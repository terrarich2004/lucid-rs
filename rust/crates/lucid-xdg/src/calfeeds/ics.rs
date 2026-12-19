use super::rrule::parse_rrule;
use super::tz::{VTimezone, VtzComponent};
use jiff::SignedDuration;
use jiff::civil::{Date, DateTime};
use std::collections::HashMap;

pub(super) type PropEntry = (HashMap<String, String>, String);
pub(super) type EventProps = HashMap<String, Vec<PropEntry>>;

pub fn unfold(text: &str) -> Vec<String> {
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    for line in norm.split('\n') {
        if let Some(rest) = line.strip_prefix([' ', '\t'])
            && let Some(last) = out.last_mut()
        {
            last.push_str(rest);
        } else if !line.is_empty() {
            out.push(line.to_owned());
        }
    }
    out
}

pub fn split_prop(line: &str) -> Option<(String, HashMap<String, String>, String)> {
    let mut quoted = false;
    let mut split_at = None;
    for (idx, ch) in line.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == ':' && !quoted {
            split_at = Some(idx);
            break;
        }
    }
    let idx = split_at?;
    let head = &line[..idx];
    let value = &line[idx + 1..];
    let mut parts = head.split(';');
    let name = parts.next()?.to_ascii_uppercase();
    let mut params = HashMap::new();
    for p in parts {
        if let Some((k, v)) = p.split_once('=') {
            params.insert(k.to_ascii_uppercase(), v.trim_matches('"').to_owned());
        }
    }
    Some((name, params, value.to_owned()))
}

pub fn unescape(s: &str) -> String {
    // Match calfeeds.py's sequential replacements accurately while handling escaped backslashes cleanly:
    // Note Python does: s.replace("\\n"," ").replace("\\N"," ").replace("\\,",",").replace("\\;",";").replace("\\\\","\\")
    s.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

pub(super) fn parse_offset_secs(s: &str) -> Option<i32> {
    let s = s.trim();
    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (1i32, r)
    } else if let Some(r) = s.strip_prefix('-') {
        (-1i32, r)
    } else {
        (1i32, s)
    };
    if rest.len() < 4 || !rest.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let hh: i32 = rest[..2].parse().ok()?;
    let mm: i32 = rest[2..4].parse().ok()?;
    let ss: i32 = if rest.len() >= 6 && rest.as_bytes()[4..6].iter().all(u8::is_ascii_digit) {
        rest[4..6].parse().ok()?
    } else {
        0
    };
    Some(sign * (hh * 3600 + mm * 60 + ss))
}

pub(super) fn parse_naive_dt(s: &str) -> Option<DateTime> {
    let s = s.trim();
    if s.len() < 15
        || !s.as_bytes()[..8].iter().all(u8::is_ascii_digit)
        || s.as_bytes()[8] != b'T'
        || !s.as_bytes()[9..15].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let y: i16 = s[..4].parse().ok()?;
    let m: i8 = s[4..6].parse().ok()?;
    let d: i8 = s[6..8].parse().ok()?;
    let hh: i8 = s[9..11].parse().ok()?;
    let mm: i8 = s[11..13].parse().ok()?;
    let ss: i8 = s[13..15].parse().ok()?;
    DateTime::new(y, m, d, hh, mm, ss, 0).ok()
}

pub(super) fn parse_date(s: &str) -> Option<Date> {
    let s = s.trim();
    if s.len() < 8 || !s.as_bytes()[..8].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let y: i16 = s[..4].parse().ok()?;
    let m: i8 = s[4..6].parse().ok()?;
    let d: i8 = s[6..8].parse().ok()?;
    Date::new(y, m, d).ok()
}

pub(super) fn parse_duration(text: &str) -> SignedDuration {
    let sign = if text.starts_with('-') { -1i64 } else { 1i64 };
    let rest = text.trim_start_matches(['+', '-', 'P']);
    let mut total_secs = 0i64;
    let mut num = String::new();
    let mut in_time = false;
    for ch in rest.chars() {
        if ch == 'T' {
            in_time = true;
        } else if ch.is_ascii_digit() {
            num.push(ch);
        } else {
            let n: i64 = num.parse().unwrap_or(0);
            num.clear();
            let mul = match (in_time, ch) {
                (false, 'W') => 7 * 86400,
                (false, 'D') => 86400,
                (true, 'H') => 3600,
                (true, 'M') => 60,
                (true, 'S') => 1,
                _ => 0,
            };
            total_secs += n * mul;
        }
    }
    SignedDuration::from_secs(sign * total_secs)
}

pub(super) fn parse_ics(text: &str) -> (Vec<EventProps>, HashMap<String, VTimezone>) {
    let lines = unfold(text);
    let mut events: Vec<EventProps> = Vec::new();
    let mut zones: HashMap<String, VTimezone> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cur_ev: Option<EventProps> = None;

    let mut cur_tzid: Option<String> = None;
    let mut cur_vtz = VTimezone::default();
    let mut cur_vtz_comp: Option<HashMap<String, Vec<String>>> = None;

    for line in lines {
        let Some((name, params, value)) = split_prop(&line) else {
            continue;
        };
        if name == "BEGIN" {
            let kind = value.to_ascii_uppercase();
            stack.push(kind.clone());
            if kind == "VEVENT" && stack.len() == 2 {
                cur_ev = Some(HashMap::new());
            } else if kind == "VTIMEZONE" {
                cur_tzid = None;
                cur_vtz = VTimezone::default();
            } else if (kind == "STANDARD" || kind == "DAYLIGHT")
                && stack.contains(&"VTIMEZONE".to_owned())
            {
                cur_vtz_comp = Some(HashMap::new());
            }
        } else if name == "END" {
            let top = stack.pop().unwrap_or_default();
            if top == "VEVENT"
                && let Some(ev) = cur_ev.take()
            {
                events.push(ev);
            } else if (top == "STANDARD" || top == "DAYLIGHT")
                && let Some(map) = cur_vtz_comp.take()
            {
                if let Some(dt) = map
                    .get("DTSTART")
                    .and_then(|v| v.first())
                    .and_then(|s| parse_naive_dt(s))
                    && let Some(off_to) = map
                        .get("TZOFFSETTO")
                        .and_then(|v| v.first())
                        .and_then(|s| parse_offset_secs(s))
                {
                    let off_from = map
                        .get("TZOFFSETFROM")
                        .and_then(|v| v.first())
                        .and_then(|s| parse_offset_secs(s))
                        .unwrap_or(off_to);
                    let rrule = map
                        .get("RRULE")
                        .and_then(|v| v.first())
                        .and_then(|s| parse_rrule(s));
                    let rdates: Vec<DateTime> = map
                        .get("RDATE")
                        .into_iter()
                        .flatten()
                        .flat_map(|s| s.split(','))
                        .filter_map(parse_naive_dt)
                        .collect();
                    cur_vtz.comps.push(VtzComponent {
                        dtstart: dt,
                        offset_from_secs: off_from,
                        offset_to_secs: off_to,
                        rrule,
                        rdates,
                    });
                }
            } else if top == "VTIMEZONE"
                && let Some(id) = cur_tzid.take()
            {
                let mut vtz = std::mem::take(&mut cur_vtz);
                vtz.tzid = id.clone();
                zones.insert(id, vtz);
            }
        } else {
            if stack.last().is_some_and(|s| s == "VEVENT")
                && let Some(ref mut ev) = cur_ev
            {
                ev.entry(name.clone())
                    .or_default()
                    .push((params.clone(), value.clone()));
            }
            if let Some(ref mut map) = cur_vtz_comp {
                map.entry(name).or_default().push(value);
            } else if stack.last().is_some_and(|s| s == "VTIMEZONE") && name == "TZID" {
                cur_tzid = Some(value);
            }
        }
    }

    (events, zones)
}
