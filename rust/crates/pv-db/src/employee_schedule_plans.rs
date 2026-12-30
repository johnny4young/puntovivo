//! Recurring schedule plans repository (`workforce.schedulePlans.*`), matching:
//! - `packages/server/src/services/labor/schedule-recurrence.ts`
//! - `packages/server/src/services/labor/schedule-plan-reads.ts`
//! - `packages/server/src/services/labor/schedule-plan-admission.ts`
//! - `packages/server/src/application/workforce/schedule-plans.ts`

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{Datelike, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{
    AvailabilitySlot, MAX_LIST_DAYS, MAX_SHIFT_DURATION_MS, add_calendar_days_strict,
    availability_slots_allow_shift, manager_can_target, parse_canonical_time, parse_iso_ms,
    parse_workforce_date, visible_roles_for_actor, zoned_wall_time_to_iso,
};
use crate::locale::{
    BusinessClockError, TenantBusinessClock, assert_tenant_business_clock_current,
    resolve_tenant_business_clock,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

pub const MAX_RECURRENCE_RULES: usize = 100;
pub const MAX_RECURRENCE_OCCURRENCES: usize = 1_000;

#[derive(Debug)]
pub enum SchedulePlanError {
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
    },
    NotFound {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Clock(BusinessClockError),
    Db(DbError),
}

impl From<DbError> for SchedulePlanError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for SchedulePlanError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for SchedulePlanError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

fn plan_not_found() -> SchedulePlanError {
    SchedulePlanError::NotFound {
        error_code: "SCHEDULE_PLAN_NOT_FOUND",
        message: "The schedule plan is not available".to_string(),
    }
}

fn employee_not_found() -> SchedulePlanError {
    SchedulePlanError::NotFound {
        error_code: "SCHEDULE_EMPLOYEE_NOT_FOUND",
        message: "The employee is not available for scheduling.".to_string(),
    }
}

fn plan_changed() -> SchedulePlanError {
    SchedulePlanError::Conflict {
        error_code: "SCHEDULE_PLAN_CHANGED",
        message: "The draft or scheduling policy changed; reload before publishing".to_string(),
        details: None,
    }
}

fn recurrence_invalid() -> SchedulePlanError {
    SchedulePlanError::BadRequest {
        error_code: "SCHEDULE_RECURRENCE_INVALID",
        message: "The recurring schedule cannot form a complete valid draft".to_string(),
    }
}

fn stale_version(expected_version: i64) -> SchedulePlanError {
    SchedulePlanError::Conflict {
        error_code: "STALE_VERSION",
        message: format!("Stale schedule_plan version: no row matched version {expected_version}"),
        details: Some(json!({
            "entity": "schedule_plan",
            "suppliedVersion": expected_version,
        })),
    }
}

// ============================================================================
// WIRE TYPES & RECURRENCE EXPANSION
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleRecurrenceRule {
    pub id: String,
    pub user_id: String,
    pub weekdays: Vec<i64>,
    pub interval_weeks: i64,
    pub start_time: String,
    pub end_time: String,
    pub end_day_offset: i64,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleRecurrenceInput {
    pub site_id: String,
    pub from_date: String,
    pub until_date: String,
    pub anchor_week_start: String,
    pub rules: Vec<ScheduleRecurrenceRule>,
}

#[derive(Debug, Clone)]
pub struct ExpandedOccurrence {
    pub rule_id: String,
    pub user_id: String,
    pub site_id: String,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub starts_at: String,
    pub ends_at: String,
    pub time_zone: String,
    pub notes: Option<String>,
}

pub fn expand_schedule_recurrence(
    input: &ScheduleRecurrenceInput,
    time_zone: &str,
) -> Result<Vec<ExpandedOccurrence>, SchedulePlanError> {
    let from = parse_workforce_date(&input.from_date).ok_or_else(recurrence_invalid)?;
    let until = parse_workforce_date(&input.until_date).ok_or_else(recurrence_invalid)?;
    let anchor = parse_workforce_date(&input.anchor_week_start).ok_or_else(recurrence_invalid)?;
    let days = until.signed_duration_since(from).num_days();
    if !(1..=MAX_LIST_DAYS).contains(&days)
        || anchor.weekday().number_from_monday() != 1
        || anchor > from
        || input.rules.is_empty()
        || input.rules.len() > MAX_RECURRENCE_RULES
    {
        return Err(recurrence_invalid());
    }
    if parse_supported_timezone(time_zone).is_none() {
        return Err(recurrence_invalid());
    }

    let mut seen_rule_ids: HashSet<&str> = HashSet::with_capacity(input.rules.len());
    for rule in &input.rules {
        let id = rule.id.trim();
        let user_id = rule.user_id.trim();
        if id.is_empty()
            || !seen_rule_ids.insert(id)
            || user_id.is_empty()
            || !(1..=4).contains(&rule.interval_weeks)
            || rule.weekdays.is_empty()
            || !(0..=1).contains(&rule.end_day_offset)
            || parse_canonical_time(&rule.start_time).is_none()
            || parse_canonical_time(&rule.end_time).is_none()
            || (rule.end_day_offset == 0 && rule.end_time <= rule.start_time)
            || rule
                .notes
                .as_deref()
                .is_some_and(|n| js_string_len(n.trim()) > 500)
        {
            return Err(recurrence_invalid());
        }
        let mut seen_days: HashSet<i64> = HashSet::with_capacity(rule.weekdays.len());
        for &day in &rule.weekdays {
            if !(1..=7).contains(&day) || !seen_days.insert(day) {
                return Err(recurrence_invalid());
            }
        }
    }

    let mut pending: Vec<(&ScheduleRecurrenceRule, String)> = Vec::new();
    let mut date = input.from_date.clone();
    while date < input.until_date {
        let parsed_day = parse_workforce_date(&date).ok_or_else(recurrence_invalid)?;
        let weekday = i64::from(parsed_day.weekday().number_from_monday());
        let week = parsed_day
            .signed_duration_since(anchor)
            .num_days()
            .div_euclid(7);
        for rule in &input.rules {
            if !rule.weekdays.contains(&weekday) || week % rule.interval_weeks != 0 {
                continue;
            }
            if pending.len() == MAX_RECURRENCE_OCCURRENCES {
                return Err(recurrence_invalid());
            }
            pending.push((rule, date.clone()));
        }
        date = add_calendar_days_strict(&date, 1).ok_or_else(recurrence_invalid)?;
    }
    if pending.is_empty() {
        return Err(recurrence_invalid());
    }

    let mut endpoints: HashMap<String, String> = HashMap::new();
    let mut resolve = |d: &str, t: &str| -> Option<String> {
        let key = format!("{d}T{t}");
        if let Some(cached) = endpoints.get(&key) {
            return Some(cached.clone());
        }
        let resolved = zoned_wall_time_to_iso(d, t, time_zone)?;
        endpoints.insert(key, resolved.clone());
        Some(resolved)
    };

    let mut occurrences = Vec::with_capacity(pending.len());
    for (rule, start_date) in pending {
        let end_date = add_calendar_days_strict(&start_date, rule.end_day_offset)
            .ok_or_else(recurrence_invalid)?;
        if parse_workforce_date(&end_date).is_none() {
            return Err(recurrence_invalid());
        }
        let starts_at = resolve(&start_date, &rule.start_time).ok_or_else(recurrence_invalid)?;
        let ends_at = resolve(&end_date, &rule.end_time).ok_or_else(recurrence_invalid)?;
        let (Some(start_ms), Some(end_ms)) = (parse_iso_ms(&starts_at), parse_iso_ms(&ends_at))
        else {
            return Err(recurrence_invalid());
        };
        let duration = end_ms - start_ms;
        if duration <= 0 || duration > MAX_SHIFT_DURATION_MS {
            return Err(recurrence_invalid());
        }
        let notes = rule
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        occurrences.push(ExpandedOccurrence {
            rule_id: rule.id.clone(),
            user_id: rule.user_id.clone(),
            site_id: input.site_id.clone(),
            start_date,
            start_time: rule.start_time.clone(),
            end_date,
            end_time: rule.end_time.clone(),
            starts_at,
            ends_at,
            time_zone: time_zone.to_string(),
            notes,
        });
    }

    occurrences.sort_by(|a, b| {
        a.user_id
            .cmp(&b.user_id)
            .then_with(|| a.starts_at.cmp(&b.starts_at))
            .then_with(|| a.ends_at.cmp(&b.ends_at))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    for pair in occurrences.windows(2) {
        if pair[0].user_id == pair[1].user_id && pair[0].ends_at > pair[1].starts_at {
            return Err(recurrence_invalid());
        }
    }
    Ok(occurrences)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub title: String,
    pub from_date: String,
    pub until_date: String,
    pub anchor_week_start: String,
    pub time_zone: String,
    pub rules: Vec<ScheduleRecurrenceRule>,
    pub status: String,
    pub version: i64,
    pub occurrence_count: i64,
    pub created_by_user_id: String,
    pub updated_by_user_id: String,
    pub decided_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleOccurrenceRow {
    pub id: String,
    pub tenant_id: String,
    pub plan_id: String,
    pub rule_id: String,
    pub user_id: String,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub starts_at: String,
    pub ends_at: String,
    pub notes: Option<String>,
    pub published_shift_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanSnapshot {
    pub plan: SchedulePlanRow,
    pub occurrences: Vec<ScheduleOccurrenceRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanDisplayEntity {
    pub id: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanDisplayMeta {
    pub employees: Vec<SchedulePlanDisplayEntity>,
    pub site: SchedulePlanDisplayEntity,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanDisplayResponse {
    pub plan: SchedulePlanRow,
    pub occurrences: Vec<ScheduleOccurrenceRow>,
    pub display: SchedulePlanDisplayMeta,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanListItem {
    pub id: String,
    pub title: String,
    pub site_id: String,
    pub from_date: String,
    pub until_date: String,
    pub time_zone: String,
    pub status: String,
    pub version: i64,
    pub occurrence_count: i64,
    pub created_at: String,
    pub updated_at: String,
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanCursor {
    pub created_at: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlansListPage {
    pub items: Vec<SchedulePlanListItem>,
    pub next_cursor: Option<SchedulePlanCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulePlanMutationResult {
    pub id: String,
    pub version: i64,
    pub status: String,
    pub occurrence_count: i64,
}

// ============================================================================
// SNAPSHOT, TARGETS & ADMISSION HELPERS
// ============================================================================

fn assert_plan_targets_conn(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    site_id: &str,
    user_ids: &[String],
    active_only: bool,
) -> Result<(), SchedulePlanError> {
    let site_sql = if active_only {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1"
    } else {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1"
    };
    let site_found: Option<String> = conn
        .query_row(site_sql, params![tenant_id, site_id], |r| r.get(0))
        .optional()?;
    if site_found.is_none() {
        return Err(plan_not_found());
    }

    let unique_ids: Vec<String> = user_ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique_ids.is_empty() || unique_ids.len() > MAX_RECURRENCE_RULES {
        return Err(plan_not_found());
    }
    let json_ids = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare(
        "SELECT id, role, is_active FROM users
         WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
    )?;
    let emps: Vec<(String, String, bool)> = stmt
        .query_map(params![tenant_id, json_ids], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if emps.len() != unique_ids.len()
        || emps.iter().any(|(_, role, active)| {
            !manager_can_target(actor_role, role) || (active_only && !active)
        })
    {
        return Err(employee_not_found());
    }
    Ok(())
}

fn read_plan_snapshot_conn(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
) -> Result<SchedulePlanSnapshot, SchedulePlanError> {
    let plan: SchedulePlanRow = conn
        .query_row(
            "SELECT id, tenant_id, site_id, title, from_date, until_date, anchor_week_start,
                    time_zone, rules_json, status, version, occurrence_count,
                    created_by_user_id, updated_by_user_id, decided_at, created_at, updated_at
             FROM employee_schedule_plans
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, id],
            |r| {
                let raw_rules: String = r.get(8)?;
                let rules: Vec<ScheduleRecurrenceRule> =
                    serde_json::from_str(&raw_rules).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            8,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                Ok(SchedulePlanRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    site_id: r.get(2)?,
                    title: r.get(3)?,
                    from_date: r.get(4)?,
                    until_date: r.get(5)?,
                    anchor_week_start: r.get(6)?,
                    time_zone: r.get(7)?,
                    rules,
                    status: r.get(9)?,
                    version: r.get(10)?,
                    occurrence_count: r.get(11)?,
                    created_by_user_id: r.get(12)?,
                    updated_by_user_id: r.get(13)?,
                    decided_at: r.get(14)?,
                    created_at: r.get(15)?,
                    updated_at: r.get(16)?,
                })
            },
        )
        .optional()?
        .ok_or_else(plan_not_found)?;

    let mut occ_stmt = conn.prepare(
        "SELECT id, tenant_id, plan_id, rule_id, user_id, start_date, start_time,
                end_date, end_time, starts_at, ends_at, notes, published_shift_id
         FROM employee_schedule_occurrences
         WHERE tenant_id = ?1 AND plan_id = ?2
         ORDER BY id ASC
         LIMIT 1001",
    )?;
    let occurrences: Vec<ScheduleOccurrenceRow> = occ_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(ScheduleOccurrenceRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                plan_id: r.get(2)?,
                rule_id: r.get(3)?,
                user_id: r.get(4)?,
                start_date: r.get(5)?,
                start_time: r.get(6)?,
                end_date: r.get(7)?,
                end_time: r.get(8)?,
                starts_at: r.get(9)?,
                ends_at: r.get(10)?,
                notes: r.get(11)?,
                published_shift_id: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if (occurrences.len() as i64) != plan.occurrence_count
        || occurrences.is_empty()
        || occurrences.len() > MAX_RECURRENCE_OCCURRENCES
    {
        return Err(plan_not_found());
    }

    let mut all_users: Vec<String> = occurrences.iter().map(|o| o.user_id.clone()).collect();
    all_users.extend(plan.rules.iter().map(|r| r.user_id.clone()));
    assert_plan_targets_conn(
        conn,
        tenant_id,
        actor_role,
        &plan.site_id,
        &all_users,
        false,
    )?;
    Ok(SchedulePlanSnapshot { plan, occurrences })
}

fn plan_digest(snapshot: &SchedulePlanSnapshot) -> String {
    let serialized = serde_json::to_string(snapshot).unwrap_or_else(|_| "{}".to_string());
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn assert_draft(
    snapshot: &SchedulePlanSnapshot,
    expected_version: i64,
) -> Result<(), SchedulePlanError> {
    if snapshot.plan.version != expected_version {
        return Err(stale_version(expected_version));
    }
    if snapshot.plan.status != "draft" {
        return Err(SchedulePlanError::Conflict {
            error_code: "SCHEDULE_PLAN_STATE_INVALID",
            message: "Only a draft schedule can be changed or published".to_string(),
            details: None,
        });
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PolicyRowForDigest {
    id: String,
    version: i64,
    from_date: String,
    until_date: Option<String>,
    starts_at: String,
    ends_at: Option<String>,
    time_zone: String,
    slots: Vec<AvailabilitySlot>,
}

fn load_active_policies_for_occ(
    conn: &Connection,
    tenant_id: &str,
    occ: &ScheduleOccurrenceRow,
) -> Result<Vec<PolicyRowForDigest>, SchedulePlanError> {
    let mut stmt = conn.prepare(
        "SELECT id, version, from_date, until_date, starts_at, ends_at, time_zone, slots_json
         FROM employee_availability
         WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'active'
           AND starts_at < ?3 AND (ends_at IS NULL OR ends_at > ?4)
         ORDER BY id ASC
         LIMIT 101",
    )?;
    let rows: Vec<PolicyRowForDigest> = stmt
        .query_map(
            params![tenant_id, occ.user_id, occ.ends_at, occ.starts_at],
            |r| {
                let raw_slots: String = r.get(7)?;
                let slots: Vec<AvailabilitySlot> =
                    serde_json::from_str(&raw_slots).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            7,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                Ok(PolicyRowForDigest {
                    id: r.get(0)?,
                    version: r.get(1)?,
                    from_date: r.get(2)?,
                    until_date: r.get(3)?,
                    starts_at: r.get(4)?,
                    ends_at: r.get(5)?,
                    time_zone: r.get(6)?,
                    slots,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > 100 {
        return Err(SchedulePlanError::Conflict {
            error_code: "SCHEDULE_AVAILABILITY_CONFLICT",
            message: "A shift falls outside current employee availability".to_string(),
            details: None,
        });
    }
    Ok(rows)
}

fn assert_no_occ_conflict_conn(
    conn: &Connection,
    tenant_id: &str,
    occ: &ScheduleOccurrenceRow,
) -> Result<(), SchedulePlanError> {
    let time_off: Option<String> = conn
        .query_row(
            "SELECT id FROM employee_time_off
             WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'approved'
               AND starts_at < ?3 AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, occ.user_id, occ.ends_at, occ.starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if time_off.is_some() {
        return Err(SchedulePlanError::Conflict {
            error_code: "SCHEDULE_TIME_OFF_CONFLICT",
            message: "The employee has approved time off in this interval".to_string(),
            details: None,
        });
    }

    let conflict: Option<String> = conn
        .query_row(
            "SELECT id FROM scheduled_shifts
             WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'scheduled'
               AND starts_at < ?3 AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, occ.user_id, occ.ends_at, occ.starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(conflict_id) = conflict {
        return Err(SchedulePlanError::Conflict {
            error_code: "SCHEDULE_SHIFT_OVERLAP",
            message: "The employee already has a scheduled shift in this time window.".to_string(),
            details: Some(json!({ "conflictingShiftId": conflict_id })),
        });
    }
    Ok(())
}

fn assert_frozen_intent(snapshot: &SchedulePlanSnapshot) -> Result<(), SchedulePlanError> {
    let rec = ScheduleRecurrenceInput {
        site_id: snapshot.plan.site_id.clone(),
        from_date: snapshot.plan.from_date.clone(),
        until_date: snapshot.plan.until_date.clone(),
        anchor_week_start: snapshot.plan.anchor_week_start.clone(),
        rules: snapshot.plan.rules.clone(),
    };
    let expected =
        expand_schedule_recurrence(&rec, &snapshot.plan.time_zone).map_err(|_| plan_changed())?;
    if expected.len() != snapshot.occurrences.len() {
        return Err(plan_changed());
    }
    let mut by_key: HashMap<(&str, &str), &ExpandedOccurrence> = HashMap::new();
    for item in &expected {
        by_key.insert((item.rule_id.as_str(), item.start_date.as_str()), item);
    }
    for row in &snapshot.occurrences {
        let Some(orig) = by_key.get(&(row.rule_id.as_str(), row.start_date.as_str())) else {
            return Err(plan_changed());
        };
        if row.published_shift_id.is_some()
            || row.tenant_id != snapshot.plan.tenant_id
            || row.plan_id != snapshot.plan.id
            || row.user_id != orig.user_id
            || row.end_date != orig.end_date
            || row.start_time != orig.start_time
            || row.end_time != orig.end_time
            || row.starts_at != orig.starts_at
            || row.ends_at != orig.ends_at
            || row.notes != orig.notes
        {
            return Err(plan_changed());
        }
    }
    Ok(())
}

fn preflight_plan_conn(
    conn: &Connection,
    snapshot: &SchedulePlanSnapshot,
) -> Result<String, SchedulePlanError> {
    assert_frozen_intent(snapshot)?;
    let mut hasher = Sha256::new();
    for occ in &snapshot.occurrences {
        assert_no_occ_conflict_conn(conn, &snapshot.plan.tenant_id, occ)?;
        let selected = load_active_policies_for_occ(conn, &snapshot.plan.tenant_id, occ)?;
        let chunk =
            serde_json::to_string(&(&occ.id, &selected)).unwrap_or_else(|_| "[]".to_string());
        hasher.update(chunk.as_bytes());
        for p in &selected {
            if !availability_slots_allow_shift(
                &p.starts_at,
                p.ends_at.as_deref(),
                &p.time_zone,
                &p.slots,
                &occ.starts_at,
                &occ.ends_at,
            ) {
                return Err(SchedulePlanError::Conflict {
                    error_code: "SCHEDULE_AVAILABILITY_CONFLICT",
                    message: "A shift falls outside current employee availability".to_string(),
                    details: None,
                });
            }
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn assert_plan_preflight_current_tx(
    tx: &Transaction<'_>,
    snapshot: &SchedulePlanSnapshot,
    expected: &str,
) -> Result<(), SchedulePlanError> {
    let mut hasher = Sha256::new();
    for occ in &snapshot.occurrences {
        assert_no_occ_conflict_conn(tx, &snapshot.plan.tenant_id, occ)?;
        let selected = load_active_policies_for_occ(tx, &snapshot.plan.tenant_id, occ)?;
        let chunk =
            serde_json::to_string(&(&occ.id, &selected)).unwrap_or_else(|_| "[]".to_string());
        hasher.update(chunk.as_bytes());
    }
    if format!("{:x}", hasher.finalize()) != expected {
        return Err(plan_changed());
    }
    Ok(())
}

// ============================================================================
// READS
// ============================================================================

fn read_plan_snapshot_deferred(
    conn: &mut Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
) -> Result<SchedulePlanSnapshot, SchedulePlanError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)
}

pub fn get_schedule_plan_display(
    conn: &mut Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
) -> Result<SchedulePlanDisplayResponse, SchedulePlanError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let snapshot = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    let rule_user_ids: Vec<String> = snapshot
        .plan
        .rules
        .iter()
        .map(|r| r.user_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let json_ids = serde_json::to_string(&rule_user_ids).unwrap_or_else(|_| "[]".to_string());
    let employees: Vec<SchedulePlanDisplayEntity> = {
        let mut stmt = tx.prepare(
            "SELECT id, name, is_active FROM users
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))
             ORDER BY id ASC",
        )?;
        stmt.query_map(params![tenant_id, json_ids], |r| {
            Ok(SchedulePlanDisplayEntity {
                id: r.get(0)?,
                name: r.get(1)?,
                is_active: r.get::<_, i64>(2)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let site: SchedulePlanDisplayEntity = tx
        .query_row(
            "SELECT id, name, is_active FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, snapshot.plan.site_id],
            |r| {
                Ok(SchedulePlanDisplayEntity {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    is_active: r.get::<_, i64>(2)? != 0,
                })
            },
        )
        .optional()?
        .ok_or_else(plan_not_found)?;

    Ok(SchedulePlanDisplayResponse {
        plan: snapshot.plan,
        occurrences: snapshot.occurrences,
        display: SchedulePlanDisplayMeta { employees, site },
    })
}

pub fn list_schedule_plans(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    site_id: &str,
    status: Option<&str>,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<SchedulePlansListPage, SchedulePlanError> {
    let roles = visible_roles_for_actor(actor_role);
    let roles_json = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());
    let mut sql = String::from(
        "SELECT p.id, p.title, p.site_id, p.from_date, p.until_date, p.time_zone,
                p.status, p.version, p.occurrence_count, p.created_at, p.updated_at, p.decided_at
         FROM employee_schedule_plans p
         WHERE p.tenant_id = ?1 AND p.site_id = ?2
           AND EXISTS (
               SELECT 1 FROM employee_schedule_occurrences o
               WHERE o.tenant_id = ?1 AND o.plan_id = p.id
           )
           AND NOT EXISTS (
               SELECT 1 FROM employee_schedule_occurrences o
               WHERE o.tenant_id = ?1 AND o.plan_id = p.id
                 AND NOT EXISTS (
                     SELECT 1 FROM users u
                     WHERE u.tenant_id = ?1 AND u.id = o.user_id
                       AND u.role IN (SELECT value FROM json_each(?3))
                 )
           )
           AND NOT EXISTS (
               SELECT 1 FROM json_each(p.rules_json) AS rule
               WHERE NOT EXISTS (
                   SELECT 1 FROM users u
                   WHERE u.tenant_id = ?1 AND u.id = json_extract(rule.value, '$.userId')
                     AND u.role IN (SELECT value FROM json_each(?3))
               )
           )",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        site_id.to_string().into(),
        roles_json.into(),
    ];
    if let Some(st) = status {
        bind_values.push(st.to_string().into());
        sql.push_str(&format!(" AND p.status = ?{}", bind_values.len()));
    }
    if let Some((c_at, c_id)) = cursor {
        bind_values.push(c_at.to_string().into());
        let i_at = bind_values.len();
        bind_values.push(c_id.to_string().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (p.created_at < ?{i_at} OR (p.created_at = ?{i_at} AND p.id < ?{i_id}))"
        ));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY p.created_at DESC, p.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(SchedulePlanListItem {
                id: r.get(0)?,
                title: r.get(1)?,
                site_id: r.get(2)?,
                from_date: r.get(3)?,
                until_date: r.get(4)?,
                time_zone: r.get(5)?,
                status: r.get(6)?,
                version: r.get(7)?,
                occurrence_count: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
                decided_at: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| SchedulePlanCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(SchedulePlansListPage { items, next_cursor })
}

// ============================================================================
// WRITES
// ============================================================================

fn assert_workforce_actor_and_clock_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    clock: &TenantBusinessClock,
) -> Result<(), SchedulePlanError> {
    let live_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    let tenant_active: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let role_ok =
        live_role.as_deref() == Some(actor_role) && matches!(actor_role, "admin" | "manager");
    if tenant_active.is_none() || !role_ok {
        return Err(SchedulePlanError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Workforce authority changed; sign in again".to_string(),
        });
    }
    assert_tenant_business_clock_current(tx, tenant_id, clock, Utc::now())?;
    Ok(())
}

fn insert_occurrences_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    plan_id: &str,
    rows: &[ExpandedOccurrence],
) -> Result<(), SchedulePlanError> {
    for row in rows {
        tx.execute(
            "INSERT INTO employee_schedule_occurrences (
                id, tenant_id, plan_id, rule_id, user_id, start_date, start_time,
                end_date, end_time, starts_at, ends_at, notes, published_shift_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)",
            params![
                nanoid_21(),
                tenant_id,
                plan_id,
                row.rule_id,
                row.user_id,
                row.start_date,
                row.start_time,
                row.end_date,
                row.end_time,
                row.starts_at,
                row.ends_at,
                row.notes,
            ],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_plan_event_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    snapshot: &SchedulePlanSnapshot,
    kind: &str,
    reason: Option<&str>,
) -> Result<SchedulePlanMutationResult, SchedulePlanError> {
    let plan = &snapshot.plan;
    let snapshot_json = serde_json::to_string(snapshot).unwrap_or_else(|_| "{}".to_string());
    tx.execute(
        "INSERT INTO employee_schedule_plan_events (
            id, tenant_id, plan_id, version, kind, actor_id, operation_id,
            reason, snapshot_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            nanoid_21(),
            tenant_id,
            plan.id,
            plan.version,
            kind,
            actor_id,
            meta.operation_id,
            reason,
            snapshot_json,
            plan.updated_at,
        ],
    )?;

    let result = SchedulePlanMutationResult {
        id: plan.id.clone(),
        version: plan.version,
        status: plan.status.clone(),
        occurrence_count: plan.occurrence_count,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "schedule_plan.changed",
            resource_type: "schedule_plan",
            resource_id: &plan.id,
            before: None,
            after: Some(&result_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "employee_schedule_plans",
            entity_id: &plan.id,
            operation: if kind == "created" {
                "create"
            } else {
                "update"
            },
            data: &result_val,
            device_id: Some(meta.lookup.device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
        },
    )?;
    complete_command_in_tx(
        tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn create_schedule_plan_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    title: &str,
    recurrence: &ScheduleRecurrenceInput,
) -> Result<SchedulePlanMutationResult, SchedulePlanError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let user_ids: Vec<String> = recurrence.rules.iter().map(|r| r.user_id.clone()).collect();
    assert_plan_targets_conn(
        conn,
        tenant_id,
        actor_role,
        &recurrence.site_id,
        &user_ids,
        true,
    )?;
    let rows = expand_schedule_recurrence(recurrence, &clock.timezone)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_workforce_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    assert_plan_targets_conn(
        &tx,
        tenant_id,
        actor_role,
        &recurrence.site_id,
        &user_ids,
        true,
    )?;

    let id = nanoid_21();
    let now = now_iso_utc();
    let rules_json = serde_json::to_string(&recurrence.rules).unwrap_or_else(|_| "[]".to_string());
    tx.execute(
        "INSERT INTO employee_schedule_plans (
            id, tenant_id, site_id, title, from_date, until_date, anchor_week_start,
            time_zone, rules_json, status, version, occurrence_count,
            created_by_user_id, updated_by_user_id, decided_at, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'draft', 1, ?10, ?11, ?11, NULL, ?12, ?12
         )",
        params![
            id,
            tenant_id,
            recurrence.site_id,
            title,
            recurrence.from_date,
            recurrence.until_date,
            recurrence.anchor_week_start,
            clock.timezone,
            rules_json,
            rows.len() as i64,
            actor_id,
            now,
        ],
    )?;
    insert_occurrences_in_tx(&tx, tenant_id, &id, &rows)?;
    let snapshot = read_plan_snapshot_conn(&tx, tenant_id, actor_role, &id)?;
    let result = record_plan_event_in_tx(
        &tx, anchor_key, tenant_id, actor_id, meta, &snapshot, "created", None,
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn regenerate_schedule_plan_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    expected_version: i64,
    title: &str,
    recurrence: &ScheduleRecurrenceInput,
    reason: &str,
) -> Result<SchedulePlanMutationResult, SchedulePlanError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let before = read_plan_snapshot_deferred(conn, tenant_id, actor_role, id)?;
    assert_draft(&before, expected_version)?;
    let digest = plan_digest(&before);
    let user_ids: Vec<String> = recurrence.rules.iter().map(|r| r.user_id.clone()).collect();
    assert_plan_targets_conn(
        conn,
        tenant_id,
        actor_role,
        &recurrence.site_id,
        &user_ids,
        true,
    )?;
    let rows = expand_schedule_recurrence(recurrence, &before.plan.time_zone)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_workforce_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    let current = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    assert_draft(&current, expected_version)?;
    if plan_digest(&current) != digest {
        return Err(plan_changed());
    }
    assert_plan_targets_conn(
        &tx,
        tenant_id,
        actor_role,
        &recurrence.site_id,
        &user_ids,
        true,
    )?;

    tx.execute(
        "DELETE FROM employee_schedule_occurrences WHERE tenant_id = ?1 AND plan_id = ?2",
        params![tenant_id, id],
    )?;
    let now = now_iso_utc();
    let rules_json = serde_json::to_string(&recurrence.rules).unwrap_or_else(|_| "[]".to_string());
    let changed = tx.execute(
        "UPDATE employee_schedule_plans
         SET title = ?1, site_id = ?2, from_date = ?3, until_date = ?4, anchor_week_start = ?5,
             rules_json = ?6, occurrence_count = ?7, version = ?8, updated_at = ?9, updated_by_user_id = ?10
         WHERE tenant_id = ?11 AND id = ?12 AND status = 'draft' AND version = ?13",
        params![
            title,
            recurrence.site_id,
            recurrence.from_date,
            recurrence.until_date,
            recurrence.anchor_week_start,
            rules_json,
            rows.len() as i64,
            expected_version + 1,
            now,
            actor_id,
            tenant_id,
            id,
            expected_version,
        ],
    )?;
    if changed == 0 {
        return Err(stale_version(expected_version));
    }
    insert_occurrences_in_tx(&tx, tenant_id, id, &rows)?;
    let snapshot = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    let result = record_plan_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &snapshot,
        "regenerated",
        Some(reason),
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn discard_schedule_plan_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    expected_version: i64,
    reason: &str,
) -> Result<SchedulePlanMutationResult, SchedulePlanError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_workforce_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    let current = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    assert_draft(&current, expected_version)?;
    let now = now_iso_utc();
    let changed = tx.execute(
        "UPDATE employee_schedule_plans
         SET status = 'discarded', version = ?1, decided_at = ?2, updated_at = ?2, updated_by_user_id = ?3
         WHERE tenant_id = ?4 AND id = ?5 AND version = ?6 AND status = 'draft'",
        params![
            expected_version + 1,
            now,
            actor_id,
            tenant_id,
            id,
            expected_version,
        ],
    )?;
    if changed == 0 {
        return Err(stale_version(expected_version));
    }
    let snapshot = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    let result = record_plan_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &snapshot,
        "discarded",
        Some(reason),
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn publish_schedule_plan_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    expected_version: i64,
) -> Result<SchedulePlanMutationResult, SchedulePlanError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let before = read_plan_snapshot_deferred(conn, tenant_id, actor_role, id)?;
    assert_draft(&before, expected_version)?;
    let mut users_before: Vec<String> = before
        .plan
        .rules
        .iter()
        .map(|r| r.user_id.clone())
        .collect();
    users_before.extend(before.occurrences.iter().map(|o| o.user_id.clone()));
    assert_plan_targets_conn(
        conn,
        tenant_id,
        actor_role,
        &before.plan.site_id,
        &users_before,
        true,
    )?;
    let digest = plan_digest(&before);
    let policies_digest = preflight_plan_conn(conn, &before)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_workforce_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    let current = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    assert_draft(&current, expected_version)?;
    if plan_digest(&current) != digest {
        return Err(plan_changed());
    }
    let mut users_cur: Vec<String> = current
        .plan
        .rules
        .iter()
        .map(|r| r.user_id.clone())
        .collect();
    users_cur.extend(current.occurrences.iter().map(|o| o.user_id.clone()));
    assert_plan_targets_conn(
        &tx,
        tenant_id,
        actor_role,
        &current.plan.site_id,
        &users_cur,
        true,
    )?;
    assert_plan_preflight_current_tx(&tx, &current, &policies_digest)?;

    let now = now_iso_utc();
    for occ in &current.occurrences {
        let shift_id = nanoid_21();
        tx.execute(
            "INSERT INTO scheduled_shifts (
                id, tenant_id, user_id, site_id, starts_at, ends_at, time_zone,
                status, notes, version, created_by_user_id, updated_by_user_id,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'scheduled', ?8, 1, ?9, ?9, ?10, ?10)",
            params![
                shift_id,
                tenant_id,
                occ.user_id,
                current.plan.site_id,
                occ.starts_at,
                occ.ends_at,
                current.plan.time_zone,
                occ.notes,
                actor_id,
                now,
            ],
        )?;
        tx.execute(
            "UPDATE employee_schedule_occurrences
             SET published_shift_id = ?1
             WHERE tenant_id = ?2 AND id = ?3 AND plan_id = ?4",
            params![shift_id, tenant_id, occ.id, id],
        )?;
        let sync_data = json!({
            "id": shift_id,
            "siteId": current.plan.site_id,
            "version": 1,
            "status": "scheduled",
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "scheduled_shifts",
                entity_id: &shift_id,
                operation: "create",
                data: &sync_data,
                device_id: Some(meta.lookup.device_id),
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.lookup.idempotency_key),
            },
        )?;
    }

    let changed = tx.execute(
        "UPDATE employee_schedule_plans
         SET status = 'published', version = ?1, decided_at = ?2, updated_at = ?2, updated_by_user_id = ?3
         WHERE tenant_id = ?4 AND id = ?5 AND version = ?6 AND status = 'draft'",
        params![
            expected_version + 1,
            now,
            actor_id,
            tenant_id,
            id,
            expected_version,
        ],
    )?;
    if changed == 0 {
        return Err(stale_version(expected_version));
    }
    let snapshot = read_plan_snapshot_conn(&tx, tenant_id, actor_role, id)?;
    let result = record_plan_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &snapshot,
        "published",
        None,
    )?;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_rule() -> ScheduleRecurrenceRule {
        ScheduleRecurrenceRule {
            id: "r1".to_string(),
            user_id: "u1".to_string(),
            weekdays: vec![1, 3],
            interval_weeks: 1,
            start_time: "08:00".to_string(),
            end_time: "12:00".to_string(),
            end_day_offset: 0,
            notes: None,
        }
    }

    fn base_input(rules: Vec<ScheduleRecurrenceRule>) -> ScheduleRecurrenceInput {
        ScheduleRecurrenceInput {
            site_id: "s1".to_string(),
            from_date: "2026-06-01".to_string(),
            until_date: "2026-06-08".to_string(),
            anchor_week_start: "2026-06-01".to_string(),
            rules,
        }
    }

    #[test]
    fn expand_schedule_recurrence_rejects_invalid_rules_without_panicking() {
        let mut zero_interval = base_rule();
        zero_interval.interval_weeks = 0;
        assert!(expand_schedule_recurrence(&base_input(vec![zero_interval]), "UTC").is_err());

        let mut bad_day = base_rule();
        bad_day.weekdays = vec![1, 8];
        assert!(expand_schedule_recurrence(&base_input(vec![bad_day]), "UTC").is_err());

        let mut dup_day = base_rule();
        dup_day.weekdays = vec![1, 1];
        assert!(expand_schedule_recurrence(&base_input(vec![dup_day]), "UTC").is_err());

        let mut bad_offset = base_rule();
        bad_offset.end_day_offset = 2;
        assert!(expand_schedule_recurrence(&base_input(vec![bad_offset]), "UTC").is_err());

        let mut reversed_time = base_rule();
        reversed_time.start_time = "14:00".to_string();
        reversed_time.end_time = "14:00".to_string();
        assert!(expand_schedule_recurrence(&base_input(vec![reversed_time]), "UTC").is_err());

        let mut long_notes = base_rule();
        long_notes.notes = Some("a".repeat(501));
        assert!(expand_schedule_recurrence(&base_input(vec![long_notes]), "UTC").is_err());

        let r1 = base_rule();
        let mut r2 = base_rule();
        r2.weekdays = vec![2];
        assert!(expand_schedule_recurrence(&base_input(vec![r1, r2]), "UTC").is_err());
    }
}
