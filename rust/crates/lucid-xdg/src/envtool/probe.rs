use super::{
    EnvPaths, GSET_IFACE, LUCID_CURSORS, NOSHADOW, PORTAL_DEST, PORTAL_PATH, PORTAL_SETTINGS_IFACE,
    QT_BUILTIN_STYLES, dirs_with, font_family, icon_themes, ini_get, lua_env_get,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tokio::runtime::Builder;
use zbus::{Connection, OwnedVariant, Variant};

fn cursor_themes(paths: &EnvPaths) -> Vec<String> {
    let mut items: Vec<String> = dirs_with(&paths.icon_dirs, "cursors")
        .into_iter()
        .filter(|n| !n.ends_with(NOSHADOW) && n != LUCID_CURSORS)
        .collect();
    items.sort_by_key(|a| a.to_lowercase());
    items
}

fn gtk_themes(paths: &EnvPaths) -> Vec<String> {
    let mut out = HashSet::from(["Adwaita".to_string()]);
    for d in &paths.theme_dirs {
        let Ok(entries) = fs::read_dir(d) else {
            continue;
        };
        for entry in entries.flatten() {
            let base = entry.path();
            let has_css = ["gtk-3.0", "gtk-4.0"].iter().any(|g| {
                ["gtk.css", "gtk-dark.css"]
                    .iter()
                    .any(|css| base.join(g).join(css).is_file())
            });
            if has_css {
                out.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut items: Vec<String> = out.into_iter().collect();
    items.sort_by_key(|a| a.to_lowercase());
    items
}

fn qt_styles(paths: &EnvPaths) -> Vec<String> {
    let mut found: HashSet<String> = QT_BUILTIN_STYLES.iter().map(|s| (*s).to_string()).collect();
    let roots = [
        PathBuf::from("/usr/lib/qt6/plugins/styles"),
        PathBuf::from("/usr/lib/qt/plugins/styles"),
        PathBuf::from("/usr/lib/qt5/plugins/styles"),
        paths.home.join(".local/lib/qt6/plugins/styles"),
    ];
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = fname
                .strip_prefix("lib")
                .and_then(|s| s.strip_suffix(".so"))
            {
                if stem == "qt5ct-style" || stem == "qt6ct-style" {
                    continue;
                }
                found.insert(stem.to_string());
            }
        }
    }
    if paths.home.join(".config/Kvantum").is_dir() || crate::which_exe("kvantummanager") {
        found.insert("kvantum".to_string());
        found.insert("kvantum-dark".to_string());
    }
    let mut items: Vec<String> = found.into_iter().collect();
    items.sort_by_key(|a| a.to_lowercase());
    items
}

fn unwrap_variant_str(v: &Variant<'_>) -> Option<String> {
    match lucid_core::dbus::unwrap_val(v) {
        Variant::Str(s) => Some(s.as_str().to_string()),
        Variant::I32(n) => Some(n.to_string()),
        Variant::U32(n) => Some(n.to_string()),
        Variant::I64(n) => Some(n.to_string()),
        Variant::U64(n) => Some(n.to_string()),
        Variant::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        _ => None,
    }
}

fn read_gnome_interface_portal() -> Option<HashMap<String, String>> {
    let rt = Builder::new_current_thread().enable_all().build().ok()?;
    rt.block_on(async {
        let conn = Connection::session().await.ok()?;
        let reply = conn
            .call_method(
                Some(PORTAL_DEST),
                PORTAL_PATH,
                Some(PORTAL_SETTINGS_IFACE),
                "ReadAll",
                &(&[GSET_IFACE][..],),
            )
            .await
            .ok()?;
        let body: HashMap<String, HashMap<String, OwnedVariant>> =
            reply.body().deserialize().ok()?;
        let ns = body.get(GSET_IFACE)?;
        let mut out = HashMap::new();
        for (k, ov) in ns {
            if let Some(s) = unwrap_variant_str(ov)
                && !s.is_empty()
            {
                out.insert(k.clone(), s);
            }
        }
        Some(out)
    })
}

fn gsettings_cli_get(key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", GSET_IFACE, key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        s = s[1..s.len() - 1].to_string();
    }
    if s.is_empty() { None } else { Some(s) }
}

pub(super) fn font_split(desc: Option<&str>) -> (String, i64) {
    let Some(desc) = desc else {
        return (String::new(), 0);
    };
    if desc.is_empty() {
        return (String::new(), 0);
    }
    let s = desc.trim();
    let mut num_start = s.len();
    let mut seen_dot = false;
    let mut has_digit = false;
    for (idx, ch) in s.char_indices().rev() {
        if ch.is_ascii_digit() {
            has_digit = true;
            num_start = idx;
        } else if ch == '.' && !seen_dot && has_digit {
            seen_dot = true;
            num_start = idx;
        } else {
            break;
        }
    }
    if has_digit && num_start > 0 {
        let num_part = &s[num_start..];
        let prefix = &s[..num_start];
        let trimmed_prefix = prefix.trim_end();
        if !num_part.starts_with('.')
            && trimmed_prefix.len() < prefix.len()
            && let Ok(num) = num_part.parse::<f64>()
            && num.is_finite()
        {
            return (font_family(trimmed_prefix), num as i64);
        }
    }
    (font_family(desc), 0)
}

pub(super) fn qfont_parse(v: Option<&str>) -> (String, i64) {
    let Some(v) = v else {
        return (String::new(), 0);
    };
    if v.is_empty() {
        return (String::new(), 0);
    }
    let stripped = v.trim().trim_matches('"');
    let mut parts: Vec<&str> = stripped.split(',').collect();
    if parts.len() > 2 && parts[1].is_empty() {
        parts.remove(1);
    }
    if parts.len() < 2 {
        return (stripped.to_string(), 0);
    }
    let size = match parts[1].trim().parse::<f64>() {
        Ok(f) if f.is_finite() => f as i64,
        _ => 0,
    };
    (parts[0].to_string(), size)
}

pub(super) fn normalize_color_scheme(raw: Option<&str>) -> String {
    let mut scheme = raw.unwrap_or("").trim();
    if let Some(rest) = scheme.strip_prefix("prefer-") {
        scheme = rest;
    } else if scheme == "default" {
        scheme = "auto";
    }
    if scheme.is_empty() {
        "auto".to_string()
    } else {
        scheme.to_string()
    }
}

/// Entrypoint for `lucid-rs envtool-probe`.
pub fn run_envtool_probe() -> i32 {
    let paths = EnvPaths::from_home(&crate::home_dir());
    let has_gsettings = crate::which_exe("gsettings");
    let portal = read_gnome_interface_portal();
    let gset = |key: &str| -> Option<String> {
        if let Some(ref map) = portal
            && let Some(v) = map.get(key)
        {
            return Some(v.clone());
        }
        if has_gsettings {
            gsettings_cli_get(key)
        } else {
            None
        }
    };

    let gtk_font = ini_get(&paths.gtk3, "Settings", "gtk-font-name").or_else(|| gset("font-name"));
    let (fam, size) = font_split(gtk_font.as_deref());
    let doc_font = gset("document-font-name");
    let (doc_fam, doc_size) = font_split(doc_font.as_deref());
    let mono_font = gset("monospace-font-name");
    let (mono_fam, mono_size) = font_split(mono_font.as_deref());

    let csize_str = lua_env_get(&paths.hypr_env, "XCURSOR_SIZE")
        .or_else(|| gset("cursor-size"))
        .or_else(|| ini_get(&paths.gtk3, "Settings", "gtk-cursor-theme-size"))
        .unwrap_or_else(|| "24".to_string());
    let csize = csize_str
        .parse::<i64>()
        .ok()
        .filter(|&x| x > 0)
        .unwrap_or(24);

    let scheme_raw = gset("color-scheme");
    let scheme = normalize_color_scheme(scheme_raw.as_deref());

    let qt6_style = ini_get(&paths.qt6ct, "Appearance", "style");
    let qt6_icons = ini_get(&paths.qt6ct, "Appearance", "icon_theme");
    let qgen_raw = ini_get(&paths.qt6ct, "Fonts", "general");
    let qfix_raw = ini_get(&paths.qt6ct, "Fonts", "fixed");
    let (qgen_fam, qgen_size) = qfont_parse(qgen_raw.as_deref());
    let (qfix_fam, qfix_size) = qfont_parse(qfix_raw.as_deref());

    let mut cursor = lua_env_get(&paths.hypr_env, "XCURSOR_THEME")
        .or_else(|| gset("cursor-theme"))
        .or_else(|| ini_get(&paths.gtk3, "Settings", "gtk-cursor-theme-name"))
        .unwrap_or_default();
    let shadow = !cursor.ends_with(NOSHADOW);
    if !shadow {
        cursor.truncate(cursor.len() - NOSHADOW.len());
    }
    let lucid_cursor = cursor == LUCID_CURSORS;
    if lucid_cursor {
        cursor.clear();
    }

    let payload = json!({
        "cursorThemes": cursor_themes(&paths),
        "iconThemes": icon_themes(&paths),
        "gtkThemes": gtk_themes(&paths),
        "qtStyles": qt_styles(&paths),
        "current": {
            "cursorTheme": cursor,
            "cursorLucid": lucid_cursor,
            "cursorShadow": shadow,
            "cursorSize": csize,
            "iconTheme": gset("icon-theme")
                .or_else(|| ini_get(&paths.gtk3, "Settings", "gtk-icon-theme-name"))
                .or(qt6_icons)
                .unwrap_or_default(),
            "gtkTheme": gset("gtk-theme")
                .or_else(|| ini_get(&paths.gtk3, "Settings", "gtk-theme-name"))
                .unwrap_or_default(),
            "qtStyle": qt6_style.unwrap_or_else(|| "Fusion".to_string()),
            "qtPlatformTheme": lua_env_get(&paths.hypr_env, "QT_QPA_PLATFORMTHEME").unwrap_or_default(),
            "colorScheme": scheme,
            "appFont": if fam.is_empty() { qgen_fam } else { fam.clone() },
            "appFontSize": if size > 0 { size } else if qgen_size > 0 { qgen_size } else { 11 },
            "documentFont": if doc_fam.is_empty() { fam } else { doc_fam },
            "documentFontSize": if doc_size > 0 { doc_size } else if size > 0 { size } else { 11 },
            "monoFont": if mono_fam.is_empty() { qfix_fam } else { mono_fam },
            "monoFontSize": if mono_size > 0 { mono_size } else if qfix_size > 0 { qfix_size } else { 10 },
        },
        "targets": {
            "gtk2": paths.gtk2.is_file(),
            "gtk3": paths.gtk3.is_file(),
            "gtk4": paths.gtk4.is_file(),
            "gsettings": has_gsettings,
            "qt5ct": paths.qt5ct.is_file(),
            "qt6ct": paths.qt6ct.is_file(),
            "hyprland": paths.hypr_env.is_file(),
            "hyprctl": crate::which_exe("hyprctl"),
            "xcursor": true,
        }
    });
    println!("{payload}");
    0
}
