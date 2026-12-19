//! Parallel directory tree scanner, largest-file heap, and sample-hash duplicate finder (`storage scan`).

use crate::classify::{
    BY_KIND, CAT_OTHER, CAT_SYSTEM, CATS, KIND_CAT, is_library_path, kind_of, path_rules,
};
use crate::volumes::{MountRow, mount_of, mountinfo, statvfs};
use crate::{MIB, env_dirs, realpath_str};
use jwalk::WalkDirGeneric;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use xxhash_rust::xxh3::Xxh3;

const MAX_KIDS: usize = 120;
const MAX_SCAN_DEPTH: usize = 256;
const LARGE_MIN: u64 = 64 * MIB;
const LARGE_KEEP: usize = 60;
const DUP_MIN: u64 = 16 * MIB;
const DUP_KEEP: usize = 40;

#[derive(Clone, Eq, PartialEq)]
struct LargeItem {
    size: u64,
    path: String,
    mtime: i64,
    kind: usize,
}

impl Ord for LargeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order for min-heap
        other
            .size
            .cmp(&self.size)
            .then_with(|| other.path.cmp(&self.path))
            .then_with(|| other.mtime.cmp(&self.mtime))
            .then_with(|| other.kind.cmp(&self.kind))
    }
}

impl PartialOrd for LargeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone)]
struct DupeCandidate {
    path: String,
    blocks_bytes: u64,
    mtime: i64,
    kind: usize,
}

#[derive(Serialize)]
struct DupeFileOut {
    p: String,
    s: u64,
    m: i64,
    k: usize,
}

#[derive(Serialize)]
struct DupeGroupOut {
    size: u64,
    waste: u64,
    files: Vec<DupeFileOut>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TreeNode {
    Dir {
        n: String,
        t: u8,
        s: u64,
        f: u64,
        k: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        u: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        c: Option<Vec<TreeNode>>,
    },
    File {
        n: String,
        t: u8,
        s: u64,
        k: usize,
        m: i64,
    },
    Other {
        n: String,
        t: u8,
        s: u64,
        o: u64,
    },
}

impl TreeNode {
    fn size(&self) -> u64 {
        match self {
            TreeNode::Dir { s, .. } | TreeNode::File { s, .. } | TreeNode::Other { s, .. } => *s,
        }
    }
}

fn sample_hash(path: &str, size: u64) -> Option<u128> {
    const CHUNK: usize = 64 * 1024;
    const SAMPLES: u64 = 9;
    let mut f = File::open(path).ok()?;
    let mut hasher = Xxh3::new();
    let mut buf = vec![0u8; CHUNK];
    if size <= SAMPLES * CHUNK as u64 {
        loop {
            let mut read_total = 0usize;
            while read_total < CHUNK {
                match f.read(&mut buf[read_total..]) {
                    Ok(0) => break,
                    Ok(n) => read_total += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
            if read_total == 0 {
                break;
            }
            hasher.update(&buf[..read_total]);
            if read_total < CHUNK {
                break;
            }
        }
        return Some(hasher.digest128());
    }

    let span = u128::from(size.saturating_sub(CHUNK as u64));
    for i in 0..SAMPLES {
        let off = u64::try_from(span * u128::from(i) / u128::from(SAMPLES - 1)).unwrap_or(u64::MAX);
        f.seek(SeekFrom::Start(off)).ok()?;
        let mut read_total = 0usize;
        while read_total < CHUNK {
            match f.read(&mut buf[read_total..]) {
                Ok(0) => break,
                Ok(n) => read_total += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        hasher.update(&buf[..read_total]);
    }
    Some(hasher.digest128())
}

#[derive(Debug, Default)]
struct ScanState;

impl jwalk::ClientState for ScanState {
    type ReadDirState = ();
    type DirEntryState = Option<fs::Metadata>;
}

struct DirAcc {
    depth: usize,
    name: String,
    cat: i8,
    size: u64,
    count: u64,
    kinds: [u64; 8],
    kids: Vec<TreeNode>,
    small_s: u64,
    small_n: u64,
}

impl DirAcc {
    fn new(depth: usize, name: String, cat: i8, own: u64) -> Self {
        Self {
            depth,
            name,
            cat,
            size: own,
            count: 0,
            kinds: [0; 8],
            kids: Vec::new(),
            small_s: 0,
            small_n: 0,
        }
    }

    fn attach_child(&mut self, node: TreeNode, child_kinds: [u64; 8], keep_min: u64) {
        for (i, v) in child_kinds.iter().enumerate() {
            self.kinds[i] += *v;
        }
        let sub_s = node.size();
        self.size += sub_s;
        if let TreeNode::Dir { f, .. } = &node {
            self.count += *f;
        }
        if sub_s >= keep_min {
            self.kids.push(node);
        } else {
            self.small_s += sub_s;
            self.small_n += 1;
        }
    }

    fn finalize(mut self) -> (TreeNode, [u64; 8]) {
        self.kids.sort_by_key(|node| Reverse(node.size()));
        if self.kids.len() > MAX_KIDS {
            for node in self.kids.drain(MAX_KIDS..) {
                self.small_s += node.size();
                self.small_n += 1;
            }
        }
        if self.small_s > 0 || self.small_n > 0 {
            self.kids.push(TreeNode::Other {
                n: String::new(),
                t: 2,
                s: self.small_s,
                o: self.small_n,
            });
        }

        let dom_kind = if self.size > 0 {
            let mut best_idx = 0usize;
            let mut best_val = self.kinds[0];
            for (i, &val) in self.kinds.iter().enumerate().skip(1) {
                if val > best_val {
                    best_val = val;
                    best_idx = i;
                }
            }
            best_idx
        } else {
            0
        };

        let node = TreeNode::Dir {
            n: self.name,
            t: 1,
            s: self.size,
            f: self.count,
            k: dom_kind,
            u: None,
            c: if self.kids.is_empty() {
                None
            } else {
                Some(self.kids)
            },
        };
        (node, self.kinds)
    }
}

struct Scanner {
    keep_min: u64,
    rules: HashMap<String, i8>,
    skip: HashSet<String>,
    files: u64,
    bytes: u64,
    errors: u64,
    cats: [u64; 12],
    large: BinaryHeap<LargeItem>,
    seen_links: HashSet<(u64, u64)>,
    sizes: HashMap<u64, Vec<DupeCandidate>>,
    last_tick: Instant,
}

impl Scanner {
    fn tick(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_tick).as_secs_f64() > 0.2 {
            self.last_tick = now;
            let stdout = io::stdout();
            let mut h = stdout.lock();
            let _ = writeln!(h, "p {} {}", self.files, self.bytes);
            let _ = h.flush();
        }
    }

    fn add_cat_bytes(&mut self, cat: i8, bytes: u64) {
        let idx = usize::try_from(cat)
            .ok()
            .filter(|&i| i < self.cats.len())
            .unwrap_or(CAT_OTHER);
        self.cats[idx] += bytes;
        self.bytes += bytes;
    }

    fn walk(&mut self, root: &Path, root_name: &str, cat: i8, own: u64) -> TreeNode {
        let skip_arc = Arc::new(std::mem::take(&mut self.skip));

        let walker = WalkDirGeneric::<ScanState>::new(root)
            .skip_hidden(false)
            .follow_links(false)
            .max_depth(MAX_SCAN_DEPTH)
            .sort(false)
            .process_read_dir(move |depth, _dir_path, _state, children| {
                if depth.is_none() {
                    return;
                }
                children.retain_mut(|res| {
                    let Ok(entry) = res else {
                        return true;
                    };
                    let is_dir = entry.file_type().is_dir();
                    let entry_path = entry.path();
                    if is_dir
                        && !skip_arc.is_empty()
                        && skip_arc.contains(entry_path.to_string_lossy().as_ref())
                    {
                        return false;
                    }
                    let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                        entry.read_children = None;
                        return true;
                    };
                    entry.client_state = Some(meta);
                    true
                });
            });

        let mut dir_stack: Vec<DirAcc> = Vec::new();
        for item in walker {
            let Ok(entry) = item else {
                self.errors += 1;
                continue;
            };
            let depth = entry.depth();
            if depth == 0 {
                self.add_cat_bytes(cat, own);
                if entry
                    .read_children
                    .as_ref()
                    .and_then(|rc| rc.error())
                    .is_some()
                {
                    self.errors += 1;
                    return TreeNode::Dir {
                        n: root_name.to_owned(),
                        t: 1,
                        s: own,
                        f: 0,
                        k: 0,
                        u: Some(1),
                        c: None,
                    };
                }
                dir_stack.push(DirAcc::new(0, root_name.to_owned(), cat, own));
                continue;
            }

            while dir_stack.last().is_some_and(|top| top.depth >= depth) {
                if let Some(finished) = dir_stack.pop() {
                    let (node, child_kinds) = finished.finalize();
                    if let Some(parent) = dir_stack.last_mut() {
                        parent.attach_child(node, child_kinds, self.keep_min);
                    }
                }
            }

            let Some(meta) = entry.client_state.as_ref() else {
                self.errors += 1;
                continue;
            };
            let entry_path = entry.path();
            let entry_str = entry_path.to_string_lossy().into_owned();
            let entry_name = entry.file_name().to_string_lossy().into_owned();
            let parent_cat = dir_stack.last().map_or(cat, |d| d.cat);

            if meta.file_type().is_dir() {
                let next_cat = self.rules.get(&entry_str).copied().unwrap_or(parent_cat);
                let dir_own = meta.blocks() * 512;
                self.add_cat_bytes(next_cat, dir_own);
                if entry
                    .read_children
                    .as_ref()
                    .and_then(|rc| rc.error())
                    .is_some()
                {
                    self.errors += 1;
                    let unreadable = TreeNode::Dir {
                        n: entry_name,
                        t: 1,
                        s: dir_own,
                        f: 0,
                        k: 0,
                        u: Some(1),
                        c: None,
                    };
                    if let Some(parent) = dir_stack.last_mut() {
                        parent.attach_child(unreadable, [0; 8], self.keep_min);
                    }
                } else {
                    dir_stack.push(DirAcc::new(depth, entry_name, next_cat, dir_own));
                }
                continue;
            }

            if meta.nlink() > 1 {
                let key = (meta.dev(), meta.ino());
                if !self.seen_links.insert(key) {
                    continue;
                }
            }

            let b = meta.blocks() * 512;
            let is_reg = meta.file_type().is_file();
            let k = if is_reg {
                kind_of(&entry_name, meta.mode())
            } else {
                0
            };

            self.files += 1;
            let c = self.rules.get(&entry_str).copied().unwrap_or(parent_cat);
            let cat_idx = if c == BY_KIND {
                KIND_CAT[k]
            } else {
                usize::try_from(c)
                    .ok()
                    .filter(|&i| i < self.cats.len())
                    .unwrap_or(CAT_OTHER)
            };
            self.cats[cat_idx] += b;
            self.bytes += b;

            if let Some(parent) = dir_stack.last_mut() {
                parent.kinds[k] += b;
                parent.size += b;
                parent.count += 1;
                if b >= self.keep_min {
                    parent.kids.push(TreeNode::File {
                        n: entry_name,
                        t: 0,
                        s: b,
                        k,
                        m: meta.mtime(),
                    });
                } else {
                    parent.small_s += b;
                    parent.small_n += 1;
                }
            }

            if c == BY_KIND && b >= DUP_MIN && is_reg && !is_library_path(&entry_str) {
                if !entry_str.contains("/.") {
                    self.sizes
                        .entry(meta.size())
                        .or_default()
                        .push(DupeCandidate {
                            path: entry_str.clone(),
                            blocks_bytes: b,
                            mtime: meta.mtime(),
                            kind: k,
                        });
                }
                if b >= LARGE_MIN {
                    let item = LargeItem {
                        size: b,
                        path: entry_str,
                        mtime: meta.mtime(),
                        kind: k,
                    };
                    if self.large.len() < LARGE_KEEP {
                        self.large.push(item);
                    } else if let Some(top) = self.large.peek()
                        && item.size > top.size
                    {
                        self.large.pop();
                        self.large.push(item);
                    }
                }
            }

            if (self.files & 1023) == 0 {
                self.tick();
            }
        }

        while dir_stack.len() > 1 {
            if let Some(finished) = dir_stack.pop() {
                let (node, child_kinds) = finished.finalize();
                if let Some(parent) = dir_stack.last_mut() {
                    parent.attach_child(node, child_kinds, self.keep_min);
                }
            }
        }

        if let Some(root_acc) = dir_stack.pop() {
            root_acc.finalize().0
        } else {
            self.errors += 1;
            TreeNode::Dir {
                n: root_name.to_owned(),
                t: 1,
                s: own,
                f: 0,
                k: 0,
                u: Some(1),
                c: None,
            }
        }
    }

    fn dupes(&self) -> Vec<DupeGroupOut> {
        let candidates: Vec<(u64, &Vec<DupeCandidate>)> = self
            .sizes
            .iter()
            .filter(|(_, fs)| fs.len() >= 2)
            .map(|(&sz, fs)| (sz, fs))
            .collect();

        let mut groups: Vec<DupeGroupOut> = candidates
            .par_iter()
            .flat_map_iter(|&(size, files)| {
                let mut by: HashMap<u128, Vec<DupeFileOut>> = HashMap::new();
                for cand in files {
                    if let Some(h) = sample_hash(&cand.path, size) {
                        by.entry(h).or_default().push(DupeFileOut {
                            p: cand.path.clone(),
                            s: cand.blocks_bytes,
                            m: cand.mtime,
                            k: cand.kind,
                        });
                    }
                }
                let mut local = Vec::new();
                for (_, mut fs) in by {
                    if fs.len() > 1 {
                        fs.sort_by_key(|f| f.m);
                        let sum: u64 = fs.iter().map(|f| f.s).sum();
                        let max: u64 = fs.iter().map(|f| f.s).max().unwrap_or(0);
                        local.push(DupeGroupOut {
                            size,
                            waste: sum - max,
                            files: fs,
                        });
                    }
                }
                local
            })
            .collect();

        groups.sort_by_key(|g| Reverse(g.waste));
        groups.truncate(DUP_KEEP);
        groups
    }
}

fn atomic_write_bytes(dest_path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = match dest_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;

    let target_mode = match fs::symlink_metadata(dest_path) {
        Ok(m) if !m.file_type().is_symlink() => m.permissions().mode() & 0o777,
        _ => 0o644,
    };

    let pid = std::process::id();
    let (mut file, tmp_path) = loop {
        let seq = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let candidate = parent.join(format!(".lucid-scan.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    let res = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        file.set_permissions(Permissions::from_mode(target_mode))?;
        drop(file);
        fs::rename(&tmp_path, dest_path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn is_shorter_mount(candidate: &str, current: &str) -> bool {
    if candidate == "/" {
        return current != "/";
    }
    if current == "/" {
        return false;
    }
    let cand_len = candidate.chars().count();
    let curr_len = current.chars().count();
    cand_len < curr_len || (cand_len == curr_len && candidate < current)
}

fn root_covers(parent_root: &str, child_root: &str) -> bool {
    if parent_root == "/" {
        return true;
    }
    child_root == parent_root
        || (child_root.starts_with(parent_root)
            && child_root.as_bytes().get(parent_root.len()) == Some(&b'/'))
}

fn is_snapshot_mount(r: &MountRow) -> bool {
    r.root.contains("snapshot") || r.mount.ends_with("/.snapshots")
}

fn compute_skip_paths(root: &str, rows: &[MountRow], vol: Option<&MountRow>) -> HashSet<String> {
    let source = vol.map_or("", |v| v.source.as_str());
    let mut primary_by_dev_root: HashMap<(&str, &str), &str> = HashMap::new();
    let mut primary_roots_by_dev: HashMap<&str, Vec<&str>> = HashMap::new();

    for r in rows {
        if r.source != source || is_snapshot_mount(r) {
            continue;
        }
        let key = (r.dev_id.as_str(), r.root.as_str());
        match primary_by_dev_root.get(&key) {
            Some(&cur) if !is_shorter_mount(r.mount.as_str(), cur) => {}
            _ => {
                primary_by_dev_root.insert(key, r.mount.as_str());
            }
        }
    }
    for &(dev_id, m_root) in primary_by_dev_root.keys() {
        primary_roots_by_dev.entry(dev_id).or_default().push(m_root);
    }

    let mut skip = HashSet::new();
    for r in rows {
        let m = r.mount.as_str();
        if m == root {
            continue;
        }
        if r.source != source || is_snapshot_mount(r) {
            skip.insert(m.to_owned());
            continue;
        }
        let is_primary = primary_by_dev_root
            .get(&(r.dev_id.as_str(), r.root.as_str()))
            .is_some_and(|&p| p == m);
        let covered_by_ancestor =
            primary_roots_by_dev
                .get(r.dev_id.as_str())
                .is_some_and(|roots| {
                    roots.iter().any(|&parent_root| {
                        parent_root != r.root && root_covers(parent_root, &r.root)
                    })
                });
        if !is_primary || covered_by_ancestor {
            skip.insert(m.to_owned());
        }
    }
    skip
}

pub(crate) fn cmd_scan(raw_root: &str, dest: &str, hint: u64) -> i32 {
    let (home, cache, data, trash, uid) = env_dirs();
    let root = realpath_str(raw_root);
    let rows = mountinfo();
    let vol = mount_of(&root, &rows);
    let source = vol.map_or_else(String::new, |v| v.source.clone());

    let skip = compute_skip_paths(&root, &rows, vol);

    let sv = statvfs(&root).unwrap_or_default();
    let at_mount = vol.is_some_and(|v| v.mount == root);
    let keep_min = if hint > 0 {
        (64 * 1024).max(hint / 30_000)
    } else {
        MIB.max(sv.used / 40_000)
    };
    let mount_str = vol.map_or(root.as_str(), |v| v.mount.as_str());
    let rules = path_rules(mount_str, &home, &cache, &data, &trash, uid);

    let mut cat = if vol.is_some_and(|v| v.mount == "/") {
        CAT_SYSTEM
    } else {
        BY_KIND
    };
    let mut p = PathBuf::from(&root);
    loop {
        let ps = p.to_string_lossy();
        if let Some(&c) = rules.get(ps.as_ref()) {
            cat = c;
            break;
        }
        if ps == "/" || ps.is_empty() {
            break;
        }
        if !p.pop() {
            break;
        }
    }
    let home_vol = mount_of(&home, &rows);

    let t0 = Instant::now();
    let mut scanner = Scanner {
        keep_min,
        rules,
        skip,
        files: 0,
        bytes: 0,
        errors: 0,
        cats: [0; 12],
        large: BinaryHeap::new(),
        seen_links: HashSet::new(),
        sizes: HashMap::new(),
        last_tick: Instant::now() - std::time::Duration::from_secs(1),
    };

    let own = fs::symlink_metadata(&root)
        .map(|m| m.blocks() * 512)
        .unwrap_or(0);
    let root_name = Path::new(&root)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| root.clone());

    let tree = scanner.walk(Path::new(&root), &root_name, cat, own);
    let dupes = if hint == 0 {
        scanner.dupes()
    } else {
        Vec::new()
    };
    let mut large_vec: Vec<LargeItem> = scanner.large.into_iter().collect();
    large_vec.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.path.cmp(&a.path))
            .then_with(|| b.mtime.cmp(&a.mtime))
            .then_with(|| b.kind.cmp(&a.kind))
    });
    let large_json: Vec<Value> = large_vec
        .into_iter()
        .map(|it| json!({ "p": it.path, "s": it.size, "m": it.mtime, "k": it.kind }))
        .collect();

    let home_prefix = format!("{}/", root.trim_end_matches('/'));
    let home_match = home_vol.is_some_and(|hv| hv.source == source)
        && format!("{home}/").starts_with(&home_prefix);
    let home_field = if home_match { home } else { String::new() };

    let mut cats_map = Map::new();
    for (i, &v) in scanner.cats.iter().enumerate() {
        if v > 0 {
            cats_map.insert(CATS[i].to_owned(), json!(v));
        }
    }

    let now_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let took = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;

    let result = json!({
        "v": 1,
        "root": root,
        "mount": vol.map_or(root.as_str(), |v| v.mount.as_str()),
        "source": source,
        "atMount": at_mount,
        "time": now_sec,
        "took": took,
        "size": sv.size,
        "used": sv.used,
        "avail": sv.avail,
        "files": scanner.files,
        "scanned": scanner.bytes,
        "errors": scanner.errors,
        "keepMin": keep_min,
        "home": home_field,
        "cats": Value::Object(cats_map),
        "large": large_json,
        "dupes": dupes,
        "tree": tree,
    });

    let dest_path = Path::new(dest);
    let Ok(json_bytes) = serde_json::to_vec(&result) else {
        return 1;
    };
    if atomic_write_bytes(dest_path, &json_bytes).is_err() {
        return 1;
    }

    let stdout = io::stdout();
    let mut h = stdout.lock();
    let _ = writeln!(
        h,
        "d {} {} {}",
        scanner.files, scanner.bytes, scanner.errors
    );
    let _ = h.flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn sample_hash_distinguishes_content_and_samples_large_files() {
        let dir = TempDir::new().unwrap();
        let a = dir.path().join("a.bin");
        let b = dir.path().join("b.bin");
        let c = dir.path().join("c.bin");

        fs::write(&a, vec![0xAAu8; 4096]).unwrap();
        fs::write(&b, vec![0xAAu8; 4096]).unwrap();
        fs::write(&c, vec![0xBBu8; 4096]).unwrap();

        let ha = sample_hash(a.to_str().unwrap(), 4096).unwrap();
        let hb = sample_hash(b.to_str().unwrap(), 4096).unwrap();
        let hc = sample_hash(c.to_str().unwrap(), 4096).unwrap();
        assert_eq!(ha, hb);
        assert_ne!(ha, hc);
        assert!(sample_hash("/nonexistent_lucid_test_file", 10).is_none());

        // Large file (> 512 KiB): difference in middle must change sample hash
        let big1 = dir.path().join("big1.bin");
        let big2 = dir.path().join("big2.bin");
        let data1 = vec![0x11u8; 700 * 1024];
        let mut data2 = vec![0x11u8; 700 * 1024];
        data2[350 * 1024] = 0x99;
        fs::write(&big1, &data1).unwrap();
        fs::write(&big2, &data2).unwrap();
        let hb1 = sample_hash(big1.to_str().unwrap(), data1.len() as u64).unwrap();
        let hb2 = sample_hash(big2.to_str().unwrap(), data2.len() as u64).unwrap();
        assert_ne!(hb1, hb2);
    }

    #[test]
    fn atomic_write_bytes_creates_and_replaces_without_temp_leak() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("nested").join("scan.json");
        atomic_write_bytes(&target, b"{\"v\":1}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"v\":1}");

        atomic_write_bytes(&target, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"v\":2}");

        let entries: Vec<_> = fs::read_dir(dir.path().join("nested"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["scan.json"]);
    }

    #[test]
    fn scan_temp_dir_counts_hidden_skips_symlink_dirs_and_detects_dupes() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        let hidden = dir.path().join(".hidden_dir");
        let outside = TempDir::new().unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&hidden).unwrap();

        fs::write(sub.join("notes.rs"), b"fn main() {}\n").unwrap();
        fs::write(hidden.join("secret.txt"), b"hidden\n").unwrap();
        fs::write(outside.path().join("external.bin"), vec![1u8; 8192]).unwrap();
        // Symlinked directory must NOT be traversed when follow_links(false)
        symlink(outside.path(), dir.path().join("link_dir")).unwrap();

        let out_json = dir.path().join("out").join("result.json");
        let rc = cmd_scan(dir.path().to_str().unwrap(), out_json.to_str().unwrap(), 1);
        assert_eq!(rc, 0);

        let parsed: Value = serde_json::from_slice(&fs::read(&out_json).unwrap()).unwrap();
        assert_eq!(parsed["v"], 1);
        assert_eq!(parsed["errors"], 0);
        // 2 regular files + 1 symlink entry = 3 non-dir entries; outside/external.bin is NOT counted
        assert_eq!(parsed["files"], 3);
        assert!(parsed["tree"]["c"].is_array());

        // Verify duplicate detection via xxh3 sample_hash on real files
        let d1 = sub.join("dupe1.bin");
        let d2 = sub.join("dupe2.bin");
        let payload = vec![0x5Au8; 700 * 1024];
        fs::write(&d1, &payload).unwrap();
        fs::write(&d2, &payload).unwrap();
        let mut scanner = Scanner {
            keep_min: 1,
            rules: HashMap::new(),
            skip: HashSet::new(),
            files: 0,
            bytes: 0,
            errors: 0,
            cats: [0; 12],
            large: BinaryHeap::new(),
            seen_links: HashSet::new(),
            sizes: HashMap::new(),
            last_tick: Instant::now(),
        };
        let sz = payload.len() as u64;
        scanner.sizes.insert(
            sz,
            vec![
                DupeCandidate {
                    path: d1.to_string_lossy().into_owned(),
                    blocks_bytes: sz,
                    mtime: 100,
                    kind: 0,
                },
                DupeCandidate {
                    path: d2.to_string_lossy().into_owned(),
                    blocks_bytes: sz,
                    mtime: 200,
                    kind: 0,
                },
            ],
        );
        let dupes = scanner.dupes();
        assert_eq!(dupes.len(), 1);
        assert_eq!(dupes[0].files.len(), 2);
        assert_eq!(dupes[0].size, sz);
        assert_eq!(dupes[0].waste, sz);
    }

    #[test]
    fn compute_skip_paths_deterministically_prunes_bind_mounts_and_snapshots() {
        use crate::volumes::parse_mountinfo;

        let sample = "\
22 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
30 22 259:2 / /mnt/z_root_bind rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
31 22 259:2 /var/log /home/user/log_bind rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
32 22 0:29 /@home /mnt/b_home rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
33 22 0:29 /@home /mnt/a_home rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
34 22 0:30 /@snapshots /.snapshots rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
35 22 0:26 / /proc rw,nosuid - proc proc rw\n";
        let rows = parse_mountinfo(sample);
        let vol = mount_of("/", &rows);
        let skip = compute_skip_paths("/", &rows, vol);

        // Bind mount of `/` and subdirectory bind mount are pruned; `/` is kept.
        assert!(!skip.contains("/"));
        assert!(skip.contains("/mnt/z_root_bind"));
        assert!(skip.contains("/home/user/log_bind"));
        // Equal-length bind mounts on same `(dev_id, root)` deterministically keep lexicographically smaller `/mnt/a_home`.
        assert!(!skip.contains("/mnt/a_home"));
        assert!(skip.contains("/mnt/b_home"));
        // Snapshot & foreign filesystem mounts are pruned.
        assert!(skip.contains("/.snapshots"));
        assert!(skip.contains("/proc"));

        // Reversed mountinfo order produces the exact same skip set.
        let reversed_lines: Vec<&str> = sample.lines().rev().collect();
        let rows_rev = parse_mountinfo(&reversed_lines.join("\n"));
        let vol_rev = mount_of("/", &rows_rev);
        assert_eq!(compute_skip_paths("/", &rows_rev, vol_rev), skip);

        // Scanning a bind mount directly must never prune the scan root itself.
        let skip_bind_root = compute_skip_paths("/mnt/z_root_bind", &rows, vol);
        assert!(!skip_bind_root.contains("/mnt/z_root_bind"));
    }

    #[test]
    fn scanner_walk_skips_precomputed_bind_mount_dir_and_keeps_siblings() {
        let dir = TempDir::new().unwrap();
        let keep_dir = dir.path().join("keep");
        let skip_dir = dir.path().join("bind_dup");
        fs::create_dir_all(&keep_dir).unwrap();
        fs::create_dir_all(&skip_dir).unwrap();
        fs::write(keep_dir.join("a.txt"), vec![b'x'; 4096]).unwrap();
        fs::write(skip_dir.join("b.txt"), vec![b'y'; 4096]).unwrap();

        let mut skip = HashSet::new();
        skip.insert(skip_dir.to_string_lossy().into_owned());

        let mut scanner = Scanner {
            keep_min: 1,
            rules: HashMap::new(),
            skip,
            files: 0,
            bytes: 0,
            errors: 0,
            cats: [0; 12],
            large: BinaryHeap::new(),
            seen_links: HashSet::new(),
            sizes: HashMap::new(),
            last_tick: Instant::now(),
        };
        let tree = scanner.walk(dir.path(), "root", BY_KIND, 0);
        assert_eq!(scanner.files, 1);
        assert_eq!(scanner.errors, 0);
        if let TreeNode::Dir { c: Some(kids), .. } = tree {
            assert_eq!(kids.len(), 1);
            if let TreeNode::Dir { n, .. } = &kids[0] {
                assert_eq!(n, "keep");
            } else {
                panic!("expected directory child");
            }
        } else {
            panic!("expected directory children");
        }
    }
}
