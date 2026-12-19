//! GitHub contribution calendar fetcher & parser matching `github-contributions.py` 1:1.

use jiff::Zoned;
use lucid_core::{atomic_write_text, home_dir};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn valid_github_user(user: &str) -> bool {
    let bytes = user.as_bytes();
    if bytes.is_empty() || bytes.len() > 39 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    let mut prev_dash = false;
    for &b in bytes {
        if b == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if b.is_ascii_alphanumeric() {
            prev_dash = false;
        } else {
            return false;
        }
    }
    true
}

fn cache_path(user: &str) -> PathBuf {
    let base = env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("lucid")
        .join(format!("github-{}.json", user.to_ascii_lowercase()))
}

fn parse_xml_fragment(raw: &str) -> Option<roxmltree::Document<'_>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    roxmltree::Document::parse(trimmed).ok()
}

fn collect_element_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut text = String::new();
    for d in node.descendants() {
        if let Some(t) = d.text() {
            text.push_str(t);
        }
    }
    text
}

fn parse_contributions_doc(doc: &roxmltree::Document<'_>) -> Vec<(String, u64, u8)> {
    let mut counts: HashMap<String, u64> = HashMap::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "tool-tip"
            && let Some(target) = node.attribute("for")
        {
            let text = collect_element_text(node);
            let count = parse_leading_count(&text).unwrap_or(0);
            counts.insert(target.to_owned(), count);
        }
    }

    let mut days: BTreeMap<String, (u64, u8)> = BTreeMap::new();
    for node in doc.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if (tag == "td" || tag == "rect")
            && let Some(date) = node.attribute("data-date")
            && is_yyyy_mm_dd(date)
        {
            let count = node
                .attribute("id")
                .and_then(|id| counts.get(id).copied())
                .or_else(|| {
                    node.attribute("data-count")
                        .and_then(|c| c.trim().parse::<u64>().ok())
                })
                .unwrap_or(0);
            let level = node
                .attribute("data-level")
                .and_then(|lv| {
                    if lv.len() == 1 && lv.as_bytes()[0].is_ascii_digit() {
                        lv.parse::<u8>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            days.insert(date.to_owned(), (count, level));
        }
    }
    days.into_iter().map(|(d, (n, lv))| (d, n, lv)).collect()
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn html_tag_to_xml(tag: &str, tag_name: &str) -> String {
    let clean = tag.replace("&nbsp;", "&#160;");
    if clean.trim_end().ends_with("/>") {
        clean
    } else if let Some(prefix) = clean.strip_suffix('>') {
        format!("{prefix}></{tag_name}>")
    } else {
        clean
    }
}

fn parse_leading_count(raw: &str) -> Option<u64> {
    let s = raw.trim_start();
    let digits_end = s
        .find(|c: char| !c.is_ascii_digit() && c != ',')
        .unwrap_or(s.len());
    let num_part = &s[..digits_end];
    if num_part.is_empty() || !num_part.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let after = s[digits_end..].trim_start();
    let ws_before = s.len() - digits_end - after.len();
    if ws_before == 0 {
        return None;
    }
    // Check word "contribution" or "contributions" followed by word boundary
    let rest_word = after
        .strip_prefix("contributions")
        .or_else(|| after.strip_prefix("contribution"))?;
    if rest_word
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    num_part.replace(',', "").parse::<u64>().ok()
}

pub fn parse_contributions(page: &str) -> Vec<(String, u64, u8)> {
    if let Some(doc) = parse_xml_fragment(page) {
        return parse_contributions_doc(&doc);
    }
    let wrapped = format!("<root>{}</root>", page.replace("&nbsp;", "&#160;"));
    if let Some(doc) = parse_xml_fragment(&wrapped) {
        return parse_contributions_doc(&doc);
    }

    // Real-world GitHub HTML5 documents contain non-XML elements elsewhere on the page;
    // extract individual `<tool-tip>...</tool-tip>` and `<td>`/`<rect>` fragments and parse each via `roxmltree`.
    let mut counts: HashMap<String, u64> = HashMap::new();
    let mut pos = 0usize;
    while let Some(start) = page[pos..].find("<tool-tip") {
        let tag_start = pos + start;
        let next_after_name = tag_start + "<tool-tip".len();
        if page[next_after_name..]
            .chars()
            .next()
            .is_some_and(|c| !c.is_ascii_whitespace() && c != '>')
        {
            pos = next_after_name;
            continue;
        }
        let Some(tag_end) = find_tag_end(page, next_after_name) else {
            break;
        };
        let body_start = tag_end + 1;
        let Some(close_rel) = page[body_start..].find("</tool-tip>") else {
            pos = body_start;
            continue;
        };
        let frag_end = body_start + close_rel + "</tool-tip>".len();
        let frag = page[tag_start..frag_end].replace("&nbsp;", "&#160;");
        if let Some(doc) = parse_xml_fragment(&frag)
            && let Some(node) = doc.descendants().find(|n| n.has_tag_name("tool-tip"))
            && let Some(target) = node.attribute("for")
        {
            let text = collect_element_text(node);
            let count = parse_leading_count(&text).unwrap_or(0);
            counts.insert(target.to_owned(), count);
        }
        pos = frag_end;
    }

    let mut days: BTreeMap<String, (u64, u8)> = BTreeMap::new();
    for tag_name in ["td", "rect"] {
        let open_pat = format!("<{tag_name}");
        pos = 0;
        while let Some(start) = page[pos..].find(&open_pat) {
            let tag_start = pos + start;
            let next_after_name = tag_start + open_pat.len();
            if page[next_after_name..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_ascii_whitespace() && c != '>' && c != '/')
            {
                pos = next_after_name;
                continue;
            }
            let Some(tag_end) = find_tag_end(page, next_after_name) else {
                break;
            };
            let xml_frag = html_tag_to_xml(&page[tag_start..=tag_end], tag_name);
            if let Some(doc) = parse_xml_fragment(&xml_frag)
                && let Some(node) = doc.descendants().find(|n| n.has_tag_name(tag_name))
                && let Some(date) = node.attribute("data-date")
                && is_yyyy_mm_dd(date)
            {
                let count = node
                    .attribute("id")
                    .and_then(|id| counts.get(id).copied())
                    .or_else(|| {
                        node.attribute("data-count")
                            .and_then(|c| c.trim().parse::<u64>().ok())
                    })
                    .unwrap_or(0);
                let level = node
                    .attribute("data-level")
                    .and_then(|lv| {
                        if lv.len() == 1 && lv.as_bytes()[0].is_ascii_digit() {
                            lv.parse::<u8>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                days.insert(date.to_owned(), (count, level));
            }
            pos = tag_end + 1;
        }
    }

    days.into_iter().map(|(d, (n, lv))| (d, n, lv)).collect()
}

fn is_yyyy_mm_dd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn extract_total(page: &str) -> Option<u64> {
    let wrapped = format!("<root>{}</root>", page.replace("&nbsp;", "&#160;"));
    if let Some(doc) = parse_xml_fragment(page).or_else(|| parse_xml_fragment(&wrapped))
        && let Some(node) = doc.descendants().find(|n| {
            n.is_element() && n.attribute("id") == Some("js-contribution-activity-description")
        })
    {
        return parse_leading_count(&collect_element_text(node));
    }
    let needle = "id=\"js-contribution-activity-description\"";
    let idx = page.find(needle)?;
    let after_id = &page[idx + needle.len()..];
    let gt = after_id.find('>')?;
    parse_leading_count(&after_id[gt + 1..])
}

pub fn streaks(days: &[(String, u64, u8)], today_iso: &str) -> (u64, u64) {
    let mut current = 0u64;
    let mut longest = 0u64;
    let mut run = 0u64;
    for &(_, n, _) in days {
        if n > 0 {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    for (d, n, _) in days.iter().rev() {
        if *n > 0 {
            current += 1;
        } else if d == today_iso && current == 0 {
            continue;
        } else {
            break;
        }
    }
    (current, longest)
}

enum FetchResult {
    Ok(String),
    HttpError(u16),
    NetworkError,
}

fn fetch_github_page(user: &str) -> FetchResult {
    let url = format!("https://github.com/users/{user}/contributions");
    let resp = match lucid_core::http::fetch_url_bytes(
        &url,
        15,
        4 * 1024 * 1024,
        Some("lucid-github-widget"),
        &[("Accept", "text/html")],
    ) {
        Ok(r) => r,
        Err(_) => return FetchResult::NetworkError,
    };
    if resp.status_code >= 400 {
        return FetchResult::HttpError(resp.status_code);
    }
    FetchResult::Ok(String::from_utf8_lossy(&resp.body).into_owned())
}

fn print_compact(val: &Value) {
    if let Ok(s) = serde_json::to_string(val) {
        println!("{s}");
    }
}

/// Entrypoint for `lucid-rs github-contributions <user>`.
pub fn run_github_contributions(argv: &[String]) -> i32 {
    let user = argv.first().map(|s| s.trim()).unwrap_or("");
    if !valid_github_user(user) {
        print_compact(&json!({ "ok": false, "user": user, "error": "invalid" }));
        return 0;
    }

    let page = match fetch_github_page(user) {
        FetchResult::Ok(body) => body,
        FetchResult::HttpError(code) => {
            let err = if code == 404 { "notfound" } else { "http" };
            print_compact(&json!({ "ok": false, "user": user, "error": err }));
            return 0;
        }
        FetchResult::NetworkError => {
            let cp = cache_path(user);
            if let Ok(raw) = fs::read_to_string(&cp)
                && let Ok(Value::Object(mut cached)) = serde_json::from_str::<Value>(&raw)
            {
                cached.insert("stale".to_owned(), Value::Bool(true));
                print_compact(&Value::Object(cached));
                return 0;
            }
            print_compact(&json!({ "ok": false, "user": user, "error": "offline" }));
            return 0;
        }
    };

    let days = parse_contributions(&page);
    if days.is_empty() {
        print_compact(&json!({ "ok": false, "user": user, "error": "parse" }));
        return 0;
    }
    let sum_days: u64 = days.iter().map(|(_, n, _)| *n).sum();
    let total = extract_total(&page).unwrap_or(sum_days);
    let today_iso = Zoned::now().date().to_string();
    let (current, longest) = streaks(&days, &today_iso);
    let fetched = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let days_json: Vec<Value> = days
        .into_iter()
        .map(|(d, n, lv)| json!([d, n, lv]))
        .collect();

    let mut result = Map::new();
    result.insert("ok".to_owned(), json!(true));
    result.insert("user".to_owned(), json!(user));
    result.insert("total".to_owned(), json!(total));
    result.insert("streak".to_owned(), json!(current));
    result.insert("longest".to_owned(), json!(longest));
    result.insert("fetched".to_owned(), json!(fetched));
    result.insert("days".to_owned(), Value::Array(days_json));
    let val = Value::Object(result);

    let cp = cache_path(user);
    if let Ok(serialized) = serde_json::to_string(&val) {
        let _ = atomic_write_text(&cp, &serialized, None);
    }

    print_compact(&val);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_usernames_matching_github_rules() {
        assert!(valid_github_user("octocat"));
        assert!(valid_github_user("a-b-c1"));
        assert!(!valid_github_user(""));
        assert!(!valid_github_user("-bad"));
        assert!(!valid_github_user("bad-"));
        assert!(!valid_github_user("a--b"));
        assert!(!valid_github_user("bad user"));
    }

    #[test]
    fn parses_html_cells_tooltips_and_streaks() {
        let html = r#"
<h2 id="js-contribution-activity-description"> 1,234 contributions in the last year</h2>
<table>
  <td tabindex="0" id="c1" data-date="2026-12-11" data-level="2"></td>
  <td id="c2" data-date="2026-12-12" data-level="4"></td>
  <td id="c3" data-date="2026-12-13" data-level="0"></td>
</table>
<tool-tip for="c1">3 contributions on December 11.</tool-tip>
<tool-tip for="c2">1,001 contributions on Dec 12.</tool-tip>
<tool-tip for="c3">No contributions on Dec 13.</tool-tip>
"#;
        let days = parse_contributions(html);
        assert_eq!(
            days,
            vec![
                ("2026-12-11".to_owned(), 3, 2),
                ("2026-12-12".to_owned(), 1001, 4),
                ("2026-12-13".to_owned(), 0, 0),
            ]
        );
        assert_eq!(extract_total(html), Some(1234));
        assert_eq!(streaks(&days, "2026-12-13"), (2, 2));
    }

    #[test]
    fn parses_html5_document_with_unclosed_tags_and_svg_rects() {
        let html5 = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><link rel="icon" href="/x"></head><body>
        <td id='c1' data-date='2026-12-11' data-level='3'></td>
        <tool-tip for='c1'>7&nbsp;contributions on Dec 11.</tool-tip>
        <svg><rect data-date="2026-12-12" data-count="4" data-level="2"/></svg>
        </body></html>"#;
        let days = parse_contributions(html5);
        assert_eq!(
            days,
            vec![
                ("2026-12-11".to_owned(), 7, 3),
                ("2026-12-12".to_owned(), 4, 2),
            ]
        );
    }
}
