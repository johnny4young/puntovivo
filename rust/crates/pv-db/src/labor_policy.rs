//! Pure labor/workforce domain logic: tenant wall-time conversion, weekly
//! availability evaluation, statutory overtime classification (CO/MX/CL/PE/AR),
//! and operational regular labor-cost estimation matching:
//! - `packages/server/src/services/labor/timezone.ts`
//! - `packages/server/src/services/labor/scheduled-shift-policy.ts`
//! - `packages/server/src/services/labor/availability.ts`
//! - `packages/server/src/services/labor/overtime-policy.ts`
//! - `packages/server/src/services/labor/overtime-calculator.ts`
//! - `packages/server/src/services/labor/employment-contract.ts`
//! - `packages/server/src/services/labor/labor-costing.ts`

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{
    DateTime, Datelike, Days, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat,
    TimeZone, Timelike, Utc,
};
use serde::{Deserialize, Serialize};

use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::money::round_money;

pub const SCHEDULE_ROLES: &[&str] = &["admin", "manager", "cashier", "viewer"];
pub const MAX_LIST_DAYS: i64 = 31;
pub const MAX_SHIFT_DURATION_MS: i64 = 24 * 60 * 60 * 1_000;
pub const BROAD_QUERY_MARGIN_MS: i64 = 36 * 60 * 60 * 1_000;
const MAX_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_991.0;

pub fn manager_can_target(actor_role: &str, target_role: &str) -> bool {
    if actor_role == "admin" {
        return SCHEDULE_ROLES.contains(&target_role);
    }
    actor_role == "manager" && matches!(target_role, "manager" | "cashier" | "viewer")
}

pub fn visible_roles_for_actor(actor_role: &str) -> Vec<&'static str> {
    SCHEDULE_ROLES
        .iter()
        .copied()
        .filter(|role| manager_can_target(actor_role, role))
        .collect()
}

pub fn parse_canonical_date(date: &str) -> Option<NaiveDate> {
    if date.len() != 10 {
        return None;
    }
    let bytes = date.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    if d.format("%Y-%m-%d").to_string() != date {
        return None;
    }
    Some(d)
}

pub fn parse_canonical_time(time: &str) -> Option<NaiveTime> {
    if time.len() != 5 {
        return None;
    }
    let bytes = time.as_bytes();
    if bytes[2] != b':' {
        return None;
    }
    let hour: u32 = time[0..2].parse().ok()?;
    let min: u32 = time[3..5].parse().ok()?;
    if hour > 23 || min > 59 {
        return None;
    }
    NaiveTime::from_hms_opt(hour, min, 0)
}

pub fn add_calendar_days_strict(date: &str, days: i64) -> Option<String> {
    let parsed = parse_canonical_date(date)?;
    let shifted = if days >= 0 {
        parsed.checked_add_days(Days::new(days as u64))?
    } else {
        parsed.checked_sub_days(Days::new(days.unsigned_abs()))?
    };
    Some(shifted.format("%Y-%m-%d").to_string())
}

/// Converts tenant wall time `(YYYY-MM-DD, HH:mm)` in `time_zone` to canonical UTC ISO-8601.
/// Rejects non-existent DST gap times; picks earliest instant on fall-back repeated times.
pub fn zoned_wall_time_to_iso(date: &str, time: &str, time_zone: &str) -> Option<String> {
    let d = parse_canonical_date(date)?;
    let t = parse_canonical_time(time)?;
    let tz = parse_supported_timezone(time_zone)?;
    let naive = NaiveDateTime::new(d, t);
    let dt = match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => dt,
        LocalResult::Ambiguous(earliest, _latest) => earliest,
        LocalResult::None => return None,
    };
    Some(
        dt.with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

/// Converts local calendar day `YYYY-MM-DD` in `time_zone` to the UTC ISO-8601
/// start instant of that day, including DST spring-forward days that skip 00:00.
pub fn zoned_day_start_to_iso(date: &str, time_zone: &str) -> Option<String> {
    let d = parse_canonical_date(date)?;
    let tz = parse_supported_timezone(time_zone)?;
    let start = crate::dashboard::local_day_start_to_utc(d, tz)?;
    Some(start.to_rfc3339_opts(SecondsFormat::Millis, true))
}

pub fn is_yyyy_mm_dd_format(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

pub fn parse_iso_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn is_utc_iso_datetime(raw: &str) -> bool {
    raw.ends_with('Z') && raw.contains('T') && parse_iso_ms(raw).is_some()
}

pub fn calendar_date_in_tz(iso: &str, time_zone: &str) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(iso).ok()?.with_timezone(&Utc);
    let tz = parse_supported_timezone(time_zone)?;
    Some(dt.with_timezone(&tz).format("%Y-%m-%d").to_string())
}

/// Weekday index matching JS `Date.prototype.getUTCDay()`: 0 = Sunday .. 6 = Saturday.
pub fn js_weekday(local_date: &str) -> Option<i64> {
    let d = parse_canonical_date(local_date)?;
    Some(i64::from(d.weekday().num_days_from_sunday()))
}

pub fn labor_week_start_date(local_date: &str, first_day_of_week: i64) -> Option<String> {
    let wd = js_weekday(local_date)?;
    let offset = (wd - first_day_of_week).rem_euclid(7);
    add_calendar_days_strict(local_date, -offset)
}

pub fn duration_seconds(start_iso: &str, end_iso: &str) -> i64 {
    let (Some(s), Some(e)) = (parse_iso_ms(start_iso), parse_iso_ms(end_iso)) else {
        return 0;
    };
    if e <= s { 0 } else { (e - s).div_euclid(1_000) }
}

pub fn overlap_seconds(
    start_iso: &str,
    end_iso: &str,
    window_start_iso: &str,
    window_end_iso: &str,
) -> i64 {
    let (Some(s), Some(e), Some(ws), Some(we)) = (
        parse_iso_ms(start_iso),
        parse_iso_ms(end_iso),
        parse_iso_ms(window_start_iso),
        parse_iso_ms(window_end_iso),
    ) else {
        return 0;
    };
    let from = s.max(ws);
    let to = e.min(we);
    if to <= from {
        0
    } else {
        (to - from).div_euclid(1_000)
    }
}

// ============================================================================
// WORKFORCE CALENDAR & AVAILABILITY WINDOWS
// ============================================================================

/// Validates a business-calendar date (`YYYY-MM-DD`, never year `0000`).
pub fn parse_workforce_date(date: &str) -> Option<NaiveDate> {
    if date.starts_with("0000-") {
        return None;
    }
    parse_canonical_date(date)
}

/// Resolves a half-open `[fromDate, untilDate)` time-off window in the business timezone,
/// matching `resolveTimeOffWindow` in `services/labor/time-off.ts`.
pub fn resolve_time_off_window_instants(
    from_date: &str,
    until_date: &str,
    time_zone: &str,
) -> Option<(String, String)> {
    let from = parse_workforce_date(from_date)?;
    let until = parse_workforce_date(until_date)?;
    let days = until.signed_duration_since(from).num_days();
    if !(1..=366).contains(&days) {
        return None;
    }
    let tz = parse_supported_timezone(time_zone)?;
    let start_iso = resolve_utc_day_window(from, tz)?.start_iso;
    let last_day = until.pred_opt()?;
    let end_iso = resolve_utc_day_window(last_day, tz)?.end_exclusive_iso;
    if end_iso <= start_iso {
        return None;
    }
    Some((start_iso, end_iso))
}

/// Resolves a `[fromDate, untilDate)` availability period (null `untilDate` = open-ended),
/// matching `resolveAvailabilityWindow` in `services/labor/availability.ts`.
pub fn resolve_availability_window_instants(
    from_date: &str,
    until_date: Option<&str>,
    time_zone: &str,
) -> Option<(String, Option<String>)> {
    let from = parse_workforce_date(from_date)?;
    let tz = parse_supported_timezone(time_zone)?;
    let start_iso = resolve_utc_day_window(from, tz)?.start_iso;
    let end_iso = match until_date {
        None => None,
        Some(raw) => {
            let until = parse_workforce_date(raw)?;
            if until <= from {
                return None;
            }
            let iso = resolve_utc_day_window(until, tz)?.start_iso;
            if iso <= start_iso {
                return None;
            }
            Some(iso)
        }
    };
    Some((start_iso, end_iso))
}

// ============================================================================
// WEEKLY AVAILABILITY COMPILER (`services/labor/availability.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvailabilitySlot {
    pub weekday: i64,
    pub start_minute: i64,
    pub end_minute: i64,
}

/// Validates and canonically sorts weekly availability slots (max 56, no overlaps).
pub fn validate_and_sort_availability_slots(
    slots: &[AvailabilitySlot],
) -> Result<Vec<AvailabilitySlot>, &'static str> {
    if slots.len() > 56 {
        return Err("Too many availability slots");
    }
    for s in slots {
        if !(1..=7).contains(&s.weekday)
            || !(0..=1439).contains(&s.start_minute)
            || !(1..=1440).contains(&s.end_minute)
            || s.end_minute <= s.start_minute
        {
            return Err("Split overnight windows at midnight");
        }
    }
    let mut ordered = slots.to_vec();
    ordered.sort_by_key(|s| (s.weekday, s.start_minute));
    for pair in ordered.windows(2) {
        if pair[0].weekday == pair[1].weekday && pair[0].end_minute > pair[1].start_minute {
            return Err("Weekly availability windows must not overlap");
        }
    }
    Ok(ordered)
}

pub fn availability_slots_allow_shift(
    policy_starts_at: &str,
    policy_ends_at: Option<&str>,
    policy_time_zone: &str,
    slots: &[AvailabilitySlot],
    shift_starts_at: &str,
    shift_ends_at: &str,
) -> bool {
    if validate_and_sort_availability_slots(slots).is_err() {
        return false;
    }

    let Some(tz) = parse_supported_timezone(policy_time_zone) else {
        return false;
    };
    let Some(eff_start) = parse_iso_ms(policy_starts_at) else {
        return false;
    };
    let eff_end = match policy_ends_at {
        Some(end) => match parse_iso_ms(end) {
            Some(ms) if ms > eff_start => Some(ms),
            _ => return false,
        },
        None => None,
    };
    let (Some(shift_start), Some(shift_end)) =
        (parse_iso_ms(shift_starts_at), parse_iso_ms(shift_ends_at))
    else {
        return false;
    };
    if shift_end <= shift_start || shift_end - shift_start > MAX_SHIFT_DURATION_MS {
        return false;
    }

    let start = eff_start.max(shift_start);
    let end = match eff_end {
        Some(e) => e.min(shift_end),
        None => shift_end,
    };

    let mut instant = start;
    while instant < end {
        let Some(utc_dt) = DateTime::<Utc>::from_timestamp_millis(instant) else {
            return false;
        };
        let local = utc_dt.with_timezone(&tz);
        // Reject odd-second historical timezone offsets just like TS `compileAvailability`.
        if local.second() != utc_dt.second() {
            return false;
        }
        let iso_wd = i64::from(local.weekday().number_from_monday());
        let minute = i64::from(local.hour()) * 60 + i64::from(local.minute());
        let covered = slots
            .iter()
            .any(|s| s.weekday == iso_wd && s.start_minute <= minute && s.end_minute > minute);
        if !covered {
            return false;
        }
        instant = (instant.div_euclid(60_000) + 1) * 60_000;
    }
    true
}

pub fn availability_policy_allows_shift(
    policy_starts_at: &str,
    policy_ends_at: Option<&str>,
    policy_time_zone: &str,
    raw_slots_json: &str,
    shift_starts_at: &str,
    shift_ends_at: &str,
) -> bool {
    let Ok(slots) = serde_json::from_str::<Vec<AvailabilitySlot>>(raw_slots_json) else {
        return false;
    };
    availability_slots_allow_shift(
        policy_starts_at,
        policy_ends_at,
        policy_time_zone,
        &slots,
        shift_starts_at,
        shift_ends_at,
    )
}

// ============================================================================
// STATUTORY OVERTIME POLICY & CALCULATOR (`overtime-{policy,calculator}.ts`)
// ============================================================================

const HOURS: i64 = 3_600;

const CO_SOURCES: &[&str] = &[
    "https://www.funcionpublica.gov.co/eva/gestornormativo/norma.php?i=260676",
    "https://www.funcionpublica.gov.co/eva/gestornormativo/norma.php?i=166506",
    "https://www1.funcionpublica.gov.co/eva/gestornormativo/norma.php?50=&i=281",
];
const CL_SOURCES: &[&str] = &[
    "https://www.dt.gob.cl/portal/1628/w3-article-60176.html",
    "https://dt.gob.cl/portal/1628/w3-article-60151.html",
];
const MX_SOURCES: &[&str] = &["https://www.diputados.gob.mx/LeyesBiblio/pdf/LFT.pdf"];
const PE_SOURCES: &[&str] = &[
    "https://www.gob.pe/institucion/sunafil/noticias/1100081-conoce-las-diferencias-entre-trabajo-forzoso-y-trabajo-en-sobretiempo",
];
const AR_SOURCES: &[&str] =
    &["https://www.argentina.gob.ar/justicia/derechofacil/leysimple/jornada-de-trabajo"];

const CO_LIMITS: &[&str] = &[
    "contracted_schedule",
    "holiday_calendar",
    "colombia_flexible_schedule",
];
const MX_LIMITS: &[&str] = &[
    "contracted_schedule",
    "holiday_calendar",
    "collective_agreement",
    "mexico_shift_type",
];
const GENERIC_LIMITS: &[&str] = &[
    "contracted_schedule",
    "holiday_calendar",
    "collective_agreement",
];

#[derive(Debug, Clone, Copy)]
pub struct OvertimePolicyProfile {
    pub id: &'static str,
    pub country_code: &'static str,
    pub effective_from: &'static str,
    pub weekly_regular_seconds: i64,
    pub daily_regular_seconds: Option<i64>,
    pub day_start_minute: Option<i64>,
    pub night_start_minute: Option<i64>,
    pub limitations: &'static [&'static str],
    pub source_urls: &'static [&'static str],
}

const PROFILES: &[OvertimePolicyProfile] = &[
    OvertimePolicyProfile {
        id: "CO-2021-48H",
        country_code: "CO",
        effective_from: "0001-01-01",
        weekly_regular_seconds: 48 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(21 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CO-2023-47H",
        country_code: "CO",
        effective_from: "2023-07-15",
        weekly_regular_seconds: 47 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(21 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CO-2024-46H",
        country_code: "CO",
        effective_from: "2024-07-15",
        weekly_regular_seconds: 46 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(21 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CO-2025-44H",
        country_code: "CO",
        effective_from: "2025-07-15",
        weekly_regular_seconds: 44 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(21 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CO-2025-44H-NIGHT-19",
        country_code: "CO",
        effective_from: "2025-12-25",
        weekly_regular_seconds: 44 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(19 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CO-2026-42H",
        country_code: "CO",
        effective_from: "2026-07-15",
        weekly_regular_seconds: 42 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: Some(6 * 60),
        night_start_minute: Some(19 * 60),
        limitations: CO_LIMITS,
        source_urls: CO_SOURCES,
    },
    OvertimePolicyProfile {
        id: "MX-48H",
        country_code: "MX",
        effective_from: "0001-01-01",
        weekly_regular_seconds: 48 * HOURS,
        daily_regular_seconds: Some(8 * HOURS),
        day_start_minute: None,
        night_start_minute: None,
        limitations: MX_LIMITS,
        source_urls: MX_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CL-45H",
        country_code: "CL",
        effective_from: "0001-01-01",
        weekly_regular_seconds: 45 * HOURS,
        daily_regular_seconds: None,
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: CL_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CL-2024-44H",
        country_code: "CL",
        effective_from: "2024-04-26",
        weekly_regular_seconds: 44 * HOURS,
        daily_regular_seconds: None,
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: CL_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CL-2026-42H",
        country_code: "CL",
        effective_from: "2026-04-26",
        weekly_regular_seconds: 42 * HOURS,
        daily_regular_seconds: None,
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: CL_SOURCES,
    },
    OvertimePolicyProfile {
        id: "CL-2028-40H",
        country_code: "CL",
        effective_from: "2028-04-26",
        weekly_regular_seconds: 40 * HOURS,
        daily_regular_seconds: None,
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: CL_SOURCES,
    },
    OvertimePolicyProfile {
        id: "PE-48H",
        country_code: "PE",
        effective_from: "0001-01-01",
        weekly_regular_seconds: 48 * HOURS,
        daily_regular_seconds: Some(8 * HOURS),
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: PE_SOURCES,
    },
    OvertimePolicyProfile {
        id: "AR-48H",
        country_code: "AR",
        effective_from: "0001-01-01",
        weekly_regular_seconds: 48 * HOURS,
        daily_regular_seconds: Some(9 * HOURS),
        day_start_minute: None,
        night_start_minute: None,
        limitations: GENERIC_LIMITS,
        source_urls: AR_SOURCES,
    },
];

pub fn is_overtime_country(country_code: &str) -> bool {
    matches!(country_code, "CO" | "MX" | "CL" | "PE" | "AR")
}

pub fn resolve_overtime_policy(
    country_code: &str,
    local_date: &str,
) -> Option<OvertimePolicyProfile> {
    if !is_overtime_country(country_code) {
        return None;
    }
    let mut resolved: Option<OvertimePolicyProfile> = None;
    for &profile in PROFILES {
        if profile.country_code == country_code
            && profile.effective_from <= local_date
            && resolved.is_none_or(|r| profile.effective_from > r.effective_from)
        {
            resolved = Some(profile);
        }
    }
    resolved
}

pub fn profiles_in_range(
    country_code: &str,
    from_date: &str,
    to_date: &str,
) -> Vec<OvertimePolicyProfile> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut date = from_date.to_string();
    while date.as_str() < to_date {
        if let Some(p) = resolve_overtime_policy(country_code, &date)
            && seen.insert(p.id)
        {
            out.push(p);
        }
        let Some(next) = add_calendar_days_strict(&date, 1) else {
            break;
        };
        date = next;
    }
    out
}

#[derive(Debug, Clone)]
pub struct OvertimeBreakInput {
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OvertimeShiftInput {
    pub id: String,
    pub user_id: String,
    pub started_at: String,
    pub ended_at: String,
    pub breaks: Vec<OvertimeBreakInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertimePremiumAllocation {
    pub code: &'static str,
    pub multiplier: f64,
    pub seconds: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OvertimeShiftAllocation {
    pub regular_seconds: i64,
    pub overtime_seconds: i64,
    pub premiums: Vec<OvertimePremiumAllocation>,
    pub policy_ids: Vec<&'static str>,
}

struct WorkInterval {
    shift_id: String,
    user_id: String,
    start_ms: i64,
    end_ms: i64,
}

struct WorkSegment {
    shift_id: String,
    user_id: String,
    start_ms: i64,
    end_ms: i64,
    local_date: String,
    profile: OvertimePolicyProfile,
    local_start_minute: i64,
}

struct Accumulator {
    regular_ms: i64,
    overtime_ms: i64,
    premiums: Vec<(&'static str, f64, i64)>,
    policy_ids: Vec<&'static str>,
}

impl Accumulator {
    fn new() -> Self {
        Self {
            regular_ms: 0,
            overtime_ms: 0,
            premiums: Vec::new(),
            policy_ids: Vec::new(),
        }
    }

    fn add_policy(&mut self, id: &'static str) {
        if !self.policy_ids.contains(&id) {
            self.policy_ids.push(id);
        }
    }

    fn add_premium(&mut self, code: &'static str, multiplier: f64, ms: i64) {
        if let Some(entry) = self.premiums.iter_mut().find(|(c, _, _)| *c == code) {
            entry.2 += ms;
        } else {
            self.premiums.push((code, multiplier, ms));
        }
    }

    fn add_tiered_premium(
        &mut self,
        ms: i64,
        used_ms: i64,
        tier_ms: i64,
        first: (&'static str, f64),
        later: (&'static str, f64),
    ) {
        let first_ms = ms.min((tier_ms - used_ms).max(0));
        if first_ms > 0 {
            self.add_premium(first.0, first.1, first_ms);
        }
        let later_ms = ms - first_ms;
        if later_ms > 0 {
            self.add_premium(later.0, later.1, later_ms);
        }
    }
}

#[derive(Default)]
struct ThresholdState {
    regular_ms: i64,
    overtime_ms: i64,
}

fn work_intervals(shift: &OvertimeShiftInput) -> Vec<WorkInterval> {
    let (Some(start_ms), Some(end_ms)) = (
        parse_iso_ms(&shift.started_at),
        parse_iso_ms(&shift.ended_at),
    ) else {
        return Vec::new();
    };
    if end_ms <= start_ms {
        return Vec::new();
    }

    let mut breaks: Vec<(i64, i64)> = shift
        .breaks
        .iter()
        .filter_map(|b| {
            let bs = parse_iso_ms(&b.started_at)?.clamp(start_ms, end_ms);
            let be = b
                .ended_at
                .as_deref()
                .and_then(parse_iso_ms)
                .unwrap_or(end_ms)
                .clamp(start_ms, end_ms);
            (be > bs).then_some((bs, be))
        })
        .collect();
    breaks.sort_by_key(|&(s, e)| (s, e));

    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (bs, be) in breaks {
        if let Some(prev) = merged.last_mut()
            && bs <= prev.1
        {
            prev.1 = prev.1.max(be);
        } else {
            merged.push((bs, be));
        }
    }

    let mut out = Vec::new();
    let mut cursor = start_ms;
    for (bs, be) in merged {
        if bs > cursor {
            out.push(WorkInterval {
                shift_id: shift.id.clone(),
                user_id: shift.user_id.clone(),
                start_ms: cursor,
                end_ms: bs,
            });
        }
        cursor = cursor.max(be);
    }
    if cursor < end_ms {
        out.push(WorkInterval {
            shift_id: shift.id.clone(),
            user_id: shift.user_id.clone(),
            start_ms: cursor,
            end_ms,
        });
    }
    out
}

fn local_minute_at(instant_ms: i64, tz: chrono_tz::Tz) -> i64 {
    let dt = DateTime::<Utc>::from_timestamp_millis(instant_ms)
        .unwrap_or_else(Utc::now)
        .with_timezone(&tz);
    i64::from(dt.hour()) * 60 + i64::from(dt.minute())
}

fn split_interval(
    interval: WorkInterval,
    country_code: &str,
    time_zone: &str,
    tz: chrono_tz::Tz,
) -> Vec<WorkSegment> {
    let mut segments = Vec::new();
    let mut cursor = interval.start_ms;
    while cursor < interval.end_ms {
        let cursor_dt = DateTime::<Utc>::from_timestamp_millis(cursor).unwrap_or_else(Utc::now);
        let local_date = cursor_dt.with_timezone(&tz).format("%Y-%m-%d").to_string();
        let Some(profile) = resolve_overtime_policy(country_code, &local_date) else {
            break;
        };
        let Some(next_day) = add_calendar_days_strict(&local_date, 1) else {
            break;
        };
        let Some(next_midnight) =
            zoned_day_start_to_iso(&next_day, time_zone).and_then(|s| parse_iso_ms(&s))
        else {
            break;
        };
        let day_end = interval.end_ms.min(next_midnight);
        if day_end <= cursor {
            break;
        }

        let mut boundaries: BTreeSet<i64> = BTreeSet::new();
        if country_code == "CO" {
            if let Some(m) = profile.day_start_minute {
                boundaries.insert(m);
            }
            if let Some(m) = profile.night_start_minute {
                boundaries.insert(m);
            }
        }
        if country_code == "AR" && js_weekday(&local_date) == Some(6) {
            boundaries.insert(13 * 60);
        }

        let mut instants: Vec<i64> = boundaries
            .into_iter()
            .filter_map(|m| {
                let hhmm = format!("{:02}:{:02}", m / 60, m % 60);
                zoned_wall_time_to_iso(&local_date, &hhmm, time_zone).and_then(|s| parse_iso_ms(&s))
            })
            .filter(|&inst| inst > cursor && inst < day_end)
            .collect();
        instants.sort_unstable();
        instants.push(day_end);

        for end_ms in instants {
            segments.push(WorkSegment {
                shift_id: interval.shift_id.clone(),
                user_id: interval.user_id.clone(),
                start_ms: cursor,
                end_ms,
                local_date: local_date.clone(),
                profile,
                local_start_minute: local_minute_at(cursor, tz),
            });
            cursor = end_ms;
        }
    }
    segments
}

pub fn calculate_overtime(
    country_code: &str,
    time_zone: &str,
    first_day_of_week: i64,
    shifts: &[OvertimeShiftInput],
) -> HashMap<String, OvertimeShiftAllocation> {
    let Some(tz) = parse_supported_timezone(time_zone) else {
        return HashMap::new();
    };
    let mut accumulators: HashMap<String, Accumulator> = HashMap::new();
    for s in shifts {
        accumulators
            .entry(s.id.clone())
            .or_insert_with(Accumulator::new);
    }

    let mut segments: Vec<WorkSegment> = shifts
        .iter()
        .flat_map(work_intervals)
        .flat_map(|iv| split_interval(iv, country_code, time_zone, tz))
        .collect();
    segments.sort_by(|a, b| {
        a.start_ms
            .cmp(&b.start_ms)
            .then(a.shift_id.cmp(&b.shift_id))
    });

    let mut weekly_states: HashMap<String, ThresholdState> = HashMap::new();
    let mut daily_states: HashMap<String, ThresholdState> = HashMap::new();

    for seg in segments {
        let acc = accumulators
            .entry(seg.shift_id.clone())
            .or_insert_with(Accumulator::new);
        acc.add_policy(seg.profile.id);
        let week_start = labor_week_start_date(&seg.local_date, first_day_of_week)
            .unwrap_or_else(|| seg.local_date.clone());
        let week_key = format!("{}:{week_start}", seg.user_id);
        let day_key = format!("{}:{}", seg.user_id, seg.local_date);

        let weekly = weekly_states.entry(week_key).or_default();
        let daily = daily_states.entry(day_key).or_default();

        let duration_ms = seg.end_ms - seg.start_ms;
        let weekly_rem = (seg.profile.weekly_regular_seconds * 1_000 - weekly.regular_ms).max(0);
        let daily_rem = match seg.profile.daily_regular_seconds {
            Some(secs) => (secs * 1_000 - daily.regular_ms).max(0),
            None => i64::MAX,
        };
        let regular_ms = duration_ms.min(weekly_rem).min(daily_rem);
        let overtime_ms = duration_ms - regular_ms;

        acc.regular_ms += regular_ms;
        acc.overtime_ms += overtime_ms;
        weekly.regular_ms += regular_ms;
        daily.regular_ms += regular_ms;

        if overtime_ms > 0 {
            match country_code {
                "CO" => {
                    let night = match (seg.profile.day_start_minute, seg.profile.night_start_minute)
                    {
                        (Some(ds), Some(ns)) => {
                            seg.local_start_minute < ds || seg.local_start_minute >= ns
                        }
                        _ => false,
                    };
                    if night {
                        acc.add_premium("co_night_overtime", 1.75, overtime_ms);
                    } else {
                        acc.add_premium("co_day_overtime", 1.25, overtime_ms);
                    }
                }
                "MX" => {
                    acc.add_tiered_premium(
                        overtime_ms,
                        weekly.overtime_ms,
                        9 * 3_600 * 1_000,
                        ("mx_double_overtime", 2.0),
                        ("mx_triple_overtime", 3.0),
                    );
                }
                "CL" => {
                    acc.add_premium("cl_overtime", 1.5, overtime_ms);
                }
                "PE" => {
                    acc.add_tiered_premium(
                        overtime_ms,
                        daily.overtime_ms,
                        2 * 3_600 * 1_000,
                        ("pe_first_two_overtime", 1.25),
                        ("pe_additional_overtime", 1.35),
                    );
                }
                _ => {
                    let wd = js_weekday(&seg.local_date).unwrap_or(1);
                    let rest_day = wd == 0 || (wd == 6 && seg.local_start_minute >= 13 * 60);
                    if rest_day {
                        acc.add_premium("ar_rest_day_overtime", 2.0, overtime_ms);
                    } else {
                        acc.add_premium("ar_ordinary_overtime", 1.5, overtime_ms);
                    }
                }
            }
            weekly.overtime_ms += overtime_ms;
            daily.overtime_ms += overtime_ms;
        }
    }

    accumulators
        .into_iter()
        .map(|(shift_id, acc)| {
            (
                shift_id,
                OvertimeShiftAllocation {
                    regular_seconds: acc.regular_ms.div_euclid(1_000),
                    overtime_seconds: acc.overtime_ms.div_euclid(1_000),
                    premiums: acc
                        .premiums
                        .into_iter()
                        .map(|(code, multiplier, ms)| OvertimePremiumAllocation {
                            code,
                            multiplier,
                            seconds: ms.div_euclid(1_000),
                        })
                        .collect(),
                    policy_ids: acc.policy_ids,
                },
            )
        })
        .collect()
}

// ============================================================================
// OPERATIONAL REGULAR LABOR COST (`employment-contract.ts` + `labor-costing.ts`)
// ============================================================================

pub fn try_round_money_to_safe_cents(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = round_money(value);
    let cents = (rounded * 100.0).round();
    if rounded.is_finite() && cents.is_finite() && cents.abs() <= MAX_SAFE_INTEGER_F64 {
        Some(rounded)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostComponent {
    pub currency_code: String,
    pub amount: f64,
}

#[derive(Debug, Clone)]
pub struct OperationalCostContract {
    pub user_id: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub time_zone: String,
    pub currency_code: String,
    pub pay_basis: String,
    pub pay_amount: f64,
    pub costing_hourly_rate: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct OperationalCostAttendanceRow {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub breaks: Vec<OvertimeBreakInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalShiftCostRow {
    pub employee_shift_id: String,
    pub user_id: String,
    pub user_name: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub costed_from: String,
    pub costed_until: String,
    pub worked_seconds: i64,
    pub priced_seconds: i64,
    pub unavailable_seconds: i64,
    pub status: &'static str,
    pub components: Vec<CostComponent>,
    pub reasons: Vec<&'static str>,
}

pub fn estimate_operational_shift_cost(
    row: &OperationalCostAttendanceRow,
    contracts: &[OperationalCostContract],
    window_starts_at: &str,
    window_ends_at: &str,
    observed_at: &str,
) -> OperationalShiftCostRow {
    let observed_end = row.clocked_out_at.as_deref().unwrap_or(observed_at);
    let row_start_ms = parse_iso_ms(&row.clocked_in_at).unwrap_or(0);
    let row_end_ms = parse_iso_ms(observed_end).unwrap_or(row_start_ms);
    let win_start_ms = parse_iso_ms(window_starts_at).unwrap_or(row_start_ms);
    let win_end_ms = parse_iso_ms(window_ends_at).unwrap_or(row_end_ms);

    let eff_start_ms = row_start_ms.max(win_start_ms);
    let eff_end_ms = row_end_ms.min(win_end_ms);
    let eff_start = crate::epoch_ms_to_iso_utc(eff_start_ms);
    let eff_end = crate::epoch_ms_to_iso_utc(eff_start_ms.max(eff_end_ms));

    let total_worked_seconds = if eff_end <= eff_start {
        0
    } else {
        let elapsed = overlap_seconds(&eff_start, &eff_end, &eff_start, &eff_end);
        let break_secs: i64 = row
            .breaks
            .iter()
            .map(|b| {
                overlap_seconds(
                    &b.started_at,
                    b.ended_at.as_deref().unwrap_or(observed_end),
                    &eff_start,
                    &eff_end,
                )
            })
            .sum();
        (elapsed - break_secs).max(0)
    };

    let mut components: BTreeMap<String, f64> = BTreeMap::new();
    let mut reasons: BTreeSet<&'static str> = BTreeSet::new();
    let mut priced_seconds = 0i64;
    let mut covered_seconds = 0i64;

    struct SegmentWindow<'a> {
        contract: &'a OperationalCostContract,
        starts_at: String,
        ends_at: String,
    }
    let mut windows: Vec<SegmentWindow<'_>> = Vec::new();
    for c in contracts {
        let Some(c_start_iso) = zoned_day_start_to_iso(&c.effective_from, &c.time_zone) else {
            reasons.insert("invalid_contract_boundary");
            continue;
        };
        let c_end_iso = match c.effective_until.as_deref() {
            Some(until) => match zoned_day_start_to_iso(until, &c.time_zone) {
                Some(iso) => iso,
                None => {
                    reasons.insert("invalid_contract_boundary");
                    continue;
                }
            },
            None => "9999-12-31T23:59:59.999Z".to_string(),
        };
        let (Some(cs_ms), Some(ce_ms)) = (parse_iso_ms(&c_start_iso), parse_iso_ms(&c_end_iso))
        else {
            reasons.insert("invalid_contract_boundary");
            continue;
        };
        let seg_start_ms = eff_start_ms.max(cs_ms);
        let seg_end_ms = eff_end_ms.min(ce_ms);
        if seg_end_ms <= seg_start_ms {
            continue;
        }
        windows.push(SegmentWindow {
            contract: c,
            starts_at: crate::epoch_ms_to_iso_utc(seg_start_ms),
            ends_at: crate::epoch_ms_to_iso_utc(seg_end_ms),
        });
    }

    windows.sort_by(|a, b| {
        a.starts_at
            .cmp(&b.starts_at)
            .then(a.ends_at.cmp(&b.ends_at))
    });
    let has_overlap = windows
        .windows(2)
        .any(|pair| pair[1].starts_at < pair[0].ends_at);
    if has_overlap {
        reasons.insert("employment_terms_overlap");
        return OperationalShiftCostRow {
            employee_shift_id: row.id.clone(),
            user_id: row.user_id.clone(),
            user_name: row.user_name.clone(),
            site_id: row.site_id.clone(),
            site_name: row.site_name.clone(),
            clocked_in_at: row.clocked_in_at.clone(),
            clocked_out_at: row.clocked_out_at.clone(),
            costed_from: eff_start,
            costed_until: eff_end,
            worked_seconds: total_worked_seconds,
            priced_seconds: 0,
            unavailable_seconds: total_worked_seconds,
            status: "unavailable",
            components: Vec::new(),
            reasons: reasons.into_iter().collect(),
        };
    }

    for seg in windows {
        let elapsed = overlap_seconds(&seg.starts_at, &seg.ends_at, &seg.starts_at, &seg.ends_at);
        let break_secs: i64 = row
            .breaks
            .iter()
            .map(|b| {
                overlap_seconds(
                    &b.started_at,
                    b.ended_at.as_deref().unwrap_or(observed_end),
                    &seg.starts_at,
                    &seg.ends_at,
                )
            })
            .sum();
        let seg_worked = (elapsed - break_secs).max(0);
        covered_seconds += seg_worked;

        let hourly_rate = if seg.contract.pay_basis == "hourly" {
            Some(seg.contract.pay_amount)
        } else {
            seg.contract.costing_hourly_rate
        };
        let Some(rate) = hourly_rate else {
            reasons.insert("monthly_costing_rate_missing");
            continue;
        };
        let Some(seg_amount) = try_round_money_to_safe_cents((rate * (seg_worked as f64)) / 3600.0)
        else {
            reasons.insert("unsafe_money_range");
            continue;
        };
        let prev = components
            .get(&seg.contract.currency_code)
            .copied()
            .unwrap_or(0.0);
        let Some(accumulated) = try_round_money_to_safe_cents(prev + seg_amount) else {
            reasons.insert("unsafe_money_range");
            continue;
        };
        components.insert(seg.contract.currency_code.clone(), accumulated);
        priced_seconds += seg_worked;
    }

    if total_worked_seconds - covered_seconds > 0 {
        reasons.insert("employment_terms_missing");
    }
    let unavailable_seconds = (total_worked_seconds - priced_seconds).max(0);
    let status = if unavailable_seconds == 0 {
        "complete"
    } else if priced_seconds > 0 {
        "partial"
    } else {
        "unavailable"
    };

    OperationalShiftCostRow {
        employee_shift_id: row.id.clone(),
        user_id: row.user_id.clone(),
        user_name: row.user_name.clone(),
        site_id: row.site_id.clone(),
        site_name: row.site_name.clone(),
        clocked_in_at: row.clocked_in_at.clone(),
        clocked_out_at: row.clocked_out_at.clone(),
        costed_from: eff_start,
        costed_until: eff_end,
        worked_seconds: total_worked_seconds,
        priced_seconds,
        unavailable_seconds,
        status,
        components: components
            .into_iter()
            .map(|(currency_code, amount)| CostComponent {
                currency_code,
                amount,
            })
            .collect(),
        reasons: reasons.into_iter().collect(),
    }
}

pub fn aggregate_operational_cost_totals(
    rows: &[OperationalShiftCostRow],
) -> (Vec<CostComponent>, Vec<String>) {
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    let mut unavailable: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        for c in &row.components {
            if unavailable.contains(&c.currency_code) {
                continue;
            }
            let prev = totals.get(&c.currency_code).copied().unwrap_or(0.0);
            match try_round_money_to_safe_cents(prev + c.amount) {
                Some(sum) => {
                    totals.insert(c.currency_code.clone(), sum);
                }
                None => {
                    totals.remove(&c.currency_code);
                    unavailable.insert(c.currency_code.clone());
                }
            }
        }
    }
    let out_totals = totals
        .into_iter()
        .map(|(currency_code, amount)| CostComponent {
            currency_code,
            amount: round_money(amount),
        })
        .collect();
    (out_totals, unavailable.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_time_rejects_dst_gap_and_picks_earliest_fallback() {
        // America/New_York spring forward 2026-03-08 02:30 does not exist.
        assert!(zoned_wall_time_to_iso("2026-03-08", "02:30", "America/New_York").is_none());
        // Fall back 2026-11-01 01:30 occurs twice; earliest is EDT (-04:00 -> 05:30Z).
        assert_eq!(
            zoned_wall_time_to_iso("2026-11-01", "01:30", "America/New_York").as_deref(),
            Some("2026-11-01T05:30:00.000Z")
        );
    }

    #[test]
    fn colombia_overtime_splits_day_and_night_after_2025_night_19() {
        // 10h shift on 2026-06-15 in America/Bogota (UTC-5): 10:00 -> 20:00 local (15:00Z -> 01:00Z).
        // Colombia 2025 44h profile has 9h daily regular + night starting at 19:00 -> 1h night overtime (1.75x).
        let shifts = vec![OvertimeShiftInput {
            id: "s1".to_string(),
            user_id: "u1".to_string(),
            started_at: "2026-06-15T15:00:00.000Z".to_string(),
            ended_at: "2026-06-16T01:00:00.000Z".to_string(),
            breaks: vec![],
        }];
        let res = calculate_overtime("CO", "America/Bogota", 1, &shifts);
        let alloc = res.get("s1").unwrap();
        assert_eq!(alloc.regular_seconds, 9 * 3600);
        assert_eq!(alloc.overtime_seconds, 3600);
        assert_eq!(alloc.premiums.len(), 1);
        assert_eq!(alloc.premiums[0].code, "co_night_overtime");
        assert_eq!(alloc.premiums[0].multiplier, 1.75);
        assert_eq!(alloc.premiums[0].seconds, 3600);
    }

    #[test]
    fn chile_midnight_dst_spring_forward_preserves_saturday_and_overnight_shifts() {
        assert_eq!(
            zoned_day_start_to_iso("2026-09-06", "America/Santiago").as_deref(),
            Some("2026-09-06T04:00:00.000Z")
        );
        assert!(zoned_day_start_to_iso("2026-02-30", "America/Santiago").is_none());

        let shifts = vec![
            OvertimeShiftInput {
                id: "sat".to_string(),
                user_id: "u1".to_string(),
                started_at: "2026-09-05T13:00:00.000Z".to_string(),
                ended_at: "2026-09-05T21:00:00.000Z".to_string(),
                breaks: vec![],
            },
            OvertimeShiftInput {
                id: "overnight".to_string(),
                user_id: "u2".to_string(),
                started_at: "2026-09-06T02:00:00.000Z".to_string(),
                ended_at: "2026-09-06T06:00:00.000Z".to_string(),
                breaks: vec![],
            },
        ];
        let res = calculate_overtime("CL", "America/Santiago", 1, &shifts);
        let sat = res.get("sat").unwrap();
        assert_eq!(sat.regular_seconds, 8 * 3600);
        assert_eq!(sat.overtime_seconds, 0);

        let overnight = res.get("overnight").unwrap();
        assert_eq!(overnight.regular_seconds, 4 * 3600);
        assert_eq!(overnight.overtime_seconds, 0);
    }
}
