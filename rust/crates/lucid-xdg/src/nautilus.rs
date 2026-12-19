//! Native Nautilus MIME, FileManager1, and XDG desktop portal enforcer matching `nautilus_integration.py` 1:1.

use lucid_core::{atomic_write_text, home_dir, which_exe};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const NAUTILUS_DESKTOP: &str = "org.gnome.Nautilus.desktop";
const OBSOLETE_DIR_ASSOCIATIONS: [&str; 2] =
    ["lucid.lumen.desktop", "com.system76.CosmicFiles.desktop"];

fn update_ini_section_key(text: &str, section: &str, key: &str, value: Option<&str>) -> String {
    let header = format!("[{section}]");
    let mut in_section = false;
    let mut section_found = false;
    let mut key_written = false;
    let mut out: Vec<String> = Vec::new();

    let emit_key = |out: &mut Vec<String>, key_written: &mut bool| {
        if let Some(v) = value
            && !*key_written
        {
            if let Some(last) = out.last_mut()
                && !last.ends_with('\n')
            {
                last.push('\n');
            }
            out.push(format!("{key}={v}\n"));
        }
        *key_written = true;
    };

    for line in text.split_inclusive('\n') {
        let stripped = line.trim();
        if stripped.starts_with('[') && stripped.ends_with(']') {
            if in_section {
                emit_key(&mut out, &mut key_written);
                in_section = false;
            }
            if stripped == header {
                section_found = true;
                in_section = true;
            }
            out.push(line.to_owned());
            continue;
        }
        if in_section
            && !stripped.starts_with(['#', ';'])
            && let Some((k, _)) = line.split_once('=')
            && k.trim() == key
        {
            emit_key(&mut out, &mut key_written);
            continue;
        }
        out.push(line.to_owned());
    }

    if in_section {
        emit_key(&mut out, &mut key_written);
    } else if !section_found && let Some(v) = value {
        if let Some(last) = out.last_mut() {
            if !last.ends_with('\n') {
                last.push('\n');
            }
            if !last.trim().is_empty() {
                out.push("\n".to_owned());
            }
        }
        out.push(format!("{header}\n"));
        out.push(format!("{key}={v}\n"));
    }

    out.concat()
}

fn strip_obsolete_added_mime(text: &str) -> String {
    let mut in_added = false;
    let mut out: Vec<String> = Vec::new();
    for line in text.split_inclusive('\n') {
        let stripped = line.trim();
        if stripped.starts_with('[') && stripped.ends_with(']') {
            in_added = stripped == "[Added Associations]";
            out.push(line.to_owned());
            continue;
        }
        if in_added
            && !stripped.starts_with(['#', ';'])
            && let Some(val) = stripped.strip_prefix("inode/directory=")
        {
            let entries: Vec<&str> = val
                .split(';')
                .filter(|e| !e.is_empty() && !OBSOLETE_DIR_ASSOCIATIONS.contains(e))
                .collect();
            if !entries.is_empty() {
                out.push(format!("inode/directory={};\n", entries.join(";")));
            }
            continue;
        }
        out.push(line.to_owned());
    }
    out.concat()
}

fn reload_dbus() -> Result<(), String> {
    if which_exe("busctl") {
        let status = Command::new("busctl")
            .args([
                "--user",
                "call",
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ReloadConfig",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("busctl: {e}"))?;
        if !status.success() {
            return Err(format!("busctl exited with {status}"));
        }
    }
    Ok(())
}

fn ensure_mimeapps(home: &Path, check_only: bool, dry_run: bool) -> Result<bool, String> {
    let mimeapps = home.join(".config/mimeapps.list");
    let original = fs::read_to_string(&mimeapps).unwrap_or_default();
    let updated = update_ini_section_key(
        &original,
        "Default Applications",
        "inode/directory",
        Some(NAUTILUS_DESKTOP),
    );
    let updated = strip_obsolete_added_mime(&updated);
    if updated == original {
        return Ok(false);
    }
    if !check_only && !dry_run {
        atomic_write_text(&mimeapps, &updated, None)
            .map_err(|e| format!("{}: {e}", mimeapps.display()))?;
    }
    Ok(true)
}

fn ensure_lumen_desktop_clean(
    home: &Path,
    check_only: bool,
    dry_run: bool,
) -> Result<bool, String> {
    let apps_dir = home.join(".local/share/applications");
    let lumen_desktop = apps_dir.join("lucid.lumen.desktop");
    let mut changed = false;

    if lumen_desktop.is_file()
        && let Ok(original) = fs::read_to_string(&lumen_desktop)
    {
        let mut out_lines = Vec::new();
        for line in original.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if !trimmed.starts_with(['#', ';'])
                && let Some(raw) = trimmed.strip_prefix("MimeType=")
            {
                let mimes: Vec<&str> = raw
                    .trim()
                    .split(';')
                    .filter(|m| !m.is_empty() && *m != "inode/directory")
                    .collect();
                if !mimes.is_empty() {
                    out_lines.push(format!("MimeType={};\n", mimes.join(";")));
                }
                continue;
            }
            out_lines.push(line.to_owned());
        }
        let updated = update_ini_section_key(
            &out_lines.concat(),
            "Desktop Entry",
            "NoDisplay",
            Some("true"),
        );
        if updated != original {
            changed = true;
            if !check_only && !dry_run {
                atomic_write_text(&lumen_desktop, &updated, None)
                    .map_err(|e| format!("{}: {e}", lumen_desktop.display()))?;
            }
        }
    }

    let mimeinfo_cache = apps_dir.join("mimeinfo.cache");
    let mut cache_dirty = false;
    if mimeinfo_cache.is_file()
        && let Ok(bytes) = fs::read(&mimeinfo_cache)
    {
        let txt = String::from_utf8_lossy(&bytes);
        for line in txt.lines() {
            let trimmed = line.trim_start();
            if !trimmed.starts_with(['#', ';'])
                && trimmed.starts_with("inode/directory=")
                && trimmed.contains("lucid.lumen.desktop")
            {
                cache_dirty = true;
                break;
            }
        }
    }

    if (changed || cache_dirty) && !check_only && !dry_run && which_exe("update-desktop-database") {
        let status = Command::new("update-desktop-database")
            .arg("-q")
            .arg(&apps_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("update-desktop-database: {e}"))?;
        if !status.success() {
            return Err(format!("update-desktop-database exited with {status}"));
        }
    }

    Ok(changed || cache_dirty)
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn ensure_filemanager1_native(
    home: &Path,
    check_only: bool,
    dry_run: bool,
) -> Result<bool, String> {
    let svc = home.join(".local/share/dbus-1/services/org.freedesktop.FileManager1.service");
    if !svc.exists() {
        return Ok(false);
    }
    if !check_only && !dry_run {
        remove_if_present(&svc)?;
        reload_dbus()?;
    }
    Ok(true)
}

fn inspect_preferred_portal(text: &str) -> (bool, bool, bool) {
    let mut in_preferred = false;
    let mut has_default = false;
    let mut has_chooser = false;
    let mut needs_chooser_fix = false;

    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with(['#', ';']) {
            continue;
        }
        if s.starts_with('[') && s.ends_with(']') {
            in_preferred = s == "[preferred]";
            continue;
        }
        if !in_preferred {
            continue;
        }
        let Some((k_raw, v_raw)) = s.split_once('=') else {
            continue;
        };
        match k_raw.trim() {
            "default" => has_default = true,
            "org.freedesktop.impl.portal.FileChooser" => {
                has_chooser = true;
                if v_raw.split(';').map(str::trim).any(|x| x == "lucid") {
                    needs_chooser_fix = true;
                }
            }
            _ => {}
        }
    }
    (has_default, has_chooser, needs_chooser_fix)
}

fn ensure_portal_clean(home: &Path, check_only: bool, dry_run: bool) -> Result<bool, String> {
    let mut changed = false;
    let lucid_portal_svc =
        home.join(".local/share/dbus-1/services/org.freedesktop.impl.portal.desktop.lucid.service");
    let lucid_portal_file = home.join(".local/share/xdg-desktop-portal/portals/lucid.portal");

    for p in [&lucid_portal_svc, &lucid_portal_file] {
        if p.exists() {
            changed = true;
            if !check_only && !dry_run {
                remove_if_present(p)?;
            }
        }
    }

    let portal_conf = home.join(".config/xdg-desktop-portal/hyprland-portals.conf");
    let original = fs::read_to_string(&portal_conf).unwrap_or_default();
    let mut updated = original.clone();

    let (has_default, has_chooser, needs_chooser_fix) = inspect_preferred_portal(&updated);
    if !has_default {
        updated = update_ini_section_key(&updated, "preferred", "default", Some("hyprland;gtk"));
    }

    if !has_chooser || needs_chooser_fix {
        updated = update_ini_section_key(
            &updated,
            "preferred",
            "org.freedesktop.impl.portal.FileChooser",
            Some("gtk"),
        );
    }

    if updated != original {
        changed = true;
        if !check_only && !dry_run {
            atomic_write_text(&portal_conf, &updated, None)
                .map_err(|e| format!("{}: {e}", portal_conf.display()))?;
        }
    }

    if changed && !check_only && !dry_run {
        // SAFETY: `getuid()` takes no pointers and always succeeds.
        let uid = unsafe { libc::getuid() };
        if which_exe("pkill") {
            Command::new("pkill")
                .args(["-u", &uid.to_string(), "-f", r"lucidlumen/holdname\.py"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| format!("pkill: {e}"))?;
        }
        reload_dbus()?;
        if which_exe("systemctl") {
            Command::new("systemctl")
                .args(["--user", "try-restart", "xdg-desktop-portal.service"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| format!("systemctl: {e}"))?;
        }
    }

    Ok(changed)
}

/// Run the idempotent Nautilus defaults check/update against `$HOME`, propagating I/O/spawn errors.
pub fn try_ensure_nautilus(
    home: &Path,
    check_only: bool,
    dry_run: bool,
) -> Result<Vec<&'static str>, String> {
    let mut changed = Vec::new();
    if ensure_mimeapps(home, check_only, dry_run)? {
        changed.push("mimeapps.list");
    }
    if ensure_lumen_desktop_clean(home, check_only, dry_run)? {
        changed.push("lucid.lumen.desktop");
    }
    if ensure_filemanager1_native(home, check_only, dry_run)? {
        changed.push("org.freedesktop.FileManager1.service");
    }
    if ensure_portal_clean(home, check_only, dry_run)? {
        changed.push("xdg-desktop-portal");
    }
    Ok(changed)
}

/// Run the idempotent Nautilus defaults check/update against `$HOME`.
pub fn ensure_nautilus(home: &Path, check_only: bool, dry_run: bool) -> Vec<&'static str> {
    match try_ensure_nautilus(home, check_only, dry_run) {
        Ok(changed) => changed,
        Err(err) => {
            eprintln!("nautilus_integration: {err}");
            Vec::new()
        }
    }
}

/// Entrypoint for `lucid-rs nautilus-defaults [--check] [--dry-run] [--quiet]`.
pub fn run_nautilus_defaults(argv: &[String]) -> i32 {
    let mut check = false;
    let mut dry_run = false;
    let mut quiet = false;
    for a in argv {
        match a.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: nautilus_integration.py [-h] [--check] [--dry-run] [--quiet]\n\nEnsure Nautilus handles folder opening and portals.\n\noptions:\n  -h, --help  show this help message and exit\n  --check     Exit 1 if any change is needed\n  --dry-run   Report needed changes without writing\n  --quiet     Suppress output when no changes are made"
                );
                return 0;
            }
            "--check" => check = true,
            "--dry-run" => dry_run = true,
            "--quiet" => quiet = true,
            other => {
                eprintln!("nautilus_integration.py: error: unrecognized arguments: {other}");
                return 2;
            }
        }
    }

    let home = home_dir();
    let changed = match try_ensure_nautilus(&home, check, dry_run) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("nautilus_integration: error: {err}");
            return 1;
        }
    };
    if !changed.is_empty() {
        let action = if check || dry_run {
            "NEEDS-UPDATE"
        } else {
            "UPDATED"
        };
        println!("{action}: {}", changed.join(", "));
    } else if !quiet {
        println!("Nautilus integration already configured.");
    }

    if check && !changed.is_empty() { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_update_and_obsolete_strip_preserve_layout() {
        let src = "[Default Applications]\ntext/plain=code.desktop\n\n[Added Associations]\ninode/directory=lucid.lumen.desktop;org.gnome.Nautilus.desktop;\n";
        let out = update_ini_section_key(
            src,
            "Default Applications",
            "inode/directory",
            Some(NAUTILUS_DESKTOP),
        );
        let out = strip_obsolete_added_mime(&out);
        assert!(out.contains("inode/directory=org.gnome.Nautilus.desktop\n"));
        assert!(!out.contains("lucid.lumen.desktop"));
    }

    #[test]
    fn appends_newline_before_adding_key_and_ignores_comments() {
        let no_nl =
            "[Default Applications]\n# inode/directory=old.desktop\ntext/plain=code.desktop";
        let out = update_ini_section_key(
            no_nl,
            "Default Applications",
            "inode/directory",
            Some(NAUTILUS_DESKTOP),
        );
        assert_eq!(
            out,
            "[Default Applications]\n# inode/directory=old.desktop\ntext/plain=code.desktop\ninode/directory=org.gnome.Nautilus.desktop\n"
        );

        let commented_portal =
            "[preferred]\n# default=kde\n; org.freedesktop.impl.portal.FileChooser=lucid\n";
        let (has_def, has_ch, needs_fix) = inspect_preferred_portal(commented_portal);
        assert!(!has_def);
        assert!(!has_ch);
        assert!(!needs_fix);
    }

    #[test]
    fn propagates_write_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let file_as_cfg = tmp.path().join(".config");
        fs::write(&file_as_cfg, b"not a dir").unwrap();
        assert!(ensure_mimeapps(tmp.path(), false, false).is_err());
    }
}
