//! Pure VDF, XDG Desktop Entry, and Matugen TOML parsers verified via `rust-anything` (`tools-helpers-rs`).

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::collections::HashMap;

const OFF: &str = "#lucid-off# ";
const MAX_VDF_DEPTH: usize = 256;

pub use lucid_core::py_splitlines;

fn is_py_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn starts_with_ci(hay: &str, pfx: &str) -> Option<usize> {
    let mut hc = hay.char_indices();
    let mut end = 0;
    for pc in pfx.chars() {
        let (idx, c) = hc.next()?;
        let (cl, pl) = (c.to_ascii_lowercase(), pc.to_ascii_lowercase());
        if cl != pl && !matches!((c, pl), ('\u{17f}', 's') | ('\u{212a}', 'k')) {
            return None;
        }
        end = idx + c.len_utf8();
    }
    Some(end)
}

/// Parse Valve VDF / `.acf` text into a lowercased-key nested JSON object.
#[must_use]
pub fn parse_vdf(text: &str) -> Value {
    let (mut arena, mut stack, mut key) = (vec![Map::new()], vec![0usize], None::<String>);
    let (bytes, mut i) = (text.as_bytes(), 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let (mut j, mut closed) = (i + 1, false);
                while j < bytes.len() {
                    if bytes[j] == b'\\' {
                        if j + 1 < bytes.len()
                            && bytes[j + 1] != b'\n'
                            && let Some(ch) = text[j + 1..].chars().next()
                        {
                            j += 1 + ch.len_utf8();
                            continue;
                        }
                        break;
                    }
                    if bytes[j] == b'"' {
                        closed = true;
                        break;
                    }
                    let Some(ch) = text[j..].chars().next() else {
                        break;
                    };
                    j += ch.len_utf8();
                }
                if closed {
                    let word = &text[i + 1..j];
                    if let Some(k) = key.take() {
                        if let Some(&top) = stack.last() {
                            arena[top].insert(
                                k.to_lowercase(),
                                Value::String(word.replace("\\\\", "\\")),
                            );
                        }
                    } else {
                        key = Some(word.to_owned());
                    }
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            b'{' => {
                if stack.len() >= MAX_VDF_DEPTH {
                    return Value::Object(Map::new());
                }
                let child = arena.len();
                arena.push(Map::new());
                if let Some(k) = key.take()
                    && let Some(&top) = stack.last()
                {
                    arena[top].insert(k.to_lowercase(), json!(child as u64));
                }
                stack.push(child);
                i += 1;
            }
            b'}' => {
                if stack.len() > 1 {
                    stack.pop();
                }
                key = None;
                i += 1;
            }
            _ => i += 1,
        }
    }
    enum Frame {
        Enter(usize),
        Finish(usize),
    }

    let mut results: Vec<Option<Map<String, Value>>> = vec![None; arena.len()];
    let mut work = vec![Frame::Enter(0)];
    while let Some(frame) = work.pop() {
        match frame {
            Frame::Enter(idx) => {
                work.push(Frame::Finish(idx));
                for v in arena[idx].values() {
                    if let Some(ci) = v.as_u64()
                        && let Some(cidx) = usize::try_from(ci).ok().filter(|&c| c < arena.len())
                    {
                        work.push(Frame::Enter(cidx));
                    }
                }
            }
            Frame::Finish(idx) => {
                let mut out = Map::with_capacity(arena[idx].len());
                for (k, v) in &arena[idx] {
                    let val = if let Some(ci) = v.as_u64()
                        && let Some(cidx) = usize::try_from(ci).ok().filter(|&c| c < arena.len())
                    {
                        Value::Object(results[cidx].take().unwrap_or_default())
                    } else {
                        v.clone()
                    };
                    out.insert(k.clone(), val);
                }
                results[idx] = Some(out);
            }
        }
    }
    results[0]
        .take()
        .map(Value::Object)
        .unwrap_or_else(|| Value::Object(Map::new()))
}

#[must_use]
pub fn vdf_dig<'a>(mut node: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    for &k in keys {
        let obj = node?.as_object()?;
        node = obj.get(&k.to_lowercase());
    }
    node
}

#[must_use]
pub fn vdf_to_int(v: Option<&Value>) -> i64 {
    let Some(v) = v else {
        return 0;
    };
    match v {
        Value::Bool(b) => i64::from(*b),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|x| x as i64))
            .unwrap_or(0),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return 0;
            }
            trimmed.parse::<i64>().unwrap_or(0)
        }
        _ => 0,
    }
}

#[must_use]
pub fn is_steam_tool(title: &str) -> bool {
    for pfx in ["Proton", "SteamVR"] {
        if let Some(end) = starts_with_ci(title, pfx)
            && title[end..].chars().next().is_none_or(|c| !is_py_word(c))
        {
            return true;
        }
    }
    starts_with_ci(title, "Steam Linux Runtime").is_some()
        || starts_with_ci(title, "Steamworks Common Redistributables").is_some()
}

/// Parse the `[Desktop Entry]` group (unlocalized keys only, first key wins).
#[must_use]
pub fn desktop_entry(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut inside = false;
    for line in py_splitlines(text) {
        let s = line.trim();
        if s.starts_with('[') {
            inside = s == "[Desktop Entry]";
            continue;
        }
        if !inside || s.is_empty() || s.starts_with('#') {
            continue;
        }
        let Some((k_raw, v_raw)) = s.split_once('=') else {
            continue;
        };
        let k = k_raw.trim();
        if !k.contains('[') {
            out.entry(k.to_owned())
                .or_insert_with(|| v_raw.trim().to_owned());
        }
    }
    out
}

#[must_use]
pub fn desktop_truthy(v: &str) -> bool {
    v.trim().eq_ignore_ascii_case("true")
}

#[must_use]
pub fn desktop_applies(e: &HashMap<String, String>, desktops: &[String]) -> (bool, String) {
    let mine: Vec<String> = desktops.iter().map(|d| d.to_lowercase()).collect();
    if let Some(only_raw) = e.get("OnlyShowIn") {
        let only: Vec<&str> = only_raw.split(';').filter(|x| !x.is_empty()).collect();
        if !only.is_empty() && !only.iter().any(|d| mine.contains(&d.to_lowercase())) {
            return (false, format!("only {}", only.join(", ")));
        }
    }
    if let Some(nots_raw) = e.get("NotShowIn") {
        let nots: Vec<&str> = nots_raw.split(';').filter(|x| !x.is_empty()).collect();
        if nots.iter().any(|d| mine.contains(&d.to_lowercase())) {
            return (false, format!("not for {}", nots.join(", ")));
        }
    }
    if e.get("X-systemd-skip").is_some_and(|v| desktop_truthy(v)) {
        return (false, "systemd starts it itself".to_owned());
    }
    (true, String::new())
}

#[must_use]
pub fn desktop_program(e: &HashMap<String, String>) -> String {
    let exec_raw = e.get("Exec").map(String::as_str).unwrap_or("");
    let words: Vec<&str> = exec_raw
        .split_whitespace()
        .filter(|w| !w.starts_with('%'))
        .collect();
    let mut idx = 0usize;
    while idx < words.len() && (words[idx] == "env" || words[idx].contains('=')) {
        idx += 1;
    }
    words.get(idx).copied().unwrap_or("").to_owned()
}

#[must_use]
pub fn toml_value(line: &str) -> String {
    let trimmed = line.trim();
    if let Ok(doc) = trimmed.parse::<toml_edit::DocumentMut>()
        && let Some((_, item)) = doc.iter().next()
        && let Some(s) = item.as_str()
    {
        return s.to_owned();
    }
    let s = line.trim_start();
    let klen: usize = s
        .chars()
        .take_while(|&c| is_py_word(c) || c == '.' || c == '-')
        .map(char::len_utf8)
        .sum();
    let Some(rest) = (klen > 0)
        .then(|| s[klen..].trim_start())
        .and_then(|x| x.strip_prefix('='))
    else {
        return String::new();
    };
    let rest = rest.trim_start();
    let mut chars = rest.chars();
    let Some(quote) = chars.next().filter(|&q| q == '\'' || q == '"') else {
        return String::new();
    };
    chars
        .as_str()
        .split('\n')
        .next()
        .and_then(|l| l.split_once(quote))
        .map_or(String::new(), |(v, _)| v.to_owned())
}

fn match_header(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !s.starts_with('[') {
        return None;
    }
    if let Ok(doc) = s.parse::<toml_edit::DocumentMut>()
        && let Some((k, item)) = doc.iter().next()
    {
        if let Some(sub) = item.as_table()
            && let Some((sub_k, _)) = sub.iter().next()
        {
            return Some(format!("{k}.{sub_k}"));
        }
        return Some(k.to_owned());
    }
    let after_open = s.strip_prefix('[')?;
    let after_open2 = after_open.strip_prefix('[').unwrap_or(after_open);
    let body_start = after_open2.trim_start();
    let close_pos = body_start.find(']')?;
    let key = body_start[..close_pos].trim_end();
    let after_close = &body_start[close_pos + 1..];
    let after_close2 = after_close.strip_prefix(']').unwrap_or(after_close);
    let tail = after_close2.trim_start();
    if tail.is_empty() || (tail.starts_with('#') && !tail.contains('\n')) {
        Some(key.to_owned())
    } else {
        None
    }
}

fn match_template_key(key: &str) -> Option<String> {
    let rest = key.strip_prefix("templates")?;
    let rest = rest.trim_start().strip_prefix('.')?.trim_start();
    if let Some((quoted, _)) = rest.strip_prefix('"').and_then(|a| a.split_once('"')) {
        return Some(quoted.to_owned());
    }
    if let Some((quoted, _)) = rest.strip_prefix('\'').and_then(|a| a.split_once('\'')) {
        return Some(quoted.to_owned());
    }
    let tok: String = rest
        .chars()
        .take_while(|&c| c != '.' && !c.is_whitespace())
        .collect();
    if tok.is_empty() { None } else { Some(tok) }
}

fn match_field_key(raw: &str) -> Option<&'static str> {
    let s = raw.trim_start();
    ["input_path", "output_path", "post_hook"]
        .into_iter()
        .find(|&field| {
            s.strip_prefix(field)
                .is_some_and(|after| after.trim_start().starts_with('='))
        })
}

#[derive(Clone, Default)]
pub struct MatugenTemplate {
    pub name: String,
    pub enabled: bool,
    pub input_path: String,
    pub output_path: String,
    pub post_hook: String,
}

#[derive(Clone, Default)]
pub struct MatugenBlock {
    pub is_template: bool,
    pub name: String,
    pub enabled: bool,
    pub start: usize,
    pub end: usize,
    pub input_path: String,
    pub output_path: String,
    pub post_hook: String,
}

fn collect_toml_block_fields(tbl: &toml_edit::Table, b: &mut MatugenBlock) {
    for (k, v) in tbl.iter() {
        match k {
            "input_path" => {
                if let Some(s) = v.as_str() {
                    b.input_path = s.to_owned();
                }
            }
            "output_path" => {
                if let Some(s) = v.as_str() {
                    b.output_path = s.to_owned();
                }
            }
            "post_hook" => {
                if let Some(s) = v.as_str() {
                    b.post_hook = s.to_owned();
                }
            }
            _ => {
                if let Some(sub) = v.as_table() {
                    collect_toml_block_fields(sub, b);
                }
            }
        }
    }
}

#[must_use]
pub fn parse_matugen_blocks(text: &str) -> (Vec<String>, Vec<MatugenBlock>) {
    let lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    let mut blocks = Vec::new();
    let mut cur = MatugenBlock {
        enabled: true,
        ..Default::default()
    };
    for (i, line) in lines.iter().enumerate() {
        let off = line.starts_with(OFF);
        let raw = line.strip_prefix(OFF).unwrap_or(line);
        let Some(key) = match_header(raw) else {
            continue;
        };
        cur.end = i;
        blocks.push(cur);
        let tname = match_template_key(&key);
        cur = MatugenBlock {
            is_template: tname.is_some(),
            name: tname.unwrap_or(key),
            enabled: !off,
            start: i,
            ..Default::default()
        };
    }
    cur.end = lines.len();
    blocks.push(cur);

    for b in &mut blocks {
        if !b.is_template {
            continue;
        }
        let block_text: String = lines[b.start..b.end]
            .iter()
            .map(|l| l.strip_prefix(OFF).unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(doc) = block_text.parse::<toml_edit::DocumentMut>() {
            collect_toml_block_fields(doc.as_table(), b);
            continue;
        }
        for line in &lines[b.start..b.end] {
            let raw = line.strip_prefix(OFF).unwrap_or(line);
            if let Some(fk) = match_field_key(raw) {
                let v = toml_value(raw);
                match fk {
                    "input_path" => b.input_path = v,
                    "output_path" => b.output_path = v,
                    "post_hook" => b.post_hook = v,
                    _ => {}
                }
            }
        }
    }
    (lines, blocks)
}

#[must_use]
pub fn parse_matugen_templates(text: &str) -> Vec<MatugenTemplate> {
    let (_, blocks) = parse_matugen_blocks(text);
    let mut order = Vec::new();
    let mut seen: HashMap<String, MatugenBlock> = HashMap::new();
    for b in blocks {
        if !b.is_template {
            continue;
        }
        if let Some(prev) = seen.get_mut(&b.name) {
            if prev.input_path.is_empty() {
                prev.input_path = b.input_path;
            }
            if prev.output_path.is_empty() {
                prev.output_path = b.output_path;
            }
            if prev.post_hook.is_empty() {
                prev.post_hook = b.post_hook;
            }
        } else {
            order.push(b.name.clone());
            seen.insert(b.name.clone(), b);
        }
    }

    order
        .into_iter()
        .filter_map(|name| {
            let b = seen.remove(&name)?;
            Some(MatugenTemplate {
                name: b.name,
                enabled: b.enabled,
                input_path: b.input_path,
                output_path: b.output_path,
                post_hook: b.post_hook,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vdf_and_tools() {
        let raw = r#"
"AppState"
{
    "appid" "108600"
    "name"  "Project \"Zomboid\" \\Test"
    "StateFlags" "4"
}
"#;
        let vdf = parse_vdf(raw);
        let st = vdf_dig(Some(&vdf), &["AppState"]).unwrap();
        assert_eq!(st["appid"], "108600");
        assert_eq!(st["name"], "Project \\\"Zomboid\\\" \\Test");
        assert_eq!(vdf_to_int(st.get("stateflags")), 4);
        assert!(is_steam_tool("Proton Experimental"));
        assert!(!is_steam_tool("Hades II"));
    }

    #[test]
    fn parses_matugen_commented_templates() {
        let toml = "[config]\n\n#lucid-off# [templates.'kitty']\n#lucid-off# input_path = '~/a'\n[templates.kitty.extra]\noutput_path = '~/b'\n";
        let tpls = parse_matugen_templates(toml);
        assert_eq!(tpls.len(), 1);
        assert!(!tpls[0].enabled);
        assert_eq!(tpls[0].input_path, "~/a");
        assert_eq!(tpls[0].output_path, "~/b");
    }

    #[test]
    fn vdf_trailing_backslash_does_not_panic() {
        let vdf = parse_vdf("\"k\" \"unterminated\\");
        assert!(vdf.is_object());
        let vdf2 = parse_vdf("\"k\" \"ok\" \"bad\" \"\\");
        assert_eq!(vdf2["k"], "ok");
    }

    #[test]
    fn vdf_deeply_nested_braces_do_not_stack_overflow() {
        let mut deep_keyed = String::new();
        for _ in 0..2000 {
            deep_keyed.push_str("\"a\" { ");
        }
        for _ in 0..2000 {
            deep_keyed.push_str("} ");
        }
        let v1 = parse_vdf(&deep_keyed);
        assert!(v1.is_object());

        let deep_bare = "{".repeat(2000) + &"}".repeat(2000);
        let v2 = parse_vdf(&deep_bare);
        assert!(v2.is_object());
    }
}
