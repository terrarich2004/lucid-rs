//! ICS calendar fetcher, VTIMEZONE + RFC 5545 RRULE expander matching `calfeeds.py` 1:1.

mod fetch;
mod ics;
mod rrule;
mod tz;

pub use ics::{split_prop, unescape, unfold};

use fetch::fetch_ics;
use ics::{EventProps, parse_duration, parse_ics, unescape as ics_unescape};
use jiff::civil::DateTime;
use jiff::{SignedDuration, Timestamp, Zoned};
use lucid_core::atomic_write_text;
use rayon::prelude::*;
use rrule::expand_rrule_naive;
use rrule::parse_rrule;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_json::ser::Formatter;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tz::{
    CalWhen, TzCache, VTimezone, as_dt, dt_to_utc_ts, expand_rrule_aware, ts_to_local_dt, when,
    zone_of,
};

const PAST_DAYS: i64 = 62;
const AHEAD_DAYS: i64 = 366;
const MAX_PER_FEED: usize = 3000;
const MAX_SPAN_DAYS: i64 = 31;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct CalEventOut {
    id: String,
    name: String,
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    #[serde(rename = "allDay")]
    all_day: bool,
    repeat: String,
    feed: String,
    cal: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct FeedStatusOut {
    ok: bool,
    at: u64,
    count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct OrderedStatus(Vec<(String, FeedStatusOut)>);

impl OrderedStatus {
    fn get(&self, id: &str) -> Option<&FeedStatusOut> {
        self.0.iter().rfind(|(k, _)| k == id).map(|(_, st)| st)
    }
}

impl Serialize for OrderedStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for OrderedStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedStatusVisitor;
        impl<'de> Visitor<'de> for OrderedStatusVisitor {
            type Value = OrderedStatus;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of feed id to feed status")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((k, v)) = access.next_entry::<String, FeedStatusOut>()? {
                    entries.push((k, v));
                }
                Ok(OrderedStatus(entries))
            }
        }
        deserializer.deserialize_map(OrderedStatusVisitor)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct CalCacheOut {
    events: Vec<CalEventOut>,
    status: OrderedStatus,
}

struct PyJsonFormatter;

impl Formatter for PyJsonFormatter {
    fn begin_array_value<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + std::io::Write>(
        &mut self,
        writer: &mut W,
    ) -> std::io::Result<()> {
        writer.write_all(b": ")
    }
}

fn occurrences(
    events: &[EventProps],
    zones: &HashMap<String, VTimezone>,
    now: &Zoned,
) -> Vec<CalEventOut> {
    let local_tz = now.time_zone();
    let now_ts = now.timestamp();
    let lo_ts = now_ts - SignedDuration::from_hours(24 * PAST_DAYS);
    let hi_ts = now_ts + SignedDuration::from_hours(24 * AHEAD_DAYS);
    let lo_naive = now.datetime() - SignedDuration::from_hours(24 * PAST_DAYS);
    let hi_naive = now.datetime() + SignedDuration::from_hours(24 * AHEAD_DAYS);
    let mut tz_cache = TzCache::new();

    let mut moved: HashMap<String, Vec<CalWhen>> = HashMap::new();
    for ev in events {
        if let Some(rec) = ev.get("RECURRENCE-ID").and_then(|v| v.first())
            && let Some(uid_prop) = ev.get("UID").and_then(|v| v.first())
            && let Some(w) = when(&rec.0, &rec.1, zones)
        {
            moved.entry(uid_prop.1.clone()).or_default().push(w);
        }
    }

    let mut out = Vec::new();
    for ev in events {
        let Some((dt_p, dt_v)) = ev.get("DTSTART").and_then(|v| v.first()) else {
            continue;
        };
        let Some(start) = when(dt_p, dt_v, zones) else {
            continue;
        };
        let uid = ev
            .get("UID")
            .and_then(|v| v.first())
            .map(|(_, s)| s.as_str())
            .unwrap_or("");
        let all_day = matches!(start, CalWhen::Date(_));
        let first_dt = as_dt(&start);

        let span = if let Some((ep, evv)) = ev.get("DTEND").and_then(|v| v.first()) {
            let Some(end_w) = when(ep, evv, zones) else {
                continue;
            };
            as_dt(&end_w).duration_since(first_dt)
        } else if let Some((_, dv)) = ev.get("DURATION").and_then(|v| v.first()) {
            parse_duration(dv)
        } else if all_day {
            SignedDuration::from_hours(24)
        } else {
            SignedDuration::ZERO
        };

        if ev
            .get("STATUS")
            .and_then(|v| v.first())
            .is_some_and(|(_, s)| s.eq_ignore_ascii_case("CANCELLED"))
        {
            continue;
        }

        let local_starts: Vec<DateTime> = if let Some(start_zone) = zone_of(&start) {
            let win_lo = lo_ts - span;
            let win_hi = hi_ts;
            let mut set: BTreeSet<Timestamp> = BTreeSet::new();
            if ev.contains_key("RRULE") && !ev.contains_key("RECURRENCE-ID") {
                if let Some(rrs) = ev.get("RRULE") {
                    for (_, rstr) in rrs {
                        if let Some(rule) = parse_rrule(rstr) {
                            for ts in expand_rrule_aware(
                                &rule,
                                first_dt,
                                start_zone,
                                win_lo,
                                win_hi,
                                &mut tz_cache,
                            ) {
                                set.insert(ts);
                            }
                        }
                    }
                }
                for (rp, rv) in ev.get("RDATE").into_iter().flatten() {
                    for one in rv.split(',') {
                        if let Some(w) = when(rp, one, zones) {
                            let z = zone_of(&w).unwrap_or(start_zone);
                            if let Some(ts) = dt_to_utc_ts(as_dt(&w), z, &mut tz_cache)
                                && ts >= win_lo
                                && ts <= win_hi
                            {
                                set.insert(ts);
                            }
                        }
                    }
                }
                for (ep, evv) in ev.get("EXDATE").into_iter().flatten() {
                    for one in evv.split(',') {
                        if let Some(w) = when(ep, one, zones) {
                            let z = zone_of(&w).unwrap_or(start_zone);
                            if let Some(ts) = dt_to_utc_ts(as_dt(&w), z, &mut tz_cache) {
                                set.remove(&ts);
                            }
                        }
                    }
                }
                if let Some(mvs) = moved.get(uid) {
                    for w in mvs {
                        let z = zone_of(w).unwrap_or(start_zone);
                        if let Some(ts) = dt_to_utc_ts(as_dt(w), z, &mut tz_cache) {
                            set.remove(&ts);
                        }
                    }
                }
            } else if let Some(ts) = dt_to_utc_ts(first_dt, start_zone, &mut tz_cache)
                && ts >= win_lo
                && ts <= win_hi
            {
                set.insert(ts);
            }
            set.into_iter()
                .map(|ts| ts_to_local_dt(ts, local_tz))
                .collect()
        } else {
            let win_lo = lo_naive - span;
            let win_hi = hi_naive;
            let mut set: BTreeSet<DateTime> = BTreeSet::new();
            if ev.contains_key("RRULE") && !ev.contains_key("RECURRENCE-ID") {
                if let Some(rrs) = ev.get("RRULE") {
                    for (_, rstr) in rrs {
                        if let Some(rule) = parse_rrule(rstr) {
                            for dt in expand_rrule_naive(&rule, first_dt, win_lo, win_hi) {
                                set.insert(dt);
                            }
                        }
                    }
                }
                for (rp, rv) in ev.get("RDATE").into_iter().flatten() {
                    for one in rv.split(',') {
                        if let Some(w) = when(rp, one, zones) {
                            let dt = match zone_of(&w) {
                                Some(z) => dt_to_utc_ts(as_dt(&w), z, &mut tz_cache)
                                    .map(|ts| ts_to_local_dt(ts, local_tz))
                                    .unwrap_or_else(|| as_dt(&w)),
                                None => as_dt(&w),
                            };
                            if dt >= win_lo && dt <= win_hi {
                                set.insert(dt);
                            }
                        }
                    }
                }
                for (ep, evv) in ev.get("EXDATE").into_iter().flatten() {
                    for one in evv.split(',') {
                        if let Some(w) = when(ep, one, zones) {
                            let dt = match zone_of(&w) {
                                Some(z) => dt_to_utc_ts(as_dt(&w), z, &mut tz_cache)
                                    .map(|ts| ts_to_local_dt(ts, local_tz))
                                    .unwrap_or_else(|| as_dt(&w)),
                                None => as_dt(&w),
                            };
                            set.remove(&dt);
                        }
                    }
                }
                if let Some(mvs) = moved.get(uid) {
                    for w in mvs {
                        let dt = match zone_of(w) {
                            Some(z) => dt_to_utc_ts(as_dt(w), z, &mut tz_cache)
                                .map(|ts| ts_to_local_dt(ts, local_tz))
                                .unwrap_or_else(|| as_dt(w)),
                            None => as_dt(w),
                        };
                        set.remove(&dt);
                    }
                }
            } else if first_dt >= win_lo && first_dt <= win_hi {
                set.insert(first_dt);
            }
            set.into_iter().collect()
        };

        let title = ics_unescape(
            ev.get("SUMMARY")
                .and_then(|v| v.first())
                .map(|(_, s)| s.as_str())
                .unwrap_or(""),
        )
        .trim()
        .to_owned();

        let span_days = span.as_secs().div_euclid(86400);
        let days = if all_day {
            span_days.clamp(1, MAX_SPAN_DAYS)
        } else {
            1
        };

        for s in local_starts {
            for i in 0..days {
                let Ok(d) = s.checked_add(SignedDuration::from_hours(24 * i)) else {
                    continue;
                };
                let id_str = format!(
                    "{uid}@{:04}{:02}{:02}T{:02}{:02}",
                    d.year(),
                    d.month(),
                    d.day(),
                    d.hour(),
                    d.minute()
                );
                out.push(CalEventOut {
                    id: id_str,
                    name: title.clone(),
                    year: i64::from(d.year()),
                    month: i64::from(d.month()) - 1,
                    day: i64::from(d.day()),
                    hour: if all_day { 0 } else { i64::from(d.hour()) },
                    minute: if all_day { 0 } else { i64::from(d.minute()) },
                    all_day,
                    repeat: String::new(),
                    feed: String::new(),
                    cal: String::new(),
                });
            }
        }
    }
    out
}

fn feed_id_str(f: &Value) -> String {
    f.get("id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| f.get("id").map(Value::to_string).unwrap_or_default())
}

fn refresh_with<F>(feeds: &[Value], old: &CalCacheOut, now: &Zoned, fetcher: F) -> CalCacheOut
where
    F: Fn(&str) -> Result<String, String> + Sync,
{
    let per_feed: Vec<(String, Vec<CalEventOut>, FeedStatusOut)> = feeds
        .par_iter()
        .map(|f| {
            let fid = feed_id_str(f);
            let name = f
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_default();
            let url = f.get("url").and_then(|v| v.as_str()).unwrap_or("");

            let (mut got, st) = match fetcher(url) {
                Ok(text) => {
                    let (evs, zones) = parse_ics(&text);
                    let mut g = occurrences(&evs, &zones, now);
                    g.truncate(MAX_PER_FEED);
                    let ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let st = FeedStatusOut {
                        ok: true,
                        at: ms,
                        count: g.len(),
                        error: None,
                    };
                    (g, st)
                }
                Err(err) => {
                    let kept: Vec<CalEventOut> = old
                        .events
                        .iter()
                        .filter(|e| e.feed == fid)
                        .cloned()
                        .collect();
                    let prev_at = old.status.get(&fid).map_or(0, |s| s.at);
                    let short_err: String = err.chars().take(160).collect();
                    let st = FeedStatusOut {
                        ok: false,
                        at: prev_at,
                        count: kept.len(),
                        error: Some(short_err),
                    };
                    (kept, st)
                }
            };

            let pfx = format!("{fid}:");
            for e in &mut got {
                e.feed = fid.clone();
                e.cal = name.clone();
                if !e.id.starts_with(&pfx) {
                    e.id = format!("{pfx}{}", e.id);
                }
            }
            (fid, got, st)
        })
        .collect();

    let mut events = Vec::new();
    let mut status_map: HashMap<String, FeedStatusOut> = HashMap::with_capacity(per_feed.len());
    let mut order: Vec<String> = Vec::with_capacity(per_feed.len());
    let mut seen = HashSet::with_capacity(per_feed.len());
    for (fid, got, st) in per_feed {
        events.extend(got);
        if seen.insert(fid.clone()) {
            order.push(fid.clone());
        }
        status_map.insert(fid, st);
    }

    let ordered_status = order
        .into_iter()
        .filter_map(|fid| status_map.remove(&fid).map(|st| (fid, st)))
        .collect();

    CalCacheOut {
        events,
        status: OrderedStatus(ordered_status),
    }
}

fn serialize_cache_python_style(out: &CalCacheOut) -> Result<String, String> {
    let mut buf = Vec::with_capacity(256);
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, PyJsonFormatter);
    out.serialize(&mut ser).map_err(|e| e.to_string())?;
    String::from_utf8(buf).map_err(|e| e.to_string())
}

fn selftest() -> i32 {
    let ics = [
        "BEGIN:VCALENDAR",
        "BEGIN:VTIMEZONE",
        "TZID:Romance Standard Time",
        "BEGIN:STANDARD",
        "DTSTART:16010101T030000",
        "TZOFFSETFROM:+0200",
        "TZOFFSETTO:+0100",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10",
        "END:STANDARD",
        "BEGIN:DAYLIGHT",
        "DTSTART:16010101T020000",
        "TZOFFSETFROM:+0100",
        "TZOFFSETTO:+0200",
        "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3",
        "END:DAYLIGHT",
        "END:VTIMEZONE",
        "BEGIN:VEVENT",
        "UID:a",
        "DTSTART:20261202T150000Z",
        "DTEND:20261202T160000Z",
        "SUMMARY:Dentist\\, Dr. X",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:b",
        "DTSTART;VALUE=DATE:20261224",
        "DTEND;VALUE=DATE:20261227",
        "SUMMARY:Holidays",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:c",
        "DTSTART;TZID=Romance Standard Time:20261130T090000",
        "DTEND;TZID=Romance Standard Time:20261130T093000",
        "RRULE:FREQ=WEEKLY;COUNT=4",
        "EXDATE;TZID=Romance Standard Time:20261207T090000",
        "SUMMARY:Stand",
        " up",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:c",
        "RECURRENCE-ID;TZID=Romance Standard Time:20261214T090000",
        "DTSTART;TZID=Romance Standard Time:20261214T110000",
        "SUMMARY:Standup moved",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:d",
        "DTSTART:20261203T100000Z",
        "STATUS:CANCELLED",
        "SUMMARY:Gone",
        "END:VEVENT",
        "BEGIN:VEVENT",
        "UID:e",
        "SUMMARY:no start",
        "END:VEVENT",
        "END:VCALENDAR",
        "",
    ]
    .join("\r\n");

    let Ok(dt_now) = DateTime::new(2026, 11, 25, 0, 0, 0, 0) else {
        return 1;
    };
    let Ok(now) = dt_now.to_zoned(jiff::tz::TimeZone::UTC) else {
        return 1;
    };
    let feeds = vec![serde_json::json!({ "id": "f1", "name": "Work", "url": "x" })];
    let got = refresh_with(&feeds, &CalCacheOut::default(), &now, |_| Ok(ics.clone()));
    let mut names: Vec<(String, i64, i64, i64, i64, i64)> = got
        .events
        .iter()
        .map(|e| (e.name.clone(), e.year, e.month + 1, e.day, e.hour, e.minute))
        .collect();
    names.sort();
    assert!(names.contains(&("Dentist, Dr. X".to_owned(), 2026, 12, 2, 15, 0)));
    let hols: Vec<_> = names
        .iter()
        .filter(|n| n.0 == "Holidays")
        .cloned()
        .collect();
    assert_eq!(
        hols,
        vec![
            ("Holidays".to_owned(), 2026, 12, 24, 0, 0),
            ("Holidays".to_owned(), 2026, 12, 25, 0, 0),
            ("Holidays".to_owned(), 2026, 12, 26, 0, 0),
        ]
    );
    let stand: Vec<_> = names.iter().filter(|n| n.0 == "Standup").cloned().collect();
    assert_eq!(
        stand,
        vec![
            ("Standup".to_owned(), 2026, 11, 30, 8, 0),
            ("Standup".to_owned(), 2026, 12, 21, 8, 0),
        ]
    );
    assert!(names.contains(&("Standup moved".to_owned(), 2026, 12, 14, 10, 0)));
    assert!(!names.iter().any(|n| n.0 == "Gone" || n.0 == "no start"));
    assert!(got.status.get("f1").is_some_and(|s| s.ok));

    let again = refresh_with(&feeds, &got, &now, |_| Err("offline".to_owned()));
    assert_eq!(again.events.len(), got.events.len());
    assert!(again.status.get("f1").is_some_and(|s| !s.ok));

    println!("ok {} events", got.events.len());
    0
}

/// Entrypoint for `lucid-rs calfeeds <feeds_json|-> <cache_path>` or `--test`.
pub fn run_calfeeds(argv: &[String]) -> i32 {
    if argv.len() == 1 && argv[0] == "--test" {
        return selftest();
    }
    if argv.len() < 2 {
        eprintln!(
            "usage: calfeeds.py '<feeds json>' <cache path> | calfeeds.py - <cache path> | calfeeds.py --test"
        );
        return 1;
    }
    let raw = if argv[0] == "-" {
        env::var("LUCID_CAL_FEEDS").unwrap_or_default()
    } else {
        argv[0].clone()
    };
    let feeds: Vec<Value> =
        match serde_json::from_str(if raw.trim().is_empty() { "[]" } else { &raw }) {
            Ok(Value::Array(a)) => a,
            Ok(_) => Vec::new(),
            Err(e) => {
                eprintln!("calfeeds: invalid feeds json: {e}");
                return 1;
            }
        };
    let cache_path = Path::new(&argv[1]);
    let old: CalCacheOut = fs::read_to_string(cache_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let now = Zoned::now();
    let data = refresh_with(&feeds, &old, &now, fetch_ics);
    let serialized = match serialize_cache_python_style(&data) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("calfeeds: failed encoding cache: {e}");
            return 1;
        }
    };
    if let Err(e) = atomic_write_text(cache_path, &serialized, None) {
        eprintln!("calfeeds: failed writing cache: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::Weekday;
    use jiff::tz::TimeZone;

    #[test]
    fn selftest_matches_calfeeds_py_verbatim() {
        assert_eq!(selftest(), 0);
        assert_eq!(run_calfeeds(&["--test".to_owned()]), 0);
    }

    #[test]
    fn parses_duration_and_quoted_params() {
        assert_eq!(
            parse_duration("P2DT3H15M"),
            SignedDuration::from_secs(2 * 86400 + 3 * 3600 + 900)
        );
        let (n, p, v) = split_prop("DTSTART;TZID=\"America/New_York\":20261201T090000").unwrap();
        assert_eq!(n, "DTSTART");
        assert_eq!(p.get("TZID").map(String::as_str), Some("America/New_York"));
        assert_eq!(v, "20261201T090000");
    }

    #[test]
    fn unfold_leading_ws_and_rrule_utf8_byday_do_not_panic() {
        let lines = unfold("   leading\r\nSUMMARY:hi\r\n there\r\n");
        assert_eq!(lines, vec!["   leading", "SUMMARY:hithere"]);

        let rule = parse_rrule("FREQ=MONTHLY;BYDAY=éA,1\u{00e9},2MO,-1FR").unwrap();
        assert_eq!(rule.byday.len(), 2);
        assert_eq!(rule.byday[0].nth, Some(2));
        assert_eq!(rule.byday[0].weekday, Weekday::Monday);
        assert_eq!(rule.byday[1].nth, Some(-1));
        assert_eq!(rule.byday[1].weekday, Weekday::Friday);
    }

    #[test]
    fn fetch_ics_rejects_file_scheme() {
        assert!(fetch_ics("file:///etc/passwd").is_err());
    }

    #[test]
    fn interval_65536_and_40000_do_not_loop_or_wrap() {
        let r65k = parse_rrule("FREQ=YEARLY;INTERVAL=65536").unwrap();
        assert_eq!(r65k.interval, 10_000);
        let r40k = parse_rrule("FREQ=YEARLY;INTERVAL=40000").unwrap();
        assert_eq!(r40k.interval, 10_000);

        let start = DateTime::new(2020, 1, 1, 9, 0, 0, 0).unwrap();
        let win_s = DateTime::new(2020, 1, 1, 0, 0, 0, 0).unwrap();
        let win_e = DateTime::new(2030, 1, 1, 0, 0, 0, 0).unwrap();

        assert_eq!(expand_rrule_naive(&r65k, start, win_s, win_e), vec![start]);
        assert_eq!(expand_rrule_naive(&r40k, start, win_s, win_e), vec![start]);

        let rd = parse_rrule("FREQ=DAILY;INTERVAL=65536").unwrap();
        assert_eq!(rd.interval, 10_000);
    }

    #[test]
    fn minutely_starting_over_138_days_ago_emits_in_window() {
        let rule = parse_rrule("FREQ=MINUTELY;INTERVAL=2").unwrap();
        let dtstart = DateTime::new(2026, 1, 1, 0, 0, 0, 0).unwrap();
        // ~181 days later (> 260,000 minutes > 200,000 iteration limit without O(1) fast-forward).
        let win_start = DateTime::new(2026, 7, 1, 12, 0, 0, 0).unwrap();
        let win_end = DateTime::new(2026, 7, 1, 12, 5, 0, 0).unwrap();

        let occs = expand_rrule_naive(&rule, dtstart, win_start, win_end);
        assert_eq!(
            occs,
            vec![
                DateTime::new(2026, 7, 1, 12, 0, 0, 0).unwrap(),
                DateTime::new(2026, 7, 1, 12, 2, 0, 0).unwrap(),
                DateTime::new(2026, 7, 1, 12, 4, 0, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn vtimezone_1601_transition_matches_exact_utc_timestamp() {
        let ics = [
            "BEGIN:VCALENDAR",
            "BEGIN:VTIMEZONE",
            "TZID:Romance Standard Time",
            "BEGIN:STANDARD",
            "DTSTART:16010101T030000",
            "TZOFFSETFROM:+0200",
            "TZOFFSETTO:+0100",
            "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10",
            "END:STANDARD",
            "BEGIN:DAYLIGHT",
            "DTSTART:16010101T020000",
            "TZOFFSETFROM:+0100",
            "TZOFFSETTO:+0200",
            "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3",
            "END:DAYLIGHT",
            "END:VTIMEZONE",
            "END:VCALENDAR",
        ]
        .join("\r\n");

        let (_, zones) = parse_ics(&ics);
        let z = tz::zone_for(Some("Romance Standard Time"), &zones).unwrap();
        let mut cache = TzCache::new();

        // Summer (CEST +0200): 2026-07-15T12:00:00 -> 2026-07-15T10:00:00Z
        let summer = DateTime::new(2026, 7, 15, 12, 0, 0, 0).unwrap();
        let summer_ts = dt_to_utc_ts(summer, &z, &mut cache).unwrap();
        assert_eq!(
            summer_ts,
            DateTime::new(2026, 7, 15, 10, 0, 0, 0)
                .unwrap()
                .to_zoned(TimeZone::UTC)
                .unwrap()
                .timestamp()
        );

        // Winter (CET +0100): 2026-11-30T09:00:00 -> 2026-11-30T08:00:00Z
        let winter = DateTime::new(2026, 11, 30, 9, 0, 0, 0).unwrap();
        let winter_ts = dt_to_utc_ts(winter, &z, &mut cache).unwrap();
        assert_eq!(
            winter_ts,
            DateTime::new(2026, 11, 30, 8, 0, 0, 0)
                .unwrap()
                .to_zoned(TimeZone::UTC)
                .unwrap()
                .timestamp()
        );

        assert!(cache.contains_key(&("Romance Standard Time".to_owned(), 2026)));
    }

    #[test]
    fn parallel_refresh_preserves_feed_order() {
        let now = DateTime::new(2026, 12, 1, 0, 0, 0, 0)
            .unwrap()
            .to_zoned(TimeZone::UTC)
            .unwrap();
        let feeds = vec![
            serde_json::json!({ "id": "f1", "name": "One", "url": "1" }),
            serde_json::json!({ "id": "f2", "name": "Two", "url": "2" }),
            serde_json::json!({ "id": "f3", "name": "Three", "url": "3" }),
        ];
        let out = refresh_with(&feeds, &CalCacheOut::default(), &now, |url| {
            Ok(format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:u{url}\r\nDTSTART:20261202T100000Z\r\nSUMMARY:Ev{url}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            ))
        });
        let feeds_order: Vec<&str> = out.events.iter().map(|e| e.feed.as_str()).collect();
        assert_eq!(feeds_order, vec!["f1", "f2", "f3"]);
        let status_keys: Vec<&str> = out.status.0.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(status_keys, vec!["f1", "f2", "f3"]);
    }
}
