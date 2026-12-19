use std::cmp::Ordering;

use super::hocr::LineGroup;

const NARROW_CHARS: &str = "iIl1|.,;:'!`\"()-[]{}ijltf";
const WIDE_CHARS: &str = "mwMWШЩЖЮФЫ@#%&_";
const DASHES: &str = "-‐‑–—";
const BULLETISH: [&str; 9] = ["«", "»", "©", "°", "*", "+", "e", "o", "¢"];
const LIST_BULLETS: &str = "-‐‑–—•∙●○◦▪▫■□‣⁃*+>»«©°→✓✔✗✘☐☑";

pub(crate) fn cw_char(ch: char) -> f64 {
    if NARROW_CHARS.contains(ch) {
        0.45
    } else if WIDE_CHARS.contains(ch) {
        1.35
    } else {
        1.0
    }
}

pub(crate) fn neumaier_sum(xs: &[f64]) -> f64 {
    let (mut sum, mut c) = (0.0_f64, 0.0_f64);
    for &x in xs {
        let t = sum + x;
        c += if sum.abs() >= x.abs() {
            (sum - t) + x
        } else {
            (x - t) + sum
        };
        sum = t;
    }
    sum + c
}

fn median_num(vals: &[f64], def: f64) -> f64 {
    if vals.is_empty() {
        return def;
    }
    let mut v = vals.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    v[v.len() / 2]
}

fn is_list_line(text: &str) -> bool {
    let Some(c0) = text.chars().next() else {
        return false;
    };
    let ws_after = |idx: usize| text[idx..].chars().next().is_none_or(char::is_whitespace);
    if LIST_BULLETS.contains(c0) && ws_after(c0.len_utf8()) {
        return true;
    }
    if c0 == '[' {
        let a = &text[1..];
        if let Some(r) = a.strip_prefix(']')
            && r.chars().next().is_none_or(char::is_whitespace)
        {
            return true;
        }
        if let Some(c1) = a.chars().next()
            && matches!(c1, ' ' | 'x' | 'X')
            && let Some(r) = a[c1.len_utf8()..].strip_prefix(']')
            && r.chars().next().is_none_or(char::is_whitespace)
        {
            return true;
        }
    }
    let s = text.strip_prefix('(').unwrap_or(text);
    let mut it = s.chars();
    let Some(f) = it.next() else {
        return false;
    };
    if f.is_ascii_digit() {
        let (mut digits, mut bi) = (1usize, f.len_utf8());
        for c in it {
            if c.is_ascii_digit() && digits < 3 {
                digits += 1;
                bi += c.len_utf8();
            } else {
                return matches!(c, '.' | ')' | ':')
                    && s[bi + c.len_utf8()..]
                        .chars()
                        .next()
                        .is_none_or(char::is_whitespace);
            }
        }
    } else if f.is_ascii_alphabetic()
        && let Some(c1) = it.next()
        && matches!(c1, '.' | ')')
    {
        return s[2..].chars().next().is_none_or(char::is_whitespace);
    }
    false
}

fn joined(text: String, more: &str) -> String {
    let n = text.chars().count();
    if n > 1
        && text.chars().last().is_some_and(|c| DASHES.contains(c))
        && text.chars().nth(n - 2).is_some_and(char::is_alphanumeric)
        && more.chars().next().is_some_and(char::is_alphanumeric)
    {
        return format!("{text}{more}");
    }
    format!("{text} {more}")
}

pub(crate) fn normalize_and_reflow(lines: &mut [LineGroup]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let lh = median_num(
        &lines
            .iter()
            .map(|l| (l.bottom - l.top) as f64)
            .collect::<Vec<_>>(),
        1.0,
    )
    .max(1.0);
    let cws: Vec<f64> = lines
        .iter()
        .flat_map(|l| &l.items)
        .filter(|i| i.t.chars().count() >= 3)
        .map(|i| (i.w as f64) / (i.t.chars().count() as f64))
        .collect();
    let cw = median_num(&cws, lh * 0.45);
    let n_lines = lines.len();
    for l in lines.iter_mut() {
        if n_lines > 1
            && l.items.len() > 1
            && BULLETISH.contains(&l.items[0].t.as_str())
            && (l.items[0].w as f64) <= 1.6 * cw
        {
            l.items[0].t = "•".to_owned();
            l.text = l
                .items
                .iter()
                .map(|i| i.t.as_str())
                .collect::<Vec<_>>()
                .join(" ");
        }
    }

    let adv: Vec<f64> = lines
        .iter()
        .flat_map(|l| &l.items)
        .filter(|i| i.t.chars().count() >= 3 && i.t.chars().all(char::is_alphanumeric))
        .map(|i| (i.w as f64) / (i.t.chars().count() as f64))
        .collect();
    let space = (cw * 0.5).max(lh * 0.2);
    let usual = median_num(
        &lines
            .windows(2)
            .filter(|w| w[1].top > w[0].top && ((w[1].left - w[0].left) as f64).abs() <= 4.0 * cw)
            .map(|w| (w[1].top - w[0].top) as f64)
            .collect::<Vec<_>>(),
        lh * 1.6,
    );

    let (mut runs, mut cur): (Vec<Vec<usize>>, Vec<usize>) = (Vec::new(), vec![0]);
    for i in 1..lines.len() {
        let (a, b) = (&lines[i - 1], &lines[i]);
        let d = (b.top - a.top) as f64;
        if d > 0.0 && d <= 1.45 * usual && b.left < a.right && b.right > a.left {
            cur.push(i);
        } else {
            runs.push(cur);
            cur = vec![i];
        }
    }
    runs.push(cur);

    let mean = if adv.is_empty() {
        0.0
    } else {
        neumaier_sum(&adv) / (adv.len() as f64)
    };
    let spread = if adv.len() >= 4 && mean > 0.0 {
        let sq: Vec<f64> = adv.iter().map(|&v| (v - mean) * (v - mean)).collect();
        (neumaier_sum(&sq) / (adv.len() as f64)).sqrt() / mean
    } else {
        1.0
    };
    let mono = spread < 0.06;

    let prose = |run: &[usize], right: i64| -> bool {
        if mono || run.len() < 2 {
            return false;
        }
        let reach = run[..run.len() - 1]
            .iter()
            .filter(|&&i| ((right - lines[i].right) as f64) <= 6.0 * cw)
            .count();
        reach >= 2
            || run
                .iter()
                .map(|&i| lines[i].text.chars().count())
                .max()
                .unwrap_or(0)
                >= 45
    };
    let starts = |l: &LineGroup| {
        if is_list_line(&l.text) && l.items.len() > 1 {
            l.items[1].x
        } else {
            l.left
        }
    };

    let mut out_runs: Vec<(&[usize], String)> = Vec::with_capacity(runs.len());
    for run in &runs {
        let right = run.iter().map(|&i| lines[i].right).max().unwrap_or(0);
        let wraps = prose(run, right);
        let mut text = lines[run[0]].text.clone();
        for w in run.windows(2) {
            let (a, b) = (&lines[w[0]], &lines[w[1]]);
            let wrapped = wraps
                && !is_list_line(&b.text)
                && ((b.left - starts(a)) as f64).abs() <= 1.5 * cw
                && ((right - a.right) as f64) <= (b.first as f64) + space + 1.5 * cw;
            text = if wrapped {
                joined(text, &b.text)
            } else {
                format!("{text}\n{}", b.text)
            };
        }
        out_runs.push((run.as_slice(), text));
    }

    let mut result = out_runs[0].1.clone();
    for pair in out_runs.windows(2) {
        if let (Some(&ai), Some(&bi)) = (pair[0].0.last(), pair[1].0.first()) {
            let d = (lines[bi].top - lines[ai].top) as f64;
            result.push_str(if d > 0.0 && d <= 1.45 * usual {
                "\n"
            } else {
                "\n\n"
            });
            result.push_str(&pair[1].1);
        }
    }
    result
}
