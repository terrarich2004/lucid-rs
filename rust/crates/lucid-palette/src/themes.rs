//! Shared theme storage, Lucid palette file parsing, and base16/base24 line parsing.

#![forbid(unsafe_code)]

use crate::color::is_hex6;
use crate::{dark_side, describe};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Core 6 palette roles required by every shell surface.
pub const CORE_ROLES: [&str; 6] = [
    "surface",
    "on_surface",
    "primary",
    "secondary",
    "tertiary",
    "error",
];

#[derive(Debug, Clone)]
pub struct LucidPaletteFile {
    pub name: String,
    pub mode: String,
    pub palette: Map<String, Value>,
}

/// Convert `s` to a lowercase hyphenated slug matching `lucid_palette.save_theme` and `add-theme.py`.
#[must_use]
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = true;
    for ch in s.chars() {
        let lc = ch.to_ascii_lowercase();
        if lc.is_ascii_alphanumeric() {
            out.push(lc);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "theme".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Title-case matching Python's `str.title()`.
#[must_use]
pub fn py_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_cased = false;
    for ch in s.chars() {
        if ch.is_alphabetic() {
            if prev_cased {
                out.extend(ch.to_lowercase());
            } else {
                out.extend(ch.to_uppercase());
            }
            prev_cased = true;
        } else {
            out.push(ch);
            prev_cased = false;
        }
    }
    out
}

/// Default directory holding user/imported Lucid themes (`~/.config/lucid/themes`).
#[must_use]
pub fn theme_dir() -> PathBuf {
    lucid_core::home_dir().join(".config/lucid/themes")
}

/// Persist a complete palette as `<theme_dir>/<id>/` and return `meta.json` fields.
pub fn save_theme(
    theme_root: &Path,
    name: &str,
    pal: &Map<String, Value>,
    mode: &str,
    source: &str,
    detected: &str,
) -> Result<Map<String, Value>, String> {
    fs::create_dir_all(theme_root).map_err(|e| format!("failed to create theme root: {e}"))?;
    let base = slug(name);
    let mut tid = base.clone();
    let mut n = 2usize;
    let dir = loop {
        let cand = theme_root.join(&tid);
        match fs::create_dir(&cand) {
            Ok(()) => break cand,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                tid = format!("{base}-{n}");
                n += 1;
            }
            Err(e) => return Err(format!("failed to create theme dir: {e}")),
        }
    };

    let res = (|| -> Result<Map<String, Value>, String> {
        let pal_val = Value::Object(pal.clone());
        let face = if mode == "light" {
            dark_side(&pal_val)?
        } else {
            pal_val.clone()
        };
        let qs_text = serde_json::to_string_pretty(&face).map_err(|e| e.to_string())?;
        fs::write(dir.join("quickshell.json"), qs_text)
            .map_err(|e| format!("failed writing quickshell.json: {e}"))?;

        if mode == "light" {
            let light_text = serde_json::to_string_pretty(&pal_val).map_err(|e| e.to_string())?;
            fs::write(dir.join("quickshell-light.json"), light_text)
                .map_err(|e| format!("failed writing quickshell-light.json: {e}"))?;
        }

        let swatch_bg = pal
            .get("surface")
            .and_then(|v| v.as_str())
            .unwrap_or("#000000");
        let swatch_acc = pal
            .get("primary")
            .and_then(|v| v.as_str())
            .unwrap_or("#ffffff");
        let desc = describe(&pal_val)?;

        let mut meta = Map::new();
        meta.insert("id".to_owned(), json!(tid));
        meta.insert("name".to_owned(), json!(name));
        meta.insert("desc".to_owned(), json!(desc));
        meta.insert("swatchBg".to_owned(), json!(swatch_bg));
        meta.insert("swatchAccent".to_owned(), json!(swatch_acc));
        meta.insert("source".to_owned(), json!(source));
        meta.insert("detected".to_owned(), json!(detected));
        meta.insert("user".to_owned(), json!(true));

        let meta_text = serde_json::to_string_pretty(&Value::Object(meta.clone()))
            .map_err(|e| e.to_string())?;
        fs::write(dir.join("meta.json"), meta_text)
            .map_err(|e| format!("failed writing meta.json: {e}"))?;
        Ok(meta)
    })();
    if res.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    res
}

/// Read an exported Lucid palette JSON (`lucid_palette.read_lucid_palette`).
#[must_use]
pub fn read_lucid_palette(path: &Path) -> Option<LucidPaletteFile> {
    let raw = fs::read_to_string(path).ok()?;
    let data: Value = serde_json::from_str(&raw).ok()?;
    let obj = data.as_object()?;
    if obj.get("lucid")?.as_str()? != "palette" {
        return None;
    }
    let raw_pal = obj.get("palette")?.as_object()?;
    let mut pal = Map::new();
    for (k, v) in raw_pal {
        if let Some(s) = v.as_str()
            && is_hex6(s)
        {
            pal.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
        }
    }
    if CORE_ROLES.iter().any(|r| !pal.contains_key(*r)) {
        return None;
    }
    let mode = if obj.get("mode").and_then(|v| v.as_str()) == Some("light") {
        "light"
    } else {
        "dark"
    }
    .to_owned();
    let name = obj
        .get("name")
        .and_then(|v| match v {
            Value::Null => Some(""),
            Value::String(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
        .trim()
        .to_owned();
    Some(LucidPaletteFile {
        name,
        mode,
        palette: pal,
    })
}

/// Parse `key: value` metadata fields matching `scheme-gallery.py` `FIELD`.
#[must_use]
pub fn parse_yaml_scalar_fields(text: &str) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        for key in ["system", "name", "author", "variant", "slug"] {
            if let Some(after_k) = trimmed.strip_prefix(key) {
                let after_ws = after_k.trim_start();
                let Some(rhs) = after_ws.strip_prefix(':') else {
                    continue;
                };
                let mut v = rhs.trim();
                if let Some(rest) = v.strip_prefix('"') {
                    v = rest.strip_suffix('"').unwrap_or(rest);
                } else if let Some(rest) = v.strip_prefix('\'') {
                    v = rest.strip_suffix('\'').unwrap_or(rest);
                }
                fields.insert(key.to_owned(), v.to_owned());
                break;
            }
        }
    }
    fields
}

/// Parse `baseXX` hex values matching `scheme-gallery.py` (`allow_eq=false`) or `add-theme.py` (`allow_eq=true`).
#[must_use]
pub fn parse_base_colors(text: &str, allow_eq: bool, quoted_key: bool) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for line in text.lines() {
        let mut s = line.trim_start();
        let mut quote_char = None;
        if quoted_key {
            if let Some(after) = s.strip_prefix('"') {
                quote_char = Some('"');
                s = after;
            } else if let Some(after) = s.strip_prefix('\'') {
                quote_char = Some('\'');
                s = after;
            }
        }
        let Some(prefix4) = s.get(..4) else {
            continue;
        };
        if !prefix4.eq_ignore_ascii_case("base") {
            continue;
        }
        let Some(key6) = s.get(..6) else {
            continue;
        };
        if !key6.as_bytes()[4..6].iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let key = key6.to_ascii_lowercase();
        let mut rest = s.get(6..).unwrap_or("");
        if let Some(q) = quote_char {
            let Some(after) = rest.strip_prefix(q) else {
                continue;
            };
            rest = after;
        } else if quoted_key
            && let Some(after) = rest.strip_prefix('"').or_else(|| rest.strip_prefix('\''))
        {
            rest = after;
        }
        rest = rest.trim_start();
        let after_sep = if allow_eq {
            rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))
        } else {
            rest.strip_prefix(':')
        };
        let Some(after_sep) = after_sep else {
            continue;
        };
        rest = after_sep.trim_start();
        if let Some(after) = rest.strip_prefix('"').or_else(|| rest.strip_prefix('\'')) {
            rest = after;
        }
        if let Some(after_hash) = rest.strip_prefix('#') {
            rest = after_hash;
        }
        if let Some(hex6) = rest.get(..6)
            && hex6.bytes().all(|b| b.is_ascii_hexdigit())
        {
            found.insert(key, format!("#{}", hex6.to_ascii_lowercase()));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_base_colors_handles_multibyte_utf8_without_panic() {
        let input = "\
            🦀ab12: \"#112233\"\n\
            \"абв\": \"#445566\"\n\
            base🦀: \"#778899\"\n\
            base00🦀: \"#112233\"\n\
            \"base01\"🦀: \"#112233\"\n\
            base02: 🦀#aabbcc\n\
            base03: \"#1a1b26\" # trailing 🦀 comment\n\
            'base04' = '#c0caf5'\n\
            base05 = \"🦀112233\"\n";
        let parsed = parse_base_colors(input, true, true);
        assert_eq!(parsed.get("base03").map(String::as_str), Some("#1a1b26"));
        assert_eq!(parsed.get("base04").map(String::as_str), Some("#c0caf5"));
        assert!(!parsed.contains_key("base00"));
        assert!(!parsed.contains_key("base01"));
        assert!(!parsed.contains_key("base02"));
        assert!(!parsed.contains_key("base05"));

        // Non-quoted / colon-only mode also rejects non-ASCII safely.
        let parsed_strict = parse_base_colors(input, false, false);
        assert_eq!(
            parsed_strict.get("base03").map(String::as_str),
            Some("#1a1b26")
        );
        assert!(!parsed_strict.contains_key("base04"));
    }
}
