//! Read-only cursor probes matching `cursortheme.py probe` and `cursorshadow.py probe`.

use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const CURSOR_NAME: &str = "lucid-cursors";
const CURSOR_DESIGN: i64 = 9;
const SHADOW_SUFFIX: &str = "-noshadow";
const SVG_DIRS: [&str; 3] = ["cursors_scalable", "svgs", "src"];

fn xdg_data_home(home: &Path) -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => home.join(".local/share"),
    }
}

/// Entrypoint for `lucid-rs cursortheme-probe`.
pub fn run_cursortheme_probe() -> i32 {
    let home = crate::home_dir();
    let theme_dir = xdg_data_home(&home).join("icons").join(CURSOR_NAME);
    let stamp_path = theme_dir.join("lucid.json");
    let stamp = fs::read_to_string(&stamp_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null);
    let live = theme_dir.join("manifest.hl").is_file();

    println!(
        "{}",
        json!({
            "ok": true,
            "theme": CURSOR_NAME,
            "stamp": stamp,
            "design": CURSOR_DESIGN,
            "live": live,
        })
    );
    0
}

fn shadow_icon_dirs(home: &Path) -> [PathBuf; 3] {
    [
        home.join(".icons"),
        home.join(".local/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ]
}

fn shadow_theme_dir(dirs: &[PathBuf; 3], name: &str) -> Option<PathBuf> {
    for d in dirs {
        let p = d.join(name);
        if p.join("cursors").is_dir() {
            return Some(p);
        }
    }
    None
}

fn shadow_svg_dir(base: &Path) -> Option<PathBuf> {
    for sub in SVG_DIRS {
        let p = base.join(sub);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn is_shadow_variant(name: &str) -> bool {
    name.ends_with(SHADOW_SUFFIX)
}

fn base_theme_name(name: &str) -> &str {
    name.strip_suffix(SHADOW_SUFFIX).unwrap_or(name)
}

fn count_drawn_and_shadow_hits(
    node: roxmltree::Node<'_, '_>,
    shadow_ids: &HashSet<String>,
    hit: &mut usize,
    drawn: &mut usize,
) {
    for child in node.children().filter(|c| c.is_element()) {
        let tname = child.tag_name().name();
        if matches!(tname, "defs" | "filter" | "metadata" | "title" | "desc") {
            continue;
        }
        if child
            .attribute("filter")
            .is_some_and(|f| shadow_ids.contains(f.trim()))
        {
            *hit += 1;
            continue;
        }
        if matches!(
            tname,
            "path"
                | "rect"
                | "circle"
                | "ellipse"
                | "polygon"
                | "polyline"
                | "line"
                | "image"
                | "use"
                | "text"
        ) {
            *drawn += 1;
        }
        count_drawn_and_shadow_hits(child, shadow_ids, hit, drawn);
    }
}

fn svg_has_strippable_shadow(svg: &str) -> bool {
    let Ok(doc) = roxmltree::Document::parse(svg) else {
        return false;
    };
    // Collect filter ids matching blur/shadow filters, matching `cursorshadow.py:strip_shadow`.
    let mut shadow_ids = HashSet::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() != "filter" {
            continue;
        }
        let Some(fid) = node.attribute("id").filter(|s| !s.is_empty()) else {
            continue;
        };
        let fid_low = fid.to_ascii_lowercase();
        let id_is_shadow = fid_low.contains("shadow") || fid_low.contains("drop");
        let mut has_prim = false;
        let mut all_blurs = true;
        for prim in node.children().filter(|c| c.is_element()) {
            has_prim = true;
            if !matches!(
                prim.tag_name().name(),
                "feGaussianBlur" | "feDropShadow" | "feOffset"
            ) {
                all_blurs = false;
            }
        }
        if (has_prim && all_blurs) || id_is_shadow {
            shadow_ids.insert(format!("url(#{fid})"));
        }
    }
    if shadow_ids.is_empty() {
        return false;
    }

    let mut hit = 0usize;
    let mut drawn = 0usize;
    count_drawn_and_shadow_hits(doc.root_element(), &shadow_ids, &mut hit, &mut drawn);
    hit > 0 && drawn > 0
}

fn capability(dirs: &[PathBuf; 3], name: &str) -> (bool, &'static str) {
    let Some(base) = shadow_theme_dir(dirs, name) else {
        return (false, "that theme is not installed");
    };
    let Some(sdir) = shadow_svg_dir(&base) else {
        return (
            false,
            "this theme ships only rendered images, with no vector sources to rebuild from",
        );
    };
    let Ok(entries) = fs::read_dir(&sdir) else {
        return (
            false,
            "this theme's pointer is drawn without a shadow already",
        );
    };
    let mut dirs_sorted: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs_sorted.sort();
    for d in dirs_sorted {
        if !d.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&d) else {
            continue;
        };
        let mut files_sorted: Vec<PathBuf> = files.flatten().map(|e| e.path()).collect();
        files_sorted.sort();
        for f in files_sorted {
            if f.extension().and_then(|e| e.to_str()) != Some("svg") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&f)
                && svg_has_strippable_shadow(&text)
            {
                return (true, "");
            }
            break;
        }
    }
    (
        false,
        "this theme's pointer is drawn without a shadow already",
    )
}

/// Entrypoint for `lucid-rs cursorshadow-probe [themes...]`.
pub fn run_cursorshadow_probe(args: &[String]) -> i32 {
    let dirs = shadow_icon_dirs(&crate::home_dir());
    let names: Vec<String> = if args.is_empty() {
        let mut seen = HashSet::new();
        for d in &dirs {
            let Ok(entries) = fs::read_dir(d) else {
                continue;
            };
            for entry in entries.flatten() {
                let n = entry.file_name().to_string_lossy().into_owned();
                if !is_shadow_variant(&n) && entry.path().join("cursors").is_dir() {
                    seen.insert(n);
                }
            }
        }
        let mut list: Vec<String> = seen.into_iter().collect();
        list.sort_by_key(|a| a.to_lowercase());
        list
    } else {
        args.to_vec()
    };

    let mut out = Map::new();
    for raw in names {
        let n = base_theme_name(&raw).to_string();
        let (ok, why) = capability(&dirs, &n);
        let variant = format!("{n}{SHADOW_SUFFIX}");
        let built = shadow_theme_dir(&dirs, &variant).is_some();
        out.insert(
            n,
            json!({
                "capable": ok,
                "reason": why,
                "variant": variant,
                "built": built,
            }),
        );
    }

    let renderer = crate::which_exe("rsvg-convert") || crate::which_exe("magick");
    println!(
        "{}",
        json!({
            "ok": true,
            "themes": Value::Object(out),
            "renderer": renderer,
        })
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_svg_detection() {
        let with_shadow = r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><filter id="drop"><feGaussianBlur stdDeviation="2"/></filter></defs><path filter="url(#drop)" d="M0 0"/><path d="M1 1"/></svg>"#;
        let without_shadow = r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M1 1"/></svg>"#;
        let shadow_only_group = r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><filter id="drop"><feGaussianBlur stdDeviation="2"/></filter></defs><g filter="url(#drop)"><path d="M0 0"/></g></svg>"#;
        assert!(svg_has_strippable_shadow(with_shadow));
        assert!(!svg_has_strippable_shadow(without_shadow));
        assert!(!svg_has_strippable_shadow(shadow_only_group));
    }
}
