use lucid_core::py_splitlines;
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::HashMap;

use super::reflow::{cw_char, neumaier_sum};

#[derive(Clone, Debug)]
pub(crate) struct WordItem {
    pub(crate) key: [i64; 3],
    pub(crate) x: i64,
    pub(crate) y: i64,
    pub(crate) w: i64,
    pub(crate) h: i64,
    pub(crate) conf: f64,
    pub(crate) t: String,
    pub(crate) chars: Vec<(f64, f64, String)>,
}

#[derive(Clone, Debug)]
pub(crate) struct LineGroup {
    pub(crate) items: Vec<WordItem>,
    pub(crate) left: i64,
    pub(crate) right: i64,
    pub(crate) top: i64,
    pub(crate) bottom: i64,
    pub(crate) text: String,
    pub(crate) first: i64,
}

pub(crate) fn synth_vec(x0: f64, mut x1: f64, text: &str) -> Vec<(f64, f64, String)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    if x1 <= x0 {
        x1 = x0 + (chars.len() as f64).max(1.0);
    }
    let weights: Vec<f64> = chars.iter().map(|&c| cw_char(c)).collect();
    let sw = neumaier_sum(&weights);
    let total = if sw == 0.0 { chars.len() as f64 } else { sw };
    let (span, mut cur, n) = (x1 - x0, x0, chars.len());
    chars
        .iter()
        .enumerate()
        .map(|(i, &ch)| {
            let nx = if i == n - 1 {
                x1
            } else {
                cur + span * (weights[i] / total)
            };
            let row = (cur, nx, ch.to_string());
            cur = nx;
            row
        })
        .collect()
}

fn take_ws_prefix(s: &str) -> usize {
    s.chars()
        .take_while(|c| c.is_whitespace())
        .map(char::len_utf8)
        .sum()
}

fn take_digits_prefix(s: &str) -> usize {
    s.chars()
        .take_while(char::is_ascii_digit)
        .map(char::len_utf8)
        .sum()
}

fn search_kw_after_ws<F, T>(title: &str, kw: &str, mut f: F) -> Option<T>
where
    F: FnMut(&str) -> Option<T>,
{
    let mut from = 0usize;
    while let Some(rel) = title[from..].find(kw) {
        let start = from + rel + kw.len();
        let ws = take_ws_prefix(&title[start..]);
        if ws > 0
            && let Some(v) = f(&title[start + ws..])
        {
            return Some(v);
        }
        from = start;
    }
    None
}

fn search_four_uints(title: &str, kw: &str) -> Option<[i64; 4]> {
    search_kw_after_ws(title, kw, |mut s| {
        let mut nums = [0i64; 4];
        for (i, slot) in nums.iter_mut().enumerate() {
            let d = take_digits_prefix(s);
            if d == 0 {
                return None;
            }
            *slot = s[..d].parse::<i64>().ok()?;
            s = &s[d..];
            if i < 3 {
                let w = take_ws_prefix(s);
                if w == 0 {
                    return None;
                }
                s = &s[w..];
            }
        }
        Some(nums)
    })
}

fn search_conf(title: &str) -> Option<f64> {
    search_kw_after_ws(title, "x_wconf", |s| {
        let mut end = usize::from(s.starts_with('-'));
        let d = take_digits_prefix(&s[end..]);
        if d == 0 {
            return None;
        }
        end += d;
        if s[end..].starts_with('.') {
            let fd = take_digits_prefix(&s[end + 1..]);
            if fd > 0 {
                end += 1 + fd;
            }
        }
        s[..end].parse::<f64>().ok()
    })
}

fn has_span_class(node: Node<'_, '_>, classes: &[&str]) -> bool {
    node.is_element()
        && node.tag_name().name().ends_with("span")
        && node
            .attribute("class")
            .unwrap_or("")
            .split_whitespace()
            .any(|c| classes.contains(&c))
}

fn collect_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                out.push_str(t);
            }
        } else if child.is_element() {
            collect_text(child, out);
        }
    }
}

fn visit_cinfo(node: Node<'_, '_>, c_list: &mut Vec<(f64, f64, String)>) {
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        if has_span_class(child, &["ocrx_cinfo"]) {
            let mut ct = String::new();
            collect_text(child, &mut ct);
            if ct.trim().is_empty() {
                continue;
            }
            let Some([cx0i, _, cx1i, _]) =
                search_four_uints(child.attribute("title").unwrap_or(""), "x_bboxes")
            else {
                continue;
            };
            let (cx0, cx1) = (cx0i as f64, cx1i as f64);
            if ct.chars().count() == 1 {
                c_list.push((cx0, cx0.max(cx1), ct));
            } else {
                c_list.extend(synth_vec(cx0, cx0.max(cx1), &ct));
            }
        } else {
            visit_cinfo(child, c_list);
        }
    }
}

fn visit_words(node: Node<'_, '_>, line_key: [i64; 3], words: &mut Vec<WordItem>) {
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        if has_span_class(child, &["ocrx_word"]) {
            let title = child.attribute("title").unwrap_or("");
            let Some([wx0, wy0, wx1, wy1]) = search_four_uints(title, "bbox") else {
                continue;
            };
            let conf = search_conf(title).unwrap_or(-1.0);
            let mut c_list = Vec::new();
            visit_cinfo(child, &mut c_list);
            let w_txt = if !c_list.is_empty() {
                let start = c_list
                    .iter()
                    .position(|c| !c.2.chars().all(char::is_whitespace))
                    .unwrap_or(c_list.len());
                let end = c_list
                    .iter()
                    .rposition(|c| !c.2.chars().all(char::is_whitespace))
                    .map_or(start, |i| i + 1);
                if end < c_list.len() {
                    c_list.truncate(end);
                }
                if start > 0 {
                    c_list.drain(..start);
                }
                c_list.iter().map(|c| c.2.as_str()).collect::<String>()
            } else {
                let mut rt = String::new();
                collect_text(child, &mut rt);
                let trimmed = rt.trim().to_owned();
                c_list = synth_vec(wx0 as f64, wx1 as f64, &trimmed);
                trimmed
            };
            if w_txt.is_empty() {
                continue;
            }
            words.push(WordItem {
                key: line_key,
                x: wx0,
                y: wy0,
                w: (wx1 - wx0).max(1),
                h: (wy1 - wy0).max(1),
                conf,
                t: w_txt,
                chars: c_list,
            });
        } else {
            visit_words(child, line_key, words);
        }
    }
}

fn visit_lines(node: Node<'_, '_>, words: &mut Vec<WordItem>, line_seq: &mut i64) {
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        if has_span_class(
            child,
            &["ocr_line", "ocr_header", "ocr_caption", "ocr_textfloat"],
        ) {
            let line_key = [0, 0, *line_seq];
            *line_seq += 1;
            visit_words(child, line_key, words);
        } else {
            visit_lines(child, words, line_seq);
        }
    }
}

pub(crate) fn parse_hocr_words(hocr_xml: &str) -> Vec<WordItem> {
    let trimmed = hocr_xml.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(doc) = Document::parse_with_options(
        trimmed,
        ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    ) else {
        return Vec::new();
    };
    let mut words = Vec::new();
    let mut line_seq = 0i64;
    visit_lines(doc.root(), &mut words, &mut line_seq);
    words
}

pub(crate) fn fallback_words_of(tsv: &str) -> Vec<WordItem> {
    let mut words = Vec::new();
    for row in py_splitlines(tsv).into_iter().skip(1) {
        let p: Vec<&str> = row.split('\t').collect();
        if p.len() < 12 || p[11].trim().is_empty() {
            continue;
        }
        let Some(ns) = [2usize, 3, 4, 6, 7, 8, 9]
            .iter()
            .map(|&i| p[i].trim().parse::<i64>().ok())
            .collect::<Option<Vec<i64>>>()
        else {
            continue;
        };
        let conf = p[10].trim().parse::<f64>().unwrap_or(-1.0);
        let wt = p[11].trim().to_owned();
        let chars = synth_vec(ns[3] as f64, (ns[3] + ns[5]) as f64, &wt);
        words.push(WordItem {
            key: [ns[0], ns[1], ns[2]],
            x: ns[3],
            y: ns[4],
            w: ns[5],
            h: ns[6],
            conf,
            t: wt,
            chars,
        });
    }
    words
}

pub(crate) fn lines_of_words(words: Vec<WordItem>) -> Vec<LineGroup> {
    let mut map: HashMap<[i64; 3], usize> = HashMap::new();
    let mut order: Vec<LineGroup> = Vec::new();
    for wd in words {
        let idx = *map.entry(wd.key).or_insert_with(|| {
            let i = order.len();
            order.push(LineGroup {
                items: Vec::new(),
                left: wd.x,
                right: wd.x + wd.w,
                top: wd.y,
                bottom: wd.y + wd.h,
                text: String::new(),
                first: wd.w,
            });
            i
        });
        let ln = &mut order[idx];
        ln.left = ln.left.min(wd.x);
        ln.right = ln.right.max(wd.x + wd.w);
        ln.top = ln.top.min(wd.y);
        ln.bottom = ln.bottom.max(wd.y + wd.h);
        ln.items.push(wd);
    }
    for ln in &mut order {
        ln.items.sort_by_key(|it| it.x);
        ln.text = ln
            .items
            .iter()
            .map(|it| it.t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        ln.first = ln.items.first().map_or(0, |it| it.w);
    }
    order
}
