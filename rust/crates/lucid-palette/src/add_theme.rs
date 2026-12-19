//! Scheme repo / folder / file importer (`add-theme.py`).

#![forbid(unsafe_code)]

use crate::themes::{parse_base_colors, py_title, read_lucid_palette, save_theme, theme_dir};
use crate::{build_palette, hue_sat_hex, tone_hex};
use lucid_core::{expand_tilde_path, home_dir, unique_path, which_exe};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, DirBuilder};
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(60);

const TEXT_EXT: [&str; 17] = [
    ".json",
    ".yaml",
    ".yml",
    ".toml",
    ".lua",
    ".css",
    ".scss",
    ".conf",
    ".cfg",
    ".ini",
    ".txt",
    ".md",
    ".xresources",
    ".itermcolors",
    ".theme",
    ".colors",
    ".tmtheme",
];
// Keep `.vim`, `.el`, `.nix` checked via helper below so all 20 extensions match `add-theme.py`.
const TEXT_EXT_EXTRA: [&str; 3] = [".vim", ".el", ".nix"];
const IMG_EXT: [&str; 4] = [".jpg", ".jpeg", ".png", ".webp"];
const SKIP_DIRS: [&str; 6] = [
    ".git",
    "node_modules",
    ".github",
    "dist",
    "build",
    "__pycache__",
];
const IDEAL_BG_TONE: f64 = 12.0;
const GENERIC_REPO: [&str; 12] = [
    "palette", "palettes", "colors", "colours", "theme", "themes", "scheme", "schemes", "dotfiles",
    "config", "base16", "",
];

const ROLE_WORDS: [(&str, &[&str]); 4] = [
    ("primary", &["base0d", "blue", "sapphire", "accent", "cyan"]),
    (
        "secondary",
        &[
            "base0c", "teal", "sky", "mauve", "purple", "magenta", "base0e",
        ],
    ),
    ("tertiary", &["base0b", "green"]),
    ("error", &["base08", "red", "maroon"]),
];
const BG_WORDS: [&str; 5] = ["base00", "base", "background", "bg", "black"];
const FG_WORDS: [&str; 5] = ["base05", "text", "foreground", "fg", "white"];
const LADDER: [(&str, &[&str]); 6] = [
    ("lowest", &["crust", "mantle"]),
    ("low", &["surface0", "base01"]),
    ("container", &["surface1", "base02"]),
    ("high", &["surface2", "base03"]),
    ("highest", &["overlay0", "base04"]),
    ("bright", &["overlay1"]),
];

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SchemeKind {
    Base16,
    NamedJson,
    Harvest,
}

impl SchemeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Base16 => "base16",
            Self::NamedJson => "named-json",
            Self::Harvest => "harvest",
        }
    }
}

#[derive(Clone)]
struct DetectedScheme {
    name: String,
    colors: HashMap<String, String>,
    color_order: Vec<String>,
    kind: SchemeKind,
}

fn fail(msg: &str) -> i32 {
    println!("{}", json!({ "ok": false, "error": msg }));
    1
}

fn is_dark(hex: &str) -> bool {
    tone_hex(hex).is_ok_and(|t| t < 50.0)
}

fn is_hex6_strict(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

fn ext_lower(p: &Path) -> String {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn is_text_ext(ext: &str) -> bool {
    TEXT_EXT.contains(&ext) || TEXT_EXT_EXTRA.contains(&ext)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_unique_temp_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = base.join(format!("lucid-add-theme-{pid}-{seq}"));
        match DirBuilder::new().mode(0o700).create(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed creating tempdir: {e}")),
        }
    }
    Err("failed creating tempdir: too many collisions".to_owned())
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ft.is_dir() {
                let dname = entry.file_name();
                if dname.to_str().is_some_and(|s| SKIP_DIRS.contains(&s)) {
                    continue;
                }
                stack.push(p);
            } else if ft.is_file() {
                files.push(p);
            }
        }
    }
    files
}

fn parse_yaml_scheme_name(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim_start();
        let rest = if let Some(r) = t.strip_prefix("scheme") {
            r
        } else if let Some(r) = t.strip_prefix("name") {
            r
        } else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(after_sep) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) else {
            continue;
        };
        let rest = after_sep.trim_start();
        let (q, inner) = if let Some(s) = rest.strip_prefix('"') {
            ('"', s)
        } else if let Some(s) = rest.strip_prefix('\'') {
            ('\'', s)
        } else {
            continue;
        };
        if let Some(end) = inner.find(q)
            && end > 0
        {
            return Some(inner[..end].to_owned());
        }
    }
    None
}

fn parse_base16(path: &Path, text: &str) -> Option<DetectedScheme> {
    let found = parse_base_colors(text, true, true);
    if found.len() < 8 || !found.contains_key("base00") {
        return None;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let name = parse_yaml_scheme_name(text).unwrap_or(stem);
    let mut order: Vec<String> = found.keys().cloned().collect();
    order.sort();
    let color_order = order
        .into_iter()
        .filter_map(|k| found.get(&k).cloned())
        .collect();
    Some(DetectedScheme {
        name,
        colors: found,
        color_order,
        kind: SchemeKind::Base16,
    })
}

fn flatten_colors(obj: &Map<String, Value>) -> (HashMap<String, String>, Vec<String>) {
    let mut out = HashMap::new();
    let mut order = Vec::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            let st = s.trim();
            if is_hex6_strict(st) {
                let lc = st.to_ascii_lowercase();
                out.insert(k.to_lowercase(), lc.clone());
                order.push(lc);
            }
        } else if let Some(sub) = v.as_object()
            && let Some(h) = sub.get("hex").and_then(|hv| hv.as_str())
        {
            let st = h.trim();
            if is_hex6_strict(st) {
                let lc = st.to_ascii_lowercase();
                out.insert(k.to_lowercase(), lc.clone());
                order.push(lc);
            }
        }
    }
    (out, order)
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(|x| x.as_str()).filter(|s| !s.is_empty())
}

fn parse_named_json(path: &Path, text: &str) -> Vec<DetectedScheme> {
    let Ok(data) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let basename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_owned();
    let mut schemes = Vec::new();

    fn visit(node: &Value, trail: &[String], basename: &str, schemes: &mut Vec<DetectedScheme>) {
        let Some(obj) = node.as_object() else {
            return;
        };
        let (direct, order) = flatten_colors(obj);
        if direct.len() >= 8 {
            let name = non_empty_str(obj.get("name"))
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| trail.last().cloned().unwrap_or_else(|| basename.to_owned()));
            schemes.push(DetectedScheme {
                name,
                colors: direct,
                color_order: order,
                kind: SchemeKind::NamedJson,
            });
            return;
        }
        for (k, v) in obj {
            if let Some(sub_obj) = v.as_object() {
                let colors_node = sub_obj
                    .get("colors")
                    .and_then(|c| c.as_object())
                    .unwrap_or(sub_obj);
                let (sub, sub_order) = flatten_colors(colors_node);
                if sub.len() >= 8 {
                    let name = non_empty_str(sub_obj.get("name")).unwrap_or(k.as_str());
                    schemes.push(DetectedScheme {
                        name: name.to_owned(),
                        colors: sub,
                        color_order: sub_order,
                        kind: SchemeKind::NamedJson,
                    });
                } else {
                    let mut next_trail = trail.to_vec();
                    next_trail.push(k.clone());
                    visit(v, &next_trail, basename, schemes);
                }
            }
        }
    }

    visit(&data, &[], &basename, &mut schemes);
    schemes
}

fn find_hexes_in_text(text: &str, counts: &mut HashMap<String, usize>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'#' && bytes[i + 1..i + 7].iter().all(u8::is_ascii_hexdigit) {
            let word_after = bytes
                .get(i + 7)
                .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_');
            if !word_after {
                let c = format!("#{}", text[i + 1..i + 7].to_ascii_lowercase());
                *counts.entry(c).or_insert(0) += 1;
                i += 7;
                continue;
            }
        }
        i += 1;
    }
}

fn harvest(files: &[PathBuf]) -> Option<DetectedScheme> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for p in files {
        if !is_text_ext(&ext_lower(p)) {
            continue;
        }
        if fs::symlink_metadata(p).is_ok_and(|m| m.len() > 2_000_000) {
            continue;
        }
        let Ok(raw) = fs::read(p) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        find_hexes_in_text(&text, &mut counts);
    }
    if counts.len() < 6 {
        return None;
    }
    let mut pairs: Vec<(String, usize)> = counts.into_iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    pairs.truncate(48);
    let color_order: Vec<String> = pairs.iter().map(|(c, _)| c.clone()).collect();
    let colors: HashMap<String, String> =
        color_order.iter().map(|c| (c.clone(), c.clone())).collect();
    Some(DetectedScheme {
        name: String::new(),
        colors,
        color_order,
        kind: SchemeKind::Harvest,
    })
}

fn pick_word<'a>(colors: &'a HashMap<String, String>, words: &[&str]) -> Option<&'a String> {
    words.iter().find_map(|w| colors.get(*w))
}

fn dedup_preserve(vals: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for v in vals {
        if seen.insert(v.clone()) {
            out.push(v.clone());
        }
    }
    out
}

fn to_palette(scheme: &DetectedScheme) -> Result<(String, String, Vec<String>, Value), String> {
    let vals = dedup_preserve(&scheme.color_order);
    let named = scheme.kind != SchemeKind::Harvest;

    let mut bg = if named {
        pick_word(&scheme.colors, &BG_WORDS).cloned()
    } else {
        None
    };
    let mut fg = if named {
        pick_word(&scheme.colors, &FG_WORDS).cloned()
    } else {
        None
    };

    let mut darks: Vec<String> = vals.iter().filter(|c| is_dark(c)).cloned().collect();
    darks.sort_by(|a, b| {
        tone_hex(a)
            .unwrap_or(0.0)
            .total_cmp(&tone_hex(b).unwrap_or(0.0))
    });
    let mut lights: Vec<String> = vals.iter().filter(|c| !is_dark(c)).cloned().collect();
    lights.sort_by(|a, b| {
        tone_hex(b)
            .unwrap_or(0.0)
            .total_cmp(&tone_hex(a).unwrap_or(0.0))
    });

    if bg.is_none() {
        bg = darks.first().cloned().or_else(|| {
            vals.iter()
                .min_by(|a, b| {
                    tone_hex(a)
                        .unwrap_or(0.0)
                        .total_cmp(&tone_hex(b).unwrap_or(0.0))
                })
                .cloned()
        });
    }
    if fg.is_none() {
        fg = lights.first().cloned().or_else(|| {
            vals.iter()
                .max_by(|a, b| {
                    tone_hex(a)
                        .unwrap_or(0.0)
                        .total_cmp(&tone_hex(b).unwrap_or(0.0))
                })
                .cloned()
        });
    }
    let bg = bg.ok_or_else(|| "empty palette".to_owned())?;
    let fg = fg.ok_or_else(|| "empty palette".to_owned())?;

    let mut hints = Map::new();
    if named {
        for (role, words) in ROLE_WORDS {
            if let Some(c) = pick_word(&scheme.colors, words) {
                hints.insert(role.to_owned(), Value::String(c.clone()));
            }
        }
        let bt = tone_hex(&bg).unwrap_or(0.0);
        let mut surfaces = Map::new();
        for (key, words) in LADDER {
            let Some(c) = pick_word(&scheme.colors, words) else {
                continue;
            };
            if !is_dark(c) {
                continue;
            }
            let t = tone_hex(c).unwrap_or(0.0);
            if (key == "lowest" && t < bt) || (key != "lowest" && t > bt) {
                surfaces.insert(key.to_owned(), Value::String(c.clone()));
            }
        }
        if surfaces.len() >= 3 {
            hints.insert("surfaces".to_owned(), Value::Object(surfaces));
        }
    }

    let mut accents: Vec<String> = vals
        .iter()
        .filter(|c| {
            hue_sat_hex(c).is_ok_and(|(_, s)| s > 0.12)
                && tone_hex(c).is_ok_and(|t| t > 25.0 && t < 92.0)
        })
        .cloned()
        .collect();
    if accents.is_empty() {
        accents = vals
            .iter()
            .filter(|c| **c != bg && **c != fg)
            .cloned()
            .collect();
        if accents.is_empty() {
            accents = vals;
        }
    }
    Ok((bg, fg, accents, Value::Object(hints)))
}

#[derive(PartialEq)]
struct SchemeSortKey(bool, f64, isize);

impl Eq for SchemeSortKey {}

impl PartialOrd for SchemeSortKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SchemeSortKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .cmp(&other.0)
            .then_with(|| self.1.total_cmp(&other.1))
            .then_with(|| self.2.cmp(&other.2))
    }
}

fn detect_from_files(files: &[PathBuf]) -> Vec<DetectedScheme> {
    let mut schemes = Vec::new();
    for p in files {
        let ext = ext_lower(p);
        if !is_text_ext(&ext) {
            continue;
        }
        if fs::symlink_metadata(p).is_ok_and(|m| m.len() > 2_000_000) {
            continue;
        }
        let Ok(raw) = fs::read(p) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        if let Some(b) = parse_base16(p, &text) {
            schemes.push(b);
        }
        if ext == ".json" {
            schemes.extend(parse_named_json(p, &text));
        }
    }

    schemes.sort_by_cached_key(|s| {
        if let Ok((bg, _, _, _)) = to_palette(s) {
            let not_dark = !is_dark(&bg);
            let dist = (tone_hex(&bg).unwrap_or(999.0) - IDEAL_BG_TONE).abs();
            SchemeSortKey(not_dark, dist, -(s.colors.len() as isize))
        } else {
            SchemeSortKey(true, 999.0, 0)
        }
    });

    if schemes.is_empty()
        && let Some(h) = harvest(files)
    {
        schemes.push(h);
    }
    schemes
}

fn is_wall_path(p: &Path) -> bool {
    let lower = p.to_string_lossy().to_ascii_lowercase();
    lower.contains("wall") || lower.contains("background") || lower.contains("wallpaper")
}

fn copy_wallpapers_from_files(all_walk: &[PathBuf], dest: &Path) -> usize {
    let imgs: Vec<&PathBuf> = all_walk
        .iter()
        .filter(|p| IMG_EXT.contains(&ext_lower(p).as_str()))
        .collect();
    let mut wallish: Vec<&PathBuf> = imgs
        .iter()
        .copied()
        .filter(|p| is_wall_path(p) && fs::symlink_metadata(p).is_ok_and(|m| m.len() > 100_000))
        .collect();
    if wallish.is_empty() {
        let big: Vec<&PathBuf> = imgs
            .iter()
            .copied()
            .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.len() > 300_000))
            .collect();
        if big.len() >= 3 && (big.len() as f64) >= (all_walk.len() as f64) * 0.25 {
            wallish = big;
        }
    }
    if wallish.is_empty() {
        return 0;
    }
    wallish.sort();
    let mut count = 0usize;
    let mut created_dir = false;
    for p in wallish.into_iter().take(60) {
        let Some(name) = p.file_name() else {
            continue;
        };
        if !dest.exists() && fs::create_dir_all(dest).is_ok() {
            created_dir = true;
        }
        let target = unique_path(dest, &name.to_string_lossy());
        if fs::copy(p, &target).is_ok() {
            count += 1;
        }
    }
    if count == 0 && created_dir {
        let _ = fs::remove_dir(dest);
    }
    count
}

#[cfg(test)]
fn copy_wallpapers(root: &Path, dest: &Path) -> usize {
    let all_walk = walk_files(root);
    copy_wallpapers_from_files(&all_walk, dest)
}

fn run_git_clone(url: &str, dst: &Path) -> Result<(), String> {
    let mut child = Command::new("git")
        .args([
            "clone",
            "-c",
            "core.symlinks=false",
            "--depth",
            "1",
            "--quiet",
            "--",
            url,
        ])
        .arg(dst)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not clone that repo. {e}"))?;

    let stderr_pipe = child.stderr.take();
    std::thread::scope(|scope| {
        let stderr_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(pipe) = stderr_pipe {
                let _ = pipe.take(64 * 1024).read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + GIT_CLONE_TIMEOUT;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err("Could not clone that repo. timed out".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("Could not clone that repo. {e}"));
                }
            }
        };

        let stderr_bytes = stderr_handle.join().unwrap_or_default();
        if timed_out {
            return Err("Could not clone that repo. timed out".to_owned());
        }
        let st = status?;
        if st.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let last_line: String = stderr
                .trim()
                .lines()
                .last()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect();
            Err(format!("Could not clone that repo. {last_line}"))
        }
    })
}

fn valid_remote_url(url: &str) -> bool {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else if let Some(r) = url.strip_prefix("git@") {
        r
    } else {
        return false;
    };
    !rest.is_empty()
        && rest.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | ':' | '/' | '~' | '-')
        })
}

#[derive(Default)]
struct CliArgs {
    url: Option<String>,
    name: String,
    variant: String,
    list: bool,
    source: String,
}

fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::default();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--list" {
            out.list = true;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--name=") {
            out.name = v.to_owned();
            i += 1;
        } else if a == "--name" {
            i += 1;
            out.name = args.get(i).cloned().ok_or("--name expects a value")?;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--variant=") {
            out.variant = v.to_owned();
            i += 1;
        } else if a == "--variant" {
            i += 1;
            out.variant = args.get(i).cloned().ok_or("--variant expects a value")?;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--source=") {
            out.source = v.to_owned();
            i += 1;
        } else if a == "--source" {
            i += 1;
            out.source = args.get(i).cloned().ok_or("--source expects a value")?;
            i += 1;
        } else if a.starts_with('-') {
            return Err(format!("unrecognized argument: {a}"));
        } else if out.url.is_none() {
            out.url = Some(a.clone());
            i += 1;
        } else {
            return Err(format!("unrecognized argument: {a}"));
        }
    }
    if out.url.is_none() {
        return Err("the following arguments are required: url".to_owned());
    }
    Ok(out)
}

fn abs_path_str(p: &Path) -> String {
    if p.is_absolute() {
        p.to_string_lossy().into_owned()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(p).to_string_lossy().into_owned()
    } else {
        p.to_string_lossy().into_owned()
    }
}

/// Entrypoint for `lucid-rs add-theme <url> [--name N] [--variant V] [--list] [--source S]`.
pub fn run_add_theme(args: &[String]) -> i32 {
    let parsed = match parse_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("add-theme: {e}");
            return 2;
        }
    };
    let url = parsed.url.unwrap_or_default().trim().to_owned();
    let local = expand_tilde_path(&url);
    let is_local = local.exists();

    if is_local
        && local.is_file()
        && !parsed.list
        && let Some(own) = read_lucid_palette(&local)
    {
        let fallback_stem = local
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("theme");
        let name = if !parsed.name.trim().is_empty() {
            parsed.name.trim().to_owned()
        } else if !own.name.is_empty() {
            own.name.clone()
        } else {
            fallback_stem.to_owned()
        };
        let source = if parsed.source.is_empty() {
            abs_path_str(&local)
        } else {
            parsed.source.clone()
        };
        match save_theme(
            &theme_dir(),
            &name,
            &own.palette,
            &own.mode,
            &source,
            "lucid",
        ) {
            Ok(mut res) => {
                res.insert("ok".to_owned(), json!(true));
                res.insert("wallpapers".to_owned(), json!(0));
                res.insert("variants".to_owned(), json!([name]));
                println!("{}", Value::Object(res));
                return 0;
            }
            Err(e) => return fail(&e),
        }
    }

    if !is_local {
        if !valid_remote_url(&url) {
            return fail("That is neither a scheme file nor a git URL.");
        }
        if !which_exe("git") {
            return fail("git is not installed.");
        }
    }

    let tmp_root = match create_unique_temp_dir() {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let _guard = TempDirGuard(tmp_root.clone());

    let clone_path = if is_local && local.is_dir() {
        local.clone()
    } else if is_local {
        let dst = tmp_root.join("repo");
        if let Err(e) = fs::create_dir_all(&dst)
            .and_then(|()| fs::copy(&local, dst.join(local.file_name().unwrap_or_default())))
        {
            return fail(&format!("Could not copy file: {e}"));
        }
        dst
    } else {
        let dst = tmp_root.join("repo");
        if let Err(msg) = run_git_clone(&url, &dst) {
            return fail(&msg);
        }
        dst
    };

    let walked_files = walk_files(&clone_path);
    let schemes = detect_from_files(&walked_files);
    if schemes.is_empty() {
        let kind_word = if is_local && !local.is_dir() {
            "file."
        } else if is_local {
            "folder."
        } else {
            "repo."
        };
        return fail(&format!("No colour scheme found in that {kind_word}"));
    }

    if parsed.list {
        let variants: Vec<&str> = schemes.iter().map(|s| s.name.as_str()).collect();
        println!("{}", json!({ "ok": true, "variants": variants }));
        return 0;
    }

    let scheme = if !parsed.variant.is_empty() {
        let v_low = parsed.variant.to_lowercase();
        schemes
            .iter()
            .find(|s| s.name.to_lowercase() == v_low)
            .unwrap_or(&schemes[0])
    } else {
        &schemes[0]
    };

    let (bg, fg, accents, hints) = match to_palette(scheme) {
        Ok(v) => v,
        Err(e) => return fail(&e),
    };
    let light = !is_dark(&bg);
    let mode = if light { "light" } else { "dark" };
    let pal = match build_palette(
        &bg,
        &fg,
        &accents,
        Some(&hints),
        scheme.kind == SchemeKind::Harvest,
        mode,
    ) {
        Ok(v) => v,
        Err(e) => return fail(&e),
    };
    let Some(pal_map) = pal.as_object() else {
        return fail("internal palette error");
    };

    let stripped = url
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or(url.trim_end_matches('/'))
        .replace(':', "/");
    let parts: Vec<&str> = stripped.split('/').collect();
    let mut repo_name = (*parts.last().unwrap_or(&"")).to_owned();
    if is_local
        && !local.is_dir()
        && let Some(stem) = Path::new(&repo_name).file_stem().and_then(|s| s.to_str())
    {
        repo_name = stem.to_owned();
    }
    let owner = if parts.len() > 1 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    if GENERIC_REPO.contains(&repo_name.to_ascii_lowercase().as_str()) && !owner.is_empty() {
        repo_name = owner.to_owned();
    }
    let sname = &scheme.name;
    let mut label = if !parsed.name.trim().is_empty() {
        parsed.name.trim().to_owned()
    } else if !sname.is_empty() && !repo_name.to_lowercase().contains(&sname.to_lowercase()) {
        format!("{repo_name} {sname}")
    } else {
        repo_name.clone()
    };
    if parsed.name.trim().is_empty() && is_local && !local.is_dir() && !sname.is_empty() {
        label = sname.clone();
    }

    let themes_root = theme_dir();
    let wall_root = home_dir().join("Pictures/wallpapers");
    let display_name = if !parsed.name.trim().is_empty() {
        parsed.name.trim().to_owned()
    } else {
        py_title(&label)
    };
    let source = if parsed.source.is_empty() {
        if is_local {
            abs_path_str(&local)
        } else {
            url.clone()
        }
    } else {
        parsed.source.clone()
    };

    let (meta, walls) = match install_detected_scheme(
        &themes_root,
        &wall_root,
        &walked_files,
        pal_map,
        mode,
        &display_name,
        &source,
        scheme.kind.as_str(),
    ) {
        Ok(res) => res,
        Err(e) => return fail(&e),
    };

    let mut out = meta;
    out.insert("ok".to_owned(), json!(true));
    out.insert("wallpapers".to_owned(), json!(walls));
    let variants: Vec<&str> = schemes.iter().map(|s| s.name.as_str()).collect();
    out.insert("variants".to_owned(), json!(variants));
    println!("{}", Value::Object(out));
    0
}

#[allow(clippy::too_many_arguments)]
fn install_detected_scheme(
    themes_root: &Path,
    wall_root: &Path,
    walked_files: &[PathBuf],
    pal_map: &Map<String, Value>,
    mode: &str,
    display_name: &str,
    source: &str,
    detected: &str,
) -> Result<(Map<String, Value>, usize), String> {
    let meta = save_theme(themes_root, display_name, pal_map, mode, source, detected)?;
    let final_tid = meta
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "internal theme id error".to_owned())?;
    let walls = copy_wallpapers_from_files(walked_files, &wall_root.join(final_tid));
    Ok((meta, walls))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn skips_light_theme_surface_hints_matching_python() {
        let mut colors = HashMap::new();
        // Catppuccin Latte-like light surfaces.
        colors.insert("base".into(), "#eff1f5".into());
        colors.insert("text".into(), "#4c4f69".into());
        colors.insert("crust".into(), "#ffffff".into());
        colors.insert("surface0".into(), "#ccd0da".into());
        colors.insert("surface1".into(), "#bcc0cc".into());
        colors.insert("surface2".into(), "#acb0be".into());
        colors.insert("overlay0".into(), "#9ca0b0".into());
        colors.insert("blue".into(), "#1e66f5".into());
        colors.insert("teal".into(), "#179299".into());
        colors.insert("green".into(), "#40a02b".into());
        colors.insert("red".into(), "#d20f39".into());
        let order = vec![
            "#eff1f5", "#4c4f69", "#ffffff", "#ccd0da", "#bcc0cc", "#acb0be", "#9ca0b0", "#1e66f5",
            "#179299", "#40a02b", "#d20f39",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let scheme = DetectedScheme {
            name: "Latte".into(),
            colors,
            color_order: order,
            kind: SchemeKind::NamedJson,
        };

        let (bg, fg, accents, hints) = to_palette(&scheme).unwrap();
        assert!(!is_dark(&bg));
        assert!(
            hints.get("surfaces").is_none(),
            "light schemes derive M3 light surface ladder matching add-theme.py"
        );

        let pal = build_palette(&bg, &fg, &accents, Some(&hints), false, "light").unwrap();
        assert_eq!(pal["surface_container"], "#dee0e4");
        assert_eq!(pal["outline_variant"], "#cdcfd3");
    }

    #[test]
    fn does_not_create_empty_wallpaper_dir() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("scheme.yaml"), "base00: '#101010'\n").unwrap();

        let wall_dest = tmp.path().join("wallpapers/test-theme");
        let count = copy_wallpapers(&repo, &wall_dest);
        assert_eq!(count, 0);
        assert!(
            !wall_dest.exists(),
            "empty wallpaper dir must not be created"
        );
    }

    #[test]
    fn walk_files_skips_symlinks() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.yaml"), "secret").unwrap();

        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("real.yaml"), "ok").unwrap();
        fs::write(repo.join("sub/nested.json"), "{}").unwrap();
        symlink(outside.join("secret.yaml"), repo.join("link.yaml")).unwrap();
        symlink(&outside, repo.join("linkdir")).unwrap();

        let mut walked = walk_files(&repo);
        walked.sort();
        assert_eq!(
            walked,
            vec![repo.join("real.yaml"), repo.join("sub/nested.json")]
        );
    }

    #[test]
    fn duplicate_theme_name_does_not_overwrite_existing() {
        let tmp = TempDir::new().unwrap();
        let themes_root = tmp.path().join("themes");
        let wall_root = tmp.path().join("wallpapers");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let dark1 = serde_json::json!({
            "surface": "#111111",
            "on_surface": "#eeeeee",
            "primary": "#7aa2f7",
            "secondary": "#bb9af7",
            "tertiary": "#9ece6a",
            "error": "#f7768e"
        });
        let pal1 = build_palette(
            "#111111",
            "#eeeeee",
            &[dark1["primary"].as_str().unwrap().to_owned()],
            None,
            false,
            "dark",
        )
        .unwrap();
        let pal2 = build_palette(
            "#222222",
            "#dddddd",
            &["#89b4fa".to_owned()],
            None,
            false,
            "dark",
        )
        .unwrap();

        let (m1, w1) = install_detected_scheme(
            &themes_root,
            &wall_root,
            &[],
            pal1.as_object().unwrap(),
            "dark",
            "Catppuccin Mocha",
            "https://example.com/1",
            "base16",
        )
        .unwrap();
        let (m2, w2) = install_detected_scheme(
            &themes_root,
            &wall_root,
            &[],
            pal2.as_object().unwrap(),
            "dark",
            "Catppuccin Mocha",
            "https://example.com/2",
            "base16",
        )
        .unwrap();

        assert_eq!(w1, 0);
        assert_eq!(w2, 0);
        assert_eq!(m1["id"], "catppuccin-mocha");
        assert_eq!(m2["id"], "catppuccin-mocha-2");
        assert!(!wall_root.join("catppuccin-mocha").exists());
        assert!(!wall_root.join("catppuccin-mocha-2").exists());

        let q1: Value = serde_json::from_str(
            &fs::read_to_string(themes_root.join("catppuccin-mocha/quickshell.json")).unwrap(),
        )
        .unwrap();
        let q2: Value = serde_json::from_str(
            &fs::read_to_string(themes_root.join("catppuccin-mocha-2/quickshell.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(q1["surface"], "#111111");
        assert_eq!(q2["surface"], "#222222");
    }

    #[test]
    fn copy_wallpapers_disambiguates_colliding_basenames_and_temp_dir_is_0700() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("wallpapers/a")).unwrap();
        fs::create_dir_all(repo.join("wallpapers/b")).unwrap();
        let p1 = repo.join("wallpapers/a/hero.png");
        let p2 = repo.join("wallpapers/b/hero.png");
        fs::write(&p1, vec![b'A'; 120_000]).unwrap();
        fs::write(&p2, vec![b'B'; 120_000]).unwrap();

        let dest = tmp.path().join("dest");
        let count = copy_wallpapers(&repo, &dest);
        assert_eq!(count, 2);
        assert_eq!(
            fs::read(dest.join("hero.png")).unwrap(),
            vec![b'A'; 120_000]
        );
        assert_eq!(
            fs::read(dest.join("hero (1).png")).unwrap(),
            vec![b'B'; 120_000]
        );

        let tdir = create_unique_temp_dir().unwrap();
        let _guard = TempDirGuard(tdir.clone());
        let mode = fs::metadata(&tdir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
