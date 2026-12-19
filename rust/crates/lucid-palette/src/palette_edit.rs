//! Palette editor & exporter (`palette-edit.py`).

#![forbid(unsafe_code)]

use crate::color::{
    at_tone_rgb, colorsys_hls_to_rgb, hue_sat_rgb, hx_triple, is_hex6, parse_hex, tone_rgb,
};
use crate::themes::{CORE_ROLES, save_theme, theme_dir};
use crate::{build_palette, tone_hex};
use lucid_core::{atomic_write_text_opts, expand_tilde_path};
use serde_json::{Map, Value, json};
use std::fs;

const DOC: &str = "palette-edit.py — the palette editor and exporter behind Settings -> Palettes.

    palette-edit.py build <bg> <fg> <primary> <secondary> <tertiary> <error> <dark|light>
        every role Lucid reads, from six key colours
    palette-edit.py save <name> <palette.json|{json}> <dark|light>
        the palette as a theme of your own, in ~/.config/lucid/themes/<id>/
    palette-edit.py export <palette.json> <lucid|base16> <file> [<name>] [<dark|light>]
        the palette written out to share or to use elsewhere: a Lucid palette
        file, which add-theme.py takes back exactly, or base16 YAML

build hands the six colours to lucid_palette.build_palette, the same builder
the importer uses, so an edited palette comes out as complete (and as
readable: a tone that would not read against the background is moved) as an
imported one. Everything answers in json on stdout.";

fn fail(msg: &str) -> i32 {
    println!("{}", json!({ "ok": false, "error": msg }));
    1
}

fn load_palette(spec: &str) -> Result<Map<String, Value>, String> {
    let val: Value = if spec.trim_start().starts_with('{') {
        serde_json::from_str(spec).map_err(|e| format!("Could not read the palette: {e}"))?
    } else {
        let path = expand_tilde_path(spec);
        let raw =
            fs::read_to_string(&path).map_err(|e| format!("Could not read the palette: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("Could not read the palette: {e}"))?
    };
    let Some(obj) = val.as_object() else {
        return Err("That is not a palette.".to_owned());
    };
    let mut pal = Map::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str()
            && is_hex6(s)
        {
            pal.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
        }
    }
    let missing: Vec<&str> = CORE_ROLES
        .iter()
        .copied()
        .filter(|r| !pal.contains_key(*r))
        .collect();
    if !missing.is_empty() {
        return Err(format!("The palette has no {}.", missing.join(", ")));
    }
    Ok(pal)
}

fn synth(hue: f64, like: &str) -> Result<String, String> {
    let rgb_like = parse_hex(like)?;
    let (_, sat0) = hue_sat_rgb(rgb_like);
    let sat = if sat0 > 0.35 { sat0 } else { 0.35 };
    let hls = colorsys_hls_to_rgb(hue / 360.0, 0.55, sat);
    Ok(hx_triple(at_tone_rgb(hls, tone_rgb(rgb_like))))
}

fn to_base16_yaml(pal: &Map<String, Value>, name: &str) -> Result<String, String> {
    let g = |role: &str, fallback: &str| -> String {
        pal.get(role)
            .and_then(|v| v.as_str())
            .unwrap_or(fallback)
            .to_owned()
    };
    let surface = g("surface", "#000000");
    let on_surface = g("on_surface", "#ffffff");
    let primary = g("primary", "#ffffff");
    let error = g("error", "#ff0000");
    let dark = tone_hex(&surface)? < 50.0;

    let outline_or_fg = g("outline_variant", &g("outline", &on_surface));
    let base06 = if !dark {
        g("inverse_primary", &on_surface)
    } else {
        g("on_primary_container", &on_surface)
    };
    let slots = [
        ("base00", surface.clone()),
        ("base01", g("surface_container_low", &surface)),
        ("base02", g("surface_container_high", &surface)),
        ("base03", outline_or_fg),
        ("base04", g("on_surface_variant", &on_surface)),
        ("base05", on_surface.clone()),
        ("base06", base06),
        ("base07", g("inverse_surface", &on_surface)),
        ("base08", error.clone()),
        ("base09", synth(30.0, &primary)?),
        ("base0A", synth(50.0, &primary)?),
        ("base0B", g("tertiary", &primary)),
        ("base0C", g("secondary", &primary)),
        ("base0D", primary.clone()),
        ("base0E", synth(300.0, &primary)?),
        ("base0F", g("error_container", &error)),
    ];

    let json_name = serde_json::to_string(name).map_err(|e| e.to_string())?;
    let mut lines = vec![
        "system: \"base16\"".to_owned(),
        format!("name: {json_name}"),
        "author: \"Lucid\"".to_owned(),
        format!("variant: \"{}\"", if dark { "dark" } else { "light" }),
        "palette:".to_owned(),
    ];
    for (k, v) in slots {
        lines.push(format!("  {k}: \"{v}\""));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

fn cmd_build(args: &[String]) -> i32 {
    if args.len() != 7 {
        return fail(DOC);
    }
    for c in &args[..6] {
        if !is_hex6(c) {
            return fail(&format!("{c} is not a colour like #rrggbb."));
        }
    }
    let mode = args[6].as_str();
    if mode != "dark" && mode != "light" {
        return fail("mode must be dark or light");
    }
    let c: Vec<String> = args[..6].iter().map(|s| s.to_ascii_lowercase()).collect();
    let hints = json!({
        "primary": c[2],
        "secondary": c[3],
        "tertiary": c[4],
        "error": c[5],
    });
    match build_palette(
        &c[0],
        &c[1],
        &[c[2].clone(), c[3].clone(), c[4].clone(), c[5].clone()],
        Some(&hints),
        false,
        mode,
    ) {
        Ok(palette) => {
            println!("{}", json!({ "ok": true, "palette": palette }));
            0
        }
        Err(e) => fail(&e),
    }
}

fn cmd_save(args: &[String]) -> i32 {
    if args.len() != 3 {
        return fail(DOC);
    }
    let name = args[0].trim();
    let path = &args[1];
    let mode = args[2].as_str();
    if name.is_empty() {
        return fail("The theme needs a name.");
    }
    if mode != "dark" && mode != "light" {
        return fail("mode must be dark or light");
    }
    let pal = match load_palette(path) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    match save_theme(&theme_dir(), name, &pal, mode, "editor", "editor") {
        Ok(mut meta) => {
            meta.insert("ok".to_owned(), json!(true));
            println!("{}", Value::Object(meta));
            0
        }
        Err(e) => fail(&e),
    }
}

fn cmd_export(args: &[String]) -> i32 {
    if !(3..=5).contains(&args.len()) {
        return fail(DOC);
    }
    let pal = match load_palette(&args[0]) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let fmt = args[1].as_str();
    let dest = expand_tilde_path(&args[2]);
    let name = args
        .get(3)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Lucid palette");
    let mode = if let Some(m) = args.get(4) {
        m.clone()
    } else {
        let dark = pal
            .get("surface")
            .and_then(|v| v.as_str())
            .and_then(|s| tone_hex(s).ok())
            .is_some_and(|t| t < 50.0);
        if dark { "dark" } else { "light" }.to_owned()
    };

    let text = match fmt {
        "lucid" => {
            let doc = json!({
                "lucid": "palette",
                "name": name,
                "mode": mode,
                "palette": pal,
            });
            match serde_json::to_string_pretty(&doc) {
                Ok(s) => format!("{s}\n"),
                Err(e) => return fail(&e.to_string()),
            }
        }
        "base16" => match to_base16_yaml(&pal, name) {
            Ok(y) => y,
            Err(e) => return fail(&e),
        },
        _ => return fail("format must be lucid or base16"),
    };

    if let Err(e) = atomic_write_text_opts(&dest, &text, None, false) {
        return fail(&format!("Could not write {}: {e}", dest.display()));
    }
    println!(
        "{}",
        json!({
            "ok": true,
            "file": dest.to_string_lossy(),
            "format": fmt,
        })
    );
    0
}

/// Entrypoint for `lucid-rs palette-edit <build|save|export> ...`.
pub fn run_palette_edit(args: &[String]) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{DOC}");
        return 2;
    };
    match sub {
        "build" => cmd_build(&args[1..]),
        "save" => cmd_save(&args[1..]),
        "export" => cmd_export(&args[1..]),
        _ => {
            eprintln!("{DOC}");
            2
        }
    }
}
