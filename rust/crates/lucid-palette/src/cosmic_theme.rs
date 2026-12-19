//! COSMIC desktop M3 theme RON writer (`cosmic-theme.py`).

#![forbid(unsafe_code)]

use lucid_core::{atomic_write_text_opts, home_dir};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

fn parse_rgb6(h: &str) -> Option<(f64, f64, f64)> {
    let s = h.strip_prefix('#')?;
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()? as f64 / 255.0;
    let g = u8::from_str_radix(&s[2..4], 16).ok()? as f64 / 255.0;
    let b = u8::from_str_radix(&s[4..6], 16).ok()? as f64 / 255.0;
    Some((r, g, b))
}

fn hexa(c: (f64, f64, f64), a: f64) -> String {
    let chan = |x: f64| -> u8 { (x.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8 };
    let alpha = (a * 255.0).round_ties_even() as u8;
    format!(
        "\"#{:02x}{:02x}{:02x}{:02x}\"",
        chan(c.0),
        chan(c.1),
        chan(c.2),
        alpha
    )
}

fn ron_struct(c: (f64, f64, f64), a: f64) -> String {
    format!(
        "(red: {:.6}, green: {:.6}, blue: {:.6}, alpha: {:.6})",
        c.0, c.1, c.2, a
    )
}

fn over(top: (f64, f64, f64), a: f64, base: (f64, f64, f64)) -> (f64, f64, f64) {
    (
        top.0 * a + base.0 * (1.0 - a),
        top.1 * a + base.1 * (1.0 - a),
        top.2 * a + base.2 * (1.0 - a),
    )
}

fn lum(c: (f64, f64, f64)) -> f64 {
    0.2126 * lucid_core::srgb_to_linear(c.0)
        + 0.7152 * lucid_core::srgb_to_linear(c.1)
        + 0.0722 * lucid_core::srgb_to_linear(c.2)
}

type Rgb = (f64, f64, f64);
type ThemeFields = Vec<(&'static str, String)>;

struct ComponentSpec {
    base: Rgb,
    on: Rgb,
    base_a: f64,
    sel: Option<Rgb>,
    sel_on: Option<Rgb>,
    focus: Rgb,
    divider: Rgb,
    border: Rgb,
}

fn component(spec: ComponentSpec) -> String {
    let ComponentSpec {
        base,
        on,
        base_a,
        sel,
        sel_on,
        focus,
        divider,
        border,
    } = spec;
    let solid = base_a > 0.001;
    let hover = if solid { over(on, 0.08, base) } else { on };
    let pressed = if solid { over(on, 0.12, base) } else { on };
    let (ha, pa) = if solid { (1.0, 1.0) } else { (0.08, 0.12) };
    let selected = match sel {
        Some(s) => hexa(s, 1.0),
        None => hexa(hover, ha),
    };
    let rows = [
        ("base", hexa(base, base_a)),
        ("hover", hexa(hover, ha)),
        ("pressed", hexa(pressed, pa)),
        ("selected", selected),
        ("selected_text", hexa(sel_on.unwrap_or(focus), 1.0)),
        ("focus", hexa(focus, 1.0)),
        ("divider", hexa(divider, 1.0)),
        ("on", hexa(on, 1.0)),
        ("disabled", hexa(base, base_a * 0.5)),
        ("on_disabled", hexa(on, 0.38)),
        ("border", hexa(border, 1.0)),
        ("disabled_border", hexa(border, 0.5)),
    ];
    let inner: Vec<String> = rows
        .into_iter()
        .map(|(k, v)| format!("    {k}: {v},"))
        .collect();
    format!("(\n{}\n)", inner.join("\n"))
}

fn container(
    base: (f64, f64, f64),
    on: (f64, f64, f64),
    comp: &str,
    divider: (f64, f64, f64),
    small: (f64, f64, f64),
) -> String {
    let indented_comp = comp.replace('\n', "\n    ");
    let rows = [
        ("base", hexa(base, 1.0)),
        ("component", indented_comp),
        ("divider", hexa(divider, 1.0)),
        ("on", hexa(on, 1.0)),
        ("small_widget", hexa(small, 0.25)),
    ];
    let inner: Vec<String> = rows
        .into_iter()
        .map(|(k, v)| format!("    {k}: {v},"))
        .collect();
    format!("(\n{}\n)", inner.join("\n"))
}

fn build_theme(colours: &Value) -> Result<(bool, ThemeFields), String> {
    let obj = colours
        .as_object()
        .ok_or_else(|| "colours.json must be a JSON object".to_owned())?;
    let mut k = HashMap::new();
    for (name, val) in obj {
        if let Some(s) = val.as_str()
            && s.starts_with('#')
            && let Some(rgb) = parse_rgb6(s)
        {
            k.insert(name.as_str(), rgb);
        }
    }
    let req = |name: &str| -> Result<(f64, f64, f64), String> {
        k.get(name)
            .copied()
            .ok_or_else(|| format!("missing color role `{name}`"))
    };

    let surface = req("surface")?;
    let dark = lum(surface) < 0.2;
    let on = req("on_surface")?;
    let onv = req("on_surface_variant")?;
    let pri = req("primary")?;
    let on_pri = req("on_primary")?;
    let sc = req("secondary_container")?;
    let on_sc = req("on_secondary_container")?;
    let div = req("outline_variant")?;
    let outline = req("outline")?;
    let err = req("error")?;
    let on_err = req("on_error")?;

    let ok = if dark {
        (
            f64::from(0x81_u8) / 255.0,
            f64::from(0xc9_u8) / 255.0,
            f64::from(0x95_u8) / 255.0,
        )
    } else {
        (
            f64::from(0x1e_u8) / 255.0,
            f64::from(0x8e_u8) / 255.0,
            f64::from(0x3e_u8) / 255.0,
        )
    };
    let warn = if dark {
        (
            f64::from(0xfd_u8) / 255.0,
            f64::from(0xd6_u8) / 255.0,
            f64::from(0x63_u8) / 255.0,
        )
    } else {
        (f64::from(0xf9_u8) / 255.0, f64::from(0xab_u8) / 255.0, 0.0)
    };
    let on_ok = if dark {
        (
            f64::from(0x0d_u8) / 255.0,
            f64::from(0x3a_u8) / 255.0,
            f64::from(0x1c_u8) / 255.0,
        )
    } else {
        (1.0, 1.0, 1.0)
    };
    let on_warn = (f64::from(0x3d_u8) / 255.0, f64::from(0x2e_u8) / 255.0, 0.0);
    let clear = (0.0, 0.0, 0.0);

    let comp = |base: Rgb, custom_on: Option<Rgb>, base_a: f64| {
        component(ComponentSpec {
            base,
            on: custom_on.unwrap_or(on),
            base_a,
            sel: Some(sc),
            sel_on: Some(on_sc),
            focus: pri,
            divider: div,
            border: outline,
        })
    };
    let filled = |base: Rgb, fg: Rgb| {
        component(ComponentSpec {
            base,
            on: fg,
            base_a: 1.0,
            sel: Some(over(fg, 0.08, base)),
            sel_on: Some(fg),
            focus: pri,
            divider: div,
            border: base,
        })
    };

    let bg = container(
        surface,
        on,
        &comp(req("surface_container_high")?, None, 1.0),
        div,
        outline,
    );
    let p_cont = container(
        req("surface_container_low")?,
        on,
        &comp(req("surface_container_high")?, None, 1.0),
        div,
        outline,
    );
    let s_cont = container(
        req("surface_container")?,
        on,
        &comp(req("surface_container_highest")?, None, 1.0),
        div,
        outline,
    );
    let acc = filled(pri, on_pri);
    let ok_comp = filled(ok, on_ok);
    let warn_comp = filled(warn, on_warn);
    let err_comp = filled(err, on_err);

    let fields = vec![
        ("name", "\"Lucid Material 3\"".to_owned()),
        ("is_dark", if dark { "true" } else { "false" }.to_owned()),
        ("is_high_contrast", "false".to_owned()),
        ("shade", hexa((0.0, 0.0, 0.0), 0.32)),
        ("background", bg.clone()),
        ("primary", p_cont.clone()),
        ("secondary", s_cont.clone()),
        ("button", comp(sc, Some(on_sc), 1.0)),
        ("accent", acc.clone()),
        ("accent_button", acc),
        ("success", ok_comp.clone()),
        ("success_button", ok_comp),
        ("warning", warn_comp.clone()),
        ("warning_button", warn_comp),
        ("destructive", err_comp.clone()),
        ("destructive_button", err_comp),
        ("icon_button", comp(clear, Some(onv), 0.0)),
        ("list_button", comp(clear, None, 0.0)),
        ("text_button", comp(clear, Some(pri), 0.0)),
        ("link_button", comp(clear, Some(pri), 0.0)),
        ("accent_text", format!("Some({})", ron_struct(pri, 1.0))),
        ("control_tint", "None".to_owned()),
        ("text_tint", "None".to_owned()),
        ("window_hint", "None".to_owned()),
        (
            "corner_radii",
            "(\n    radius_0: (0.0, 0.0, 0.0, 0.0),\n    radius_xs: (4.0, 4.0, 4.0, 4.0),\n    radius_s: (12.0, 12.0, 12.0, 12.0),\n    radius_m: (16.0, 16.0, 16.0, 16.0),\n    radius_l: (28.0, 28.0, 28.0, 28.0),\n    radius_xl: (160.0, 160.0, 160.0, 160.0),\n)".to_owned(),
        ),
        ("transparent_background", bg),
        ("transparent_primary", p_cont),
        ("transparent_secondary", s_cont),
    ];
    Ok((dark, fields))
}

fn write_fields(dir: &Path, fields: &[(&str, String)]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for (key, val) in fields {
        atomic_write_text_opts(&dir.join(key), val, None, false).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Entrypoint for `lucid-rs cosmic-theme <colours.json>`.
pub fn run_cosmic_theme(args: &[String]) -> i32 {
    let Some(arg) = args.first() else {
        eprintln!("usage: cosmic-theme.py <colours.json>");
        return 1;
    };
    let path = lucid_core::expand_tilde_path(arg);
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cosmic-theme: {e}");
            return 1;
        }
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cosmic-theme: {e}");
            return 1;
        }
    };
    let (dark, theme) = match build_theme(&val) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cosmic-theme: {e}");
            return 1;
        }
    };
    let cfg = home_dir().join(".config/cosmic");
    if let Err(e) = write_fields(&cfg.join("com.system76.CosmicTheme.Dark/v1"), &theme)
        .and_then(|()| write_fields(&cfg.join("com.system76.CosmicTheme.Light/v1"), &theme))
        .and_then(|()| {
            write_fields(
                &cfg.join("com.system76.CosmicTheme.Mode/v1"),
                &[
                    ("is_dark", if dark { "true" } else { "false" }.to_owned()),
                    ("auto_switch", "false".to_owned()),
                ],
            )
        })
    {
        eprintln!("cosmic-theme: {e}");
        return 1;
    }
    0
}
