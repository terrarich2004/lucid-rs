//! Fast parallel XDG icon theme resolver (`resolve-icons`).
//!
//! Uses GTK `icon-theme.cache` v1.0 (`pread` O(1) hash lookup) when present and fresh,
//! falling back to parallel `walk_theme_dir` when no cache exists.

use rayon::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

fn icon_search_dirs(home: &Path) -> [PathBuf; 4] {
    [
        home.join(".local/share/icons"),
        home.join(".icons"),
        PathBuf::from("/usr/share/icons"),
        PathBuf::from("/usr/local/share/icons"),
    ]
}

fn parse_inherits_line(line: &str) -> Vec<String> {
    let s = line.trim();
    let Some((key, rest)) = s.split_once('=') else {
        return Vec::new();
    };
    if key.trim() != "Inherits" {
        return Vec::new();
    }
    rest.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

fn read_theme_inherits(dirs: &[PathBuf; 4], theme: &str) -> Vec<String> {
    for d in dirs {
        let idx_path = d.join(theme).join("index.theme");
        let Ok(file) = File::open(&idx_path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let mut in_icon_theme = false;
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_icon_theme = trimmed == "[Icon Theme]";
                continue;
            }
            if in_icon_theme
                && let Some((key, _)) = trimmed.split_once('=')
                && key.trim() == "Inherits"
            {
                return parse_inherits_line(trimmed);
            }
        }
        break;
    }
    Vec::new()
}

fn build_theme_chain(dirs: &[PathBuf; 4], start: &str) -> Vec<String> {
    let first = {
        let t = start.trim();
        if t.is_empty() { "hicolor" } else { t }
    };
    let mut queue = VecDeque::from([first.to_string()]);
    let mut seen = HashSet::new();
    let mut chain = Vec::new();
    while let Some(t) = queue.pop_front() {
        if t.is_empty() || seen.contains(&t) {
            continue;
        }
        seen.insert(t.clone());
        chain.push(t.clone());
        for parent in read_theme_inherits(dirs, &t) {
            if !parent.is_empty() && !seen.contains(&parent) {
                queue.push_back(parent);
            }
        }
    }
    if !seen.contains("hicolor") {
        chain.push("hicolor".to_string());
    }
    chain
}

fn parse_size_segment(seg: &str) -> Option<usize> {
    let (base, scale) = if let Some((b, s)) = seg.split_once('@') {
        let sc = s
            .strip_suffix('x')
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&n| (1..=8).contains(&n))?;
        (b, sc)
    } else {
        (seg, 1)
    };
    if base == "scalable" {
        return Some(1024usize.saturating_mul(scale));
    }
    if let Some((w_s, h_s)) = base.split_once('x')
        && let (Ok(w), Ok(h)) = (w_s.parse::<usize>(), h_s.parse::<usize>())
        && (1..=4096).contains(&w)
        && (1..=4096).contains(&h)
    {
        return Some(w.min(h).saturating_mul(scale));
    }
    if let Ok(n) = base.parse::<usize>()
        && (8..=4096).contains(&n)
    {
        return Some(n.saturating_mul(scale));
    }
    None
}

fn score_icon_path(chain_idx: usize, path: &str) -> usize {
    let mut s = chain_idx * 10_000;
    if path.contains("/symbolic/") {
        s += 3_000;
    }
    if path.contains("/small/") {
        s += 1_000;
    }
    let best_size = path
        .split('/')
        .filter_map(parse_size_segment)
        .max()
        .unwrap_or(0);
    let size_penalty = 1024usize.saturating_sub(best_size.min(1024)) * 2;
    s += size_penalty;
    if path.ends_with(".png") {
        s += 1;
    }
    s
}

#[inline]
fn record_candidate(
    best: &mut HashMap<String, (usize, String)>,
    stem: &str,
    chain_idx: usize,
    path_str: String,
) {
    let score = score_icon_path(chain_idx, &path_str);
    match best.get_mut(stem) {
        Some((cur_score, cur_path)) => {
            if score < *cur_score || (score == *cur_score && path_str < *cur_path) {
                *cur_score = score;
                *cur_path = path_str;
            }
        }
        None => {
            best.insert(stem.to_string(), (score, path_str));
        }
    }
}

#[inline]
fn match_icon_entry(
    entry: &fs::DirEntry,
    ft: fs::FileType,
    chain_idx: usize,
    want: &HashSet<&str>,
    best: &mut HashMap<String, (usize, String)>,
) {
    let fname_os = entry.file_name();
    let Some(fname) = fname_os.to_str() else {
        return;
    };
    let stem = if let Some(s) = fname.strip_suffix(".svg") {
        s
    } else if let Some(s) = fname.strip_suffix(".png") {
        s
    } else {
        return;
    };
    if !want.contains(stem) {
        return;
    }
    if !ft.is_file() && !ft.is_symlink() {
        return;
    }
    let path = entry.path();
    // Only stat a symlink when its stem actually matches a requested icon, avoiding
    // tens of thousands of wasted stat() syscalls across large icon themes.
    // Reject broken symlinks and directory symlinks alike.
    if ft.is_symlink() && !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return;
    }
    record_candidate(best, stem, chain_idx, path.to_string_lossy().into_owned());
}

fn walk_theme_dir(
    root: &Path,
    chain_idx: usize,
    want: &HashSet<&str>,
    best: &mut HashMap<String, (usize, String)>,
) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(entry.path());
                continue;
            }
            match_icon_entry(&entry, ft, chain_idx, want, best);
        }
    }
}

#[inline]
fn gtk_icon_hash(name: &str) -> u32 {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let mut h = (bytes[0] as i8) as i32 as u32;
    for &b in &bytes[1..] {
        h = (h << 5)
            .wrapping_sub(h)
            .wrapping_add((b as i8) as i32 as u32);
    }
    h
}

trait CacheSource {
    fn byte_len(&self) -> u64;
    fn read_exact_at(&self, buf: &mut [u8], off: u64) -> bool;
}

struct FileCache {
    file: File,
    len: u64,
}

impl CacheSource for FileCache {
    #[inline]
    fn byte_len(&self) -> u64 {
        self.len
    }

    #[inline]
    fn read_exact_at(&self, buf: &mut [u8], off: u64) -> bool {
        let Some(end) = off.checked_add(buf.len() as u64) else {
            return false;
        };
        if end > self.len {
            return false;
        }
        self.file.read_exact_at(buf, off).is_ok()
    }
}

impl CacheSource for &[u8] {
    #[inline]
    fn byte_len(&self) -> u64 {
        self.len() as u64
    }

    #[inline]
    fn read_exact_at(&self, buf: &mut [u8], off: u64) -> bool {
        let Ok(start) = usize::try_from(off) else {
            return false;
        };
        let Some(end) = start.checked_add(buf.len()) else {
            return false;
        };
        let Some(slice) = self.get(start..end) else {
            return false;
        };
        buf.copy_from_slice(slice);
        true
    }
}

#[inline]
fn read_u16_be(src: &impl CacheSource, off: u64) -> Option<u16> {
    let mut buf = [0u8; 2];
    src.read_exact_at(&mut buf, off)
        .then(|| u16::from_be_bytes(buf))
}

#[inline]
fn read_u32_be(src: &impl CacheSource, off: u64) -> Option<u32> {
    let mut buf = [0u8; 4];
    src.read_exact_at(&mut buf, off)
        .then(|| u32::from_be_bytes(buf))
}

fn read_cstr(src: &impl CacheSource, off: u64) -> Option<String> {
    let total = src.byte_len();
    if off >= total {
        return None;
    }
    let mut out = Vec::new();
    let mut cur = off;
    let mut chunk = [0u8; 256];
    while out.len() < 4096 && cur < total {
        let rem = (total - cur).min(chunk.len() as u64) as usize;
        let buf = &mut chunk[..rem];
        if !src.read_exact_at(buf, cur) {
            return None;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            out.extend_from_slice(&buf[..nul]);
            return String::from_utf8(out).ok();
        }
        out.extend_from_slice(buf);
        cur = cur.checked_add(rem as u64)?;
    }
    None
}

fn is_real_dir_chain(root: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel == "." {
        return Some(root.to_path_buf());
    }
    let mut cur = root.to_path_buf();
    for comp in rel.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            return None;
        }
        cur.push(comp);
        if !fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_dir()) {
            return None;
        }
    }
    Some(cur)
}

fn visit_gtk_icon_cache(
    root: &Path,
    src: &impl CacheSource,
    names: &[&str],
    mut on_hit: impl FnMut(usize, &str, String),
) -> bool {
    if src.byte_len() < 12 {
        return false;
    }
    let Some(major) = read_u16_be(src, 0) else {
        return false;
    };
    let Some(minor) = read_u16_be(src, 2) else {
        return false;
    };
    if major != 1 || minor != 0 {
        return false;
    }
    let Some(hash_off) = read_u32_be(src, 4).map(u64::from) else {
        return false;
    };
    let Some(dir_off) = read_u32_be(src, 8).map(u64::from) else {
        return false;
    };
    let Some(n_buckets) = read_u32_be(src, hash_off).map(u64::from) else {
        return false;
    };
    let Some(n_dirs) = read_u32_be(src, dir_off).map(u64::from) else {
        return false;
    };
    if n_buckets == 0 || n_buckets > 1_000_000 || n_dirs > 100_000 {
        return false;
    }

    let mut dir_cache: HashMap<u16, Option<PathBuf>> = HashMap::new();
    for (name_idx, &name) in names.iter().enumerate() {
        let bucket = u64::from(gtk_icon_hash(name)) % n_buckets;
        let Some(bucket_off) = bucket
            .checked_mul(4)
            .and_then(|b| hash_off.checked_add(4)?.checked_add(b))
        else {
            return false;
        };
        let Some(mut off) = read_u32_be(src, bucket_off) else {
            return false;
        };
        let mut hops = 0usize;
        while off != 0xFFFF_FFFF {
            hops += 1;
            if hops > 1024 {
                return false;
            }
            let node = u64::from(off);
            let Some(next_off) = read_u32_be(src, node) else {
                return false;
            };
            let Some(name_off_pos) = node.checked_add(4) else {
                return false;
            };
            let Some(name_off) = read_u32_be(src, name_off_pos).map(u64::from) else {
                return false;
            };
            let Some(img_off_pos) = node.checked_add(8) else {
                return false;
            };
            let Some(img_list_off) = read_u32_be(src, img_off_pos).map(u64::from) else {
                return false;
            };
            let Some(stem) = read_cstr(src, name_off) else {
                return false;
            };
            if stem == name {
                let Some(n_img) = read_u32_be(src, img_list_off).map(|v| v as usize) else {
                    return false;
                };
                if n_img > 10_000 {
                    return false;
                }
                for i in 0..n_img {
                    let Some(item) = (i as u64)
                        .checked_mul(8)
                        .and_then(|off8| img_list_off.checked_add(4)?.checked_add(off8))
                    else {
                        return false;
                    };
                    let Some(d_idx) = read_u16_be(src, item) else {
                        return false;
                    };
                    let Some(flags_pos) = item.checked_add(2) else {
                        return false;
                    };
                    let Some(flags) = read_u16_be(src, flags_pos) else {
                        return false;
                    };
                    if u64::from(d_idx) >= n_dirs {
                        return false;
                    }
                    let dir_path = if let Some(cached) = dir_cache.get(&d_idx) {
                        cached.as_ref()
                    } else {
                        let Some(dir_entry_off) = u64::from(d_idx)
                            .checked_mul(4)
                            .and_then(|off4| dir_off.checked_add(4)?.checked_add(off4))
                        else {
                            return false;
                        };
                        let Some(str_off) = read_u32_be(src, dir_entry_off).map(u64::from) else {
                            return false;
                        };
                        let Some(rel) = read_cstr(src, str_off) else {
                            return false;
                        };
                        let resolved = is_real_dir_chain(root, &rel);
                        dir_cache.insert(d_idx, resolved);
                        dir_cache.get(&d_idx).and_then(|o| o.as_ref())
                    };
                    let Some(base_dir) = dir_path else {
                        continue;
                    };
                    for (bit, ext) in [(0x02u16, ".svg"), (0x04u16, ".png")] {
                        if (flags & bit) != 0 {
                            let cand = base_dir.join(format!("{name}{ext}"));
                            if fs::metadata(&cand).is_ok_and(|m| m.is_file()) {
                                on_hit(name_idx, name, cand.to_string_lossy().into_owned());
                            }
                        }
                    }
                }
                break;
            }
            off = next_off;
        }
    }
    true
}

fn open_fresh_gtk_cache(root: &Path) -> Option<FileCache> {
    let cache_path = root.join("icon-theme.cache");
    let root_meta = fs::metadata(root).ok()?;
    let cache_meta = fs::metadata(&cache_path).ok()?;
    if !cache_meta.is_file() {
        return None;
    }
    let (root_mt, cache_mt) = (root_meta.modified().ok()?, cache_meta.modified().ok()?);
    if cache_mt < root_mt {
        return None;
    }
    let len = cache_meta.len();
    if !(12..=64 * 1024 * 1024).contains(&len) {
        return None;
    }
    let file = File::open(&cache_path).ok()?;
    Some(FileCache { file, len })
}

pub(crate) fn lookup_gtk_cache_entries(
    root: &Path,
    names: &[&str],
) -> Option<Vec<(usize, String)>> {
    let cache = open_fresh_gtk_cache(root)?;
    let mut hits = Vec::new();
    if visit_gtk_icon_cache(root, &cache, names, |idx, _name, path| {
        hits.push((idx, path));
    }) {
        Some(hits)
    } else {
        None
    }
}

fn lookup_gtk_icon_cache(
    root: &Path,
    chain_idx: usize,
    want: &HashSet<&str>,
    level_best: &mut HashMap<String, (usize, String)>,
) -> bool {
    let Some(cache) = open_fresh_gtk_cache(root) else {
        return false;
    };
    let names: Vec<&str> = want.iter().copied().collect();
    let mut local = HashMap::new();
    if !visit_gtk_icon_cache(root, &cache, &names, |_idx, name, path| {
        record_candidate(&mut local, name, chain_idx, path);
    }) {
        return false;
    }
    for (k, (score, path_str)) in local {
        match level_best.get_mut(&k) {
            Some((cur_score, cur_path)) => {
                if score < *cur_score || (score == *cur_score && path_str < *cur_path) {
                    *cur_score = score;
                    *cur_path = path_str;
                }
            }
            None => {
                level_best.insert(k, (score, path_str));
            }
        }
    }
    true
}

/// Resolve icon paths for `<theme> <name...>` using level-by-level inheritance pruning.
#[must_use]
pub fn resolve_icons_map(home: &Path, theme: &str, names: &[String]) -> HashMap<String, String> {
    if names.is_empty() {
        return HashMap::new();
    }
    let dirs = icon_search_dirs(home);
    let chain = build_theme_chain(&dirs, theme);
    let mut remaining: HashSet<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    if remaining.is_empty() {
        return HashMap::new();
    }

    let mut resolved: HashMap<String, String> = HashMap::with_capacity(remaining.len());

    // Because `score_icon_path` adds `chain_idx * 10_000` (with intra-level variance <= 6049),
    // any match at `chain_idx` strictly beats every match at any later chain level.
    // Walking level-by-level (while parallelizing subdirs within each level) skips
    // downstream themes as soon as `remaining` is empty.
    for (idx, t) in chain.iter().enumerate() {
        if remaining.is_empty() {
            break;
        }
        let chain_idx = idx + 1;
        let mut sub_roots: Vec<PathBuf> = Vec::new();
        let mut level_best: HashMap<String, (usize, String)> = HashMap::new();

        for d in &dirs {
            let root = d.join(t);
            if !root.is_dir() {
                continue;
            }
            if lookup_gtk_icon_cache(&root, chain_idx, &remaining, &mut level_best) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_dir() {
                    sub_roots.push(entry.path());
                } else {
                    match_icon_entry(&entry, ft, chain_idx, &remaining, &mut level_best);
                }
            }
        }

        if !sub_roots.is_empty() {
            let partials: Vec<HashMap<String, (usize, String)>> = sub_roots
                .par_iter()
                .map(|sub| {
                    let mut local = HashMap::new();
                    walk_theme_dir(sub, chain_idx, &remaining, &mut local);
                    local
                })
                .collect();

            for part in partials {
                for (k, (score, path_str)) in part {
                    match level_best.get_mut(&k) {
                        Some((cur_score, cur_path)) => {
                            if score < *cur_score || (score == *cur_score && path_str < *cur_path) {
                                *cur_score = score;
                                *cur_path = path_str;
                            }
                        }
                        None => {
                            level_best.insert(k, (score, path_str));
                        }
                    }
                }
            }
        }

        for (k, (_, path_str)) in level_best {
            remaining.remove(k.as_str());
            resolved.insert(k, path_str);
        }
    }

    resolved
}

/// Entrypoint for `lucid-rs resolve-icons <theme> [names...]`.
pub fn run_resolve_icons(args: &[String]) -> i32 {
    let theme = args
        .first()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("hicolor");
    let names = if args.len() > 1 { &args[1..] } else { &[] };
    let home = crate::home_dir();
    let resolved = resolve_icons_map(&home, theme, names);
    let mut keys: Vec<String> = resolved.keys().cloned().collect();
    keys.sort();
    for k in keys {
        if let Some(p) = resolved.get(&k) {
            println!("{k}\t{p}");
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn inherits_and_scoring() {
        assert_eq!(
            parse_inherits_line("Inherits=Papirus, breeze, hicolor"),
            vec!["Papirus", "breeze", "hicolor"]
        );
        assert_eq!(
            parse_inherits_line("  Inherits = Papirus , , Breeze Dark , hicolor  "),
            vec!["Papirus", "Breeze Dark", "hicolor"]
        );
        assert!(parse_inherits_line("Name=Papirus").is_empty());

        let s_scale_svg = score_icon_path(1, "/a/scalable/firefox.svg");
        let s_256_png = score_icon_path(1, "/a/256x256/firefox.png");
        let s_128_png = score_icon_path(1, "/a/128x128/firefox.png");
        let s_48_2x_png = score_icon_path(1, "/a/48x48@2x/firefox.png");
        let s_48_svg = score_icon_path(1, "/a/48x48/firefox.svg");
        let s_48_png = score_icon_path(1, "/a/48x48/firefox.png");
        let s_16_svg = score_icon_path(1, "/a/16x16/firefox.svg");
        let s_sym = score_icon_path(1, "/a/symbolic/firefox-symbolic.svg");
        let s_l2 = score_icon_path(2, "/a/scalable/firefox.svg");

        assert!(s_scale_svg < s_256_png);
        assert!(s_256_png < s_128_png);
        assert!(s_128_png < s_48_2x_png);
        assert!(s_48_2x_png < s_48_svg);
        assert!(s_48_svg < s_48_png);
        assert!(s_48_png < s_16_svg);
        assert!(s_16_svg < s_sym);
        assert!(s_sym < s_l2);
    }

    #[test]
    fn bfs_theme_chain_places_hicolor_last_and_ignores_non_icon_theme_section() {
        let tmp = tempfile::tempdir().unwrap();
        let icons = tmp.path().join(".icons");
        fs::create_dir_all(icons.join("Child")).unwrap();
        fs::create_dir_all(icons.join("ParentA")).unwrap();
        fs::create_dir_all(icons.join("ParentB")).unwrap();
        fs::create_dir_all(icons.join("Grand")).unwrap();

        fs::write(
            icons.join("Child/index.theme"),
            "[48x48/apps]\nInherits=WrongSection\n[Icon Theme]\n Inherits = ParentA , , ParentB \n",
        )
        .unwrap();
        fs::write(
            icons.join("ParentA/index.theme"),
            "[Icon Theme]\nInherits=Grand\n",
        )
        .unwrap();
        fs::write(icons.join("ParentB/index.theme"), "[Icon Theme]\n").unwrap();

        let dirs = icon_search_dirs(tmp.path());
        let chain = build_theme_chain(&dirs, "Child");
        assert_eq!(
            chain,
            vec!["Child", "ParentA", "ParentB", "Grand", "hicolor"]
        );
    }

    #[test]
    fn size_tie_breaking_prefers_256_over_16_and_rejects_broken_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let tdir = tmp.path().join(".icons/TestSize");
        let dir16 = tdir.join("16x16/apps");
        let dir256 = tdir.join("256x256/apps");
        let dir_scale = tdir.join("scalable/apps");
        fs::create_dir_all(&dir16).unwrap();
        fs::create_dir_all(&dir256).unwrap();
        fs::create_dir_all(&dir_scale).unwrap();

        let p16 = dir16.join("app.png");
        let p256 = dir256.join("app.png");
        fs::write(&p16, b"16").unwrap();
        fs::write(&p256, b"256").unwrap();

        // Broken symlink in scalable should be ignored so 256x256 wins.
        let broken = dir_scale.join("app.svg");
        symlink("/nonexistent/target/app.svg", &broken).unwrap();

        let only_broken = dir_scale.join("dead-only.svg");
        symlink("/nonexistent/target/dead.svg", &only_broken).unwrap();

        let res = resolve_icons_map(tmp.path(), "TestSize", &["app".into(), "dead-only".into()]);
        assert_eq!(res.get("app").unwrap(), &p256.to_string_lossy().to_string());
        assert!(!res.contains_key("dead-only"));
    }

    #[test]
    fn level_dominance_and_early_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let top_apps = base.join(".icons/TopTheme/48x48/apps");
        let fallback_apps = base.join(".icons/FallbackTheme/scalable/apps");
        fs::create_dir_all(&top_apps).unwrap();
        fs::create_dir_all(&fallback_apps).unwrap();
        fs::write(
            base.join(".icons/TopTheme/index.theme"),
            "[Icon Theme]\nInherits=FallbackTheme\n",
        )
        .unwrap();
        let top_png = base.join(".icons/TopTheme/48x48/small/foo.png");
        fs::create_dir_all(top_png.parent().unwrap()).unwrap();
        fs::write(&top_png, b"").unwrap();
        let fall_svg = fallback_apps.join("foo.svg");
        let fall_bar = fallback_apps.join("bar.svg");
        fs::write(&fall_svg, b"").unwrap();
        fs::write(&fall_bar, b"").unwrap();

        let res = resolve_icons_map(base, "TopTheme", &["foo".into(), "bar".into()]);
        assert_eq!(
            res.get("foo").unwrap(),
            &top_png.to_string_lossy().to_string()
        );
        assert_eq!(
            res.get("bar").unwrap(),
            &fall_bar.to_string_lossy().to_string()
        );
    }

    #[test]
    fn gtk_icon_cache_hash_lookup_and_truncated_safety() {
        assert_eq!(gtk_icon_hash("firefox"), 0xCD5E_62D9);
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let apps = base.join(".icons/CacheTheme/48x48/apps");
        fs::create_dir_all(&apps).unwrap();
        let icon_svg = apps.join("my-app.svg");
        fs::write(&icon_svg, b"<svg/>").unwrap();

        // Build minimal valid GTK icon-theme.cache v1.0 (1 bucket, 1 dir)
        let mut buf = Vec::new();
        // header: major=1, minor=0, hash_off=12, dir_off=24
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&12u32.to_be_bytes());
        buf.extend_from_slice(&24u32.to_be_bytes());
        // hash table at 12: n_buckets=1, bucket[0]=36
        buf.extend_from_slice(&1u32.to_be_bytes());
        buf.extend_from_slice(&36u32.to_be_bytes());
        // dir list at 24: n_dirs=1, dir_off[0]=64
        buf.extend_from_slice(&1u32.to_be_bytes()); // n_dirs=1 (24..28)
        buf.extend_from_slice(&64u32.to_be_bytes()); // dir[0] str_off=64 (28..32)
        buf.extend_from_slice(&0u32.to_be_bytes()); // pad to 36 (32..36)
        // node at 36: next=0xFFFFFFFF, name_off=75, img_list_off=48
        buf.extend_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        buf.extend_from_slice(&75u32.to_be_bytes());
        buf.extend_from_slice(&48u32.to_be_bytes());
        // img_list at 48: n_img=1, d_idx=0, flags=0x02 (svg), data=0 (48..60)
        buf.extend_from_slice(&1u32.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&0x02u16.to_be_bytes());
        buf.extend_from_slice(&0u32.to_be_bytes());
        buf.extend_from_slice(&0u32.to_be_bytes()); // pad to 64
        buf.extend_from_slice(b"48x48/apps\0"); // offset 64..75
        buf.extend_from_slice(b"my-app\0"); // offset 75..82

        let theme_root = base.join(".icons/CacheTheme");
        fs::write(theme_root.join("icon-theme.cache"), &buf).unwrap();

        let res = resolve_icons_map(base, "CacheTheme", &["my-app".into()]);
        assert_eq!(
            res.get("my-app").unwrap(),
            &icon_svg.to_string_lossy().to_string()
        );

        // Truncating the cache at every byte length < full must not panic and must reject cleanly,
        // falling back to directory walk when written to disk.
        for trunc in 0..buf.len() {
            let slice: &[u8] = &buf[..trunc];
            assert!(
                !visit_gtk_icon_cache(&theme_root, &slice, &["my-app"], |_, _, _| {}),
                "truncated length {trunc} should fail gracefully"
            );
        }

        fs::write(theme_root.join("icon-theme.cache"), &buf[..20]).unwrap();
        let fallback_res = resolve_icons_map(base, "CacheTheme", &["my-app".into()]);
        assert_eq!(
            fallback_res.get("my-app").unwrap(),
            &icon_svg.to_string_lossy().to_string()
        );
    }
}
