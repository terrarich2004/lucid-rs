//! Read-only Matugen template list + catalog matching `templates.py list`.

#![forbid(unsafe_code)]

use crate::parsers::{MatugenBlock, parse_matugen_blocks, parse_matugen_templates};
use crate::{expand_tilde, home_dir, which_exe};
use lucid_core::{atomic_write_text, explain_matugen_error, percent_decode, safe_name};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TPL: &str = "~/.config/matugen/templates";

struct CatalogItem {
    name: &'static str,
    app: &'static str,
    input: String,
    output: String,
    hook: &'static str,
    installed: bool,
    required: bool,
}

fn cfg_path() -> PathBuf {
    home_dir().join(".config/matugen/config.toml")
}

fn expand_cfg_rel(path: &str, cfg_dir: &Path) -> PathBuf {
    let p = expand_tilde(path);
    if p.is_absolute() { p } else { cfg_dir.join(p) }
}

fn profile_dir(base: &str, suffix: &str) -> Option<PathBuf> {
    let root = home_dir().join(base);
    let rd = fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = e.file_name().into_string().ok()?;
            (name.ends_with(suffix) && p.is_dir()).then_some(p)
        })
        .collect();
    dirs.sort();
    dirs.into_iter().next()
}

fn zen_profile(home: &Path) -> Option<PathBuf> {
    let setup_zen = home.join(".config/lucid/setup-zen.sh");
    let out = Command::new(setup_zen).arg("profile").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path_str = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if path_str.is_empty() {
        return None;
    }
    let p = PathBuf::from(path_str);
    p.is_dir().then_some(p)
}

fn guard_installed(guard: &str, cfg_dir: &Path) -> bool {
    match guard {
        "always" | "profile" => true,
        "never" => false,
        _ => match guard.split_once(':') {
            Some(("dir", arg)) => expand_cfg_rel(arg, cfg_dir).is_dir(),
            Some(("cmd", arg)) => which_exe(arg),
            _ => false,
        },
    }
}

fn build_catalog(home: &Path, cfg_dir: &Path) -> Vec<CatalogItem> {
    let tpl_dir = home.join(".config/matugen/templates");
    let ff = profile_dir(".mozilla/firefox", ".default-release");
    let zen = zen_profile(home);
    let starship_hook =
        r#"for sh in fish bash zsh; do pkill -WINCH -x "$sh" 2>/dev/null; done; true"#;

    let ff_out = ff
        .as_ref()
        .map(|p| p.join("chrome/colors.css").to_string_lossy().into_owned())
        .unwrap_or_default();
    let zen_out = zen
        .as_ref()
        .map(|p| {
            p.join("chrome/lucid-zen.css")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    let zen_sites_out = zen
        .as_ref()
        .map(|p| {
            p.join("chrome/lucid-sites.css")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();

    let entries: [(&str, &str, &str, &str, &str, &str); 21] = [
        (
            "quickshell",
            "Lucid's own palette",
            "quickshell-colors.json",
            "~/.cache/quickshell/matugen.json",
            "always",
            "",
        ),
        (
            "vscode-raw",
            "VSCodium and VS Code",
            "vscode-colors",
            "~/.cache/matugen/vscode-colors",
            "always",
            "",
        ),
        (
            "vscode-json",
            "VSCodium and VS Code",
            "vscode-colors.json",
            "~/.cache/matugen/vscode-colors.json",
            "always",
            "",
        ),
        (
            "hyprland",
            "Hyprland borders",
            "hyprland-colors.lua",
            "~/.config/hypr/colors.conf",
            "dir:~/.config/hypr",
            "",
        ),
        (
            "kitty",
            "kitty",
            "kitty.conf",
            "~/.config/kitty/matugen-colors.conf",
            "cmd:kitty",
            "killall -SIGUSR1 kitty 2>/dev/null || true",
        ),
        (
            "starship",
            "Starship prompt",
            "starship-colors.toml",
            "~/.config/starship.toml",
            "cmd:starship",
            starship_hook,
        ),
        (
            "gtk3",
            "GTK 3 apps",
            "gtk-colors.css",
            "~/.config/gtk-3.0/colors.css",
            "always",
            "",
        ),
        (
            "gtk4",
            "GTK 4 apps",
            "gtk-colors.css",
            "~/.config/gtk-4.0/colors.css",
            "always",
            "",
        ),
        (
            "rofi",
            "rofi",
            "rofi-colors.rasi",
            "~/.config/rofi/colors.rasi",
            "dir:~/.config/rofi",
            "",
        ),
        (
            "waybar",
            "Waybar",
            "colors.css",
            "~/.config/waybar/colors.css",
            "dir:~/.config/waybar",
            "",
        ),
        (
            "swaync",
            "SwayNC",
            "colors.css",
            "~/.config/swaync/colors.css",
            "dir:~/.config/swaync",
            "",
        ),
        (
            "wlogout",
            "wlogout",
            "colors.css",
            "~/.config/wlogout/colors.css",
            "dir:~/.config/wlogout",
            "",
        ),
        (
            "ags",
            "AGS",
            "ags-colors.scss",
            "~/.config/ags/style/_colors.scss",
            "dir:~/.config/ags",
            "",
        ),
        (
            "vesktop",
            "Vesktop (Discord)",
            "midnight-discord.css",
            "~/.config/vesktop/themes/midnight-discord.css",
            "dir:~/.config/vesktop",
            "",
        ),
        (
            "pywalfox",
            "Firefox through Pywalfox",
            "pywalfox-colors.json",
            "~/.cache/wal/colors.json",
            "cmd:pywalfox",
            "pywalfox update",
        ),
        (
            "steam-material",
            "Steam (Millennium)",
            "steam-material.css",
            "~/.local/share/Steam/millennium/themes/Material-Theme/css/main/colors/matugen.css",
            "dir:~/.local/share/Steam/millennium/themes/Material-Theme",
            "",
        ),
        (
            "qt6ct",
            "Qt apps (qt6ct)",
            "qt6ct-colors.conf",
            "~/.config/qt6ct/colors/lucid.conf",
            "cmd:qt6ct",
            "touch -c ~/.config/qt6ct/qt6ct.conf",
        ),
        (
            "kde",
            "KDE apps",
            "kde-colors.colors",
            "~/.local/share/color-schemes/Lucid.colors",
            "cmd:qt6ct",
            "",
        ),
        (
            "firefox-website-colors",
            "Firefox",
            "firefox-colors.css",
            &ff_out,
            if ff.is_some() { "profile" } else { "never" },
            "",
        ),
        (
            "zen",
            "Zen Browser",
            "zen-userchrome.css",
            &zen_out,
            if zen.is_some() { "profile" } else { "never" },
            "",
        ),
        (
            "zen-sites",
            "Websites in Zen (GitHub)",
            "zen-sites.css",
            &zen_sites_out,
            if zen.is_some() { "profile" } else { "never" },
            "",
        ),
    ];

    entries
        .into_iter()
        .map(|(name, app, src, output, guard, hook)| CatalogItem {
            name,
            app,
            input: format!("{TPL}/{src}"),
            output: output.to_owned(),
            hook,
            installed: guard_installed(guard, cfg_dir) && tpl_dir.join(src).is_file(),
            required: name == "quickshell",
        })
        .collect()
}

/// Entrypoint for `lucid-rs templates-list`.
pub fn run_templates_list() -> i32 {
    let home = home_dir();
    let cfg = cfg_path();
    let cfg_dir = cfg.parent().unwrap_or(Path::new("/"));
    let exists = cfg.is_file();
    let text = if exists {
        fs::read(&cfg)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let tpls = parse_matugen_templates(&text);
    let cat = build_catalog(&home, cfg_dir);
    let by_name: HashMap<&str, &CatalogItem> = cat.iter().map(|c| (c.name, c)).collect();

    let mut out = Vec::with_capacity(tpls.len());
    let mut names = HashSet::new();
    let mut outputs = HashSet::new();
    for t in &tpls {
        names.insert(t.name.as_str());
        let out_path = if t.output_path.is_empty() {
            String::new()
        } else {
            let expanded = expand_cfg_rel(&t.output_path, cfg_dir)
                .to_string_lossy()
                .into_owned();
            outputs.insert(expanded.clone());
            expanded
        };
        let in_path = if t.input_path.is_empty() {
            String::new()
        } else {
            expand_cfg_rel(&t.input_path, cfg_dir)
                .to_string_lossy()
                .into_owned()
        };
        let c = by_name.get(t.name.as_str()).copied();
        out.push(json!({
            "name": t.name,
            "app": c.map_or("", |x| x.app),
            "input": t.input_path,
            "inputPath": in_path,
            "output": t.output_path,
            "outputPath": out_path,
            "hook": t.post_hook,
            "enabled": t.enabled,
            "required": c.is_some_and(|x| x.required),
            "bundled": c.is_some(),
        }));
    }

    let offer: Vec<Value> = cat
        .iter()
        .filter(|c| {
            let expanded_out = expand_cfg_rel(&c.output, cfg_dir)
                .to_string_lossy()
                .into_owned();
            c.installed && !names.contains(c.name) && !outputs.contains(&expanded_out)
        })
        .map(|c| {
            json!({
                "name": c.name,
                "app": c.app,
                "input": c.input,
                "output": c.output,
                "hook": c.hook,
                "installed": c.installed,
                "required": c.required,
            })
        })
        .collect();

    println!(
        "{}",
        json!({
            "config": cfg.to_string_lossy(),
            "exists": exists,
            "templates": out,
            "catalog": offer,
        })
    );
    0
}

const OFF: &str = "#lucid-off# ";
const DOC: &str = "templates.py — the matugen templates, as Settings -> Theme shows and edits them.

    templates.py list                       what the config holds, and the catalog
    templates.py set <name> on|off          switch a template on or off
    templates.py add <name> <input> <output> [--hook <command>]
    templates.py remove <name>
    templates.py try <input>                render a template with the last colours

Everything answers in json on stdout. ~/.config/matugen/config.toml stays the
user's own file and is edited as text, so comments, order and anything else in
it survive: a template switched off keeps its block, every line of it behind
OFF, which matugen reads as a comment. The config is copied to
config.toml.lucid-backup before each change.

An input given as an http(s) url is downloaded into ~/.config/matugen/templates
first. Templates are text; nothing downloaded is ever run.";

fn fail(message: &str) -> i32 {
    println!("{}", json!({ "ok": false, "error": message }));
    1
}

fn read_cfg_at(cfg: &Path) -> (String, Vec<String>, Vec<MatugenBlock>) {
    let text = if cfg.is_file() {
        fs::read(cfg)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let (lines, blocks) = parse_matugen_blocks(&text);
    (text, lines, blocks)
}

fn read_cfg() -> (String, Vec<String>, Vec<MatugenBlock>) {
    read_cfg_at(&cfg_path())
}

fn write_cfg_text_at(cfg: &Path, content: &str) -> Result<(), String> {
    let parent = cfg.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    if cfg.is_file() {
        let backup = parent.join("config.toml.lucid-backup");
        fs::copy(cfg, backup).map_err(|e| e.to_string())?;
    }
    atomic_write_text(cfg, content, None).map_err(|e| e.to_string())
}

fn write_cfg(lines: &[String]) -> Result<(), String> {
    write_cfg_text_at(&cfg_path(), &lines.join("\n"))
}

fn block_lines(blocks: &[MatugenBlock], name: &str) -> Vec<(usize, usize)> {
    blocks
        .iter()
        .filter(|b| b.is_template && b.name == name)
        .map(|b| (b.start, b.end))
        .collect()
}

fn wire_zen(home: &Path, name: &str) {
    if matches!(name, "zen" | "zen-sites") {
        let _ = Command::new(home.join(".config/lucid/setup-zen.sh"))
            .arg("install")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn unwire_zen(blocks: &[MatugenBlock], name: &str, cfg_dir: &Path) {
    if !matches!(name, "zen" | "zen-sites") {
        return;
    }
    for b in blocks {
        if b.is_template && b.name == name && !b.output_path.is_empty() {
            let _ = fs::remove_file(expand_cfg_rel(&b.output_path, cfg_dir));
        }
    }
}

fn toml_str_item(s: &str) -> toml_edit::Item {
    if !s.contains('\'')
        && !s.chars().any(char::is_control)
        && let Ok(val) = format!("'{s}'").parse::<toml_edit::Value>()
    {
        return toml_edit::Item::Value(val);
    }
    toml_edit::value(s)
}

fn make_template_table(src: &str, output: &str, hook: &str) -> toml_edit::Table {
    let mut tbl = toml_edit::Table::new();
    tbl.insert("input_path", toml_str_item(src));
    tbl.insert("output_path", toml_str_item(output));
    if !hook.trim().is_empty() {
        tbl.insert("post_hook", toml_str_item(hook.trim()));
    }
    tbl
}

fn add_template_to_toml(
    existing: &str,
    name: &str,
    src: &str,
    output: &str,
    hook: &str,
) -> Result<String, String> {
    if let Ok(mut doc) = existing.parse::<toml_edit::DocumentMut>() {
        if existing.trim().is_empty() {
            doc.insert("config", toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let tpls_item = doc.entry("templates").or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            toml_edit::Item::Table(t)
        });
        if let Some(tpls_tbl) = tpls_item.as_table_mut() {
            tpls_tbl.set_implicit(true);
            tpls_tbl.insert(
                name,
                toml_edit::Item::Table(make_template_table(src, output, hook)),
            );
            let mut out = doc.to_string();
            if !out.ends_with('\n') {
                out.push('\n');
            }
            return Ok(out);
        }
        return Err("existing [templates] entry in config.toml is not a table".to_owned());
    }

    // Fallback if existing config.toml has non-standard syntax elsewhere:
    // format only the new table via toml_edit so control chars/quotes/comments are safe.
    let mut snippet = toml_edit::DocumentMut::new();
    let mut tpls = toml_edit::Table::new();
    tpls.set_implicit(true);
    tpls.insert(
        name,
        toml_edit::Item::Table(make_template_table(src, output, hook)),
    );
    snippet.insert("templates", toml_edit::Item::Table(tpls));

    let mut out = existing.trim_end_matches(['\n', '\r']).to_owned();
    if out.is_empty() {
        out.push_str("[config]");
    }
    out.push_str("\n\n");
    out.push_str(&snippet.to_string());
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn build_try_config_toml(inp: &Path, out_file: &Path) -> String {
    let mut doc = toml_edit::DocumentMut::new();
    doc.insert("config", toml_edit::Item::Table(toml_edit::Table::new()));
    let mut tpls = toml_edit::Table::new();
    tpls.set_implicit(true);
    let mut try_tbl = toml_edit::Table::new();
    try_tbl.insert("input_path", toml_str_item(inp.to_string_lossy().as_ref()));
    try_tbl.insert(
        "output_path",
        toml_str_item(out_file.to_string_lossy().as_ref()),
    );
    tpls.insert("try", toml_edit::Item::Table(try_tbl));
    doc.insert("templates", toml_edit::Item::Table(tpls));
    doc.to_string()
}

fn download_url(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let resp = lucid_core::http::fetch_url_bytes(url, 20, max_bytes, Some("lucid-templates"), &[])
        .map_err(|e| {
            if e.contains("byte limit") {
                "over_1mb".to_owned()
            } else {
                e
            }
        })?;
    if !(200..300).contains(&resp.status_code) {
        return Err(format!("HTTP {}", resp.status_code));
    }
    Ok(resp.body)
}

fn sanitize_template_dest(tpl_dir: &Path, url: &str) -> Result<PathBuf, String> {
    let raw_path = url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url)
        .split_once('/')
        .map(|(_, p)| p)
        .unwrap_or("")
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let raw_seg = raw_path.rsplit('/').next().unwrap_or("");
    let clean = if raw_seg.is_empty() {
        "template".to_owned()
    } else {
        let decoded = percent_decode(raw_seg)
            .ok_or_else(|| "invalid percent-encoding in template URL".to_owned())?;
        let sanitized = safe_name(&decoded.replace('\\', "_"));
        if sanitized.is_empty() || sanitized == "." || sanitized == ".." || sanitized.contains('/')
        {
            return Err("unsafe template filename".to_owned());
        }
        sanitized
    };

    let mut dest = tpl_dir.join(&clean);
    if dest.parent() != Some(tpl_dir) {
        return Err("unsafe template destination".to_owned());
    }
    let stem = Path::new(&clean)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("template");
    let ext = Path::new(&clean)
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let mut n = 2usize;
    while dest.exists() {
        dest = tpl_dir.join(format!("{stem}-{n}{ext}"));
        if dest.parent() != Some(tpl_dir) {
            return Err("unsafe template destination".to_owned());
        }
        n += 1;
    }
    Ok(dest)
}

fn fetch_template(home: &Path, url: &str) -> Result<String, String> {
    let tpl_dir = home.join(".config/matugen/templates");
    fs::create_dir_all(&tpl_dir).map_err(|e| e.to_string())?;
    let dest = sanitize_template_dest(&tpl_dir, url)?;

    let data = match download_url(url, 1024 * 1024) {
        Ok(b) if b.len() > 1024 * 1024 => {
            return Err("that file is over 1 MB, which is not a template".to_owned());
        }
        Ok(b) => b,
        Err(e) if e == "over_1mb" => {
            return Err("that file is over 1 MB, which is not a template".to_owned());
        }
        Err(e) => return Err(format!("could not download it: {e}")),
    };
    if std::str::from_utf8(&data).is_err() {
        return Err("that file is not text".to_owned());
    }
    fs::write(&dest, &data).map_err(|e| e.to_string())?;
    Ok(if let Ok(rel) = dest.strip_prefix(home) {
        format!("~/{}", rel.to_string_lossy())
    } else {
        dest.to_string_lossy().into_owned()
    })
}

fn cmd_set(name: &str, state: &str) -> i32 {
    if state != "on" && state != "off" {
        return fail("state must be on or off");
    }
    let home = home_dir();
    let cfg = cfg_path();
    let cfg_dir = cfg.parent().unwrap_or(Path::new("/"));
    let (_, mut lines, blocks) = read_cfg();
    let ranges = block_lines(&blocks, name);
    if ranges.is_empty() {
        return fail(&format!("no template named {name}"));
    }
    if state == "off"
        && build_catalog(&home, cfg_dir)
            .iter()
            .any(|c| c.name == name && c.required)
    {
        return fail(&format!("{name} colours Lucid itself, so it stays on"));
    }
    for (start, end) in ranges {
        let mut last = end;
        while last > start
            && (lines[last - 1].trim().is_empty() || lines[last - 1].trim() == OFF.trim())
        {
            last -= 1;
        }
        for line in &mut lines[start..last] {
            if state == "off" && !line.starts_with(OFF) {
                *line = format!("{OFF}{line}");
            } else if state == "on"
                && let Some(stripped) = line.strip_prefix(OFF)
            {
                *line = stripped.to_owned();
            }
        }
    }
    if let Err(e) = write_cfg(&lines) {
        return fail(&e);
    }
    if state == "on" {
        wire_zen(&home, name);
    } else {
        unwire_zen(&blocks, name, cfg_dir);
    }
    println!(
        "{}",
        json!({ "ok": true, "name": name, "enabled": state == "on" })
    );
    0
}

fn cmd_add(name: &str, src_arg: &str, output: &str, hook: &str) -> i32 {
    let name = name.trim();
    if name.is_empty() {
        return fail("the template needs a name");
    }
    if name
        .chars()
        .any(|c| matches!(c, '"' | '\'' | '[' | ']' | '\n' | '.'))
    {
        return fail("a name can't hold quotes, brackets or dots");
    }
    if name.chars().any(char::is_control) {
        return fail("a name can't hold control characters");
    }
    let home = home_dir();
    let cfg = cfg_path();
    let cfg_dir = cfg.parent().unwrap_or(Path::new("/"));
    let (existing_text, _lines, blocks) = read_cfg();
    if !block_lines(&blocks, name).is_empty() {
        return fail(&format!("there is already a template named {name}"));
    }
    let src = if src_arg.starts_with("http://") || src_arg.starts_with("https://") {
        match fetch_template(&home, src_arg) {
            Ok(s) => s,
            Err(e) => return fail(&e),
        }
    } else {
        if !expand_cfg_rel(src_arg, cfg_dir).is_file() {
            return fail(&format!("no file at {src_arg}"));
        }
        src_arg.to_owned()
    };
    if output.trim().is_empty() {
        return fail("the template needs a file to write");
    }
    let out_expanded = expand_cfg_rel(output, cfg_dir);
    if let Some(parent) = out_expanded.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let updated = match add_template_to_toml(&existing_text, name, &src, output, hook) {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    if let Err(e) = write_cfg_text_at(&cfg, &updated) {
        return fail(&e);
    }
    wire_zen(&home, name);
    println!("{}", json!({ "ok": true, "name": name, "input": src }));
    0
}

fn cmd_remove(name: &str) -> i32 {
    let home = home_dir();
    let cfg = cfg_path();
    let cfg_dir = cfg.parent().unwrap_or(Path::new("/"));
    let (_, lines, blocks) = read_cfg();
    let ranges = block_lines(&blocks, name);
    if ranges.is_empty() {
        return fail(&format!("no template named {name}"));
    }
    if build_catalog(&home, cfg_dir)
        .iter()
        .any(|c| c.name == name && c.required)
    {
        return fail(&format!("{name} colours Lucid itself, so it stays"));
    }
    let mut kept: Vec<String> = lines
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !ranges.iter().any(|&(s, e)| *idx >= s && *idx < e))
        .map(|(_, l)| l)
        .collect();
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    kept.push(String::new());
    if let Err(e) = write_cfg(&kept) {
        return fail(&e);
    }
    unwire_zen(&blocks, name, cfg_dir);
    println!("{}", json!({ "ok": true, "name": name }));
    0
}

fn cmd_try(src: &str) -> i32 {
    let home = home_dir();
    let colours = home.join(".cache/lucid/colours.json");
    if !colours.is_file() {
        return fail(
            "change the theme or the wallpaper once first, so there are colours to try it with",
        );
    }
    let tmp_dir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => return fail(&e.to_string()),
    };
    let tmp = tmp_dir.path();

    let inp = if src.starts_with("http://") || src.starts_with("https://") {
        let data = match download_url(src, 1024 * 1024) {
            Ok(b) => b,
            Err(e) if e == "over_1mb" => {
                return fail("could not download it: over 1 MB");
            }
            Err(e) => return fail(&format!("could not download it: {e}")),
        };
        let p = tmp.join("input");
        if let Err(e) = fs::write(&p, data) {
            return fail(&e.to_string());
        }
        p
    } else {
        let p = expand_cfg_rel(src, cfg_path().parent().unwrap_or(Path::new("/")));
        if !p.is_file() {
            return fail(&format!("no file at {src}"));
        }
        p
    };

    let state_path = home.join(".cache/lucid/templates.json");
    let mode = fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.get("mode")
                .and_then(|m| m.as_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "dark".to_owned());

    let cfg = tmp.join("config.toml");
    let out_file = tmp.join("out");
    let cfg_text = build_try_config_toml(&inp, &out_file);
    if let Err(e) = fs::write(&cfg, cfg_text) {
        return fail(&e.to_string());
    }
    let mat = Command::new("matugen")
        .arg("-c")
        .arg(&cfg)
        .arg("json")
        .arg(&colours)
        .args(["-m", &mode])
        .output();
    match mat {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            return fail(&explain_matugen_error(&combined));
        }
        Err(e) => return fail(&e.to_string()),
    }
    let out_raw = fs::read(&out_file).unwrap_or_default();
    let out_str = String::from_utf8_lossy(&out_raw);
    let chars_count = out_str.chars().count();
    let text: String = out_str.chars().take(6000).collect();
    let lines = out_str.matches('\n').count() + 1;
    println!(
        "{}",
        json!({
            "ok": true,
            "text": text,
            "truncated": chars_count > 6000,
            "lines": lines,
        })
    );
    0
}

/// Entrypoint for `lucid-rs templates <list|set|add|remove|try> ...`.
pub fn run_templates(argv: &[String]) -> i32 {
    let Some(cmd) = argv.first().map(String::as_str) else {
        eprintln!("{DOC}");
        return 2;
    };
    let rest = &argv[1..];
    match cmd {
        "list" if rest.is_empty() => run_templates_list(),
        "set" if rest.len() == 2 => cmd_set(&rest[0], &rest[1]),
        "add" if rest.len() == 3 => cmd_add(&rest[0], &rest[1], &rest[2], ""),
        "add" if rest.len() == 5 && rest[3] == "--hook" => {
            cmd_add(&rest[0], &rest[1], &rest[2], &rest[4])
        }
        "remove" if rest.len() == 1 => cmd_remove(&rest[0]),
        "try" if rest.len() == 1 => cmd_try(&rest[0]),
        _ => {
            eprintln!("{DOC}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_template_dest_rejects_percent2f_traversal_and_bad_encoding() {
        let tmp = tempfile::tempdir().unwrap();
        let tpl_dir = tmp.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();

        for url in [
            "https://example.com/%2e%2e%2f%2e%2e%2f.bashrc",
            "https://example.com/dir/%2f..%2f..%2fetc%2fpasswd",
            "https://example.com/foo%2F..%2Fbar.css?x=1#y",
            "https://example.com/%2e%2e",
            "https://example.com/..%5c..%5cevil.css",
        ] {
            let dest = sanitize_template_dest(&tpl_dir, url).unwrap();
            assert_eq!(dest.parent(), Some(tpl_dir.as_path()), "escaped for {url}");
            let fname = dest.file_name().unwrap().to_str().unwrap();
            assert!(!fname.contains('/'));
            assert!(!fname.contains('\\'));
            assert_ne!(fname, ".");
            assert_ne!(fname, "..");
        }

        // Malformed percent encoding must fail instead of falling back silently.
        assert!(sanitize_template_dest(&tpl_dir, "https://example.com/bad%ZZname").is_err());
        assert!(sanitize_template_dest(&tpl_dir, "https://example.com/bad%2").is_err());
    }

    #[test]
    fn toml_edit_handles_control_chars_cr_quotes_and_preserves_comments() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        let initial = "# User header comment\n[config]\n\n#lucid-off# [templates.old]\n#lucid-off# input_path = '~/old'\n";
        fs::write(&cfg, initial).unwrap();

        let weird_in = "~/tpl\rwith'quotes\"and\x07ctrl";
        let weird_out = "~/out\r\n#notacomment";
        let weird_hook = "echo \"hi\" 'there'\r\n# done";

        let updated =
            add_template_to_toml(initial, "my-tpl", weird_in, weird_out, weird_hook).unwrap();
        write_cfg_text_at(&cfg, &updated).unwrap();

        let saved = fs::read_to_string(&cfg).unwrap();
        assert!(saved.contains("# User header comment"));
        assert!(saved.contains("#lucid-off# [templates.old]"));
        assert!(tmp.path().join("config.toml.lucid-backup").is_file());

        // Round-trip through toml_edit parser AND our matugen parser.
        let doc = saved.parse::<toml_edit::DocumentMut>().unwrap();
        let tbl = doc["templates"]["my-tpl"].as_table().unwrap();
        assert_eq!(tbl["input_path"].as_str().unwrap(), weird_in);
        assert_eq!(tbl["output_path"].as_str().unwrap(), weird_out);
        assert_eq!(tbl["post_hook"].as_str().unwrap(), weird_hook);

        let parsed = parse_matugen_templates(&saved);
        let my_tpl = parsed.iter().find(|t| t.name == "my-tpl").unwrap();
        assert_eq!(my_tpl.input_path, weird_in);
        assert_eq!(my_tpl.output_path, weird_out);
        assert_eq!(my_tpl.post_hook, weird_hook);
    }
}
