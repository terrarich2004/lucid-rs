use jiff::SignedDuration;
use jiff::civil::{Date, DateTime, Weekday};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Freq {
    Yearly,
    Monthly,
    Weekly,
    Daily,
    Hourly,
    Minutely,
    Secondly,
}

#[derive(Debug, Clone)]
pub(super) struct ByDay {
    pub(super) nth: Option<i32>,
    pub(super) weekday: Weekday,
}

#[derive(Debug, Clone)]
pub(super) enum RRuleUntil {
    Date(Date),
    DateTime { dt: DateTime, is_utc: bool },
}

impl RRuleUntil {
    pub(super) fn as_dt(&self) -> DateTime {
        match self {
            Self::Date(d) => d.at(0, 0, 0, 0),
            Self::DateTime { dt, .. } => *dt,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct RRule {
    pub(super) freq: Freq,
    pub(super) interval: i64,
    pub(super) count: Option<usize>,
    pub(super) until: Option<RRuleUntil>,
    pub(super) byday: Vec<ByDay>,
    pub(super) bymonth: Vec<i8>,
    pub(super) bymonthday: Vec<i8>,
    pub(super) byyearday: Vec<i16>,
    pub(super) bysetpos: Vec<i32>,
    pub(super) wkst: Weekday,
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    match s {
        "MO" => Some(Weekday::Monday),
        "TU" => Some(Weekday::Tuesday),
        "WE" => Some(Weekday::Wednesday),
        "TH" => Some(Weekday::Thursday),
        "FR" => Some(Weekday::Friday),
        "SA" => Some(Weekday::Saturday),
        "SU" => Some(Weekday::Sunday),
        _ => None,
    }
}

pub(super) fn parse_rrule(raw: &str) -> Option<RRule> {
    let raw = raw.trim();
    let body = raw.strip_prefix("RRULE:").unwrap_or(raw);
    let mut freq = None;
    let mut interval = 1i64;
    let mut count = None;
    let mut until = None;
    let mut byday = Vec::new();
    let mut bymonth = Vec::new();
    let mut bymonthday = Vec::new();
    let mut byyearday = Vec::new();
    let mut bysetpos = Vec::new();
    let mut wkst = Weekday::Monday;

    for part in body.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_uppercase();
        let v = v.trim();
        match k.as_str() {
            "FREQ" => {
                freq = match v.to_ascii_uppercase().as_str() {
                    "YEARLY" => Some(Freq::Yearly),
                    "MONTHLY" => Some(Freq::Monthly),
                    "WEEKLY" => Some(Freq::Weekly),
                    "DAILY" => Some(Freq::Daily),
                    "HOURLY" => Some(Freq::Hourly),
                    "MINUTELY" => Some(Freq::Minutely),
                    "SECONDLY" => Some(Freq::Secondly),
                    _ => None,
                };
            }
            "INTERVAL" => interval = v.parse::<i64>().unwrap_or(1).clamp(1, 10_000),
            "COUNT" => count = v.parse::<usize>().ok(),
            "UNTIL" => {
                until = if v.len() == 8 {
                    super::ics::parse_date(v).map(RRuleUntil::Date)
                } else {
                    super::ics::parse_naive_dt(v).map(|dt| RRuleUntil::DateTime {
                        dt,
                        is_utc: v.ends_with('Z'),
                    })
                };
            }
            "BYDAY" => {
                for tok in v.split(',') {
                    let t = tok.trim().to_ascii_uppercase();
                    if let Some(split) = t.len().checked_sub(2)
                        && t.is_char_boundary(split)
                    {
                        let (nth_str, wd_str) = t.split_at(split);
                        if let Some(wd) = parse_weekday(wd_str) {
                            let nth = if nth_str.is_empty() {
                                None
                            } else if let Ok(n) = nth_str.parse::<i32>() {
                                Some(n)
                            } else {
                                continue;
                            };
                            byday.push(ByDay { nth, weekday: wd });
                        }
                    }
                }
            }
            "BYMONTH" => {
                for tok in v.split(',') {
                    if let Ok(m) = tok.trim().parse::<i8>() {
                        bymonth.push(m);
                    }
                }
            }
            "BYMONTHDAY" => {
                for tok in v.split(',') {
                    if let Ok(d) = tok.trim().parse::<i8>() {
                        bymonthday.push(d);
                    }
                }
            }
            "BYYEARDAY" => {
                for tok in v.split(',') {
                    if let Ok(d) = tok.trim().parse::<i16>() {
                        byyearday.push(d);
                    }
                }
            }
            "BYSETPOS" => {
                for tok in v.split(',') {
                    if let Ok(p) = tok.trim().parse::<i32>() {
                        bysetpos.push(p);
                    }
                }
            }
            "WKST" => {
                if let Some(w) = parse_weekday(&v.to_ascii_uppercase()) {
                    wkst = w;
                }
            }
            _ => {}
        }
    }

    Some(RRule {
        freq: freq?,
        interval,
        count,
        until,
        byday,
        bymonth,
        bymonthday,
        byyearday,
        bysetpos,
        wkst,
    })
}

fn days_in_month(year: i16, month: i8) -> i8 {
    Date::new(year, month, 1)
        .map(|d| d.days_in_month())
        .unwrap_or(30)
}

fn weekday_to_num(w: Weekday) -> i32 {
    match w {
        Weekday::Monday => 0,
        Weekday::Tuesday => 1,
        Weekday::Wednesday => 2,
        Weekday::Thursday => 3,
        Weekday::Friday => 4,
        Weekday::Saturday => 5,
        Weekday::Sunday => 6,
    }
}

fn start_of_week(d: Date, wkst: Weekday) -> Date {
    let diff = (weekday_to_num(d.weekday()) - weekday_to_num(wkst)).rem_euclid(7) as i64;
    d.checked_sub(jiff::Span::new().days(diff)).unwrap_or(d)
}

fn apply_bysetpos(items: Vec<DateTime>, setpos: &[i32]) -> Vec<DateTime> {
    if setpos.is_empty() || items.is_empty() {
        return items;
    }
    let len = items.len() as i32;
    let mut picked = BTreeSet::new();
    for &p in setpos {
        let idx = if p > 0 { p - 1 } else { len + p };
        if idx >= 0 && idx < len {
            picked.insert(items[idx as usize]);
        }
    }
    picked.into_iter().collect()
}

fn matches_byday_in_month(d: Date, byday: &[ByDay]) -> bool {
    if byday.is_empty() {
        return true;
    }
    let dim = d.days_in_month() as i32;
    let day = d.day() as i32;
    let wd = d.weekday();
    for bd in byday {
        if bd.weekday != wd {
            continue;
        }
        let Some(nth) = bd.nth else {
            return true;
        };
        if nth > 0 {
            let occ = (day - 1) / 7 + 1;
            if occ == nth {
                return true;
            }
        } else if nth < 0 {
            let from_end = -((dim - day) / 7 + 1);
            if from_end == nth {
                return true;
            }
        }
    }
    false
}

fn matches_byday_in_year(d: Date, byday: &[ByDay]) -> bool {
    if byday.is_empty() {
        return true;
    }
    let diy = d.days_in_year() as i32;
    let doy = d.day_of_year() as i32;
    let wd = d.weekday();
    for bd in byday {
        if bd.weekday != wd {
            continue;
        }
        let Some(nth) = bd.nth else {
            return true;
        };
        if nth > 0 {
            let occ = (doy - 1) / 7 + 1;
            if occ == nth {
                return true;
            }
        } else if nth < 0 {
            let from_end = -((diy - doy) / 7 + 1);
            if from_end == nth {
                return true;
            }
        }
    }
    false
}

pub(super) fn expand_rrule_naive(
    rule: &RRule,
    dtstart: DateTime,
    win_start: DateTime,
    win_end: DateTime,
) -> Vec<DateTime> {
    let mut out = Vec::new();
    let mut emitted = 0usize;
    let max_total = rule.count.unwrap_or(50_000).min(50_000);
    let t_start = dtstart.time();
    let until_naive = rule.until.as_ref().map(RRuleUntil::as_dt);
    let limit_end = match until_naive {
        Some(u) if u < win_end => u,
        _ => win_end,
    };

    match rule.freq {
        Freq::Daily => {
            let mut d = dtstart.date();
            let step = rule.interval;
            let mut iters = 0usize;
            while iters < 200_000 {
                iters += 1;
                let cur = d.to_datetime(t_start);
                if cur > limit_end {
                    break;
                }
                let ok_month = rule.bymonth.is_empty() || rule.bymonth.contains(&d.month());
                let ok_mday = rule.bymonthday.is_empty() || {
                    let dim = d.days_in_month();
                    rule.bymonthday.iter().any(|&md| {
                        if md > 0 {
                            d.day() == md
                        } else {
                            d.day() == dim + md + 1
                        }
                    })
                };
                let ok_wday =
                    rule.byday.is_empty() || rule.byday.iter().any(|bd| bd.weekday == d.weekday());
                if ok_month && ok_mday && ok_wday {
                    emitted += 1;
                    if cur >= win_start {
                        out.push(cur);
                    }
                    if emitted >= max_total {
                        break;
                    }
                }
                let Some(next) = d.checked_add(jiff::Span::new().days(step)).ok() else {
                    break;
                };
                d = next;
            }
        }
        Freq::Weekly => {
            let mut week_anchor = start_of_week(dtstart.date(), rule.wkst);
            let mut iters = 0usize;
            let weekdays: Vec<Weekday> = if rule.byday.is_empty() {
                vec![dtstart.weekday()]
            } else {
                rule.byday.iter().map(|b| b.weekday).collect()
            };
            while iters < 100_000 {
                iters += 1;
                let mut candidates = Vec::new();
                for offset in 0..7i64 {
                    let Ok(d) = week_anchor.checked_add(jiff::Span::new().days(offset)) else {
                        continue;
                    };
                    if !weekdays.contains(&d.weekday()) {
                        continue;
                    }
                    if !rule.bymonth.is_empty() && !rule.bymonth.contains(&d.month()) {
                        continue;
                    }
                    let dt = d.to_datetime(t_start);
                    if dt < dtstart {
                        continue;
                    }
                    candidates.push(dt);
                }
                candidates.sort();
                candidates = apply_bysetpos(candidates, &rule.bysetpos);
                let mut stop = false;
                for cur in candidates {
                    if cur > limit_end {
                        stop = true;
                        break;
                    }
                    emitted += 1;
                    if cur >= win_start {
                        out.push(cur);
                    }
                    if emitted >= max_total {
                        stop = true;
                        break;
                    }
                }
                if stop || week_anchor.to_datetime(jiff::civil::Time::MIN) > limit_end {
                    break;
                }
                let Some(next) = week_anchor
                    .checked_add(jiff::Span::new().days(7 * rule.interval))
                    .ok()
                else {
                    break;
                };
                week_anchor = next;
            }
        }
        Freq::Monthly => {
            let mut months_since = 0i64;
            let base_y = i64::from(dtstart.year());
            let base_m = i64::from(dtstart.month()) - 1;
            let mut iters = 0usize;
            while iters < 30_000 {
                iters += 1;
                let total_m = base_y * 12 + base_m + months_since;
                let Ok(y) = i16::try_from(total_m.div_euclid(12)) else {
                    break;
                };
                let m = (total_m.rem_euclid(12) + 1) as i8;
                let dim = days_in_month(y, m);
                if DateTime::new(y, m, 1, 0, 0, 0, 0).is_ok_and(|dt| dt > limit_end) {
                    break;
                }
                if rule.bymonth.is_empty() || rule.bymonth.contains(&m) {
                    let mut cands = Vec::new();
                    for day in 1..=dim {
                        let Ok(d) = Date::new(y, m, day) else {
                            continue;
                        };
                        let ok_mday = if !rule.bymonthday.is_empty() {
                            rule.bymonthday.iter().any(|&md| {
                                if md > 0 {
                                    day == md
                                } else {
                                    day == dim + md + 1
                                }
                            })
                        } else if rule.byday.is_empty() {
                            day == dtstart.day()
                        } else {
                            true
                        };
                        if ok_mday && matches_byday_in_month(d, &rule.byday) {
                            let dt = d.to_datetime(t_start);
                            if dt >= dtstart {
                                cands.push(dt);
                            }
                        }
                    }
                    cands.sort();
                    cands = apply_bysetpos(cands, &rule.bysetpos);
                    let mut stop = false;
                    for cur in cands {
                        if cur > limit_end {
                            stop = true;
                            break;
                        }
                        emitted += 1;
                        if cur >= win_start {
                            out.push(cur);
                        }
                        if emitted >= max_total {
                            stop = true;
                            break;
                        }
                    }
                    if stop {
                        break;
                    }
                }
                months_since += rule.interval;
            }
        }
        Freq::Yearly => {
            let mut y = i64::from(dtstart.year());
            if rule.count.is_none() && y < i64::from(win_start.year()) {
                let diff = i64::from(win_start.year()) - y;
                let steps = diff / rule.interval;
                y += steps * rule.interval;
            }
            let mut iters = 0usize;
            while iters < 2000 {
                iters += 1;
                if !(-9999..=9999).contains(&y) {
                    break;
                }
                let y16 = y as i16;
                if DateTime::new(y16, 1, 1, 0, 0, 0, 0).is_ok_and(|dt| dt > limit_end) {
                    break;
                }
                let months: Vec<i8> = if rule.bymonth.is_empty() {
                    if rule.byday.is_empty() && rule.byyearday.is_empty() {
                        vec![dtstart.month()]
                    } else if !rule.byday.is_empty()
                        && rule.bymonthday.is_empty()
                        && rule.byyearday.is_empty()
                    {
                        (1..=12).collect()
                    } else {
                        vec![dtstart.month()]
                    }
                } else {
                    rule.bymonth.clone()
                };

                let mut cands = BTreeSet::new();
                if !rule.byyearday.is_empty() {
                    if let Ok(jan1) = Date::new(y16, 1, 1) {
                        let diy = jan1.days_in_year();
                        for &yd in &rule.byyearday {
                            let idx = if yd > 0 { yd - 1 } else { diy + yd };
                            if idx >= 0
                                && idx < diy
                                && let Ok(d) =
                                    jan1.checked_add(jiff::Span::new().days(i64::from(idx)))
                                && (rule.bymonth.is_empty() || rule.bymonth.contains(&d.month()))
                                && matches_byday_in_year(d, &rule.byday)
                            {
                                let dt = d.to_datetime(t_start);
                                if dt >= dtstart {
                                    cands.insert(dt);
                                }
                            }
                        }
                    }
                } else {
                    for &m in &months {
                        let dim = days_in_month(y16, m);
                        for day in 1..=dim {
                            let Ok(d) = Date::new(y16, m, day) else {
                                continue;
                            };
                            let ok_mday = if !rule.bymonthday.is_empty() {
                                rule.bymonthday.iter().any(|&md| {
                                    if md > 0 {
                                        day == md
                                    } else {
                                        day == dim + md + 1
                                    }
                                })
                            } else if rule.byday.is_empty() {
                                day == dtstart.day()
                            } else {
                                true
                            };
                            if !ok_mday {
                                continue;
                            }
                            let ok_day = if rule.bymonth.is_empty() {
                                matches_byday_in_year(d, &rule.byday)
                            } else {
                                matches_byday_in_month(d, &rule.byday)
                            };
                            if ok_day {
                                let dt = d.to_datetime(t_start);
                                if dt >= dtstart {
                                    cands.insert(dt);
                                }
                            }
                        }
                    }
                }

                let cands = apply_bysetpos(cands.into_iter().collect(), &rule.bysetpos);
                let mut stop = false;
                for cur in cands {
                    if cur > limit_end {
                        stop = true;
                        break;
                    }
                    emitted += 1;
                    if cur >= win_start {
                        out.push(cur);
                    }
                    if emitted >= max_total {
                        stop = true;
                        break;
                    }
                }
                if stop {
                    break;
                }
                y += rule.interval;
            }
        }
        Freq::Hourly | Freq::Minutely | Freq::Secondly => {
            let secs_step = match rule.freq {
                Freq::Hourly => 3600 * rule.interval,
                Freq::Minutely => 60 * rule.interval,
                Freq::Secondly => rule.interval,
                _ => unreachable!(),
            };
            let mut cur = dtstart;
            if rule.count.is_none() && cur < win_start {
                let diff_secs = win_start.duration_since(cur).as_secs();
                let steps = diff_secs.div_euclid(secs_step);
                if steps > 0 {
                    if let Some(jump_secs) = steps.checked_mul(secs_step)
                        && let Ok(jumped) = cur.checked_add(SignedDuration::from_secs(jump_secs))
                    {
                        cur = jumped;
                    } else {
                        return out;
                    }
                }
                while cur < win_start && cur <= limit_end {
                    let Ok(next) = cur.checked_add(SignedDuration::from_secs(secs_step)) else {
                        return out;
                    };
                    cur = next;
                }
            }
            let mut iters = 0usize;
            while iters < 200_000 {
                iters += 1;
                if cur > limit_end {
                    break;
                }
                emitted += 1;
                if cur >= win_start {
                    out.push(cur);
                }
                if emitted >= max_total {
                    break;
                }
                let Ok(next) = cur.checked_add(SignedDuration::from_secs(secs_step)) else {
                    break;
                };
                cur = next;
            }
        }
    }
    out
}
