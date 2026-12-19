//! CLI entrypoints for `app-palette`, `gen-light-palette`, and `gen-pywal-palette`.

use crate::{TINT_AUTO, app_surfaces, build_palette, invert_light, scheme_transform, tone_hex};
use lucid_core::{atomic_write_text_opts, home_dir};
use serde_json::{Map, Value, json};
use std::fs;
use std::io;
use std::path::Path;

/// Read `Settings -> General -> Accent tint` identically to `lucid_palette.light_tint()`.
#[must_use]
pub fn light_tint() -> f64 {
    let prefs = home_dir().join(".config/quickshell/lucidprefs/prefs.json");
    let Ok(bytes) = fs::read(prefs) else {
        return TINT_AUTO;
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return TINT_AUTO;
    };
    if let Some(Value::Number(num)) = map.get("surfaceTint")
        && let Some(k) = num.as_f64()
        && k >= 0.0
    {
        return k;
    }
    TINT_AUTO
}

fn read_json_file(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_json_pretty_atomic(path: &Path, val: &Value) -> io::Result<()> {
    let body = serde_json::to_string_pretty(val).map_err(io::Error::other)?;
    atomic_write_text_opts(path, &body, None, false)
}

pub(crate) fn apply_scheme_app_surfaces(scheme_json: &str) -> Result<String, String> {
    let data: Value = serde_json::from_str(scheme_json).map_err(|e| e.to_string())?;
    let transformed = scheme_transform(data, light_tint())?;
    serde_json::to_string_pretty(&transformed).map_err(|e| e.to_string())
}

pub(crate) fn merge_scheme_values(
    mut scheme: Value,
    palette: &Value,
    mode: &str,
    image: &str,
) -> Result<Value, String> {
    let scheme_obj = scheme
        .as_object_mut()
        .ok_or_else(|| "scheme JSON must be an object".to_owned())?;
    let pal_obj = palette
        .as_object()
        .ok_or_else(|| "palette JSON must be an object".to_owned())?;

    let colors = match scheme_obj.entry("colors".to_owned()) {
        serde_json::map::Entry::Occupied(e) if e.get().is_object() => e.into_mut(),
        serde_json::map::Entry::Occupied(mut e) => {
            *e.get_mut() = Value::Object(Map::new());
            e.into_mut()
        }
        serde_json::map::Entry::Vacant(e) => e.insert(Value::Object(Map::new())),
    }
    .as_object_mut()
    .ok_or_else(|| "internal colors object error".to_owned())?;

    for (k, v) in pal_obj {
        if let Some(hex) = v.as_str()
            && hex.starts_with('#')
        {
            colors.insert(
                k.clone(),
                json!({
                    "dark": { "color": hex },
                    "light": { "color": hex },
                    "default": { "color": hex },
                }),
            );
        }
    }

    scheme_obj.insert("mode".to_owned(), Value::String(mode.to_owned()));
    scheme_obj.insert("is_dark_mode".to_owned(), Value::Bool(mode == "dark"));
    scheme_obj.insert("image".to_owned(), Value::String(image.to_owned()));
    Ok(scheme)
}

/// Entrypoint for `lucid-rs merge-scheme <scheme.json> <palette.json> <mode> [image]`.
pub fn run_merge_scheme(args: &[String]) -> i32 {
    if !(3..=4).contains(&args.len()) {
        eprintln!("usage: lucid-rs merge-scheme <scheme.json> <palette.json> <mode> [image]");
        return 2;
    }
    let scheme = match read_json_file(Path::new(&args[0])) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let palette = match read_json_file(Path::new(&args[1])) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let mode = &args[2];
    let image = args.get(3).map_or("", String::as_str);
    match merge_scheme_values(scheme, &palette, mode, image)
        .and_then(|v| serde_json::to_string(&v).map_err(|e| e.to_string()))
    {
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Entrypoint for `lucid-rs app-palette [--scheme <colours.json> | <palette.json>]`.
pub fn run_app_palette(args: &[String]) -> i32 {
    let out = match args {
        [flag, path] if flag == "--scheme" => {
            let data = match read_json_file(Path::new(path)) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 1;
                }
            };
            match scheme_transform(data, light_tint()) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 1;
                }
            }
        }
        [path] => {
            let pal = match read_json_file(Path::new(path)) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 1;
                }
            };
            match app_surfaces(&pal, light_tint()) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: {e}");
                    return 1;
                }
            }
        }
        _ => {
            eprintln!("usage: app-palette.py <palette.json> | --scheme <colours.json>");
            return 2;
        }
    };

    match serde_json::to_string_pretty(&out) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Entrypoint for `lucid-rs gen-light-palette <theme-dir|theme-id>`.
pub fn run_gen_light_palette(args: &[String]) -> i32 {
    let [arg] = args else {
        eprintln!("usage: gen-light-palette.py <theme-dir|theme-id>");
        return 2;
    };
    let candidate = Path::new(arg);
    let dir = if candidate.is_dir() {
        candidate.to_path_buf()
    } else {
        home_dir().join(".config/lucid/themes").join(arg)
    };
    let src = dir.join("quickshell.json");
    if !src.is_file() {
        eprintln!("error: no palette at {}", src.display());
        return 1;
    }

    let raw = match read_json_file(&src) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let pal = match invert_light(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let out_path = dir.join("quickshell-light.json");
    if let Err(e) = write_json_pretty_atomic(&out_path, &pal) {
        eprintln!("error: {e}");
        return 1;
    }

    let surf = pal["surface"].as_str().unwrap_or("");
    let prim = pal["primary"].as_str().unwrap_or("");
    let t = tone_hex(surf).unwrap_or(0.0);
    println!(
        "light: surface {surf} (tone {t:.1})  primary {prim}  -> {}",
        out_path.display()
    );
    0
}

/// Entrypoint for `lucid-rs gen-pywal-palette [dark|light]`.
pub fn run_gen_pywal_palette(args: &[String]) -> i32 {
    let home = home_dir();
    let wal_path = home.join(".cache/wal/colors.json");
    let src = match read_json_file(&wal_path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let Some(bg) = src["special"]["background"].as_str() else {
        eprintln!(
            "error: missing special.background in {}",
            wal_path.display()
        );
        return 1;
    };
    let Some(fg) = src["special"]["foreground"].as_str() else {
        eprintln!(
            "error: missing special.foreground in {}",
            wal_path.display()
        );
        return 1;
    };
    let Some(colors_obj) = src["colors"].as_object() else {
        eprintln!("error: missing colors in {}", wal_path.display());
        return 1;
    };
    let mut accents = Vec::with_capacity(12);
    for idx in (1..7).chain(9..15) {
        let key = format!("color{idx}");
        let Some(val) = colors_obj.get(&key).and_then(Value::as_str) else {
            eprintln!("error: missing {key} in {}", wal_path.display());
            return 1;
        };
        accents.push(val.to_owned());
    }

    let mode = args.first().map(String::as_str).unwrap_or("dark");
    if mode != "dark" && mode != "light" {
        eprintln!("error: mode must be dark or light (got: {mode})");
        return 1;
    }

    let pal = match build_palette(bg, fg, &accents, None, false, mode) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let name = if mode == "dark" {
        "quickshell.json"
    } else {
        "quickshell-light.json"
    };
    let out_path = home.join(".config/lucid/themes/pywal").join(name);
    if let Err(e) = write_json_pretty_atomic(&out_path, &pal) {
        eprintln!("error: {e}");
        return 1;
    }

    let role_count = pal.as_object().map_or(0, serde_json::Map::len);
    let pal_surface = pal["surface"].as_str().unwrap_or("");
    let pal_primary = pal["primary"].as_str().unwrap_or("");
    let bg_tone = tone_hex(bg).unwrap_or(0.0);
    println!(
        "pywal -> M3 ({mode}): {role_count} roles  surface {pal_surface} (tone {bg_tone:.1})  primary {pal_primary}"
    );
    0
}

fn jq_str_field(map: &serde_json::Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | Some(Value::Bool(false)) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

fn sh_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Format all 24 shell variables read by `apply-theme.sh` in one JSON pass (`lucid-rs palette-env`).
pub fn format_palette_env(pal: &Value) -> Result<String, String> {
    let map = pal
        .as_object()
        .ok_or_else(|| "palette must be a JSON object".to_owned())?;

    const BASE_VARS: [(&str, &str); 20] = [
        ("PRIMARY", "primary"),
        ("ON_PRIMARY", "on_primary"),
        ("PRIMARY_CONTAINER", "primary_container"),
        ("SECONDARY", "secondary"),
        ("SECONDARY_CONTAINER", "secondary_container"),
        ("TERTIARY", "tertiary"),
        ("ERROR", "error"),
        ("ERROR_CONTAINER", "error_container"),
        ("SURFACE", "surface"),
        ("ON_SURFACE", "on_surface"),
        ("SURFACE_VARIANT", "surface_variant"),
        ("ON_SURFACE_VARIANT", "on_surface_variant"),
        ("SURFACE_DIM", "surface_dim"),
        ("SURFACE_CONTAINER_LOW", "surface_container_low"),
        ("SURFACE_CONTAINER", "surface_container"),
        ("SURFACE_CONTAINER_HIGH", "surface_container_high"),
        ("SURFACE_CONTAINER_HIGHEST", "surface_container_highest"),
        ("OUTLINE", "outline"),
        ("OUTLINE_VARIANT", "outline_variant"),
        ("SHADOW", "shadow"),
    ];
    const FALLBACK_VARS: [(&str, &str, &str); 4] = [
        ("INVERSE_PRIMARY", "inverse_primary", "secondary"),
        (
            "TERTIARY_CONTAINER",
            "tertiary_container",
            "secondary_container",
        ),
        ("SURFACE_BRIGHT", "surface_bright", "surface_container_high"),
        ("PRIMARY_FIXED_DIM", "primary_fixed_dim", "primary"),
    ];

    let mut out = String::with_capacity(512);
    for (var, key) in BASE_VARS {
        let val = jq_str_field(map, key);
        out.push_str(var);
        out.push('=');
        out.push_str(&sh_single_quote(&val));
        out.push('\n');
    }
    for (var, key, fb_key) in FALLBACK_VARS {
        let mut val = jq_str_field(map, key);
        if val.is_empty() {
            val = jq_str_field(map, fb_key);
        }
        out.push_str(var);
        out.push('=');
        out.push_str(&sh_single_quote(&val));
        out.push('\n');
    }
    Ok(out)
}

/// Entrypoint for `lucid-rs palette-env <palette.json>`.
pub fn run_palette_env(args: &[String]) -> i32 {
    let [path] = args else {
        eprintln!("usage: lucid-rs palette-env <palette.json>");
        return 2;
    };
    let pal = match read_json_file(Path::new(path)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    match format_palette_env(&pal) {
        Ok(script) => {
            print!("{script}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
