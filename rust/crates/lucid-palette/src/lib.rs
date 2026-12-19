//! Pure Material 3 tone-space color engine and CLI helpers for Lucid themes.
//!
//! Pure functions were ported and verified with `rust-anything`
//! (`palette-helpers-rs`: 2744/2744 recorded cases, 100% line coverage,
//! 371 fresh + 372 perturbed held-out cases, Gate passed).

#![forbid(unsafe_code)]

pub mod add_theme;
pub mod cli;
pub mod cosmic_theme;
pub mod palette_edit;
pub mod render;
pub mod scheme_gallery;
pub mod sync_starship;
pub mod themes;

pub use sync_starship::run_sync_starship;

use serde_json::{Map, Value};

const TINT_LIFT: f64 = 10.0;
pub const TINT_AUTO: f64 = 0.7;

pub mod color;

pub use color::{at_tone_hex, hue_gap_hex, hue_name, hue_sat_hex, parse_hex, tone_hex};
use color::{
    at_tone_rgb, colorsys_hls_to_rgb, hue_sat_rgb, hx_triple, is_hex6, py_max, py_min, py_mod_360,
    tint, tone_rgb,
};
pub const SURFACE_ROLES: [&str; 10] = [
    "background",
    "surface",
    "surface_dim",
    "surface_bright",
    "surface_variant",
    "surface_container_lowest",
    "surface_container_low",
    "surface_container",
    "surface_container_high",
    "surface_container_highest",
];

const SURFACE_MIN: f64 = 92.0;
const SURFACE_MAX: f64 = 98.0;
const INK_MAX: f64 = 20.0;
const ACCENT_TONE: f64 = 40.0;

const DARK_SURFACE_MIN: f64 = 6.0;
const DARK_SURFACE_MAX: f64 = 12.0;
const DARK_INK_MIN: f64 = 85.0;
const DARK_INK_MAX: f64 = 90.0;
const DARK_ACCENT_TONE: f64 = 80.0;

fn is_reddish(c: &str) -> Result<bool, String> {
    let (h, sat) = hue_sat_rgb(parse_hex(c)?);
    Ok((h >= 340.0 || h <= 20.0) && sat > 0.15)
}

fn take_candidate<F>(
    ranked: &[String],
    used: &[String],
    pred: F,
    fallback: &str,
) -> Result<String, String>
where
    F: Fn(&str) -> Result<bool, String>,
{
    for c in ranked {
        if pred(c)? {
            let mut far_enough = true;
            for u in used {
                if hue_gap_hex(c, u)? <= 25.0 {
                    far_enough = false;
                    break;
                }
            }
            if far_enough {
                return Ok(c.clone());
            }
        }
    }
    Ok(fallback.to_owned())
}

fn truthy_str_field(map: Option<&Map<String, Value>>, key: &str) -> Result<Option<String>, String> {
    let Some(m) = map else {
        return Ok(None);
    };
    let Some(v) = m.get(key) else {
        return Ok(None);
    };
    match v {
        Value::Null | Value::Bool(false) => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(format!("expected hex string or null for hint {key}")),
    }
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn rank_accents_and_sat(fg: &str, accents: &[String]) -> Result<(Vec<String>, f64), String> {
    let mut cand: Vec<String> = Vec::new();
    for c in accents {
        if hue_sat_rgb(parse_hex(c)?).1 > 0.05 {
            cand.push(c.clone());
        }
    }
    if cand.is_empty() {
        cand = accents.to_vec();
    }
    if cand.is_empty() {
        cand.push(fg.to_owned());
    }

    let mut ranked_with_key: Vec<(String, f64)> = Vec::with_capacity(cand.len());
    for c in cand {
        let s = hue_sat_rgb(parse_hex(&c)?).1;
        ranked_with_key.push((c, -s));
    }
    ranked_with_key.sort_by(|a, b| a.1.total_cmp(&b.1));
    let ranked: Vec<String> = ranked_with_key.into_iter().map(|(c, _)| c).collect();

    let mut sats: Vec<f64> = Vec::with_capacity(ranked.len());
    for c in &ranked {
        sats.push(hue_sat_rgb(parse_hex(c)?).1);
    }
    sats.sort_by(|a, b| a.total_cmp(b));
    let base_sat = py_max(
        0.30,
        py_min(
            0.70,
            if sats.is_empty() {
                0.4
            } else {
                sats[sats.len() / 2]
            },
        ),
    );
    Ok((ranked, base_sat))
}

struct CoreRoles {
    primary: String,
    secondary: String,
    tertiary: String,
    error: String,
}

fn pick_core_roles(
    ranked: &[String],
    base_sat: f64,
    bt: f64,
    light: bool,
    sgn: f64,
    hints_map: Option<&Map<String, Value>>,
    reserve_red_for_error: bool,
) -> Result<CoreRoles, String> {
    let synth = |deg: f64, t: f64| -> String {
        hx_triple(at_tone_rgb(
            colorsys_hls_to_rgb(deg / 360.0, 0.55, base_sat),
            t,
        ))
    };

    let mut used: Vec<String> = Vec::new();
    let mut primary = match truthy_str_field(hints_map, "primary")? {
        Some(p) => p,
        None => {
            let mut picked: Option<String> = None;
            if reserve_red_for_error {
                for c in ranked {
                    if !is_reddish(c)? {
                        picked = Some(c.clone());
                        break;
                    }
                }
            }
            picked.unwrap_or_else(|| ranked[0].clone())
        }
    };
    if sgn * (tone_hex(&primary)? - bt) < 45.0 {
        let target_t = if !light {
            py_min(80.0, bt + 55.0)
        } else {
            py_max(40.0, bt - 55.0)
        };
        primary = at_tone_hex(&primary, target_t)?;
    }
    used.push(primary.clone());

    let pt = tone_hex(&primary)?;
    let secondary = match truthy_str_field(hints_map, "secondary")? {
        Some(s) => s,
        None => {
            let fb = synth(hue_sat_rgb(parse_hex(&primary)?).0 + 40.0, pt);
            take_candidate(
                ranked,
                &used,
                |c| {
                    let sat_ok = hue_sat_rgb(parse_hex(c)?).1 > 0.05;
                    if !sat_ok {
                        return Ok(false);
                    }
                    if reserve_red_for_error && is_reddish(c)? {
                        return Ok(false);
                    }
                    Ok(true)
                },
                &fb,
            )?
        }
    };
    used.push(secondary.clone());

    let tertiary = match truthy_str_field(hints_map, "tertiary")? {
        Some(t) => t,
        None => {
            let fb = synth(145.0, pt);
            take_candidate(
                ranked,
                &used,
                |c| {
                    let (h, sat) = hue_sat_rgb(parse_hex(c)?);
                    Ok((55.0..=175.0).contains(&h) && sat > 0.15)
                },
                &fb,
            )?
        }
    };
    used.push(tertiary.clone());

    let far = if reserve_red_for_error {
        let ph = hue_sat_rgb(parse_hex(&primary)?).0;
        let mut best_d = 350.0_f64;
        let mut best_score = -1.0_f64;
        for d in [350.0, 10.0, 20.0] {
            let diff = py_mod_360((d - ph).abs());
            let score = py_min(diff, 360.0 - diff);
            if score > best_score {
                best_score = score;
                best_d = d;
            }
        }
        best_d
    } else {
        10.0
    };
    let error = match truthy_str_field(hints_map, "error")? {
        Some(e) => e,
        None => {
            let fb = synth(far, pt);
            take_candidate(ranked, &used, is_reddish, &fb)?
        }
    };

    Ok(CoreRoles {
        primary,
        secondary,
        tertiary,
        error,
    })
}

fn build_surface_ladder(
    bg: &str,
    bt: f64,
    light: bool,
    sgn: f64,
    surf_map: Option<&Map<String, Value>>,
) -> Result<Map<String, Value>, String> {
    let rungs: [(&str, f64); 5] = if light {
        [
            ("low", bt - 3.0),
            ("container", bt - 6.0),
            ("high", bt - 9.0),
            ("highest", bt - 12.0),
            ("", 0.0),
        ]
    } else {
        [
            ("low", bt + 5.0),
            ("container", bt + 9.0),
            ("high", bt + 14.0),
            ("highest", bt + 19.0),
            ("bright", bt + 22.0),
        ]
    };
    let rung_count = if light { 4 } else { 5 };
    let mut ladder: Map<String, Value> = Map::new();
    let mut edge = bt;
    for &(key, dt) in &rungs[..rung_count] {
        let hinted = truthy_str_field(surf_map, key)?;
        if let Some(ref c) = hinted
            && sgn * (tone_hex(c)? - edge) > 0.0
        {
            ladder.insert(key.to_owned(), Value::String(hx_triple(parse_hex(c)?)));
            edge = tone_hex(c)?;
        } else {
            let t = if sgn * (dt - edge) >= 3.0 {
                dt
            } else {
                edge + sgn * 3.0
            };
            ladder.insert(key.to_owned(), Value::String(at_tone_hex(bg, t)?));
            edge = t;
        }
    }

    let low_hint = truthy_str_field(surf_map, "lowest")?;
    if light {
        let b_hint = truthy_str_field(surf_map, "bright")?;
        let bright_val = if let Some(ref b) = b_hint
            && tone_hex(b)? > bt
        {
            hx_triple(parse_hex(b)?)
        } else {
            at_tone_hex(bg, py_min(100.0, bt + 1.0))?
        };
        ladder.insert("bright".to_owned(), Value::String(bright_val));

        let lowest_val = if let Some(ref low) = low_hint
            && tone_hex(low)? > bt
        {
            hx_triple(parse_hex(low)?)
        } else {
            at_tone_hex(bg, py_min(100.0, bt + 3.0))?
        };
        ladder.insert("lowest".to_owned(), Value::String(lowest_val));
    } else {
        let lowest_val = if let Some(ref low) = low_hint
            && tone_hex(low)? < bt
        {
            hx_triple(parse_hex(low)?)
        } else {
            at_tone_hex(bg, py_max(0.0, bt - 4.0))?
        };
        ladder.insert("lowest".to_owned(), Value::String(lowest_val));
    }
    Ok(ladder)
}

fn assemble_palette_map(
    bg: &str,
    fg: &str,
    roles: CoreRoles,
    ladder: &Map<String, Value>,
    light: bool,
) -> Result<Value, String> {
    let CoreRoles {
        primary,
        secondary,
        tertiary,
        error,
    } = roles;
    let on_accent = if light { 100.0 } else { 20.0 };
    let accent_container = if light { 90.0 } else { 30.0 };
    let on_accent_container = if light { 10.0 } else { 90.0 };
    let inverse_primary = if light { 80.0 } else { 40.0 };
    let on_surface_variant = if light { 30.0 } else { 80.0 };
    let outline = if light { 50.0 } else { 60.0 };
    let inverse_on_surface = if light { 95.0 } else { 20.0 };

    let lget = |k: &str| -> String {
        ladder
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };

    let mut out = Map::new();
    out.insert("source_color".into(), Value::String(primary.clone()));
    out.insert("primary".into(), Value::String(primary.clone()));
    out.insert(
        "on_primary".into(),
        Value::String(at_tone_hex(&primary, on_accent)?),
    );
    out.insert(
        "primary_container".into(),
        Value::String(at_tone_hex(&primary, accent_container)?),
    );
    out.insert(
        "on_primary_container".into(),
        Value::String(at_tone_hex(&primary, on_accent_container)?),
    );
    out.insert(
        "inverse_primary".into(),
        Value::String(at_tone_hex(&primary, inverse_primary)?),
    );

    out.insert("secondary".into(), Value::String(secondary.clone()));
    out.insert(
        "on_secondary".into(),
        Value::String(at_tone_hex(&secondary, on_accent)?),
    );
    out.insert(
        "secondary_container".into(),
        Value::String(at_tone_hex(&secondary, accent_container)?),
    );
    out.insert(
        "on_secondary_container".into(),
        Value::String(at_tone_hex(&secondary, on_accent_container)?),
    );

    out.insert("tertiary".into(), Value::String(tertiary.clone()));
    out.insert(
        "on_tertiary".into(),
        Value::String(at_tone_hex(&tertiary, on_accent)?),
    );
    out.insert(
        "tertiary_container".into(),
        Value::String(at_tone_hex(&tertiary, accent_container)?),
    );
    out.insert(
        "on_tertiary_container".into(),
        Value::String(at_tone_hex(&tertiary, on_accent_container)?),
    );

    out.insert("error".into(), Value::String(error.clone()));
    out.insert(
        "on_error".into(),
        Value::String(at_tone_hex(&error, on_accent)?),
    );
    out.insert(
        "error_container".into(),
        Value::String(at_tone_hex(&error, accent_container)?),
    );
    out.insert(
        "on_error_container".into(),
        Value::String(at_tone_hex(&error, on_accent_container)?),
    );

    out.insert(
        "surface_container_lowest".into(),
        Value::String(lget("lowest")),
    );
    out.insert("surface".into(), Value::String(bg.to_owned()));
    out.insert("surface_dim".into(), Value::String(bg.to_owned()));
    out.insert("surface_container_low".into(), Value::String(lget("low")));
    out.insert("surface_container".into(), Value::String(lget("container")));
    out.insert("surface_container_high".into(), Value::String(lget("high")));
    out.insert(
        "surface_container_highest".into(),
        Value::String(lget("highest")),
    );
    out.insert("surface_bright".into(), Value::String(lget("bright")));
    out.insert("surface_tint".into(), Value::String(primary));
    out.insert("on_surface".into(), Value::String(fg.to_owned()));
    out.insert(
        "on_surface_variant".into(),
        Value::String(at_tone_hex(fg, on_surface_variant)?),
    );
    out.insert("surface_variant".into(), Value::String(lget("high")));
    out.insert("outline".into(), Value::String(at_tone_hex(fg, outline)?));
    out.insert("outline_variant".into(), Value::String(lget("highest")));
    out.insert("inverse_surface".into(), Value::String(fg.to_owned()));
    out.insert(
        "inverse_on_surface".into(),
        Value::String(at_tone_hex(bg, inverse_on_surface)?),
    );
    out.insert("shadow".into(), Value::String("#000000".into()));
    out.insert("scrim".into(), Value::String("#000000".into()));

    Ok(Value::Object(out))
}

/// Build the full 36-role Material 3 palette dict from background, foreground, and accents.
pub fn build_palette(
    bg: &str,
    fg: &str,
    accents: &[String],
    hints: Option<&Value>,
    reserve_red_for_error: bool,
    mode: &str,
) -> Result<Value, String> {
    let light = mode == "light";
    let sgn = if light { -1.0 } else { 1.0 };
    let bt = tone_hex(bg)?;
    let (ranked, base_sat) = rank_accents_and_sat(fg, accents)?;

    let hints_map = match hints {
        None => None,
        Some(v) if !is_truthy(v) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err("hints must be an object or null".to_owned()),
    };

    let roles = pick_core_roles(
        &ranked,
        base_sat,
        bt,
        light,
        sgn,
        hints_map,
        reserve_red_for_error,
    )?;

    let surf_map = match hints_map.and_then(|m| m.get("surfaces")) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err("hints.surfaces must be an object".to_owned()),
    };
    let ladder = build_surface_ladder(bg, bt, light, sgn, surf_map)?;

    assemble_palette_map(bg, fg, roles, &ladder, light)
}

fn require_pal_str(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    let val = obj.get(key).ok_or_else(|| format!("missing key: {key}"))?;
    val.as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("expected string for key {key}"))
}

/// Convert a light 36-role palette into its dark equivalent.
pub fn dark_side(pal: &Value) -> Result<Value, String> {
    let obj = pal
        .as_object()
        .ok_or_else(|| "palette must be an object".to_owned())?;
    let light_bg = require_pal_str(obj, "surface")?;
    let light_fg = require_pal_str(obj, "on_surface")?;

    let fg_tone = tone_hex(&light_fg)?;
    let bg_tone = tone_hex(&light_bg)?;
    let bg = at_tone_hex(
        &light_fg,
        py_min(DARK_SURFACE_MAX, py_max(DARK_SURFACE_MIN, fg_tone)),
    )?;
    let fg = at_tone_hex(
        &light_bg,
        py_min(DARK_INK_MAX, py_max(DARK_INK_MIN, bg_tone)),
    )?;

    let mut hints = Map::new();
    let mut accents = Vec::new();
    for role in ["primary", "secondary", "tertiary", "error"] {
        if let Some(c) = truthy_str_field(Some(obj), role)? {
            let toned = at_tone_hex(&c, DARK_ACCENT_TONE)?;
            accents.push(toned.clone());
            hints.insert(role.to_owned(), Value::String(toned));
        }
    }
    let hints_val = Value::Object(hints);
    build_palette(&bg, &fg, &accents, Some(&hints_val), false, "dark")
}

/// Convert a dark 36-role palette into its light equivalent (`gen-light-palette.py`).
pub fn invert_light(pal: &Value) -> Result<Value, String> {
    let obj = pal
        .as_object()
        .ok_or_else(|| "palette must be an object".to_owned())?;
    let dark_bg_s = require_pal_str(obj, "surface")?;
    let dark_fg_s = require_pal_str(obj, "on_surface")?;

    let dark_bg = parse_hex(&dark_bg_s)?;
    let dark_fg = parse_hex(&dark_fg_s)?;

    let bg = hx_triple(at_tone_rgb(
        dark_fg,
        py_min(SURFACE_MAX, py_max(SURFACE_MIN, tone_rgb(dark_fg))),
    ));
    let fg = hx_triple(at_tone_rgb(dark_bg, py_min(INK_MAX, tone_rgb(dark_bg))));

    let mut hints = Map::new();
    let mut accents = Vec::new();
    for role in ["primary", "secondary", "tertiary", "error"] {
        if let Some(c) = truthy_str_field(Some(obj), role)? {
            let toned = hx_triple(at_tone_rgb(parse_hex(&c)?, ACCENT_TONE));
            accents.push(toned.clone());
            hints.insert(role.to_owned(), Value::String(toned));
        }
    }
    let hints_val = Value::Object(hints);
    build_palette(&bg, &fg, &accents, Some(&hints_val), false, "light")
}

fn surface_word(c: &str) -> Result<String, String> {
    let t = tone_hex(c)?;
    let (h, s) = hue_sat_rgb(parse_hex(c)?);
    if t >= 50.0 {
        if s < 0.10 {
            return Ok(if t >= 95.0 { "white" } else { "light grey" }.to_owned());
        }
        let adj = if t >= 90.0 { "pale" } else { "light" };
        return Ok(format!("{adj} {}", hue_name(h)));
    }
    if s < 0.10 {
        return Ok(if t < 8.0 {
            "near-black"
        } else if t < 16.0 {
            "charcoal"
        } else {
            "slate"
        }
        .to_owned());
    }
    let shade = if t < 12.0 {
        "deep"
    } else if t < 22.0 {
        "dark"
    } else {
        "dim"
    };
    Ok(format!("{shade} {}", hue_name(h)))
}

fn accent_word(c: &str) -> Result<String, String> {
    let (h, s) = hue_sat_rgb(parse_hex(c)?);
    let n = hue_name(h);
    if s < 0.35 {
        Ok(format!("muted {n}"))
    } else if s > 0.85 {
        Ok(format!("vivid {n}"))
    } else {
        Ok(n.to_owned())
    }
}

fn py_capitalize(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().collect();
    out.push_str(&chars.as_str().to_lowercase());
    out
}

/// Produce a one-line human description matching `lucid_palette.describe`.
pub fn describe(pal: &Value) -> Result<String, String> {
    let obj = pal
        .as_object()
        .ok_or_else(|| "palette must be an object".to_owned())?;
    let surface = require_pal_str(obj, "surface")?;
    let primary = require_pal_str(obj, "primary")?;

    let surf = surface_word(&surface)?;
    let mut acc = accent_word(&primary)?;
    let (sh, ss) = hue_sat_rgb(parse_hex(&surface)?);
    let sh_name = hue_name(sh);
    if acc.contains(sh_name) && ss >= 0.10 {
        let lift = tone_hex(&primary)? - tone_hex(&surface)?;
        let last_word = acc.split_whitespace().last().unwrap_or(&acc).to_owned();
        if lift < 0.0 {
            acc = format!("deeper {last_word}");
        } else {
            let prefix = if lift > 45.0 { "brighter " } else { "lifted " };
            acc = format!("{prefix}{last_word}");
        }
    }
    Ok(format!("{} with {acc} accents", py_capitalize(&surf)))
}

/// Apply Theme.qml's light-mode surface tinting to a `{role: hex}` palette dict.
pub fn app_surfaces(pal: &Value, k: f64) -> Result<Value, String> {
    let obj = pal
        .as_object()
        .ok_or_else(|| "palette must be an object".to_owned())?;
    let surface_val = obj.get("surface").unwrap_or(&Value::Null);
    let primary_val = obj.get("primary").unwrap_or(&Value::Null);
    if !is_truthy(surface_val) || !is_truthy(primary_val) {
        return Ok(pal.clone());
    }
    let surface_str = surface_val
        .as_str()
        .ok_or_else(|| "surface must be string".to_owned())?;
    if tone_hex(surface_str)? <= 50.0 || k <= 0.0 {
        return Ok(pal.clone());
    }

    let lowest_val = obj
        .get("surface_container_lowest")
        .filter(|v| is_truthy(v))
        .unwrap_or(surface_val);
    let lowest_str = lowest_val
        .as_str()
        .ok_or_else(|| "surface_container_lowest must be string".to_owned())?;
    let shift = py_max(0.0, tone_hex(lowest_str)? - (100.0 - k * TINT_LIFT));

    let primary_str = primary_val
        .as_str()
        .ok_or_else(|| "primary must be string".to_owned())?;
    let prim_rgb = parse_hex(primary_str)?;

    let mut out = obj.clone();
    for role in SURFACE_ROLES {
        if let Some(Value::String(v)) = obj.get(role)
            && is_hex6(v)
        {
            let mut c = parse_hex(v)?;
            if shift != 0.0 {
                c = at_tone_rgb(c, tone_rgb(c) - shift);
            }
            out.insert(
                role.to_owned(),
                Value::String(hx_triple(tint(c, k, prim_rgb))),
            );
        }
    }
    Ok(Value::Object(out))
}

/// Rewrite matugen `--scheme` surface roles' `default` and `light` entries cleanly.
pub fn scheme_transform(data: Value, k: f64) -> Result<Value, String> {
    let mut out_data = data;
    let obj = out_data
        .as_object_mut()
        .ok_or_else(|| "scheme data must be an object".to_owned())?;
    let colors_val = match obj.get_mut("colors") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => return Ok(out_data),
        Some(v) => v,
    };
    let colors = colors_val
        .as_object_mut()
        .ok_or_else(|| "colors must be an object".to_owned())?;

    let mut flat = Map::new();
    for (role, v) in colors.iter() {
        if let Some(c) = v
            .as_object()
            .and_then(|m| m.get("default"))
            .and_then(Value::as_object)
            .and_then(|d| d.get("color"))
            .and_then(Value::as_str)
        {
            flat.insert(role.clone(), Value::String(c.to_owned()));
        }
    }

    let flat_val = Value::Object(flat.clone());
    let soft_val = app_surfaces(&flat_val, k)?;
    let soft = soft_val
        .as_object()
        .ok_or_else(|| "app_surfaces returned non-object".to_owned())?;

    for role in SURFACE_ROLES {
        if let (Some(flat_c), Some(soft_c)) = (
            flat.get(role).and_then(Value::as_str),
            soft.get(role).and_then(Value::as_str),
        ) && soft_c != flat_c
            && let Some(role_obj) = colors.get_mut(role).and_then(Value::as_object_mut)
        {
            for variant in ["default", "light"] {
                if let Some(var_obj) = role_obj.get_mut(variant).and_then(Value::as_object_mut) {
                    var_obj.insert("color".to_owned(), Value::String(soft_c.to_owned()));
                }
            }
        }
    }
    Ok(out_data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_ties_even_matches_python() {
        assert_eq!(
            hx_triple((0.5 / 255.0, 2.5 / 255.0, 3.5 / 255.0)),
            "#000204"
        );
    }

    #[test]
    fn invert_and_app_surfaces_preserve_roles() {
        let dark = json!({
            "surface": "#1a1b26",
            "on_surface": "#c0caf5",
            "primary": "#7aa2f7",
            "secondary": "#bb9af7",
            "tertiary": "#9ece6a",
            "error": "#f7768e"
        });
        let light = invert_light(&dark).expect("light inversion succeeds");
        let obj = light.as_object().expect("palette object");
        assert_eq!(obj.len(), 36);
        let surf_tone = tone_hex(obj["surface"].as_str().unwrap()).unwrap();
        assert!(
            (91.0..=98.5).contains(&surf_tone),
            "unexpected surface tone {surf_tone}"
        );
        // Dark palette passes through app_surfaces untouched.
        assert_eq!(app_surfaces(&dark, 0.7).unwrap(), dark);
        // Light palette shifts/tints surfaces cleanly.
        let tinted = app_surfaces(&light, 0.7).unwrap();
        assert_ne!(
            tinted["surface_container_lowest"],
            light["surface_container_lowest"]
        );
    }

    #[test]
    fn describe_and_dark_side_roundtrip() {
        let dark = json!({
            "surface": "#1e1e2e",
            "on_surface": "#cdd6f4",
            "primary": "#89b4fa",
            "secondary": "#cba6f7",
            "tertiary": "#a6e3a1",
            "error": "#f38ba8"
        });
        let desc = describe(&dark).unwrap();
        assert!(desc.ends_with("accents"));
        let light = invert_light(&dark).unwrap();
        let back_dark = dark_side(&light).unwrap();
        assert!(tone_hex(back_dark["surface"].as_str().unwrap()).unwrap() <= 12.0);
    }
}
