//! Read-only desktop appearance prober & applier matching `envtool.py`.

mod apply;
mod icons;
mod probe;

pub use apply::run_envtool_apply;
pub use icons::run_envtool_icons;
pub use probe::run_envtool_probe;

use lucid_core::atomic_write_text;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const NOSHADOW: &str = "-noshadow";
const LUCID_CURSORS: &str = "lucid-cursors";
const XCURSOR_MARK: &str = "# written by lucid settings > environment\n";
const GSET_IFACE: &str = "org.gnome.desktop.interface";
const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS_IFACE: &str = "org.freedesktop.portal.Settings";
const QT_BUILTIN_STYLES: [&str; 2] = ["Fusion", "Windows"];
const PREVIEW_NAMES: [&str; 4] = [
    "folder",
    "user-home",
    "system-file-manager",
    "text-x-generic",
];

struct EnvPaths {
    home: PathBuf,
    gtk3: PathBuf,
    gtk4: PathBuf,
    gtk2: PathBuf,
    qt5ct: PathBuf,
    qt6ct: PathBuf,
    hypr_env: PathBuf,
    icon_dirs: [PathBuf; 3],
    theme_dirs: [PathBuf; 3],
}

impl EnvPaths {
    fn from_home(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            gtk3: home.join(".config/gtk-3.0/settings.ini"),
            gtk4: home.join(".config/gtk-4.0/settings.ini"),
            gtk2: home.join(".gtkrc-2.0"),
            qt5ct: home.join(".config/qt5ct/qt5ct.conf"),
            qt6ct: home.join(".config/qt6ct/qt6ct.conf"),
            hypr_env: home.join(".config/hypr/modules/env.lua"),
            icon_dirs: [
                home.join(".icons"),
                home.join(".local/share/icons"),
                PathBuf::from("/usr/share/icons"),
            ],
            theme_dirs: [
                home.join(".themes"),
                home.join(".local/share/themes"),
                PathBuf::from("/usr/share/themes"),
            ],
        }
    }
}

fn ini_get(path: &Path, section: &str, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut cur: Option<String> = None;
    for ln in text.lines() {
        let s = ln.trim();
        if s.starts_with('[') && s.ends_with(']') {
            cur = Some(s[1..s.len() - 1].to_string());
            continue;
        }
        if cur.as_deref() != Some(section)
            || !s.contains('=')
            || s.starts_with('#')
            || s.starts_with(';')
        {
            continue;
        }
        if let Some((k, v)) = s.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn parse_lua_quoted(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '"' {
            return Some((out, &rest[idx + 1..]));
        }
        if ch == '\\' {
            let (_, esc) = chars.next()?;
            match esc {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0'..='9' => {
                    let mut val = (esc as u32) - ('0' as u32);
                    for _ in 0..2 {
                        let mut peek = chars.clone();
                        if let Some((_, d @ '0'..='9')) = peek.next() {
                            let next_val = val * 10 + ((d as u32) - ('0' as u32));
                            if next_val <= 255 {
                                val = next_val;
                                chars.next();
                            } else {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    if let Some(ch) = char::from_u32(val) {
                        out.push(ch);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn lua_env_get(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for ln in text.lines() {
        let s = ln.trim_start();
        let Some(after_call) = s.strip_prefix("hl.env(") else {
            continue;
        };
        let Some((k, after_k)) = parse_lua_quoted(after_call.trim_start()) else {
            continue;
        };
        if k != key {
            continue;
        }
        let Some(after_c) = after_k.trim_start().strip_prefix(',') else {
            continue;
        };
        let Some((val, after_val)) = parse_lua_quoted(after_c.trim_start()) else {
            continue;
        };
        if after_val.trim() == ")" {
            return Some(val);
        }
    }
    None
}

fn dirs_with(icon_dirs: &[PathBuf; 3], sub: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for d in icon_dirs {
        let Ok(entries) = fs::read_dir(d) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().join(sub).is_dir() {
                out.insert(name);
            }
        }
    }
    out
}

fn icon_themes(paths: &EnvPaths) -> Vec<String> {
    let cursors = dirs_with(&paths.icon_dirs, "cursors");
    let mut out = HashSet::new();
    for d in &paths.icon_dirs {
        let Ok(entries) = fs::read_dir(d) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.path().join("index.theme").is_file() {
                continue;
            }
            if cursors.contains(&name) || name == "default" || name == "hicolor" {
                continue;
            }
            out.insert(name);
        }
    }
    let mut items: Vec<String> = out.into_iter().collect();
    items.sort_by_key(|a| a.to_lowercase());
    items
}

fn font_family(name: &str) -> String {
    name.trim().trim_end_matches([',', ' ']).trim().to_string()
}

fn read_lines(path: &Path) -> Option<Vec<String>> {
    let raw = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&raw);
    Some(text.lines().map(ToOwned::to_owned).collect())
}

fn write_lines(path: &Path, lines: &[String]) -> Result<(), String> {
    let mut joined = lines.join("\n");
    while joined.ends_with('\n') {
        joined.pop();
    }
    joined.push('\n');
    atomic_write_text(path, &joined, None).map_err(|e| format!("{}: {e}", path.display()))
}

fn sanitize_ini_val(v: &str) -> String {
    v.chars()
        .filter(|&c| c != '\n' && c != '\r' && c != '\0')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::apply::{
        Gtk2Val, LUA_LUCID_COMMENT, gtk2_set, ini_set, lua_env_set, parse_positive_i64, pos_i64_or,
    };
    use super::icons::extract_square_px;
    use super::lua_env_get;
    use super::probe::{font_split, normalize_color_scheme, qfont_parse};
    use serde_json::json;
    use std::fs;

    #[test]
    fn font_and_scheme_helpers() {
        assert_eq!(
            font_split(Some("Google Sans Flex 11")),
            ("Google Sans Flex".into(), 11)
        );
        assert_eq!(
            qfont_parse(Some("\"Noto Sans,,9,-1\"")),
            ("Noto Sans".into(), 9)
        );
        assert_eq!(normalize_color_scheme(Some("prefer-dark")), "dark");
        assert_eq!(normalize_color_scheme(Some("default")), "auto");
        assert_eq!(
            extract_square_px("/usr/share/icons/Papirus/48x48/places"),
            Some(48)
        );
    }

    #[test]
    fn lua_and_gtk2_escaping_and_repeated_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let lua_path = tmp.path().join("env.lua");
        fs::write(
            &lua_path,
            "hl.env(\"XCURSOR_THEME\", \"Old\")\nhl.env(\"XCURSOR_THEME\", \"Old2\")\n",
        )
        .unwrap();

        let tricky = "Theme\"With\\Quotes\nAnd\r\0Ctrl";
        let changed1 = lua_env_set(
            &lua_path,
            &[
                ("XCURSOR_THEME", Some(tricky.to_owned())),
                ("QS_ICON_THEME", Some("Papirus".to_owned())),
            ],
        )
        .unwrap();
        assert!(changed1);

        let content1 = fs::read_to_string(&lua_path).unwrap();
        assert_eq!(content1.matches(LUA_LUCID_COMMENT).count(), 1);
        assert_eq!(
            lua_env_get(&lua_path, "XCURSOR_THEME").as_deref(),
            Some(tricky)
        );
        assert_eq!(
            content1
                .lines()
                .filter(|l| l.starts_with("hl.env(\"XCURSOR_THEME\""))
                .count(),
            2
        );
        for l in content1
            .lines()
            .filter(|l| l.starts_with("hl.env(\"XCURSOR_THEME\""))
        {
            assert!(l.contains(r#"\"With\\Quotes\nAnd\r\000Ctrl"#));
        }

        // Second run adding another missing key must NOT duplicate the comment.
        let changed2 = lua_env_set(
            &lua_path,
            &[
                ("XCURSOR_THEME", Some(tricky.to_owned())),
                ("HYPRCURSOR_THEME", Some("Breeze".to_owned())),
            ],
        )
        .unwrap();
        assert!(changed2);
        let content2 = fs::read_to_string(&lua_path).unwrap();
        assert_eq!(content2.matches(LUA_LUCID_COMMENT).count(), 1);

        // GTK2 escaping
        let gtk2 = tmp.path().join(".gtkrc-2.0");
        gtk2_set(
            &gtk2,
            &[(
                "gtk-theme-name",
                Some(Gtk2Val::Str("A\"B\\C\nD".to_owned())),
            )],
        )
        .unwrap();
        let gtk2_txt = fs::read_to_string(&gtk2).unwrap();
        assert_eq!(gtk2_txt, "gtk-theme-name=\"A\\\"B\\\\C\\nD\"\n");
    }

    #[test]
    fn positive_size_rejection_and_write_error_propagation() {
        assert_eq!(parse_positive_i64(Some(&json!(0))), None);
        assert_eq!(parse_positive_i64(Some(&json!(-24))), None);
        assert_eq!(parse_positive_i64(Some(&json!("-10"))), None);
        assert_eq!(parse_positive_i64(Some(&json!("0"))), None);
        assert_eq!(parse_positive_i64(Some(&json!(24))), Some(24));
        assert_eq!(pos_i64_or(Some(&json!(-5)), 11), 11);
        assert_eq!(pos_i64_or(Some(&json!(0)), 11), 11);
        assert_eq!(pos_i64_or(Some(&json!(12)), 11), 12);

        let tmp = tempfile::tempdir().unwrap();
        let file_as_dir = tmp.path().join("not_a_dir");
        fs::write(&file_as_dir, b"x").unwrap();
        let bad_target = file_as_dir.join("settings.ini");
        assert!(ini_set(&bad_target, "Settings", &[("k", Some("v".into()))]).is_err());
    }
}
