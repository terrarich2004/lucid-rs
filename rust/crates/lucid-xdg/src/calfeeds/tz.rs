use super::ics::{parse_date, parse_naive_dt};
use super::rrule::{RRule, RRuleUntil, expand_rrule_naive};
use jiff::civil::{Date, DateTime};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub(super) struct VtzComponent {
    pub(super) dtstart: DateTime,
    pub(super) offset_from_secs: i32,
    pub(super) offset_to_secs: i32,
    pub(super) rrule: Option<RRule>,
    pub(super) rdates: Vec<DateTime>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct VTimezone {
    pub(super) tzid: String,
    pub(super) comps: Vec<VtzComponent>,
}

#[derive(Debug, Clone)]
pub(super) enum ZoneRef {
    Iana(TimeZone),
    Custom(VTimezone),
}

#[derive(Debug, Clone)]
pub(super) enum CalWhen {
    Date(Date),
    DateTime { dt: DateTime, zone: Option<ZoneRef> },
}

pub(super) type TzCache = HashMap<(String, i16), Vec<(DateTime, i32)>>;

pub(super) fn zone_for(tzid: Option<&str>, zones: &HashMap<String, VTimezone>) -> Option<ZoneRef> {
    let id = tzid?.trim();
    if id.is_empty() {
        return None;
    }
    if let Ok(tz) = TimeZone::get(id) {
        return Some(ZoneRef::Iana(tz));
    }
    zones.get(id).cloned().map(ZoneRef::Custom)
}

pub(super) fn when(
    params: &HashMap<String, String>,
    value: &str,
    zones: &HashMap<String, VTimezone>,
) -> Option<CalWhen> {
    let val = value.trim();
    if params.get("VALUE").is_some_and(|v| v == "DATE") || val.len() == 8 {
        return parse_date(val).map(CalWhen::Date);
    }
    let dt = parse_naive_dt(val)?;
    if val.ends_with('Z') {
        return Some(CalWhen::DateTime {
            dt,
            zone: Some(ZoneRef::Iana(TimeZone::UTC)),
        });
    }
    let z = zone_for(params.get("TZID").map(String::as_str), zones);
    Some(CalWhen::DateTime { dt, zone: z })
}

pub(super) fn as_dt(w: &CalWhen) -> DateTime {
    match w {
        CalWhen::Date(d) => d.at(0, 0, 0, 0),
        CalWhen::DateTime { dt, .. } => *dt,
    }
}

pub(super) fn zone_of(w: &CalWhen) -> Option<&ZoneRef> {
    match w {
        CalWhen::Date(_) => None,
        CalWhen::DateTime { zone, .. } => zone.as_ref(),
    }
}

pub(super) fn dt_to_utc_ts(dt: DateTime, z: &ZoneRef, cache: &mut TzCache) -> Option<Timestamp> {
    match z {
        ZoneRef::Iana(tz) => tz
            .to_ambiguous_zoned(dt)
            .compatible()
            .ok()
            .map(|z| z.timestamp()),
        ZoneRef::Custom(vtz) => {
            let off = vtz_offset_at(vtz, dt, cache);
            let offset = Offset::from_seconds(off).ok()?;
            offset.to_timestamp(dt).ok()
        }
    }
}

pub(super) fn ts_to_local_dt(ts: Timestamp, local_tz: &TimeZone) -> DateTime {
    ts.to_zoned(local_tz.clone()).datetime()
}

fn compute_year_transitions(vtz: &VTimezone, target_year: i16) -> Vec<(DateTime, i32)> {
    let mut out = Vec::new();
    let win_end = DateTime::new(target_year, 12, 31, 23, 59, 59, 0)
        .unwrap_or_else(|_| DateTime::new(9999, 12, 31, 23, 59, 59, 0).expect("valid max dt"));
    for comp in &vtz.comps {
        if comp.dtstart.year() > target_year {
            continue;
        }
        if let Some(ref rule) = comp.rrule {
            let lo_y = target_year.saturating_sub(1).max(comp.dtstart.year());
            let hi_y = target_year.saturating_add(1);
            let occs = expand_rrule_naive(
                rule,
                comp.dtstart,
                DateTime::new(lo_y, 1, 1, 0, 0, 0, 0).unwrap_or(comp.dtstart),
                DateTime::new(hi_y, 12, 31, 23, 59, 59, 0).unwrap_or(win_end),
            );
            for occ in occs {
                if occ.year() <= target_year {
                    out.push((occ, comp.offset_to_secs));
                }
            }
        } else {
            out.push((comp.dtstart, comp.offset_to_secs));
        }
        for &rd in &comp.rdates {
            if rd.year() <= target_year {
                out.push((rd, comp.offset_to_secs));
            }
        }
    }
    out.sort_by_key(|&(dt, _)| dt);
    out
}

pub(super) fn vtz_offset_at(vtz: &VTimezone, local_dt: DateTime, cache: &mut TzCache) -> i32 {
    if vtz.comps.is_empty() {
        return 0;
    }
    let target_year = local_dt.year();
    let transitions = cache
        .entry((vtz.tzid.clone(), target_year))
        .or_insert_with(|| compute_year_transitions(vtz, target_year));

    let mut best: Option<(DateTime, i32)> = None;
    for &(dt, off) in transitions.iter() {
        if dt <= local_dt && best.is_none_or(|(bt, _)| dt >= bt) {
            best = Some((dt, off));
        }
    }
    if let Some((_, off)) = best {
        return off;
    }
    vtz.comps
        .iter()
        .min_by_key(|c| c.dtstart)
        .map(|c| c.offset_from_secs)
        .unwrap_or(0)
}

pub(super) fn expand_rrule_aware(
    rule: &RRule,
    first_dt: DateTime,
    zone: &ZoneRef,
    win_start_ts: Timestamp,
    win_end_ts: Timestamp,
    cache: &mut TzCache,
) -> Vec<Timestamp> {
    let win_start_local = win_start_ts
        .to_zoned(TimeZone::UTC)
        .datetime()
        .checked_sub(SignedDuration::from_hours(36))
        .unwrap_or(first_dt);
    let win_end_local = win_end_ts
        .to_zoned(TimeZone::UTC)
        .datetime()
        .checked_add(SignedDuration::from_hours(36))
        .unwrap_or(first_dt);

    // Note: python-dateutil rrulestr with tz-aware dtstart expands wall-clock times in dtstart's tzinfo,
    // and enforces UNTIL in UTC if UNTIL ends with Z.
    let until_ts = rule.until.as_ref().and_then(|u| match u {
        RRuleUntil::Date(d) => dt_to_utc_ts(d.at(0, 0, 0, 0), zone, cache),
        RRuleUntil::DateTime { dt, is_utc } => {
            if *is_utc {
                dt_to_utc_ts(*dt, &ZoneRef::Iana(TimeZone::UTC), cache)
            } else {
                dt_to_utc_ts(*dt, zone, cache)
            }
        }
    });

    let mut rule_no_until = rule.clone();
    rule_no_until.until = None;
    let wall_occ = expand_rrule_naive(&rule_no_until, first_dt, win_start_local, win_end_local);

    let mut out = Vec::new();
    for dt in wall_occ {
        if let Some(ts) = dt_to_utc_ts(dt, zone, cache) {
            if let Some(uts) = until_ts
                && ts > uts
            {
                break;
            }
            if ts >= win_start_ts && ts <= win_end_ts {
                out.push(ts);
            }
        }
    }
    out
}
