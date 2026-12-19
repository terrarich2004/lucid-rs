//! Tinted-theming scheme gallery fetcher & indexer (`scheme-gallery.py`).

#![forbid(unsafe_code)]

use crate::themes::{parse_base_colors, parse_yaml_scalar_fields};
use flate2::read::GzDecoder;
use lucid_core::{atomic_write_text, home_dir};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tar::Archive;

const REPO: &str = "tinted-theming/schemes";
const BRANCH: &str = "spec-0.11";
const MAX_ARCHIVE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_YAML_BYTES: u64 = 64 * 1024;
const MAX_TOTAL_YAML_BYTES: u64 = 64 * 1024 * 1024;
const SYSTEMS: [&str; 2] = ["base16", "base24"];

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

const DOC: &str =
    "scheme-gallery.py — the colour schemes of tinted-theming, for Settings -> Palettes.

    scheme-gallery.py update     download the collection and index it
    scheme-gallery.py status     what is on disk, without downloading

https://github.com/tinted-theming/schemes (MIT) holds a few hundred base16 and
base24 schemes as small YAML files. update fetches the repo as one tarball
from codeload.github.com, which, unlike the GitHub API, has no rate limit for
anonymous use, keeps only base16/*.yaml and base24/*.yaml, and writes
index.json beside them: one entry per scheme with its name, author, variant
and colours, which is all the gallery needs to draw it. Adding a scheme as a
theme is add-theme.py's job, given the file.

Everything lives in ~/.cache/lucid/schemes. Only text is read; nothing
downloaded is ever run. Answers in json on stdout.";

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn dir() -> PathBuf {
    home_dir().join(".cache/lucid/schemes")
}

fn index_path() -> PathBuf {
    dir().join("index.json")
}

fn out_err(msg: &str) -> i32 {
    println!("{}", json!({ "ok": false, "error": msg }));
    0
}

fn luminance(hexcol: &str) -> f64 {
    let Some(hex) = hexcol
        .strip_prefix('#')
        .filter(|s| s.len() >= 6 && s.is_ascii())
    else {
        return 0.0;
    };
    let parse = |s: &str| u8::from_str_radix(s, 16).unwrap_or(0) as f64 / 255.0;
    let r = lucid_core::srgb_to_linear(parse(&hex[0..2]));
    let g = lucid_core::srgb_to_linear(parse(&hex[2..4]));
    let b = lucid_core::srgb_to_linear(parse(&hex[4..6]));
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[derive(Clone)]
struct SchemeEntry {
    name_lower: String,
    system: String,
    json: Value,
}

fn parse_scheme(path: &Path, system: &str) -> Option<SchemeEntry> {
    let raw = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let fields = parse_yaml_scalar_fields(&text);
    let colours = parse_base_colors(&text, false, false);
    if !colours.contains_key("base00") || !colours.contains_key("base05") || colours.len() < 16 {
        return None;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let name = fields
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| stem.clone());
    let base00 = colours.get("base00").cloned().unwrap_or_default();
    let variant = match fields.get("variant").map(|s| s.to_ascii_lowercase()) {
        Some(v) if v == "dark" || v == "light" => v,
        _ => {
            if luminance(&base00) > 0.4 {
                "light".to_owned()
            } else {
                "dark".to_owned()
            }
        }
    };
    let colors_vec: Vec<String> = (0..16)
        .map(|i| {
            let key = format!("base{i:02x}");
            colours.get(&key).cloned().unwrap_or_else(|| base00.clone())
        })
        .collect();
    let val = json!({
        "id": format!("{system}/{stem}"),
        "system": system,
        "name": name,
        "author": fields.get("author").map(String::as_str).unwrap_or(""),
        "variant": variant,
        "file": path.to_string_lossy(),
        "colors": colors_vec,
    });
    Some(SchemeEntry {
        name_lower: name.to_lowercase(),
        system: system.to_owned(),
        json: val,
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn index_all(root: &Path) -> Result<usize, String> {
    let mut entries = Vec::new();
    for system in SYSTEMS {
        let sys_dir = root.join(system);
        let Ok(rd) = fs::read_dir(&sys_dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("yaml"))
            .collect();
        paths.sort();
        for p in paths {
            if let Some(e) = parse_scheme(&p, system) {
                entries.push(e);
            }
        }
    }
    entries.sort_by(|a, b| {
        a.name_lower
            .cmp(&b.name_lower)
            .then_with(|| a.system.cmp(&b.system))
    });
    let count = entries.len();
    let schemes: Vec<Value> = entries.into_iter().map(|e| e.json).collect();
    let data = json!({
        "source": format!("https://github.com/{REPO}"),
        "updated": now_secs(),
        "schemes": schemes,
    });
    atomic_write_text(
        &root.join("index.json"),
        &serde_json::to_string(&data).map_err(|e| e.to_string())?,
        None,
    )
    .map_err(|e| e.to_string())?;
    Ok(count)
}

struct BoundedReader<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The download was far bigger than the gallery should be.",
            ));
        }
        Ok(n)
    }
}

fn create_staging_dir(root: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let pid = std::process::id();
    loop {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = root.join(format!(".staging-{pid}-{seq}"));
        match fs::create_dir(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn extract_and_install_tar_gz<R: Read>(reader: R, root: &Path) -> Result<usize, String> {
    let staging =
        create_staging_dir(root).map_err(|e| format!("Could not read the download: {e}"))?;
    let _guard = TempDirGuard(staging.clone());

    let bounded = BoundedReader {
        inner: reader,
        read: 0,
        limit: MAX_ARCHIVE_BYTES,
    };
    let gz = GzDecoder::new(bounded);
    let mut archive = Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("Could not read the download: {e}"))?;

    let mut extracted = 0usize;
    let mut total_yaml_bytes = 0u64;
    let mut yaml_buf = Vec::new();

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Could not read the download: {e}"))?;
        let path_bytes = entry.path_bytes();
        if path_bytes.contains(&0) {
            return Err("Archive contains an unsafe path.".to_owned());
        }
        let path = entry
            .path()
            .map_err(|e| format!("Could not read the download: {e}"))?
            .into_owned();
        if path.is_absolute() {
            return Err("Archive contains an unsafe path.".to_owned());
        }

        let mut comps = Vec::new();
        let mut non_utf8 = false;
        for comp in path.components() {
            match comp {
                Component::Normal(s) => match s.to_str() {
                    Some(st) => comps.push(st),
                    None => {
                        non_utf8 = true;
                        break;
                    }
                },
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err("Archive contains an unsafe path.".to_owned());
                }
            }
        }
        if non_utf8 || comps.len() != 3 {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }

        let sys = comps[1];
        let fname = comps[2];
        if !SYSTEMS.contains(&sys) || !fname.ends_with(".yaml") || fname.starts_with('.') {
            continue;
        }
        let header_size = entry
            .header()
            .size()
            .map_err(|e| format!("Could not read the download: {e}"))?;
        if header_size > MAX_YAML_BYTES {
            continue;
        }

        yaml_buf.clear();
        let bytes_read = (&mut entry)
            .take(MAX_YAML_BYTES + 1)
            .read_to_end(&mut yaml_buf)
            .map_err(|e| format!("Could not read the download: {e}"))?;
        if (bytes_read as u64) > MAX_YAML_BYTES {
            continue;
        }
        total_yaml_bytes = total_yaml_bytes.saturating_add(bytes_read as u64);
        if total_yaml_bytes > MAX_TOTAL_YAML_BYTES {
            return Err("The download was far bigger than the gallery should be.".to_owned());
        }

        let dest_dir = staging.join(sys);
        fs::create_dir_all(&dest_dir).map_err(|e| format!("Could not read the download: {e}"))?;
        let dest = dest_dir.join(fname);
        if dest.parent() != Some(dest_dir.as_path()) {
            return Err("Archive contains an unsafe path.".to_owned());
        }
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(mut f) => {
                io::Write::write_all(&mut f, &yaml_buf)
                    .map_err(|e| format!("Could not read the download: {e}"))?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not read the download: {e}")),
        }
        extracted += 1;
    }

    if extracted == 0 {
        return Err("The download held no schemes.".to_owned());
    }

    // Atomically swap each staged SYSTEMS subdirectory inside `root` (same filesystem, no EXDEV)
    // with `.old-<sys>` rollback on failure.
    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for sys in SYSTEMS {
        let staged = staging.join(sys);
        if !staged.is_dir() {
            continue;
        }
        let dst = root.join(sys);
        let old = root.join(format!(".old-{sys}"));
        if old.exists() {
            let _ = fs::remove_dir_all(&old);
        }
        let had_old = if dst.exists() {
            if let Err(e) = fs::rename(&dst, &old) {
                rollback_swaps(&swapped);
                return Err(format!("Could not read the download: {e}"));
            }
            true
        } else {
            false
        };
        if let Err(e) = fs::rename(&staged, &dst) {
            if had_old {
                let _ = fs::rename(&old, &dst);
            }
            rollback_swaps(&swapped);
            return Err(format!("Could not read the download: {e}"));
        }
        swapped.push((dst, had_old.then_some(old)));
    }

    let count = match index_all(root) {
        Ok(c) => c,
        Err(e) => {
            rollback_swaps(&swapped);
            return Err(format!("Could not read the download: {e}"));
        }
    };

    for (_, old_opt) in swapped {
        if let Some(old) = old_opt {
            let _ = fs::remove_dir_all(&old);
        }
    }
    Ok(count)
}

fn rollback_swaps(swapped: &[(PathBuf, Option<PathBuf>)]) {
    for (dst, old_opt) in swapped.iter().rev() {
        let _ = fs::remove_dir_all(dst);
        if let Some(old) = old_opt {
            let _ = fs::rename(old, dst);
        }
    }
}

fn download_archive_bytes(url: &str) -> Result<Vec<u8>, String> {
    let resp = lucid_core::http::fetch_url_bytes(
        url,
        60,
        MAX_ARCHIVE_BYTES as usize,
        Some("lucid-scheme-gallery"),
        &[],
    )
    .map_err(|e| {
        if e.contains("exceeded") {
            "The download was far bigger than the gallery should be.".to_owned()
        } else {
            format!("Could not download the gallery: {e}")
        }
    })?;
    if resp.status_code >= 400 {
        return Err(format!(
            "Could not download the gallery: HTTP {}",
            resp.status_code
        ));
    }
    Ok(resp.body)
}

fn cmd_update() -> i32 {
    let url = format!("https://codeload.github.com/{REPO}/tar.gz/refs/heads/{BRANCH}");
    let bytes = match download_archive_bytes(&url) {
        Ok(b) => b,
        Err(e) => return out_err(&e),
    };

    let root = dir();
    match extract_and_install_tar_gz(Cursor::new(bytes), &root) {
        Ok(count) => {
            println!(
                "{}",
                json!({ "ok": true, "count": count, "updated": now_secs() })
            );
            0
        }
        Err(e) => out_err(&e),
    }
}

fn cmd_status() -> i32 {
    let idx = index_path();
    if !idx.is_file() {
        println!("{}", json!({ "ok": true, "count": 0, "updated": 0 }));
        return 0;
    }
    let Ok(raw) = fs::read_to_string(&idx) else {
        println!("{}", json!({ "ok": true, "count": 0, "updated": 0 }));
        return 0;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        println!("{}", json!({ "ok": true, "count": 0, "updated": 0 }));
        return 0;
    };
    let count = val
        .get("schemes")
        .and_then(|v| v.as_array())
        .map_or(0, Vec::len);
    let updated = val.get("updated").and_then(|v| v.as_u64()).unwrap_or(0);
    println!(
        "{}",
        json!({ "ok": true, "count": count, "updated": updated })
    );
    0
}

/// Entrypoint for `lucid-rs scheme-gallery <update|status>`.
pub fn run_scheme_gallery(args: &[String]) -> i32 {
    match args {
        [sub] if sub == "update" => cmd_update(),
        [sub] if sub == "status" => cmd_status(),
        _ => {
            eprintln!("{DOC}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use tempfile::TempDir;

    fn sample_yaml(name: &str, bg: &str) -> String {
        format!(
            "system: \"base16\"\n\
             name: \"{name}\"\n\
             author: \"Test\"\n\
             variant: \"dark\"\n\
             palette:\n\
               base00: \"{bg}\"\n\
               base01: \"#111111\"\n\
               base02: \"#222222\"\n\
               base03: \"#333333\"\n\
               base04: \"#444444\"\n\
               base05: \"#eeeeee\"\n\
               base06: \"#ffffff\"\n\
               base07: \"#ffffff\"\n\
               base08: \"#ff0000\"\n\
               base09: \"#ff8800\"\n\
               base0A: \"#ffff00\"\n\
               base0B: \"#00ff00\"\n\
               base0C: \"#00ffff\"\n\
               base0D: \"#0000ff\"\n\
               base0E: \"#ff00ff\"\n\
               base0F: \"#880000\"\n"
        )
    }

    fn make_raw_tar_entry(name: &[u8], typeflag: u8, payload: &[u8]) -> Vec<u8> {
        let mut hdr = [0u8; 512];
        let nlen = name.len().min(100);
        hdr[..nlen].copy_from_slice(&name[..nlen]);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", payload.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].fill(b' ');
        hdr[156] = typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let csum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
        let csum_str = format!("{csum:06o}\0 ");
        hdr[148..156].copy_from_slice(csum_str.as_bytes());

        let mut out = Vec::with_capacity(512 + payload.len() + 512);
        out.extend_from_slice(&hdr);
        out.extend_from_slice(payload);
        let rem = payload.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
        out
    }

    fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn extracts_valid_tar_gz_in_memory_and_stages_in_root() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("schemes");

        let y1 = sample_yaml("Test Dark", "#101010");
        let y2 = sample_yaml("Test Light", "#f5f5f5");
        let mut tar_data = Vec::new();
        tar_data.extend_from_slice(&make_raw_tar_entry(
            b"schemes-spec-0.11/base16/test-dark.yaml",
            b'0',
            y1.as_bytes(),
        ));
        tar_data.extend_from_slice(&make_raw_tar_entry(
            b"schemes-spec-0.11/base24/test-light.yaml",
            b'0',
            y2.as_bytes(),
        ));
        tar_data.extend_from_slice(&make_raw_tar_entry(
            b"schemes-spec-0.11/README.md",
            b'0',
            b"ignored",
        ));
        tar_data.extend_from_slice(&[0u8; 1024]);
        let gz = gzip_bytes(&tar_data);

        let count = extract_and_install_tar_gz(Cursor::new(gz), &root).unwrap();
        assert_eq!(count, 2);
        assert!(root.join("base16/test-dark.yaml").is_file());
        assert!(root.join("base24/test-light.yaml").is_file());
        assert!(root.join("index.json").is_file());
        assert!(!root.join("README.md").exists());

        // No leftover staging or rollback directories.
        for entry in fs::read_dir(&root).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".staging-"), "leftover {name}");
            assert!(!name.starts_with(".old-"), "leftover {name}");
        }
    }

    #[test]
    fn invalid_archive_preserves_existing_schemes_without_pre_delete() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("schemes");
        fs::create_dir_all(root.join("base16")).unwrap();
        fs::write(root.join("base16/existing.yaml"), "keep-me").unwrap();
        fs::write(root.join("index.json"), "{\"schemes\":[]}").unwrap();

        let err1 = extract_and_install_tar_gz(Cursor::new(b"not a gzip"), &root).unwrap_err();
        assert!(!err1.is_empty());
        assert_eq!(
            fs::read_to_string(root.join("base16/existing.yaml")).unwrap(),
            "keep-me"
        );
        assert_eq!(
            fs::read_to_string(root.join("index.json")).unwrap(),
            "{\"schemes\":[]}"
        );

        // Valid gzip with zero schemes also preserves existing files.
        let mut tar_data = make_raw_tar_entry(b"schemes-spec-0.11/README.md", b'0', b"hi");
        tar_data.extend_from_slice(&[0u8; 1024]);
        let gz = gzip_bytes(&tar_data);
        let err2 = extract_and_install_tar_gz(Cursor::new(gz), &root).unwrap_err();
        assert!(err2.contains("no schemes"));
        assert_eq!(
            fs::read_to_string(root.join("base16/existing.yaml")).unwrap(),
            "keep-me"
        );
    }

    #[test]
    fn rejects_path_traversal_and_absolute_paths_and_ignores_symlinks() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("schemes");
        fs::create_dir_all(root.join("base16")).unwrap();
        fs::write(root.join("base16/existing.yaml"), "keep-me").unwrap();

        for bad_path in [
            b"../evil.yaml".as_slice(),
            b"schemes/base16/../../evil.yaml".as_slice(),
            b"/tmp/evil.yaml".as_slice(),
        ] {
            let mut tar_data = make_raw_tar_entry(bad_path, b'0', b"evil");
            tar_data.extend_from_slice(&[0u8; 1024]);
            let gz = gzip_bytes(&tar_data);
            let res = extract_and_install_tar_gz(Cursor::new(gz), &root);
            assert!(res.is_err(), "expected error for {:?}", bad_path);
            assert_eq!(
                fs::read_to_string(root.join("base16/existing.yaml")).unwrap(),
                "keep-me"
            );
            assert!(!tmp.path().join("evil.yaml").exists());
        }

        // Symlink entries must never be extracted as files.
        let y = sample_yaml("Valid", "#101010");
        let mut tar_data = Vec::new();
        tar_data.extend_from_slice(&make_raw_tar_entry(
            b"schemes-spec-0.11/base16/sym.yaml",
            b'2',
            b"",
        ));
        tar_data.extend_from_slice(&make_raw_tar_entry(
            b"schemes-spec-0.11/base16/valid.yaml",
            b'0',
            y.as_bytes(),
        ));
        tar_data.extend_from_slice(&[0u8; 1024]);
        let gz = gzip_bytes(&tar_data);
        let count = extract_and_install_tar_gz(Cursor::new(gz), &root).unwrap();
        assert_eq!(count, 1);
        assert!(!root.join("base16/sym.yaml").exists());
        assert!(root.join("base16/valid.yaml").is_file());
    }

    #[test]
    fn luminance_handles_short_and_utf8_inputs_without_panic() {
        assert_eq!(luminance(""), 0.0);
        assert_eq!(luminance("#12"), 0.0);
        assert_eq!(luminance("🦀🦀🦀🦀"), 0.0);
        assert!(luminance("#ffffff") > 0.99);
    }
}
