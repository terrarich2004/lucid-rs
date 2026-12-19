use super::{EnvPaths, PREVIEW_NAMES, icon_themes};
use rayon::prelude::*;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn theme_dirs(paths: &EnvPaths, name: &str) -> Vec<PathBuf> {
    paths
        .icon_dirs
        .iter()
        .map(|d| d.join(name))
        .filter(|p| p.is_dir())
        .collect()
}

fn theme_inherits(paths: &EnvPaths, name: &str, seen: &HashSet<String>) -> Vec<String> {
    for base in theme_dirs(paths, name) {
        let Ok(text) = fs::read_to_string(base.join("index.theme")) else {
            continue;
        };
        for ln in text.lines() {
            if ln.trim().to_ascii_lowercase().starts_with("inherits")
                && let Some((_, val)) = ln.split_once('=')
            {
                return val
                    .split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty() && !seen.contains(*p))
                    .map(str::to_string)
                    .collect();
            }
        }
    }
    Vec::new()
}

pub(super) fn extract_square_px(dir_path: &str) -> Option<i32> {
    let bytes = dir_path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'x' {
                let num1 = &dir_path[start..i];
                let j_start = i + 1;
                let mut j = j_start;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > j_start && &dir_path[j_start..j] == num1 {
                    return num1.parse::<i32>().ok();
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn preview_dir_priority(path: &Path) -> u8 {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return 1;
    };
    let lower = name.to_ascii_lowercase();
    if lower.contains("symbolic") {
        return 0;
    }
    if lower == "places" {
        return 5;
    }
    if lower == "scalable" || lower == "64x64" || lower == "48x48" || lower == "128x128" {
        return 4;
    }
    if lower == "actions" || lower == "animations" || lower == "emblems" || lower == "status" {
        return 1;
    }
    if path.to_string_lossy().contains("places") {
        return 4;
    }
    2
}

fn scan_theme_previews(paths: &EnvPaths, theme: &str) -> [Option<String>; 4] {
    let mut best: [(i32, Option<String>); 4] = [
        (-100_000, None),
        (-100_000, None),
        (-100_000, None),
        (-100_000, None),
    ];
    for base in theme_dirs(paths, theme) {
        if let Some(hits) = crate::resolve_icons::lookup_gtk_cache_entries(&base, &PREVIEW_NAMES) {
            for (ni, cand) in hits {
                let is_svg = cand.ends_with(".svg");
                let is_symbolic = cand.contains("symbolic");
                let dir_px = extract_square_px(&cand).unwrap_or(0);
                let mut px = if is_svg { 10_000 } else { dir_px };
                if is_symbolic {
                    px -= 20_000;
                }
                if px > best[ni].0 || best[ni].1.is_none() {
                    best[ni] = (px, Some(cand));
                }
                if best[0].0 == 10_000 {
                    return [best[0].1.take(), None, None, None];
                }
            }
            continue;
        }
        let mut stack = vec![base];
        while let Some(dir) = stack.pop() {
            let dir_str = dir.to_string_lossy();
            let is_symbolic = dir_str.contains("symbolic");
            if is_symbolic && best[0].0 >= 0 {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let dir_px = extract_square_px(&dir_str).unwrap_or(0);
            let mut subdirs: Vec<(u8, PathBuf)> = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    let prio = preview_dir_priority(&path);
                    if !(prio == 0 && best[0].0 >= 0) {
                        subdirs.push((prio, path));
                    }
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                for (ni, want) in PREVIEW_NAMES.iter().enumerate() {
                    let is_svg = fname.len() == want.len() + 4
                        && fname.starts_with(want)
                        && fname.ends_with(".svg");
                    let is_png = fname.len() == want.len() + 4
                        && fname.starts_with(want)
                        && fname.ends_with(".png");
                    if !is_svg && !is_png {
                        continue;
                    }
                    let mut px = if is_svg { 10_000 } else { dir_px };
                    if is_symbolic {
                        px -= 20_000;
                    }
                    let cand = path.to_string_lossy().into_owned();
                    if px > best[ni].0 || best[ni].1.is_none() {
                        best[ni] = (px, Some(cand));
                    }
                    // Score 10_000 on index 0 (`folder` non-symbolic SVG) cannot be beaten.
                    if best[0].0 == 10_000 {
                        return [best[0].1.take(), None, None, None];
                    }
                }
            }
            // Push lowest-priority first so LIFO pop visits `places` / `scalable` first.
            subdirs.sort_by_key(|(p, _)| *p);
            for (_, sd) in subdirs {
                stack.push(sd);
            }
        }
    }
    [
        best[0].1.take(),
        best[1].1.take(),
        best[2].1.take(),
        best[3].1.take(),
    ]
}

fn find_preview_icon(
    paths: &EnvPaths,
    theme: &str,
    depth: usize,
    seen: &mut HashSet<String>,
) -> String {
    if seen.contains(theme) || depth > 4 {
        return String::new();
    }
    seen.insert(theme.to_string());
    let hits = scan_theme_previews(paths, theme);
    for h in hits.into_iter().flatten() {
        if !h.is_empty() {
            return h;
        }
    }
    for parent in theme_inherits(paths, theme, seen) {
        let got = find_preview_icon(paths, &parent, depth + 1, seen);
        if !got.is_empty() {
            return got;
        }
    }
    String::new()
}

/// Entrypoint for `lucid-rs envtool-icons [themes...]`.
pub fn run_envtool_icons(args: &[String]) -> i32 {
    let paths = EnvPaths::from_home(&crate::home_dir());
    let themes = if args.is_empty() {
        icon_themes(&paths)
    } else {
        args.to_vec()
    };

    let pairs: Vec<(String, String)> = themes
        .par_iter()
        .map(|t| {
            let mut seen = HashSet::new();
            (t.clone(), find_preview_icon(&paths, t, 0, &mut seen))
        })
        .collect();

    let mut map: BTreeMap<String, Value> = BTreeMap::new();
    for (k, v) in pairs {
        map.insert(k, Value::String(v));
    }
    let obj: Map<String, Value> = map.into_iter().collect();
    println!("{}", Value::Object(obj));
    0
}
