//! Read-only XDG autostart inspector matching `startuptool.py list`.

#![forbid(unsafe_code)]

use crate::parsers::{desktop_applies, desktop_entry, desktop_program, desktop_truthy};
use crate::{home_dir, is_executable_file, which_exe};
use lucid_core::atomic_write_text;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MARK: &str = "X-Lucid-Hidden-Copy";
const MOVED: &str = "-- moved to Lucid Settings > Startup: ";
const DROPPED: &str = "-- taken out by Lucid Settings > Startup, it started twice: ";
const LUCID_PROGRAMS: [&str; 4] = ["awww-daemon", "swww-daemon", "quickshell", "qs"];
const ENVIRONMENT_PAGE: [&str; 4] = [
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
    "QS_ICON_THEME",
    "QT_QPA_PLATFORMTHEME",
];

fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home_dir().join(".config"),
    }
}

fn system_dirs() -> Vec<PathBuf> {
    let raw = std::env::var("XDG_CONFIG_DIRS").ok();
    let base = raw
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("/etc/xdg");
    base.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("autostart"))
        .collect()
}

fn desktops() -> Vec<String> {
    let raw = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let base = raw
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Hyprland");
    base.split(':')
        .filter(|d| !d.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn target_state() -> String {
    match Command::new("systemctl")
        .args(["--user", "is-active", "xdg-desktop-autostart.target"])
        .output()
    {
        Ok(out) => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if s.is_empty() {
                "unknown".to_owned()
            } else {
                s
            }
        }
        Err(_) => "unknown".to_owned(),
    }
}

/// Entrypoint for `lucid-rs startuptool-list`.
pub fn run_startuptool_list() -> i32 {
    println!("{}", build_listing());
    0
}

#[derive(Default)]
struct EntryLoc {
    system: Option<PathBuf>,
    user: Option<PathBuf>,
}

fn collect_entries() -> BTreeMap<String, EntryLoc> {
    let mut found: BTreeMap<String, EntryLoc> = BTreeMap::new();
    for dir in system_dirs() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".desktop"))
            .collect();
        names.sort();
        for name in names {
            let Some(id) = name.strip_suffix(".desktop") else {
                continue;
            };
            let loc = found.entry(id.to_owned()).or_default();
            if loc.system.is_none() {
                loc.system = Some(dir.join(&name));
            }
        }
    }

    let user_dir = config_home().join("autostart");
    if let Ok(rd) = fs::read_dir(&user_dir) {
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".desktop"))
            .collect();
        names.sort();
        for name in names {
            let Some(id) = name.strip_suffix(".desktop") else {
                continue;
            };
            found.entry(id.to_owned()).or_default().user = Some(user_dir.join(&name));
        }
    }
    found
}

fn build_listing() -> Value {
    let found = collect_entries();
    let desk = desktops();
    let mut entries: Vec<Value> = Vec::new();
    for (id, loc) in found {
        let Some(path) = loc.user.as_ref().or(loc.system.as_ref()) else {
            continue;
        };
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let e = desktop_entry(&text);
        if e.get("Type").map(String::as_str).unwrap_or("Application") != "Application" {
            continue;
        }
        let (applies, reason) = desktop_applies(&e, &desk);
        let prog_full = desktop_program(&e);
        let prog_base = Path::new(&prog_full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let probe = e
            .get("TryExec")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&prog_full);
        let is_installed = if probe.is_empty() {
            true
        } else if probe.contains('/') {
            is_executable_file(Path::new(probe))
        } else {
            which_exe(probe)
        };
        let hidden = e.get("Hidden").is_some_and(|v| desktop_truthy(v));
        let gnome_on = e
            .get("X-GNOME-Autostart-enabled")
            .map(String::as_str)
            .unwrap_or("true")
            .to_lowercase()
            != "false";
        let copy = e.get(MARK).is_some_and(|v| desktop_truthy(v));

        entries.push(json!({
            "id": id,
            "name": e.get("Name").map(String::as_str).filter(|s| !s.is_empty()).unwrap_or(&id),
            "comment": e.get("Comment").map(String::as_str).unwrap_or(""),
            "icon": e.get("Icon").map(String::as_str).unwrap_or(""),
            "exec": e.get("Exec").map(String::as_str).unwrap_or(""),
            "program": prog_base,
            "enabled": !hidden && gnome_on,
            "applies": applies,
            "reason": reason,
            "installed": is_installed,
            "system": loc.system.is_some(),
            "user": loc.user.is_some(),
            "copy": copy,
        }));
    }

    json!({
        "ok": true,
        "target": target_state(),
        "desktops": desk,
        "entries": entries,
    })
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".desktop-tmp-")
        .tempfile_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    let target_mode = if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            0o644
        } else {
            meta.permissions().mode()
        }
    } else {
        0o644
    };
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(target_mode))?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn split_byte_lines(raw: &[u8]) -> Vec<Vec<u8>> {
    if raw.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<Vec<u8>> = raw
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l).to_vec())
        .collect();
    if raw.ends_with(b"\n") {
        lines.pop();
    }
    lines
}

fn with_key_bytes(raw: &[u8], key: &str, value: Option<&str>) -> Vec<u8> {
    let mut lines = split_byte_lines(raw);
    let s_idx = match lines
        .iter()
        .position(|l| l.trim_ascii() == b"[Desktop Entry]")
    {
        Some(i) => i,
        None => {
            lines.insert(0, b"[Desktop Entry]".to_vec());
            0
        }
    };
    let end = ((s_idx + 1)..lines.len())
        .find(|&i| lines[i].trim_ascii_start().starts_with(b"["))
        .unwrap_or(lines.len());
    let key_bytes = key.as_bytes();
    let hits: Vec<usize> = ((s_idx + 1)..end)
        .filter(|&i| {
            let line = &lines[i];
            if line.trim_ascii_start().starts_with(b"#") {
                return false;
            }
            line.iter()
                .position(|&b| b == b'=')
                .is_some_and(|eq| line[..eq].trim_ascii() == key_bytes)
        })
        .collect();
    for &idx in hits.iter().skip(1).rev() {
        lines.remove(idx);
    }
    if let Some(&first) = hits.first() {
        match value {
            None => {
                lines.remove(first);
            }
            Some(v) => {
                lines[first] = format!("{key}={v}").into_bytes();
            }
        }
    } else if let Some(v) = value {
        let mut at = end;
        while at > s_idx + 1 && lines[at - 1].trim_ascii().is_empty() {
            at -= 1;
        }
        lines.insert(at, format!("{key}={v}").into_bytes());
    }
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(line);
    }
    out.push(b'\n');
    out
}

fn set_entry(id: &str, on: bool) -> Value {
    if id.is_empty() || id.contains('/') || id.starts_with('.') {
        return json!({ "ok": false, "error": "bad id" });
    }
    let found = collect_entries();
    let Some(where_loc) = found.get(id) else {
        return json!({ "ok": false, "error": format!("no autostart entry {id}") });
    };
    let user_dir = config_home().join("autostart");
    if on {
        if let Some(ref user_path) = where_loc.user {
            let bytes = match fs::read(user_path) {
                Ok(b) => b,
                Err(err) => return json!({ "ok": false, "error": err.to_string() }),
            };
            let text_lossy = String::from_utf8_lossy(&bytes);
            let e = desktop_entry(&text_lossy);
            if e.get(MARK).is_some_and(|v| desktop_truthy(v)) && where_loc.system.is_some() {
                if let Err(err) = fs::remove_file(user_path) {
                    return json!({ "ok": false, "error": err.to_string() });
                }
            } else {
                let mut next = with_key_bytes(&bytes, "Hidden", None);
                if e.get("X-GNOME-Autostart-enabled")
                    .is_some_and(|s| s.eq_ignore_ascii_case("false"))
                {
                    next = with_key_bytes(&next, "X-GNOME-Autostart-enabled", Some("true"));
                }
                if let Err(err) = atomic_write_bytes(user_path, &next) {
                    return json!({ "ok": false, "error": err.to_string() });
                }
            }
        }
    } else if let Some(ref user_path) = where_loc.user {
        let bytes = match fs::read(user_path) {
            Ok(b) => b,
            Err(err) => return json!({ "ok": false, "error": err.to_string() }),
        };
        let next = with_key_bytes(&bytes, "Hidden", Some("true"));
        if let Err(err) = atomic_write_bytes(user_path, &next) {
            return json!({ "ok": false, "error": err.to_string() });
        }
    } else if let Some(ref sys_path) = where_loc.system {
        let bytes = match fs::read(sys_path) {
            Ok(b) => b,
            Err(err) => return json!({ "ok": false, "error": err.to_string() }),
        };
        let step1 = with_key_bytes(&bytes, "Hidden", Some("true"));
        let next = with_key_bytes(&step1, MARK, Some("true"));
        let dest = user_dir.join(format!("{id}.desktop"));
        if let Err(err) = atomic_write_bytes(&dest, &next) {
            return json!({ "ok": false, "error": err.to_string() });
        }
    }

    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output();
    json!({ "ok": true })
}

fn lua_unescape(tok: &str) -> String {
    let body = if tok.len() >= 2 {
        &tok[1..tok.len() - 1]
    } else {
        tok
    };
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn take_lua_string(s: &str) -> Option<(&str, &str)> {
    let q = s.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let bytes = s.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == q as u8 {
            return Some((&s[..=i], &s[i + 1..]));
        }
        i += 1;
    }
    None
}

fn trailing_comment_ok(s: &str) -> bool {
    let s = s.trim_start();
    let s = s.strip_prefix(';').unwrap_or(s).trim_start();
    s.is_empty() || s.starts_with("--")
}

fn parse_exec_simple(line: &str) -> Option<String> {
    let s = line.trim_start().strip_prefix("hl.exec_cmd(")?.trim_start();
    let (tok, rest) = take_lua_string(s)?;
    let rest = rest.trim_start().strip_prefix(')')?;
    trailing_comment_ok(rest).then(|| lua_unescape(tok))
}

fn parse_env_simple(line: &str) -> Option<(String, String)> {
    let s = line.trim_start().strip_prefix("hl.env(")?.trim_start();
    let (tok1, rest) = take_lua_string(s)?;
    let rest = rest.trim_start().strip_prefix(',')?.trim_start();
    let (tok2, mut rest) = take_lua_string(rest)?;
    rest = rest.trim_start();
    if let Some(after_comma) = rest.strip_prefix(',') {
        let after_ws = after_comma.trim_start();
        if let Some(r) = after_ws.strip_prefix("true") {
            rest = r;
        } else {
            rest = after_ws.strip_prefix("false")?;
        }
    }
    let rest = rest.trim_start().strip_prefix(')')?;
    trailing_comment_ok(rest).then(|| (lua_unescape(tok1), lua_unescape(tok2)))
}

fn shell_program(cmd: &str) -> String {
    let cleaned: String = cmd
        .chars()
        .map(|c| if c == '\'' || c == '"' { ' ' } else { c })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    let mut i = 0usize;
    while i < words.len()
        && (matches!(words[i], "exec" | "env" | "command" | "-v")
            || words[i].contains('=')
            || words[i].starts_with('-'))
    {
        i += 1;
    }
    if i < words.len()
        && let Some(pos) = words.iter().position(|&w| w == "&&")
        && pos + 1 < words.len()
    {
        return shell_program(&words[pos + 1..].join(" "));
    }
    words
        .get(i)
        .and_then(|w| Path::new(w).file_name().and_then(|n| n.to_str()))
        .unwrap_or("")
        .to_owned()
}

fn has_lucid_local(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i + 2 <= bytes.len() {
        if &bytes[i..i + 2] == b".." {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let tail = &code[j..];
            for kw in ["cursor", "launcher"] {
                if let Some(after) = tail.strip_prefix(kw) {
                    let boundary = after
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
                    if boundary {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

fn hypr_module_files() -> [(&'static str, PathBuf); 2] {
    let hypr = config_home().join("hypr/modules");
    [
        ("autostart", hypr.join("autostart.lua")),
        ("env", hypr.join("env.lua")),
    ]
}

fn config_lines() -> (Vec<Value>, Vec<Value>) {
    let mut apps = Vec::new();
    let mut env = Vec::new();
    for (kind, path) in hypr_module_files() {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let path_str = path.to_string_lossy().into_owned();
        for (n, line) in text.lines().enumerate() {
            let lineno = n + 1;
            let code = line.trim();
            if code.is_empty() || code.starts_with("--") {
                continue;
            }
            if kind == "autostart" && code.contains("hl.exec_cmd") {
                let parsed = parse_exec_simple(line);
                let simple = parsed.is_some();
                let cmd = parsed.unwrap_or_default();
                let prog = if simple {
                    shell_program(&cmd)
                } else {
                    String::new()
                };
                let own = LUCID_PROGRAMS.contains(&prog.as_str()) || has_lucid_local(code);
                apps.push(json!({
                    "file": kind,
                    "path": path_str,
                    "line": lineno,
                    "text": line,
                    "cmd": if cmd.is_empty() { code.to_owned() } else { cmd },
                    "program": prog,
                    "simple": simple,
                    "lucid": own,
                }));
            } else if kind == "env" && code.contains("hl.env") {
                let parsed = parse_env_simple(line);
                let simple = parsed.is_some();
                let (name, value) = parsed.unwrap_or_default();
                let lucid = ENVIRONMENT_PAGE.contains(&name.as_str());
                env.push(json!({
                    "file": kind,
                    "path": path_str,
                    "line": lineno,
                    "text": line,
                    "name": if name.is_empty() { code.to_owned() } else { name },
                    "value": value,
                    "simple": simple,
                    "lucid": lucid,
                }));
            }
        }
    }
    (apps, env)
}

fn gpu_vendors() -> Vec<String> {
    let mut out = BTreeSet::new();
    let Ok(rd) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("card") else {
            continue;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let vendor_path = entry.path().join("device/vendor");
        if let Ok(raw) = fs::read_to_string(&vendor_path) {
            let v = raw.trim();
            let mapped = match v {
                "0x10de" => "nvidia",
                "0x8086" => "intel",
                "0x1002" => "amd",
                _ => v,
            };
            out.insert(mapped.to_owned());
        }
    }
    out.into_iter().collect()
}

fn hyprctl_json(args: &[&str]) -> Option<Value> {
    let out = Command::new("hyprctl").arg("-j").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn facts() -> Value {
    let zero = hyprctl_json(&["getoption", "xwayland:force_zero_scaling"]);
    let zero_scaling = zero.as_ref().is_some_and(|z| {
        z.get("bool").and_then(|v| v.as_bool()).unwrap_or(false)
            || z.get("int").and_then(|v| v.as_i64()).unwrap_or(0) != 0
    });
    let mons = hyprctl_json(&["monitors"])
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mut max_scale = 1.0f64;
    if !mons.is_empty() {
        max_scale = mons
            .iter()
            .filter_map(|m| m.get("scale").and_then(|s| s.as_f64()))
            .fold(0.0f64, f64::max);
        if max_scale == 0.0 {
            max_scale = 1.0;
        }
    }
    json!({
        "gpus": gpu_vendors(),
        "libvaNvidia": Path::new("/usr/lib/dri/nvidia_drv_video.so").exists(),
        "java": which_exe("java") || Path::new("/usr/lib/jvm").is_dir(),
        "zeroScaling": zero_scaling,
        "maxScale": max_scale,
    })
}

fn cmd_take_with_files(items: &[Value], file_map: &HashMap<&str, PathBuf>) -> Value {
    let mut order: Vec<String> = Vec::new();
    let mut by_file: HashMap<String, Vec<Value>> = HashMap::new();
    for it in items {
        let key = it
            .get("file")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        if !by_file.contains_key(&key) {
            order.push(key.clone());
        }
        by_file.entry(key).or_default().push(it.clone());
    }

    let mut done = Vec::new();
    let mut failed = Vec::new();
    for kind in order {
        let its = by_file.remove(&kind).unwrap_or_default();
        let Some(path) = file_map.get(kind.as_str()) else {
            failed.extend(its);
            continue;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            failed.extend(its);
            continue;
        };
        let trailing_nl = raw.ends_with('\n');
        let mut lines: Vec<String> = raw.lines().map(ToOwned::to_owned).collect();
        let mut file_done = Vec::new();
        for it in its {
            let line_num = it.get("line").and_then(|v| v.as_i64()).unwrap_or(0);
            let want_text = it.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if it.get("simple").and_then(|v| v.as_bool()) == Some(false) || line_num <= 0 {
                failed.push(it);
                continue;
            }
            let idx = (line_num - 1) as usize;
            if idx >= lines.len() || lines[idx] != want_text {
                failed.push(it);
                continue;
            }
            let is_simple = match kind.as_str() {
                "autostart" => parse_exec_simple(&lines[idx]).is_some(),
                "env" => parse_env_simple(&lines[idx]).is_some(),
                _ => false,
            };
            if !is_simple {
                failed.push(it);
                continue;
            }
            let indent_len = lines[idx].len() - lines[idx].trim_start().len();
            let indent = &lines[idx][..indent_len];
            let moved = it.get("moved").and_then(|v| v.as_bool()).unwrap_or(true);
            let prefix = if moved { MOVED } else { DROPPED };
            lines[idx] = format!("{indent}{prefix}{}", lines[idx].trim());
            file_done.push(it);
        }
        if !file_done.is_empty() {
            let mut body = lines.join("\n");
            if trailing_nl {
                body.push('\n');
            }
            if atomic_write_text(path, &body, None).is_ok() {
                done.extend(file_done);
            } else {
                failed.extend(file_done);
            }
        }
    }
    json!({ "ok": failed.is_empty(), "done": done, "failed": failed })
}

fn cmd_take(items: &[Value]) -> Value {
    let file_map: HashMap<&str, PathBuf> = hypr_module_files().into_iter().collect();
    cmd_take_with_files(items, &file_map)
}

/// Entrypoint for `lucid-rs startuptool <list|set|config|take> ...`.
pub fn run_startuptool(args: &[String]) -> i32 {
    let cmd = args.first().map(String::as_str).unwrap_or("list");
    match cmd {
        "list" => {
            println!("{}", build_listing());
            0
        }
        "set" if args.len() == 3 && matches!(args[2].as_str(), "on" | "off") => {
            println!("{}", set_entry(&args[1], args[2] == "on"));
            0
        }
        "config" => {
            let (apps, env) = config_lines();
            println!(
                "{}",
                json!({ "ok": true, "apps": apps, "env": env, "facts": facts() })
            );
            0
        }
        "take" if args.len() == 2 => {
            let parsed: Value = match serde_json::from_str(&args[1]) {
                Ok(v) => v,
                Err(e) => {
                    println!(
                        "{}",
                        json!({ "ok": false, "error": format!("bad json: {e}") })
                    );
                    return 1;
                }
            };
            let items = parsed.as_array().map(Vec::as_slice).unwrap_or(&[]);
            println!("{}", cmd_take(items));
            0
        }
        _ => {
            println!(
                "{}",
                json!({
                    "ok": false,
                    "error": "usage: startuptool.py list | set <id> on|off | config | take '<json>'",
                })
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_key_bytes_preserves_non_utf8_content() {
        let mut raw = b"[Desktop Entry]\nName=App\n# Caf".to_vec();
        raw.push(0xE9);
        raw.extend_from_slice(b"\nExec=app\n");

        let hidden = with_key_bytes(&raw, "Hidden", Some("true"));
        assert!(hidden.windows(5).any(|w| w == b"Caf\xe9\n"));
        assert!(hidden.windows(12).any(|w| w == b"Hidden=true\n"));

        let unhidden = with_key_bytes(&hidden, "Hidden", None);
        assert_eq!(unhidden, raw);
    }

    #[test]
    fn strip_suffix_desktop_keeps_trailing_letters() {
        assert_eq!("myapp.desktop".strip_suffix(".desktop"), Some("myapp"));
        assert_eq!("desktop.desktop".strip_suffix(".desktop"), Some("desktop"));
    }

    #[test]
    fn cmd_take_verifies_simple_line() {
        let tmp = tempfile::tempdir().unwrap();
        let auto_path = tmp.path().join("autostart.lua");
        let content = "hl.exec_cmd(\"nm-applet\")\nhl.exec_cmd(cmd .. \" --tray\")\n";
        fs::write(&auto_path, content).unwrap();

        let file_map = HashMap::from([("autostart", auto_path.clone())]);
        let items = vec![
            json!({
                "file": "autostart",
                "line": 1,
                "text": "hl.exec_cmd(\"nm-applet\")",
                "moved": true,
            }),
            json!({
                "file": "autostart",
                "line": 2,
                "text": "hl.exec_cmd(cmd .. \" --tray\")",
                "moved": true,
            }),
        ];
        let res = cmd_take_with_files(&items, &file_map);
        assert_eq!(res["ok"], false);
        assert_eq!(res["done"].as_array().unwrap().len(), 1);
        assert_eq!(res["failed"].as_array().unwrap().len(), 1);

        let saved = fs::read_to_string(&auto_path).unwrap();
        assert!(saved.contains("-- moved to Lucid Settings > Startup: hl.exec_cmd(\"nm-applet\")"));
        assert!(saved.contains("\nhl.exec_cmd(cmd .. \" --tray\")\n"));
    }
}
