use serde::Serialize;
use std::borrow::Cow;

use super::hocr::{LineGroup, WordItem, synth_vec};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CharOut<'a> {
    pub(crate) ch: Cow<'a, str>,
    pub(crate) x0: f64,
    pub(crate) x1: f64,
    pub(crate) line: usize,
    pub(crate) word: isize,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct WordOut<'a> {
    pub(crate) idx: usize,
    pub(crate) line: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) t: &'a str,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LineOut {
    pub(crate) line: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) text: String,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

fn round5(v: f64) -> f64 {
    (v * 100_000.0).round_ties_even() / 100_000.0
}

fn clamp_unit(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

pub(crate) fn build_payload_arrays(
    lines: &[LineGroup],
    gw: u32,
    gh: u32,
) -> (Vec<CharOut<'_>>, Vec<LineOut>, Vec<WordOut<'_>>) {
    let (mut chars_out, mut words_out, mut lines_out): (
        Vec<CharOut<'_>>,
        Vec<WordOut<'_>>,
        Vec<LineOut>,
    ) = (Vec::new(), Vec::new(), Vec::new());
    let inv_gw = 1.0 / f64::from(gw.max(1));
    let inv_gh = 1.0 / f64::from(gh.max(1));

    for ln in lines {
        let valid_items: Vec<&WordItem> = ln
            .items
            .iter()
            .filter(|it| !it.t.trim().is_empty())
            .collect();
        if valid_items.is_empty() {
            continue;
        }
        let (cur_line, line_start_char) = (lines_out.len(), chars_out.len());

        for (idx_in_line, it) in valid_items.iter().enumerate() {
            let t = it.t.trim();
            let chars_match = it.chars.iter().map(|c| c.2.as_str()).collect::<String>() == t;
            let valid_chars = if !it.chars.is_empty() && chars_match {
                Some(it.chars.as_slice())
            } else {
                None
            };

            if idx_in_line > 0
                && let Some(prev) = chars_out.last()
            {
                let px1 = prev.x1;
                let nx0 = clamp_unit(
                    valid_chars
                        .and_then(|cs| cs.first().map(|c| c.0))
                        .unwrap_or(it.x as f64)
                        * inv_gw,
                    0.0,
                    1.0,
                );
                chars_out.push(CharOut {
                    ch: Cow::Borrowed(" "),
                    x0: round5(px1.min(nx0)),
                    x1: round5(px1.max(nx0)),
                    line: cur_line,
                    word: -1,
                });
            }

            let word_id = words_out.len();
            let w_start_char = chars_out.len();
            match valid_chars {
                Some(cs) => {
                    for (cx0, cx1, ch) in cs {
                        let nx0 = clamp_unit(*cx0 * inv_gw, 0.0, 1.0);
                        let nx1 = clamp_unit(cx0.max(*cx1) * inv_gw, 0.0, 1.0).max(nx0);
                        chars_out.push(CharOut {
                            ch: Cow::Borrowed(ch.as_str()),
                            x0: round5(nx0),
                            x1: round5(nx1),
                            line: cur_line,
                            word: word_id as isize,
                        });
                    }
                }
                None => {
                    for (cx0, cx1, ch) in synth_vec(it.x as f64, (it.x + it.w) as f64, t) {
                        let nx0 = clamp_unit(cx0 * inv_gw, 0.0, 1.0);
                        let nx1 = clamp_unit(cx0.max(cx1) * inv_gw, 0.0, 1.0).max(nx0);
                        chars_out.push(CharOut {
                            ch: Cow::Owned(ch),
                            x0: round5(nx0),
                            x1: round5(nx1),
                            line: cur_line,
                            word: word_id as isize,
                        });
                    }
                }
            }
            let (wx, wy) = (
                clamp_unit((it.x as f64) * inv_gw, 0.0, 1.0),
                clamp_unit((it.y as f64) * inv_gh, 0.0, 1.0),
            );
            let (ww, wh) = (
                clamp_unit((it.w as f64) * inv_gw, 0.0, 1.0 - wx),
                clamp_unit((it.h as f64) * inv_gh, 0.0, 1.0 - wy),
            );
            words_out.push(WordOut {
                idx: word_id,
                line: cur_line,
                start: w_start_char,
                end: chars_out.len() - 1,
                t,
                x: round5(wx),
                y: round5(wy),
                w: round5(ww),
                h: round5(wh),
            });
        }

        let line_end_char = chars_out.len() - 1;
        let (lx, ly, lr, lb) = (
            clamp_unit((ln.left as f64) * inv_gw, 0.0, 1.0),
            clamp_unit((ln.top as f64) * inv_gh, 0.0, 1.0),
            clamp_unit((ln.right as f64) * inv_gw, 0.0, 1.0),
            clamp_unit((ln.bottom as f64) * inv_gh, 0.0, 1.0),
        );
        let mut line_text = String::new();
        for c in &chars_out[line_start_char..=line_end_char] {
            line_text.push_str(c.ch.as_ref());
        }
        lines_out.push(LineOut {
            line: cur_line,
            start: line_start_char,
            end: line_end_char,
            text: line_text,
            x: round5(lx),
            y: round5(ly),
            w: round5((lr - lx).max(0.0)),
            h: round5((lb - ly).max(0.0)),
        });
    }

    (chars_out, lines_out, words_out)
}
