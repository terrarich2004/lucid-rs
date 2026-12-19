//! Repaint the active Starship `[palettes.<name>]` table from `matugen.json` (`sync-starship.sh`).

#![forbid(unsafe_code)]

use lucid_core::{expand_tilde_path, home_dir};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn parse_palette_name(toml: &str) -> Option<&str> {
    for raw_line in toml.lines() {
        let line = raw_line.trim_start_matches([' ', '\t']);
        let Some(after_kw) = line.strip_prefix("palette") else {
            continue;
        };
        let after_ws = after_kw.trim_start_matches([' ', '\t']);
        let Some(after_eq) = after_ws.strip_prefix('=') else {
            continue;
        };
        let val = after_eq.trim_start_matches([' ', '\t']);
        let Some(first) = val.as_bytes().first().copied() else {
            continue;
        };
        if first != b'\'' && first != b'"' {
            continue;
        }
        let inner = &val[1..];
        if let Some(end) = inner.find(['\'', '"']) {
            let name = &inner[..end];
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn rewrite_color_line(body: &str, color_map: &[(&str, &str); 9]) -> Option<String> {
    let lead_ws = body
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let rest = &body[lead_ws..];
    if !rest.starts_with("color") {
        return None;
    }
    let digit = *rest.as_bytes().get(5)?;
    if !(b'1'..=b'9').contains(&digit) {
        return None;
    }
    let key = &rest[..6];
    let after_key = &rest[6..];
    let after_key_ws = after_key.trim_start_matches([' ', '\t']);
    if !after_key_ws.starts_with('=') {
        return None;
    }
    let (_, val) = color_map.iter().find(|&&(k, _)| k == key)?;
    if val.is_empty() {
        return None;
    }

    let eq_idx = lead_ws + 6 + (after_key.len() - after_key_ws.len());
    let after_eq = &body[eq_idx + 1..];
    let ws_after_eq = after_eq
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let q_start = eq_idx + 1 + ws_after_eq;
    let first_q = *body.as_bytes().get(q_start)?;
    if first_q != b'\'' && first_q != b'"' {
        return None;
    }
    let close_rel = body[q_start + 1..].find(['\'', '"'])?;
    let q_end = q_start + 1 + close_rel;

    let mut updated = String::with_capacity(body.len() + val.len());
    updated.push_str(&body[..eq_idx]);
    updated.push_str("= '");
    updated.push_str(val);
    updated.push('\'');
    updated.push_str(&body[q_end + 1..]);
    Some(updated)
}

fn json_str_or_empty<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    match obj.get(key) {
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    }
}

pub(crate) fn sync_starship_paths(starship: &Path, palette: &Path, no_signal: bool) -> i32 {
    if !starship.is_file() || !palette.is_file() {
        return 0;
    }

    let Ok(starship_text) = fs::read_to_string(starship) else {
        return 1;
    };
    let Some(name) = parse_palette_name(&starship_text) else {
        return 0;
    };
    let table_hdr = format!("[palettes.{name}]");
    if !starship_text
        .lines()
        .any(|l| l.trim_matches([' ', '\t']) == table_hdr)
    {
        return 0;
    }

    let Ok(pal_raw) = fs::read_to_string(palette) else {
        return 1;
    };
    let Ok(pal_val) = serde_json::from_str::<Value>(&pal_raw) else {
        return 1;
    };
    let Some(pal_obj) = pal_val.as_object() else {
        return 0;
    };

    let primary = json_str_or_empty(pal_obj, "primary");
    if primary.is_empty() {
        return 0;
    }
    let on_primary = json_str_or_empty(pal_obj, "on_primary");
    let primary_fixed_dim = {
        let v = json_str_or_empty(pal_obj, "primary_fixed_dim");
        if v.is_empty() { primary } else { v }
    };
    let color_map: [(&str, &str); 9] = [
        ("color1", primary_fixed_dim),
        ("color2", on_primary),
        ("color3", json_str_or_empty(pal_obj, "on_surface_variant")),
        ("color4", json_str_or_empty(pal_obj, "surface_container")),
        ("color5", on_primary),
        ("color6", json_str_or_empty(pal_obj, "surface_dim")),
        ("color7", json_str_or_empty(pal_obj, "surface")),
        ("color8", primary),
        ("color9", primary),
    ];

    let mut out = String::with_capacity(starship_text.len());
    let mut inside = false;
    for raw_line in starship_text.split_inclusive('\n') {
        let (body, eol) = if let Some(b) = raw_line.strip_suffix("\r\n") {
            (b, "\r\n")
        } else if let Some(b) = raw_line.strip_suffix('\n') {
            (b, "\n")
        } else {
            (raw_line, "")
        };
        let trimmed = body.trim_matches([' ', '\t']);
        if trimmed.starts_with('[') {
            inside = trimmed == table_hdr;
            out.push_str(body);
            out.push_str(eol);
            continue;
        }
        if inside && let Some(updated) = rewrite_color_line(body, &color_map) {
            out.push_str(&updated);
            out.push_str(eol);
            continue;
        }
        out.push_str(body);
        out.push_str(eol);
    }

    if out == starship_text {
        return 0;
    }

    // Write in-place so symlinked dotfiles stay symlinks.
    let mut file = match OpenOptions::new().write(true).truncate(true).open(starship) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("sync-starship: {e}");
            return 1;
        }
    };
    if let Err(e) = file.write_all(out.as_bytes()).and_then(|()| file.flush()) {
        eprintln!("sync-starship: {e}");
        return 1;
    }

    if !no_signal {
        for sh in ["fish", "bash", "zsh"] {
            let _ = Command::new("pkill")
                .args(["-WINCH", "-x", sh])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    0
}

/// Entrypoint for `lucid-rs sync-starship [palette.json] [--no-signal]`.
pub fn run_sync_starship(args: &[String]) -> i32 {
    let mut no_signal = false;
    let mut palette_arg: Option<&str> = None;
    for arg in args {
        if arg == "--no-signal" {
            no_signal = true;
        } else if arg.starts_with('-') || palette_arg.is_some() {
            eprintln!("usage: lucid-rs sync-starship [palette.json] [--no-signal]");
            return 2;
        } else {
            palette_arg = Some(arg.as_str());
        }
    }

    let palette = palette_arg
        .filter(|s| !s.is_empty())
        .map(expand_tilde_path)
        .unwrap_or_else(|| home_dir().join(".cache/quickshell/matugen.json"));
    let starship = std::env::var_os("STARSHIP_CONFIG")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config/starship.toml"));

    sync_starship_paths(&starship, &palette, no_signal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn updates_palette_preserving_quotes_symlinks_and_skipping_empty() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("starship.real.toml");
        let starship = tmp.path().join("starship.toml");
        let palette = tmp.path().join("matugen.json");

        let initial = "\
add_newline = false
palette = \"my_theme\"
format = \"\"\"
$directory$character\"\"\"

[character]
success_symbol = \"[>](bold fg:color9)\"

[palettes.other]
color1 = '#000000'

[palettes.my_theme]
color1 = \"#111111\"
color2 = '#222222'
color3 = \"#333333\"
color4 = '#444444'
color8 = '#888888'
";
        fs::write(&target, initial).unwrap();
        symlink(&target, &starship).unwrap();

        // `on_surface_variant` (color3) is intentionally omitted -> must stay untouched (`"#333333"`).
        // `primary_fixed_dim` is empty -> falls back to `primary`.
        fs::write(
            &palette,
            r##"{
                "primary": "#abcdef",
                "primary_fixed_dim": "",
                "on_primary": "#010203",
                "surface_container": "#202124",
                "surface_dim": "#101112",
                "surface": "#121314"
            }"##,
        )
        .unwrap();

        assert_eq!(sync_starship_paths(&starship, &palette, true), 0);
        // Symlink must be preserved!
        assert!(
            fs::symlink_metadata(&starship)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let updated = fs::read_to_string(&target).unwrap();
        assert!(updated.contains("palette = \"my_theme\""));
        assert!(updated.contains("format = \"\"\"\n$directory$character\"\"\""));
        assert!(updated.contains("[palettes.other]\ncolor1 = '#000000'"));
        assert!(updated.contains("color1 = '#abcdef'"));
        assert!(updated.contains("color2 = '#010203'"));
        assert!(updated.contains("color3 = \"#333333\""));
        assert!(updated.contains("color4 = '#202124'"));
        assert!(updated.contains("color8 = '#abcdef'"));

        // Second run must be a no-op (mtime unchanged).
        let before_mtime = fs::metadata(&target).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(sync_starship_paths(&starship, &palette, true), 0);
        let after_mtime = fs::metadata(&target).unwrap().modified().unwrap();
        assert_eq!(before_mtime, after_mtime);
    }

    #[test]
    fn missing_files_or_missing_palette_table_exit_zero_and_bad_args_exit_two() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("nope.toml");
        let pal = tmp.path().join("pal.json");
        fs::write(&pal, r##"{"primary":"#112233"}"##).unwrap();
        assert_eq!(sync_starship_paths(&missing, &pal, true), 0);

        let starship = tmp.path().join("starship.toml");
        fs::write(&starship, "palette = 'missing_tbl'\n[character]\n").unwrap();
        assert_eq!(sync_starship_paths(&starship, &pal, true), 0);

        assert_eq!(
            run_sync_starship(&["--unknown".to_owned(), "--no-signal".to_owned()]),
            2
        );
    }
}
