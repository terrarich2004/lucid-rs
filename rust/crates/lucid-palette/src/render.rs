//! Native parallel Matugen template renderer (`render-templates`) replacing `render-templates.sh`.

use crate::cli::apply_scheme_app_surfaces;
use lucid_core::{
    atomic_write_bytes_opts, atomic_write_text_opts, expand_tilde_path, explain_matugen_error,
    flock_exclusive, home_dir, which_exe,
};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use toml_edit::{DocumentMut, Item, Table};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const USAGE: &str = "usage: render-templates.sh <colours.json> <dark|light> <source> [--skip <output>]...\n       render-templates.sh <colours.json> <dark|light> <source> --only-output <output>\n       render-templates.sh --again [--only <name>]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemplateSpec {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) input_path: String,
    pub(crate) output_path: String,
    pub(crate) raw_block: String,
}

#[derive(Debug, Clone)]
struct RenderOutcome {
    name: String,
    output: String,
    state: &'static str,
    error: String,
    wrote_hypr: bool,
    wrote_gtk: bool,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn parse_toml_section_name(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let after_open = trimmed.trim_start_matches('[').trim_start();
    let header = match after_open.find(']') {
        Some(idx) => &after_open[..idx],
        None => after_open,
    };
    let rest = header.strip_prefix("templates")?;
    let after_dot = rest.trim_start().strip_prefix('.')?.trim_start();
    if let Some(inner) = after_dot.strip_prefix('"') {
        let end = inner.find('"').unwrap_or(inner.len());
        return Some(inner[..end].to_owned());
    }
    if let Some(inner) = after_dot.strip_prefix('\'') {
        let end = inner.find('\'').unwrap_or(inner.len());
        return Some(inner[..end].to_owned());
    }
    let end = after_dot.find([' ', '\t', '.']).unwrap_or(after_dot.len());
    Some(after_dot[..end].to_owned())
}

fn extract_toml_string_val(line: &str) -> Option<String> {
    let (_, rhs) = line.split_once('=')?;
    let v = rhs.trim_start();
    if let Some(inner) = v.strip_prefix('\'') {
        let end = inner.find('\'').unwrap_or(inner.len());
        return Some(inner[..end].to_owned());
    }
    if let Some(inner) = v.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '"' {
                break;
            }
            if c == '\\'
                && let Some(esc) = chars.next()
            {
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                continue;
            }
            out.push(c);
        }
        return Some(out);
    }
    None
}

fn split_matugen_config_toml_edit(text: &str) -> Option<(String, Vec<TemplateSpec>)> {
    let mut doc = text.parse::<DocumentMut>().ok()?;
    let templates_item = doc.remove("templates");
    let has_config = doc
        .get("config")
        .and_then(Item::as_table)
        .is_some_and(|t| !t.is_implicit());
    let mut common = doc.to_string();
    if !has_config {
        common = format!("[config]\n{common}");
    }

    let mut templates = Vec::new();
    if let Some(t_table) = templates_item.as_ref().and_then(Item::as_table) {
        for (idx, (name, item)) in t_table.iter().enumerate() {
            let mut input_path = String::new();
            let mut output_path = String::new();
            if let Some(sub) = item.as_table_like() {
                if let Some(v) = sub.get("input_path").and_then(Item::as_str) {
                    input_path = v.to_owned();
                }
                if let Some(v) = sub.get("output_path").and_then(Item::as_str) {
                    output_path = v.to_owned();
                }
            }
            let mut tdoc = DocumentMut::new();
            let mut wrapper = Table::new();
            wrapper.set_implicit(true);
            if let Some((orig_key, _)) = t_table.get_key_value(name) {
                wrapper.insert_formatted(orig_key, item.clone());
            } else {
                wrapper.insert(name, item.clone());
            }
            tdoc.insert("templates", Item::Table(wrapper));
            let mut raw_block = tdoc.to_string();
            if !raw_block.ends_with('\n') {
                raw_block.push('\n');
            }
            templates.push(TemplateSpec {
                index: idx + 1,
                name: name.to_owned(),
                input_path,
                output_path,
                raw_block,
            });
        }
    }
    Some((common, templates))
}

/// Split `~/.config/matugen/config.toml` into `(common_toml, templates)` matching `render-templates.sh`.
#[must_use]
pub(crate) fn split_matugen_config(text: &str) -> (String, Vec<TemplateSpec>) {
    if let Some(parsed) = split_matugen_config_toml_edit(text) {
        return parsed;
    }

    let mut common = String::new();
    let mut templates: Vec<TemplateSpec> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut cur: Option<usize> = None;

    for line in text.split_inclusive('\n') {
        let no_cr = line.strip_suffix('\n').unwrap_or(line);
        let clean = no_cr.strip_suffix('\r').unwrap_or(no_cr);
        let t = clean.trim_start();
        if t.starts_with('[') {
            if let Some(name) = parse_toml_section_name(clean) {
                if let Some(&idx) = by_name.get(&name) {
                    cur = Some(idx);
                } else {
                    let idx = templates.len();
                    by_name.insert(name.clone(), idx);
                    templates.push(TemplateSpec {
                        index: idx + 1,
                        name,
                        input_path: String::new(),
                        output_path: String::new(),
                        raw_block: String::new(),
                    });
                    cur = Some(idx);
                }
            } else {
                cur = None;
            }
        }

        if let Some(idx) = cur {
            templates[idx].raw_block.push_str(line);
            if !line.ends_with('\n') {
                templates[idx].raw_block.push('\n');
            }
            if let Some((lhs, _)) = clean.split_once('=') {
                let key = lhs.trim();
                if key == "input_path"
                    && let Some(val) = extract_toml_string_val(clean)
                {
                    templates[idx].input_path = val;
                } else if key == "output_path"
                    && let Some(val) = extract_toml_string_val(clean)
                {
                    templates[idx].output_path = val;
                }
            }
        } else {
            common.push_str(line);
            if !line.ends_with('\n') {
                common.push('\n');
            }
        }
    }

    let has_config = common
        .lines()
        .any(|l| l.trim_start().starts_with("[config]"));
    if !has_config {
        common = format!("[config]\n{common}");
    }
    (common, templates)
}

fn resolve_matugen_path(raw: &str, cfg_dir: &Path) -> PathBuf {
    let expanded = expand_tilde_path(raw);
    if expanded.is_absolute() {
        expanded
    } else {
        cfg_dir.join(expanded)
    }
}

fn create_exclusive_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = base.join(format!("{prefix}-{pid}-{seq}"));
        match DirBuilder::new().mode(0o700).create(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "failed to create unique temp directory",
    ))
}

struct ParsedArgs {
    again: bool,
    only: String,
    only_output: String,
    colours: String,
    mode: String,
    source: String,
    skip: Vec<String>,
}

fn parse_render_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut again = false;
    let mut idx;
    let mut colours = String::new();
    let mut mode = String::new();
    let mut source = String::new();

    if args.first().map(String::as_str) == Some("--again") {
        again = true;
        idx = 1;
    } else {
        if args.len() < 3 {
            return Err(USAGE.to_owned());
        }
        colours = args[0].clone();
        mode = args[1].clone();
        source = args[2].clone();
        idx = 3;
    }

    let mut only = String::new();
    let mut only_output = String::new();
    let mut skip = Vec::new();

    while idx < args.len() {
        match args[idx].as_str() {
            "--skip" => {
                if idx + 1 >= args.len() || again {
                    return Err(USAGE.to_owned());
                }
                skip.push(
                    expand_tilde_path(&args[idx + 1])
                        .to_string_lossy()
                        .into_owned(),
                );
                idx += 2;
            }
            "--only" => {
                if idx + 1 >= args.len() || !again {
                    return Err(USAGE.to_owned());
                }
                only = args[idx + 1].clone();
                idx += 2;
            }
            "--only-output" => {
                if idx + 1 >= args.len() || again {
                    return Err(USAGE.to_owned());
                }
                only_output = expand_tilde_path(&args[idx + 1])
                    .to_string_lossy()
                    .into_owned();
                idx += 2;
            }
            _ => return Err(USAGE.to_owned()),
        }
    }

    Ok(ParsedArgs {
        again,
        only,
        only_output,
        colours,
        mode,
        source,
        skip,
    })
}

struct RenderInputs {
    colours_path: PathBuf,
    mode: String,
    source: String,
    skip: Vec<String>,
    prev_state: Option<Value>,
}

fn load_render_inputs(
    parsed: &ParsedArgs,
    state_path: &Path,
    kept_path: &Path,
) -> Result<RenderInputs, String> {
    let mut colours_path = PathBuf::from(&parsed.colours);
    let mut mode = parsed.mode.clone();
    let mut source = parsed.source.clone();
    let mut skip = parsed.skip.clone();
    let mut prev_state: Option<Value> = None;

    if parsed.again {
        if !kept_path.is_file() || !state_path.is_file() {
            return Err("nothing rendered yet to render again".to_owned());
        }
        let raw_state = fs::read_to_string(state_path)
            .map_err(|_| format!("cannot read {}", state_path.display()))?;
        let state_val = serde_json::from_str::<Value>(&raw_state)
            .map_err(|_| format!("invalid {}", state_path.display()))?;
        colours_path = kept_path.to_path_buf();
        mode = state_val
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("dark")
            .to_owned();
        source = state_val
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        skip = state_val
            .get("skip")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        prev_state = Some(state_val);
    }

    if mode != "dark" && mode != "light" {
        return Err(format!("mode must be dark or light (got: {mode})"));
    }
    if !colours_path.is_file() {
        return Err(format!("no colours at {}", colours_path.display()));
    }

    if !parsed.again && parsed.only_output.is_empty() {
        let raw_colours = fs::read(&colours_path)
            .map_err(|_| format!("cannot read {}", colours_path.display()))?;
        atomic_write_bytes_opts(kept_path, &raw_colours, None, false)
            .map_err(|e| format!("cannot write {}: {e}", kept_path.display()))?;
        colours_path = kept_path.to_path_buf();
    }

    Ok(RenderInputs {
        colours_path,
        mode,
        source,
        skip,
        prev_state,
    })
}

fn prepare_apps_palette(colours_path: &Path, mode: &str, work_dir: &Path) -> PathBuf {
    if mode == "light" {
        let apps_tmp = work_dir.join("apps.json");
        let applied = fs::read_to_string(colours_path)
            .map_err(|e| e.to_string())
            .and_then(|s| apply_scheme_app_surfaces(&s))
            .and_then(|out| fs::write(&apps_tmp, out.as_bytes()).map_err(|e| e.to_string()));
        if applied.is_ok() {
            return apps_tmp;
        }
        eprintln!("warning: could not build the apps' light surfaces");
    }
    colours_path.to_path_buf()
}

#[allow(clippy::too_many_arguments)]
fn execute_renders(
    selected: &[&TemplateSpec],
    common_toml: &str,
    cfg_dir: &Path,
    skip: &[String],
    colours_path: &Path,
    apps_path: &Path,
    mode: &str,
    shell_out: &Path,
    hypr_dir: &Path,
    gtk4_dir: &Path,
    pid: u32,
) -> Vec<RenderOutcome> {
    let run = |t: &TemplateSpec| {
        render_one(
            t,
            common_toml,
            cfg_dir,
            skip,
            colours_path,
            apps_path,
            mode,
            shell_out,
            hypr_dir,
            gtk4_dir,
            pid,
        )
    };
    if selected.len() <= 1 {
        return selected.iter().map(|t| run(t)).collect();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 6))
        .unwrap_or(4)
        .min(selected.len());
    if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
        pool.install(|| selected.par_iter().map(|t| run(t)).collect())
    } else {
        selected.iter().map(|t| run(t)).collect()
    }
}

fn persist_and_reload(
    parsed: &ParsedArgs,
    inputs: &RenderInputs,
    outcomes: &[RenderOutcome],
    state_path: &Path,
) -> i32 {
    let failed: Vec<&str> = outcomes
        .iter()
        .filter(|o| o.state == "failed")
        .map(|o| o.name.as_str())
        .collect();

    if !parsed.only_output.is_empty() {
        return if failed.is_empty() { 0 } else { 2 };
    }

    if !parsed.only.is_empty() && outcomes.is_empty() {
        eprintln!("error: no template named {}", parsed.only);
        return 1;
    }

    let entries: Vec<Value> = outcomes
        .iter()
        .map(|o| {
            json!({
                "name": o.name,
                "output": o.output,
                "state": o.state,
                "error": o.error,
            })
        })
        .collect();

    let next_state = if !parsed.only.is_empty() {
        let mut root = inputs.prev_state.clone().unwrap_or_else(|| json!({}));
        let new_entry = entries.into_iter().next().unwrap_or_else(|| json!({}));
        let new_name = new_entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(arr) = root.get_mut("templates").and_then(Value::as_array_mut) {
            if let Some(slot) = arr
                .iter_mut()
                .find(|v| v.get("name").and_then(Value::as_str) == Some(&new_name))
            {
                *slot = new_entry;
            } else {
                arr.push(new_entry);
            }
        } else if let Some(obj) = root.as_object_mut() {
            obj.insert("templates".to_owned(), Value::Array(vec![new_entry]));
        }
        root
    } else {
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        json!({
            "time": now_s,
            "source": inputs.source,
            "mode": inputs.mode,
            "skip": inputs.skip,
            "templates": entries,
        })
    };

    if let Ok(json_str) = serde_json::to_string_pretty(&next_state) {
        let _ = atomic_write_text_opts(state_path, &json_str, None, false);
    }

    if outcomes.iter().any(|o| o.wrote_hypr) {
        let _ = Command::new("hyprctl")
            .arg("reload")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    if outcomes.iter().any(|o| o.wrote_gtk)
        && let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        && out.status.success()
    {
        let scheme = String::from_utf8_lossy(&out.stdout)
            .trim()
            .replace('\'', "");
        if !scheme.is_empty() {
            let other = if scheme == "prefer-light" {
                "prefer-dark"
            } else {
                "prefer-light"
            };
            let _ = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", "color-scheme", other])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = Command::new("gsettings")
                .args([
                    "set",
                    "org.gnome.desktop.interface",
                    "color-scheme",
                    &scheme,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    if !failed.is_empty() {
        eprintln!(
            "warning: matugen templates that did not render: {} (see {})",
            failed.join(" "),
            state_path.display()
        );
        let label = if failed.len() == 1 {
            format!("The {} template didn't render", failed[0])
        } else {
            format!("{} templates didn't render", failed.len())
        };
        let _ = Command::new("qs")
            .args(["ipc", "call", "--", "toast", "warn", "alert", &label])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return 2;
    }

    0
}

/// Entrypoint for `lucid-rs render-templates ...`.
pub fn run_render_templates(args: &[String]) -> i32 {
    let home = home_dir();
    let parsed = match parse_render_args(args) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };

    if !which_exe("matugen") {
        eprintln!("error: matugen is required");
        return 1;
    }

    let cfg_path = home.join(".config/matugen/config.toml");
    let cfg_dir = cfg_path.parent().unwrap_or_else(|| Path::new("/"));
    let state_dir = home.join(".cache/lucid");
    let state_path = state_dir.join("templates.json");
    let kept_path = state_dir.join("colours.json");
    let lock_path = state_dir.join("templates.lock");

    if let Err(e) = fs::create_dir_all(&state_dir) {
        eprintln!("error: cannot create {}: {e}", state_dir.display());
        return 1;
    }
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        eprintln!("error: cannot open lock {}", lock_path.display());
        return 1;
    };
    if let Err(e) = flock_exclusive(&lock_file) {
        eprintln!("error: cannot lock {}: {e}", lock_path.display());
        return 1;
    }

    let inputs = match load_render_inputs(&parsed, &state_path, &kept_path) {
        Ok(i) => i,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    let work_dir = match create_exclusive_temp_dir("lucid-render") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: cannot create temp dir: {e}");
            return 1;
        }
    };
    let _work_guard = TempDirGuard(work_dir.clone());

    let apps_path = prepare_apps_palette(&inputs.colours_path, &inputs.mode, &work_dir);

    let (common_toml, templates) = if cfg_path.is_file() {
        match fs::read_to_string(&cfg_path) {
            Ok(txt) => split_matugen_config(&txt),
            Err(_) => ("[config]\n".to_owned(), Vec::new()),
        }
    } else {
        ("[config]\n".to_owned(), Vec::new())
    };

    let selected: Vec<&TemplateSpec> = templates
        .iter()
        .filter(|t| parsed.only.is_empty() || t.name == parsed.only)
        .filter(|t| {
            if parsed.only_output.is_empty() {
                true
            } else {
                resolve_matugen_path(&t.output_path, cfg_dir).to_string_lossy()
                    == parsed.only_output
            }
        })
        .collect();

    let shell_out = home.join(".cache/quickshell/matugen.json");
    let hypr_dir = home.join(".config/hypr");
    let gtk4_dir = home.join(".config/gtk-4.0");
    let pid = std::process::id();

    let outcomes = execute_renders(
        &selected,
        &common_toml,
        cfg_dir,
        &inputs.skip,
        &inputs.colours_path,
        &apps_path,
        &inputs.mode,
        &shell_out,
        &hypr_dir,
        &gtk4_dir,
        pid,
    );

    persist_and_reload(&parsed, &inputs, &outcomes, &state_path)
}

#[allow(clippy::too_many_arguments)]
fn render_one(
    t: &TemplateSpec,
    common_toml: &str,
    cfg_dir: &Path,
    skip: &[String],
    colours_path: &Path,
    apps_path: &Path,
    mode: &str,
    shell_out: &Path,
    hypr_dir: &Path,
    gtk4_dir: &Path,
    pid: u32,
) -> RenderOutcome {
    let out_path = resolve_matugen_path(&t.output_path, cfg_dir);
    let out_str = out_path.to_string_lossy().into_owned();
    let in_path = resolve_matugen_path(&t.input_path, cfg_dir);

    if skip.iter().any(|s| s == &out_str) {
        return RenderOutcome {
            name: t.name.clone(),
            output: out_str,
            state: "skipped",
            error: String::new(),
            wrote_hypr: false,
            wrote_gtk: false,
        };
    }

    if !in_path.is_file() {
        return RenderOutcome {
            name: t.name.clone(),
            output: out_str,
            state: "failed",
            error: format!("no template at {}", in_path.display()),
            wrote_hypr: false,
            wrote_gtk: false,
        };
    }

    let one_path = cfg_dir.join(format!(".lucid-template-{pid}-{}.toml", t.index));
    let mut one_toml = String::with_capacity(common_toml.len() + t.raw_block.len());
    one_toml.push_str(common_toml);
    one_toml.push_str(&t.raw_block);
    if let Err(e) = fs::write(&one_path, one_toml.as_bytes()) {
        return RenderOutcome {
            name: t.name.clone(),
            output: out_str,
            state: "failed",
            error: format!("cannot write temp config: {e}"),
            wrote_hypr: false,
            wrote_gtk: false,
        };
    }
    let _guard = TempFileGuard(one_path.clone());

    let src = if out_path == shell_out {
        colours_path
    } else {
        apps_path
    };

    let out = Command::new("matugen")
        .arg("-c")
        .arg(&one_path)
        .arg("json")
        .arg(src)
        .arg("-m")
        .arg(mode)
        .stdin(Stdio::null())
        .output();

    match out {
        Ok(res) if res.status.success() => RenderOutcome {
            name: t.name.clone(),
            output: out_str,
            state: "ok",
            error: String::new(),
            wrote_hypr: out_path.starts_with(hypr_dir),
            wrote_gtk: out_path.starts_with(gtk4_dir),
        },
        Ok(res) => {
            let mut combined = String::from_utf8_lossy(&res.stdout).into_owned();
            if !res.stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&String::from_utf8_lossy(&res.stderr));
            }
            RenderOutcome {
                name: t.name.clone(),
                output: out_str,
                state: "failed",
                error: explain_matugen_error(&combined),
                wrote_hypr: false,
                wrote_gtk: false,
            }
        }
        Err(e) => RenderOutcome {
            name: t.name.clone(),
            output: out_str,
            state: "failed",
            error: e.to_string(),
            wrote_hypr: false,
            wrote_gtk: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::merge_scheme_values;

    #[test]
    fn splits_matugen_config_and_nested_sections() {
        let cfg = r#"
# header comment
custom_key = "val"

[templates.kitty]
input_path = '~/.config/matugen/templates/kitty.conf'
output_path = "~/.config/kitty/colors.conf"

[templates."my theme".sub]
extra = true

[templates."my theme"]
input_path = "a.tpl"
output_path = 'b.out'
"#;
        let (common, templates) = split_matugen_config(cfg);
        assert!(common.starts_with("[config]\n"));
        assert!(common.contains("custom_key = \"val\""));
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].name, "kitty");
        assert_eq!(
            templates[0].input_path,
            "~/.config/matugen/templates/kitty.conf"
        );
        assert_eq!(templates[0].output_path, "~/.config/kitty/colors.conf");
        assert_eq!(templates[1].name, "my theme");
        assert_eq!(templates[1].input_path, "a.tpl");
        assert_eq!(templates[1].output_path, "b.out");
        assert!(
            templates[1]
                .raw_block
                .contains("[templates.\"my theme\".sub]")
        );
    }

    #[test]
    fn explains_matugen_ansi_box_errors() {
        let sample = "\x1b[31m  ╭─[ /home/u/.config/matugen/templates/test.css:14:5 ]\x1b[0m\n\
                      \x1b[31m  ╰── unexpected identifier `foo`\x1b[0m\n";
        assert_eq!(
            explain_matugen_error(sample),
            "line 14: unexpected identifier `foo`"
        );
        assert_eq!(
            explain_matugen_error("Error: missing template field\n"),
            "missing template field"
        );
        assert_eq!(explain_matugen_error("unknown failure"), "matugen failed");
    }

    #[test]
    fn splits_matugen_config_with_escaped_strings_and_utf8() {
        let cfg = r#"
[config]
wallpaper = false

[templates.kitty]
# comment with 🦀 emoji
input_path = "a\"b.tpl" # inline comment
output_path = 'c#d.out'
"#;
        let (common, templates) = split_matugen_config(cfg);
        assert!(common.contains("[config]"));
        assert!(common.contains("wallpaper = false"));
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "kitty");
        assert_eq!(templates[0].input_path, "a\"b.tpl");
        assert_eq!(templates[0].output_path, "c#d.out");
    }

    #[test]
    fn merge_scheme_overlays_palette_colors_accurately() {
        let scheme = json!({
            "colors": {
                "primary": {"dark": {"color": "#111111"}}
            }
        });
        let palette = json!({
            "primary": "#abcdef",
            "surface": "#123456",
            "name": "not-a-hex"
        });
        let merged = merge_scheme_values(scheme, &palette, "light", "/tmp/wall.png").unwrap();
        assert_eq!(merged["mode"], "light");
        assert_eq!(merged["is_dark_mode"], false);
        assert_eq!(merged["image"], "/tmp/wall.png");
        assert_eq!(merged["colors"]["primary"]["dark"]["color"], "#abcdef");
        assert_eq!(merged["colors"]["surface"]["light"]["color"], "#123456");
        assert!(merged["colors"].get("name").is_none());
    }

    #[test]
    fn exclusive_temp_dir_has_0700_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = create_exclusive_temp_dir("lucid-render-test").unwrap();
        let _guard = TempDirGuard(dir.clone());
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
