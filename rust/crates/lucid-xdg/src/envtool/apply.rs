use super::{
    EnvPaths, GSET_IFACE, XCURSOR_MARK, font_family, parse_lua_quoted, read_lines,
    sanitize_ini_val, write_lines,
};
use lucid_core::{atomic_write_text, flock_exclusive};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

fn lua_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\000"),
            c if c.is_control() => out.push_str(&format!("\\{:03}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn gtkrc_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn parse_lua_hl_env_line(line: &str) -> Option<(&str, String, &str)> {
    let indent_len = line.len() - line.trim_start().len();
    let indent = &line[..indent_len];
    let trimmed = &line[indent_len..];
    let after_call = trimmed.strip_prefix("hl.env(")?.trim_start();
    let (key, after_k) = parse_lua_quoted(after_call)?;
    let after_c = after_k.trim_start().strip_prefix(',')?.trim_start();
    let (_old_val, after_val) = parse_lua_quoted(after_c)?;
    let tail = after_val.trim_start().strip_prefix(')')?;
    Some((indent, key, tail))
}

pub(super) fn ini_set(
    path: &Path,
    section: &str,
    pairs: &[(&str, Option<String>)],
) -> Result<bool, String> {
    let active: Vec<(&str, String)> = pairs
        .iter()
        .filter_map(|(k, v)| v.as_deref().map(|val| (*k, sanitize_ini_val(val))))
        .collect();
    if active.is_empty() {
        return Ok(false);
    }
    let active_map: HashMap<&str, &str> = active.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (created, mut lines) = match read_lines(path) {
        Some(l) => (false, l),
        None => (true, vec![format!("[{section}]")]),
    };

    let mut start = None;
    let mut end = None;
    for (i, ln) in lines.iter().enumerate() {
        let s = ln.trim();
        if s.starts_with('[') && s.ends_with(']') {
            if start.is_some() {
                end = Some(i);
                break;
            }
            if &s[1..s.len() - 1] == section {
                start = Some(i);
            }
        }
    }
    let (s_idx, e_idx) = match start {
        Some(s) => (s, end.unwrap_or(lines.len())),
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            (lines.len() - 1, lines.len())
        }
    };

    let mut seen: HashSet<&str> = HashSet::new();
    let mut changed = created;
    for line in lines.iter_mut().take(e_idx).skip(s_idx + 1) {
        let (ak, rv) = {
            let s = line.trim();
            if !s.contains('=') || s.starts_with('#') || s.starts_with(';') {
                continue;
            }
            let k = s.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
            let Some((&ak, &rv)) = active_map.get_key_value(k) else {
                continue;
            };
            (ak, rv)
        };
        seen.insert(ak);
        let new_line = format!("{ak}={rv}");
        if *line != new_line {
            *line = new_line;
            changed = true;
        }
    }
    let missing: Vec<(&str, &str)> = active
        .iter()
        .filter(|(k, _)| !seen.contains(k))
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    if !missing.is_empty() {
        let mut at = e_idx;
        while at > s_idx + 1 && lines[at - 1].trim().is_empty() {
            at -= 1;
        }
        for (rk, rv) in missing {
            lines.insert(at, format!("{rk}={rv}"));
            at += 1;
        }
        changed = true;
    }

    if changed {
        write_lines(path, &lines)?;
    }
    Ok(changed)
}

#[derive(Clone)]
pub(super) enum Gtk2Val {
    Str(String),
    Int(i64),
}

fn format_gtk2_line(key: &str, val: &Gtk2Val) -> String {
    match val {
        Gtk2Val::Int(n) => format!("{key}={n}"),
        Gtk2Val::Str(v) => format!("{key}=\"{}\"", gtkrc_escape(v)),
    }
}

pub(super) fn gtk2_set(path: &Path, pairs: &[(&str, Option<Gtk2Val>)]) -> Result<bool, String> {
    let active: Vec<(&str, Gtk2Val)> = pairs
        .iter()
        .filter_map(|(k, v)| v.clone().map(|val| (*k, val)))
        .collect();
    if active.is_empty() {
        return Ok(false);
    }
    let active_map: HashMap<&str, &Gtk2Val> = active.iter().map(|(k, v)| (*k, v)).collect();
    let mut lines = read_lines(path).unwrap_or_default();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut changed = false;
    for line in &mut lines {
        let (ak, rv) = {
            let s = line.trim();
            if s.starts_with('#') || !s.contains('=') {
                continue;
            }
            let k = s.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
            let Some((&ak, &rv)) = active_map.get_key_value(k) else {
                continue;
            };
            (ak, rv)
        };
        seen.insert(ak);
        let new_line = format_gtk2_line(ak, rv);
        if *line != new_line {
            *line = new_line;
            changed = true;
        }
    }
    for (rk, rv) in &active {
        if seen.contains(rk) {
            continue;
        }
        lines.push(format_gtk2_line(rk, rv));
        changed = true;
    }
    if changed {
        write_lines(path, &lines)?;
    }
    Ok(changed)
}

pub(super) const LUA_LUCID_COMMENT: &str = "-- set from lucid settings > environment";

pub(super) fn lua_env_set(path: &Path, pairs: &[(&str, Option<String>)]) -> Result<bool, String> {
    let active: Vec<(&str, String)> = pairs
        .iter()
        .filter_map(|(k, v)| v.clone().map(|val| (*k, val)))
        .collect();
    if active.is_empty() {
        return Ok(false);
    }
    let Some(mut lines) = read_lines(path) else {
        return Ok(false);
    };
    let active_map: HashMap<&str, &str> = active.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut changed = false;

    for line in &mut lines {
        let Some((indent, key, tail)) = parse_lua_hl_env_line(line) else {
            continue;
        };
        if let Some(&rv) = active_map.get(key.as_str()) {
            let new_line = format!(
                "{indent}hl.env(\"{}\", \"{}\"){tail}",
                lua_escape(&key),
                lua_escape(rv)
            );
            seen.insert(key);
            if *line != new_line {
                *line = new_line;
                changed = true;
            }
        }
    }
    let missing: Vec<(&str, &str)> = active
        .iter()
        .filter(|(k, _)| !seen.contains(*k))
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    if !missing.is_empty() {
        let has_comment = lines.iter().any(|l| l.trim() == LUA_LUCID_COMMENT);
        if !has_comment {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(LUA_LUCID_COMMENT.to_owned());
        }
        for (rk, rv) in missing {
            lines.push(format!(
                "hl.env(\"{}\", \"{}\")",
                lua_escape(rk),
                lua_escape(rv)
            ));
        }
        changed = true;
    }
    if changed {
        write_lines(path, &lines)?;
    }
    Ok(changed)
}

fn inherits_of_all(paths: &EnvPaths, theme: &str) -> Vec<String> {
    let mut out = Vec::new();
    for d in &paths.icon_dirs {
        let Some(lines) = read_lines(&d.join(theme).join("index.theme")) else {
            continue;
        };
        for ln in lines {
            if let Some((k, v)) = ln.split_once('=')
                && k.trim() == "Inherits"
            {
                for tok in v.split([',', ';']) {
                    let t = tok.trim();
                    if !t.is_empty() {
                        out.push(t.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn loops_back(paths: &EnvPaths, theme: &str, path: &mut Vec<String>) -> bool {
    if path.iter().any(|p| p == theme) || path.len() > 32 {
        return true;
    }
    path.push(theme.to_owned());
    let nexts = inherits_of_all(paths, theme);
    for t in nexts {
        if loops_back(paths, &t, path) {
            path.pop();
            return true;
        }
    }
    path.pop();
    false
}

fn qfont(family: &str, size: i64) -> String {
    let first =
        font_family(family.split(',').next().unwrap_or("")).replace(['"', '\n', '\r', '\0'], "");
    format!("\"{first},{size},-1,5,400,0,0,0,0,0,0,0,0,0,0,1,,0,0\"")
}

fn setcursor_safely(name: &str, size: i64) {
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/tmp".to_owned());
    let rdir = PathBuf::from(runtime);
    let lock_path = rdir.join("lucid-cursor.lock");
    let changed_path = rdir.join("lucid-cursor.changed");
    let last_path = rdir.join("lucid-cursor.last");

    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&lock_path)
    else {
        return;
    };
    if flock_exclusive(&lock_file).is_err() {
        return;
    }

    if let Ok(meta) = fs::metadata(&changed_path)
        && let Ok(mtime) = meta.modified()
        && let Ok(elapsed) = mtime.elapsed()
    {
        let settle = Duration::from_millis(500);
        if elapsed < settle {
            std::thread::sleep(settle - elapsed);
        }
    }

    let last = fs::read_to_string(&last_path)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let now = format!("{name} {size}");
    let moved = now != last;

    let size_s = size.to_string();
    let _ = Command::new("hyprctl")
        .args(["setcursor", name, &size_s])
        .output();
    if moved {
        let _ = fs::write(&last_path, format!("{now}\n"));
        if let Ok(f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&changed_path)
        {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn parse_positive_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
            .filter(|&x| x > 0),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok().filter(|&x| x > 0),
        _ => None,
    }
}

pub(super) fn pos_i64_or(v: Option<&Value>, default: i64) -> i64 {
    parse_positive_i64(v).unwrap_or(default)
}

fn apply_cfg(cfg: &Value) -> Result<Value, String> {
    let scope_gtk = cfg
        .get("applyGtk")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let scope_qt = cfg.get("applyQt").and_then(|v| v.as_bool()).unwrap_or(true);
    let scope_hypr = cfg
        .get("applyHypr")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let cursor = non_empty_str(cfg.get("cursorTheme"));
    let csize = parse_positive_i64(cfg.get("cursorSize"));
    let icons = non_empty_str(cfg.get("iconTheme"));
    let gtk = non_empty_str(cfg.get("gtkTheme"));
    let scheme = non_empty_str(cfg.get("colorScheme")).unwrap_or_else(|| "auto".to_owned());
    let dark = scheme == "dark";

    let app_fam = cfg
        .get("appFont")
        .and_then(|v| v.as_str())
        .map(font_family)
        .filter(|s| !s.is_empty());
    let app_size = pos_i64_or(cfg.get("appFontSize"), 11);
    let doc_fam = cfg
        .get("documentFont")
        .and_then(|v| v.as_str())
        .map(font_family)
        .filter(|s| !s.is_empty());
    let doc_size = pos_i64_or(cfg.get("documentFontSize"), 11);
    let mono_fam = cfg
        .get("monoFont")
        .and_then(|v| v.as_str())
        .map(font_family)
        .filter(|s| !s.is_empty());
    let mono_size = pos_i64_or(cfg.get("monoFontSize"), 10);
    let app_font = app_fam.as_ref().map(|f| format!("{f} {app_size}"));

    let paths = EnvPaths::from_home(&crate::home_dir());
    let mut touched: HashSet<&'static str> = HashSet::new();

    if scope_gtk {
        let prefer_dark = if scheme != "auto" {
            Some(if dark { "1" } else { "0" }.to_owned())
        } else {
            None
        };
        let common = [
            ("gtk-theme-name", gtk.clone()),
            ("gtk-icon-theme-name", icons.clone()),
            ("gtk-font-name", app_font.clone()),
            ("gtk-cursor-theme-name", cursor.clone()),
            ("gtk-cursor-theme-size", csize.map(|n| n.to_string())),
            ("gtk-application-prefer-dark-theme", prefer_dark),
        ];
        if ini_set(&paths.gtk3, "Settings", &common)? {
            touched.insert("gtk3");
        }
        if ini_set(&paths.gtk4, "Settings", &common)? {
            touched.insert("gtk4");
        }
        let gtk2_pairs = [
            ("gtk-theme-name", gtk.clone().map(Gtk2Val::Str)),
            ("gtk-icon-theme-name", icons.clone().map(Gtk2Val::Str)),
            ("gtk-font-name", app_font.clone().map(Gtk2Val::Str)),
            ("gtk-cursor-theme-name", cursor.clone().map(Gtk2Val::Str)),
            ("gtk-cursor-theme-size", csize.map(Gtk2Val::Int)),
        ];
        if gtk2_set(&paths.gtk2, &gtk2_pairs)? {
            touched.insert("gtk2");
        }
    }

    if let Some(ref cur) = cursor {
        let xcursor_path = paths.home.join(".icons/default/index.theme");
        let old = fs::read_to_string(&xcursor_path).unwrap_or_default();
        let mut loop_path = vec!["default".to_owned()];
        if loops_back(&paths, cur, &mut loop_path) {
            if old.starts_with(XCURSOR_MARK) {
                fs::remove_file(&xcursor_path)
                    .map_err(|e| format!("{}: {e}", xcursor_path.display()))?;
                touched.insert("xcursor");
            }
        } else {
            let body = format!(
                "{XCURSOR_MARK}[Icon Theme]\nName=Default\nComment=Default Cursor Theme\nInherits={}\n",
                sanitize_ini_val(cur)
            );
            if old != body {
                atomic_write_text(&xcursor_path, &body, None)
                    .map_err(|e| format!("{}: {e}", xcursor_path.display()))?;
                touched.insert("xcursor");
            }
        }
    }

    let has_gsettings = crate::which_exe("gsettings");
    if has_gsettings {
        let gs = [
            ("cursor-theme", cursor.clone()),
            ("icon-theme", icons.clone()),
            ("font-name", app_font.clone()),
            (
                "document-font-name",
                doc_fam.as_ref().map(|f| format!("{f} {doc_size}")),
            ),
            (
                "monospace-font-name",
                mono_fam.as_ref().map(|f| format!("{f} {mono_size}")),
            ),
            ("gtk-theme", if scope_gtk { gtk.clone() } else { None }),
            ("cursor-size", csize.map(|n| n.to_string())),
            (
                "color-scheme",
                if scheme != "auto" {
                    Some(if dark { "prefer-dark" } else { "prefer-light" }.to_owned())
                } else {
                    None
                },
            ),
        ];
        let mut children: Vec<Child> = Vec::new();
        let mut wrote = false;
        for (k, v) in gs {
            if let Some(val) = v {
                wrote = true;
                if let Ok(child) = Command::new("gsettings")
                    .args(["set", GSET_IFACE, k, &val])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    children.push(child);
                }
            }
        }
        for mut child in children {
            let _ = child.wait();
        }
        if wrote {
            touched.insert("gsettings");
        }
    }

    if scope_qt {
        let app_qf = app_fam.as_ref().map(|f| qfont(f, app_size));
        let mono_qf = mono_fam.as_ref().map(|f| qfont(f, mono_size));
        let qt_style = non_empty_str(cfg.get("qtStyle"));
        for (path, label) in [(&paths.qt5ct, "qt5ct"), (&paths.qt6ct, "qt6ct")] {
            if !path.is_file() {
                continue;
            }
            let a_ok = ini_set(
                path,
                "Appearance",
                &[("icon_theme", icons.clone()), ("style", qt_style.clone())],
            )?;
            let f_ok = ini_set(
                path,
                "Fonts",
                &[("general", app_qf.clone()), ("fixed", mono_qf.clone())],
            )?;
            if a_ok || f_ok {
                touched.insert(label);
            }
        }
    }

    if scope_hypr {
        let csize_str = csize.map(|n| n.to_string());
        let env_pairs = [
            ("XCURSOR_THEME", cursor.clone()),
            ("XCURSOR_SIZE", csize_str.clone()),
            ("HYPRCURSOR_THEME", cursor.clone()),
            ("HYPRCURSOR_SIZE", csize_str),
            ("QS_ICON_THEME", icons.clone()),
            (
                "QT_QPA_PLATFORMTHEME",
                non_empty_str(cfg.get("qtPlatformTheme")),
            ),
        ];
        if lua_env_set(&paths.hypr_env, &env_pairs)? {
            touched.insert("hyprland");
        }
    }

    if let (Some(cur), Some(sz)) = (cursor.as_deref(), csize)
        && crate::which_exe("hyprctl")
    {
        setcursor_safely(cur, sz);
        touched.insert("hyprctl");
    }

    if scope_gtk
        && let Some(ref gtk_val) = gtk
        && has_gsettings
    {
        let _ = Command::new("gsettings")
            .args(["set", GSET_IFACE, "gtk-theme", ""])
            .output();
        let _ = Command::new("gsettings")
            .args(["set", GSET_IFACE, "gtk-theme", gtk_val])
            .output();
    }

    let mut list: Vec<&'static str> = touched.into_iter().collect();
    list.sort_unstable();
    Ok(json!({ "ok": true, "touched": list }))
}

/// Entrypoint for `lucid-rs envtool-apply [<json>]` (reads stdin when no arg is given).
pub fn run_envtool_apply(args: &[String]) -> i32 {
    let raw = if let Some(first) = args.first() {
        first.trim().to_owned()
    } else {
        let mut buf = String::new();
        let _ = std::io::stdin().read_to_string(&mut buf);
        buf.trim().to_owned()
    };
    let text = if raw.is_empty() { "{}" } else { &raw };
    let cfg: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            println!(
                "{}",
                json!({ "ok": false, "error": format!("bad json: {e}") })
            );
            return 1;
        }
    };
    match apply_cfg(&cfg) {
        Ok(val) => {
            println!("{val}");
            0
        }
        Err(err) => {
            println!("{}", json!({ "ok": false, "error": err }));
            1
        }
    }
}
