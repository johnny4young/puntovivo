//! DIAN fiscal numbering range registration, lifecycle, overlap prevention and usage alerts
//! mirroring `packages/server/src/services/fiscal/numbering/{ranges,day-boundary,select}.ts`.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::{is_dian_flag_on, read_tenant_settings_json};
use crate::{DbError, ensure_tenant_site, nanoid_21, now_iso_utc};

const DAY_MS: i64 = 86_400_000;
const COLOMBIA_OFFSET_MS: i64 = -5 * 3_600_000;
const USAGE_WINDOW_DAYS: i64 = 14;
const MAX_VALIDITY_YEARS: i32 = 2;

const EXPIRY_WARNING_DAYS: i64 = 30;
const EXPIRY_CRITICAL_BUSINESS_DAYS: i64 = 15;
const REMAINING_WARNING_RATIO: f64 = 0.2;
const REMAINING_CRITICAL_RATIO: f64 = 0.05;
const STOCK_CRITICAL_DAYS: f64 = 3.0;

#[derive(Debug)]
pub enum FiscalNumberingError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for FiscalNumberingError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for FiscalNumberingError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

fn invalid(field: &'static str, reason: &'static str) -> FiscalNumberingError {
    FiscalNumberingError::BadRequest {
        error_code: "FISCAL_NUMBERING_RANGE_INVALID",
        message: format!("Numbering range {field} is invalid"),
        details: Some(json!({ "field": field, "reason": reason })),
    }
}

fn locked(reason: &'static str, extra: Value) -> FiscalNumberingError {
    let mut obj = extra.as_object().cloned().unwrap_or_default();
    obj.insert("reason".to_string(), Value::String(reason.to_string()));
    FiscalNumberingError::Conflict {
        error_code: "FISCAL_NUMBERING_RANGE_LOCKED",
        message: "The numbering range cannot change in its current state".to_string(),
        details: Some(Value::Object(obj)),
    }
}

fn overlap(details: Value) -> FiscalNumberingError {
    FiscalNumberingError::Conflict {
        error_code: "FISCAL_NUMBERING_RANGE_OVERLAP",
        message: "The range shares document numbers with another registered range".to_string(),
        details: Some(details),
    }
}

#[derive(Debug, Clone)]
struct NumberingRangeRow {
    id: String,
    tenant_id: String,
    site_id: String,
    kind: String,
    resolution_number: String,
    resolution_date: Option<String>,
    prefix: String,
    from_number: i64,
    to_number: i64,
    current_number: i64,
    technical_key: Option<String>,
    environment: String,
    valid_from: String,
    valid_until: String,
    status: String,
    created_at: String,
    retired_at: Option<String>,
    retire_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberingRangeViewDto {
    pub id: String,
    pub site_id: String,
    pub site_name: String,
    pub kind: String,
    pub resolution_number: String,
    pub resolution_date: Option<String>,
    pub prefix: String,
    pub from_number: i64,
    pub to_number: i64,
    pub current_number: i64,
    pub next_number: Option<i64>,
    pub remaining: i64,
    pub environment: String,
    pub valid_from: String,
    pub valid_until: String,
    pub status: String,
    pub technical_key_hint: Option<String>,
    pub issued_count: i64,
    pub created_at: String,
    pub retired_at: Option<String>,
    pub retire_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberingAlertDto {
    pub level: &'static str,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberingRangeUsageDto {
    pub range_id: String,
    pub site_id: String,
    pub site_name: String,
    pub kind: String,
    pub remaining: i64,
    pub remaining_ratio: f64,
    pub days_until_expiry: i64,
    pub daily_average: f64,
    pub days_of_stock_left: Option<f64>,
    pub has_scheduled_successor: bool,
    pub alert: Option<NumberingAlertDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberingRangeIdStatusDto {
    pub id: String,
    pub status: String,
}

// ============================================================================
// Colombian day boundaries & formatting helpers
// ============================================================================

fn parse_date_only(trimmed: &str) -> Option<NaiveDate> {
    if trimmed.len() == 10
        && trimmed.as_bytes().get(4) == Some(&b'-')
        && trimmed.as_bytes().get(7) == Some(&b'-')
    {
        NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()
    } else {
        None
    }
}

pub fn validity_boundary_ms(value: &str, end_of_day: bool) -> Option<i64> {
    let trimmed = value.trim();
    if let Some(date) = parse_date_only(trimmed) {
        let iso = if end_of_day {
            format!("{}T23:59:59.999-05:00", date.format("%Y-%m-%d"))
        } else {
            format!("{}T00:00:00.000-05:00", date.format("%Y-%m-%d"))
        };
        return DateTime::parse_from_rfc3339(&iso)
            .ok()
            .map(|dt| dt.timestamp_millis());
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn to_colombian_day_boundary(value: &str, end_of_day: bool) -> Option<String> {
    let ms = validity_boundary_ms(value, end_of_day)?;
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

pub fn colombian_day(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if let Some(date) = parse_date_only(trimmed) {
        return Some(date.format("%Y-%m-%d").to_string());
    }
    let ms = DateTime::parse_from_rfc3339(trimmed)
        .ok()?
        .timestamp_millis();
    Utc.timestamp_millis_opt(ms + COLOMBIA_OFFSET_MS)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

pub fn within_max_validity(valid_from: &str, valid_until: &str) -> bool {
    let (Some(from), Some(until)) = (colombian_day(valid_from), colombian_day(valid_until)) else {
        return false;
    };
    let Ok(year) = from[0..4].parse::<i32>() else {
        return false;
    };
    let limit = format!("{:04}{}", year + MAX_VALIDITY_YEARS, &from[4..]);
    until <= limit
}

pub fn business_days_between(from_iso: &str, until_iso: &str) -> i64 {
    let (Some(from_ms), Some(end_ms)) = (
        DateTime::parse_from_rfc3339(from_iso)
            .ok()
            .map(|dt| dt.timestamp_millis()),
        validity_boundary_ms(until_iso, true),
    ) else {
        return 0;
    };
    let mut days = 0i64;
    let mut cursor = from_ms + DAY_MS;
    while cursor <= end_ms {
        if let Some(dt) = Utc
            .timestamp_millis_opt(cursor + COLOMBIA_OFFSET_MS)
            .single()
        {
            let wd = dt.weekday().num_days_from_sunday();
            if wd != 0 && wd != 6 {
                days += 1;
            }
        }
        cursor += DAY_MS;
    }
    days
}

fn classify_alert(
    remaining_ratio: f64,
    days_until_expiry: i64,
    days_of_stock_left: Option<f64>,
    business_days_until_expiry: i64,
) -> Option<NumberingAlertDto> {
    if business_days_until_expiry <= EXPIRY_CRITICAL_BUSINESS_DAYS {
        return Some(NumberingAlertDto {
            level: "critical",
            reason: "expiry",
        });
    }
    if remaining_ratio < REMAINING_CRITICAL_RATIO
        || days_of_stock_left.is_some_and(|d| d < STOCK_CRITICAL_DAYS)
    {
        return Some(NumberingAlertDto {
            level: "critical",
            reason: "consumption",
        });
    }
    if days_until_expiry <= EXPIRY_WARNING_DAYS {
        return Some(NumberingAlertDto {
            level: "warning",
            reason: "expiry",
        });
    }
    if remaining_ratio < REMAINING_WARNING_RATIO {
        return Some(NumberingAlertDto {
            level: "warning",
            reason: "consumption",
        });
    }
    None
}

fn mask_technical_key(key: Option<&str>) -> Option<String> {
    let k = key?;
    if k.is_empty() {
        return None;
    }
    let chars: Vec<char> = k.chars().collect();
    let start = chars.len().saturating_sub(4);
    Some(chars[start..].iter().collect())
}

fn read_co_environment(settings: &Value) -> &'static str {
    match settings
        .get("fiscal")
        .and_then(|f| f.get("co"))
        .and_then(|c| c.get("environment"))
        .and_then(Value::as_str)
    {
        Some("produccion") => "produccion",
        _ => "habilitacion",
    }
}

fn is_country_fiscal_enabled(settings: &Value, country_code: &str) -> bool {
    let Some(fiscal) = settings.get("fiscal").and_then(Value::as_object) else {
        return true;
    };
    let Some(country) = fiscal
        .get(&country_code.to_ascii_lowercase())
        .and_then(Value::as_object)
    else {
        return true;
    };
    country.get("enabled").and_then(Value::as_bool) != Some(false)
}

fn check_resolution_usable(
    range: &NumberingRangeRow,
    requested_at: &str,
) -> Result<(), (&'static str, Value)> {
    let requested = DateTime::parse_from_rfc3339(requested_at)
        .ok()
        .map(|dt| dt.timestamp_millis());
    let from = validity_boundary_ms(&range.valid_from, false);
    let until = validity_boundary_ms(&range.valid_until, true);
    let effective = matches!(
        (requested, from, until),
        (Some(r), Some(f), Some(u)) if r >= f && r <= u
    );
    if !effective {
        return Err((
            "numbering_resolution_not_effective",
            json!({
                "resolutionId": range.id,
                "requestedAt": requested_at,
                "validFrom": range.valid_from,
                "validUntil": range.valid_until,
            }),
        ));
    }
    if range.current_number < range.from_number - 1 || range.current_number >= range.to_number {
        return Err((
            "numbering_resolution_exhausted",
            json!({
                "resolutionId": range.id,
                "currentNumber": range.current_number,
                "fromNumber": range.from_number,
                "toNumber": range.to_number,
            }),
        ));
    }
    Ok(())
}

// ============================================================================
// Prefix / interval overlap checks
// ============================================================================

struct PrefixedInterval<'a> {
    prefix: &'a str,
    from: i64,
    to: i64,
}

fn shared_document_number(
    short: &PrefixedInterval<'_>,
    long: &PrefixedInterval<'_>,
) -> Option<String> {
    if long.prefix.len() <= short.prefix.len() || !long.prefix.starts_with(short.prefix) {
        return None;
    }
    let extra = &long.prefix[short.prefix.len()..];
    if extra.is_empty()
        || !extra.starts_with(|c: char| ('1'..='9').contains(&c))
        || !extra.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let head = extra.parse::<i128>().ok()?;
    let short_from = i128::from(short.from);
    let short_to = i128::from(short.to);
    let long_from = i128::from(long.from);
    let long_to = i128::from(long.to);

    let mut scale: i128 = 10;
    while head.saturating_mul(scale) <= short_to {
        let offset = head * scale;
        let low = long_from.max(scale / 10).max(short_from - offset);
        let high = long_to.min(scale - 1).min(short_to - offset);
        if low <= high {
            return Some(format!("{}{low}", long.prefix));
        }
        scale = scale.checked_mul(10)?;
    }
    None
}

fn first_shared_number(a: &PrefixedInterval<'_>, b: &PrefixedInterval<'_>) -> Option<String> {
    shared_document_number(a, b).or_else(|| shared_document_number(b, a))
}

fn unissued_interval(from: i64, to: i64, current: i64) -> Option<(i64, i64)> {
    let next = from.max(current + 1);
    (next <= to).then_some((next, to))
}

fn claimed_interval(status: &str, from: i64, to: i64, current: i64) -> Option<(i64, i64)> {
    if status == "active" || status == "scheduled" {
        Some((from, to))
    } else if current >= from {
        Some((from, current))
    } else {
        None
    }
}

fn read_contingency_interval(settings: &Value) -> Option<(String, i64, i64)> {
    let co = settings.get("fiscal")?.get("co")?.as_object()?;
    let res_num = co
        .get("contingencyResolutionNumber")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let _ = res_num;
    let prefix = co
        .get("contingencyPrefix")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let from = co
        .get("contingencyRangeFrom")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 0)?;
    let to = co
        .get("contingencyRangeTo")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 0)?;
    let current = co
        .get("contingencyCurrentNumber")
        .and_then(Value::as_i64)
        .filter(|&v| v >= 0)
        .unwrap_or(0);
    let (u_from, u_to) = unissued_interval(from, to, current)?;
    Some((prefix, u_from, u_to))
}

fn issued_document_number_in_range(
    tx: &Transaction<'_>,
    tenant_id: &str,
    prefix: &str,
    from: i64,
    to: i64,
) -> Result<Option<String>, DbError> {
    let start = (prefix.chars().count() as i64) + 1;
    let prefix_len = prefix.chars().count() as i64;
    let lo = format!("{prefix}1");
    let hi = format!("{prefix}:");
    let mut stmt = tx.prepare(
        "SELECT document_number
         FROM fiscal_documents
         WHERE tenant_id = ?1
           AND document_number >= ?2
           AND document_number < ?3
           AND substr(document_number, 1, ?4) = ?5
           AND substr(document_number, ?6) GLOB '[1-9]*'
           AND substr(document_number, ?6) NOT GLOB '*[^0-9]*'
           AND CAST(substr(document_number, ?6) AS INTEGER) BETWEEN ?7 AND ?8
         LIMIT 20",
    )?;
    let rows = stmt
        .query_map(
            params![tenant_id, lo, hi, prefix_len, prefix, start, from, to],
            |r| r.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for doc_num in rows {
        if let Some(tail) = doc_num.strip_prefix(prefix)
            && let Ok(n) = tail.parse::<i64>()
            && format!("{prefix}{n}") == doc_num
        {
            return Ok(Some(doc_num));
        }
    }
    Ok(None)
}

fn assert_registry_free(
    tx: &Transaction<'_>,
    tenant_id: &str,
    ours: &PrefixedInterval<'_>,
) -> Result<(), FiscalNumberingError> {
    let mut stmt = tx.prepare(
        "SELECT id, prefix, status, from_number, to_number, current_number
         FROM fiscal_numbering_resolutions
         WHERE tenant_id = ?1",
    )?;
    let peers: Vec<(String, String, String, i64, i64, i64)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for (peer_id, peer_prefix, peer_status, peer_from, peer_to, peer_current) in &peers {
        let Some((c_from, c_to)) =
            claimed_interval(peer_status, *peer_from, *peer_to, *peer_current)
        else {
            continue;
        };
        if peer_prefix == ours.prefix {
            if ours.from <= c_to && c_from <= ours.to {
                return Err(overlap(json!({ "conflictingRangeId": peer_id })));
            }
            continue;
        }
        if (peer_status == "active" || peer_status == "scheduled")
            && let Some((o_from, o_to)) = unissued_interval(*peer_from, *peer_to, *peer_current)
        {
            let other = PrefixedInterval {
                prefix: peer_prefix,
                from: o_from,
                to: o_to,
            };
            if let Some(shared) = first_shared_number(ours, &other) {
                return Err(overlap(json!({
                    "conflictingRangeId": peer_id,
                    "documentNumber": shared,
                })));
            }
        }
    }

    if let Some(doc_num) =
        issued_document_number_in_range(tx, tenant_id, ours.prefix, ours.from, ours.to)?
    {
        return Err(overlap(json!({ "documentNumber": doc_num })));
    }
    Ok(())
}

/// Refuses a CO contingency range whose remaining numbers overlap a registered
/// numbering resolution or an already-issued fiscal document.
pub fn assert_contingency_range_free_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    settings: &Value,
) -> Result<(), FiscalNumberingError> {
    if let Some((prefix, from, to)) = read_contingency_interval(settings) {
        let ours = PrefixedInterval {
            prefix: &prefix,
            from,
            to,
        };
        assert_registry_free(tx, tenant_id, &ours)?;
    }
    Ok(())
}

// ============================================================================
// Repository queries & mutations
// ============================================================================

fn map_range_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<NumberingRangeRow> {
    Ok(NumberingRangeRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        kind: r.get(3)?,
        resolution_number: r.get(4)?,
        resolution_date: r.get(5)?,
        prefix: r.get(6)?,
        from_number: r.get(7)?,
        to_number: r.get(8)?,
        current_number: r.get(9)?,
        technical_key: r.get(10)?,
        environment: r.get(11)?,
        valid_from: r.get(12)?,
        valid_until: r.get(13)?,
        status: r.get(14)?,
        created_at: r.get(15)?,
        retired_at: r.get(16)?,
        retire_reason: r.get(17)?,
    })
}

fn load_range(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<NumberingRangeRow, FiscalNumberingError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, kind, resolution_number, resolution_date, prefix,
                from_number, to_number, current_number, technical_key, environment,
                valid_from, valid_until, status, created_at, retired_at, retire_reason
         FROM fiscal_numbering_resolutions
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_range_row,
    )
    .optional()?
    .ok_or_else(|| FiscalNumberingError::NotFound {
        error_code: Some("FISCAL_NUMBERING_RANGE_NOT_FOUND"),
        message: "Numbering range not found".to_string(),
    })
}

fn active_range_of(
    tx: &Transaction<'_>,
    range: &NumberingRangeRow,
) -> Result<Option<NumberingRangeRow>, DbError> {
    Ok(tx
        .query_row(
            "SELECT id, tenant_id, site_id, kind, resolution_number, resolution_date, prefix,
                    from_number, to_number, current_number, technical_key, environment,
                    valid_from, valid_until, status, created_at, retired_at, retire_reason
             FROM fiscal_numbering_resolutions
             WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND environment = ?4 AND status = 'active'
             LIMIT 1",
            params![range.tenant_id, range.site_id, range.kind, range.environment],
            map_range_row,
        )
        .optional()?)
}

fn audit_snapshot(range: &NumberingRangeRow) -> Value {
    json!({
        "siteId": range.site_id,
        "kind": range.kind,
        "resolutionNumber": range.resolution_number,
        "resolutionDate": range.resolution_date,
        "prefix": range.prefix,
        "fromNumber": range.from_number,
        "toNumber": range.to_number,
        "currentNumber": range.current_number,
        "environment": range.environment,
        "validFrom": range.valid_from,
        "validUntil": range.valid_until,
        "status": range.status,
    })
}

fn issued_counts_map(
    conn: &Connection,
    tenant_id: &str,
    range_ids: &[String],
    since: Option<&str>,
) -> Result<HashMap<String, i64>, DbError> {
    if range_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = std::iter::repeat_n("?", range_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals = Vec::with_capacity(range_ids.len() + 2);
    vals.push(SqlValue::Text(tenant_id.to_string()));
    for id in range_ids {
        vals.push(SqlValue::Text(id.clone()));
    }
    let since_clause = if let Some(s) = since {
        vals.push(SqlValue::Text(s.to_string()));
        " AND emitted_at >= ?"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT resolution_id, count(*)
         FROM fiscal_documents
         WHERE tenant_id = ? AND resolution_id IN ({placeholders}){since_clause}
         GROUP BY resolution_id"
    ))?;
    let mut out = HashMap::new();
    let rows = stmt.query_map(params_from_iter(vals.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (id, cnt) = row?;
        out.insert(id, cnt);
    }
    Ok(out)
}

fn first_issued_at_map(
    conn: &Connection,
    tenant_id: &str,
    range_ids: &[String],
) -> Result<HashMap<String, String>, DbError> {
    if range_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = std::iter::repeat_n("?", range_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals = Vec::with_capacity(range_ids.len() + 1);
    vals.push(SqlValue::Text(tenant_id.to_string()));
    for id in range_ids {
        vals.push(SqlValue::Text(id.clone()));
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT resolution_id, min(emitted_at)
         FROM fiscal_documents
         WHERE tenant_id = ? AND resolution_id IN ({placeholders})
         GROUP BY resolution_id"
    ))?;
    let mut out = HashMap::new();
    let rows = stmt.query_map(params_from_iter(vals.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    for row in rows {
        let (id, first) = row?;
        if let Some(ts) = first {
            out.insert(id, ts);
        }
    }
    Ok(out)
}

pub fn list_numbering_ranges(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<Vec<NumberingRangeViewDto>, FiscalNumberingError> {
    if let Some(sid) = site_id
        && !ensure_tenant_site(conn, tenant_id, sid)?
    {
        return Err(FiscalNumberingError::NotFound {
            error_code: None,
            message: "Site not found for this tenant".to_string(),
        });
    }

    let mut vals = vec![SqlValue::Text(tenant_id.to_string())];
    let site_clause = if let Some(sid) = site_id {
        vals.push(SqlValue::Text(sid.to_string()));
        " AND r.site_id = ?"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT r.id, r.tenant_id, r.site_id, r.kind, r.resolution_number, r.resolution_date,
                r.prefix, r.from_number, r.to_number, r.current_number, r.technical_key,
                r.environment, r.valid_from, r.valid_until, r.status, r.created_at,
                r.retired_at, r.retire_reason, s.name
         FROM fiscal_numbering_resolutions r
         INNER JOIN sites s ON s.id = r.site_id AND s.tenant_id = r.tenant_id
         WHERE r.tenant_id = ? AND r.kind IN ('DEE', 'FEV'){site_clause}
         ORDER BY s.name ASC, r.kind ASC, r.created_at DESC"
    ))?;
    let rows: Vec<(NumberingRangeRow, String)> = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            Ok((map_range_row(r)?, r.get::<_, String>(18)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let ids: Vec<String> = rows.iter().map(|(r, _)| r.id.clone()).collect();
    let counts = issued_counts_map(conn, tenant_id, &ids, None)?;

    Ok(rows
        .into_iter()
        .map(|(range, site_name)| {
            let floor = range.current_number.max(range.from_number - 1);
            let remaining = (range.to_number - floor).max(0);
            let issued_count = counts.get(&range.id).copied().unwrap_or(0);
            NumberingRangeViewDto {
                id: range.id,
                site_id: range.site_id,
                site_name,
                kind: range.kind,
                resolution_number: range.resolution_number,
                resolution_date: range.resolution_date,
                prefix: range.prefix,
                from_number: range.from_number,
                to_number: range.to_number,
                current_number: range.current_number,
                next_number: (remaining > 0).then_some(floor + 1),
                remaining,
                environment: range.environment,
                valid_from: range.valid_from,
                valid_until: range.valid_until,
                status: range.status,
                technical_key_hint: mask_technical_key(range.technical_key.as_deref()),
                issued_count,
                created_at: range.created_at,
                retired_at: range.retired_at,
                retire_reason: range.retire_reason,
            }
        })
        .collect())
}

pub fn get_numbering_usage(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<Vec<NumberingRangeUsageDto>, FiscalNumberingError> {
    if let Some(sid) = site_id
        && !ensure_tenant_site(conn, tenant_id, sid)?
    {
        return Err(FiscalNumberingError::NotFound {
            error_code: None,
            message: "Site not found for this tenant".to_string(),
        });
    }

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let environment = read_co_environment(&settings);

    let country: Option<String> = conn
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let alerts_on = country.as_deref() == Some("CO")
        && settings.as_object().is_some_and(is_dian_flag_on)
        && is_country_fiscal_enabled(&settings, "CO");

    let mut site_names = HashMap::new();
    {
        let mut stmt = conn.prepare_cached("SELECT id, name FROM sites WHERE tenant_id = ?1")?;
        let rows = stmt.query_map(params![tenant_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, name) = row?;
            site_names.insert(id, name);
        }
    }

    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(environment.to_string()),
    ];
    let site_clause = if let Some(sid) = site_id {
        vals.push(SqlValue::Text(sid.to_string()));
        " AND site_id = ?"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, site_id, kind, resolution_number, resolution_date, prefix,
                from_number, to_number, current_number, technical_key, environment,
                valid_from, valid_until, status, created_at, retired_at, retire_reason
         FROM fiscal_numbering_resolutions
         WHERE tenant_id = ? AND environment = ?
           AND kind IN ('DEE', 'FEV')
           AND status IN ('active', 'scheduled'){site_clause}"
    ))?;
    let ranges: Vec<NumberingRangeRow> = stmt
        .query_map(params_from_iter(vals.iter()), map_range_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let active: Vec<&NumberingRangeRow> = ranges.iter().filter(|r| r.status == "active").collect();
    let active_ids: Vec<String> = active.iter().map(|r| r.id.clone()).collect();
    let since_ms = now_ms - USAGE_WINDOW_DAYS * DAY_MS;
    let since_iso = Utc
        .timestamp_millis_opt(since_ms)
        .single()
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| now_iso.clone());

    let first_issued = first_issued_at_map(conn, tenant_id, &active_ids)?;
    let recent = issued_counts_map(conn, tenant_id, &active_ids, Some(&since_iso))?;

    Ok(active
        .into_iter()
        .map(|range| {
            let size = range.to_number - range.from_number + 1;
            let floor = range.current_number.max(range.from_number - 1);
            let remaining = (range.to_number - floor).max(0);
            let first_at_ms = first_issued
                .get(&range.id)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(now_ms);
            let window_days = (((now_ms - first_at_ms.max(since_ms)) as f64) / (DAY_MS as f64))
                .max(1.0)
                .min(USAGE_WINDOW_DAYS as f64);
            let daily_average = (recent.get(&range.id).copied().unwrap_or(0) as f64) / window_days;
            let remaining_ratio = if size > 0 {
                (remaining as f64) / (size as f64)
            } else {
                0.0
            };
            let range_end_ms = validity_boundary_ms(&range.valid_until, true).unwrap_or(now_ms);
            let days_until_expiry =
                (((range_end_ms - now_ms) as f64) / (DAY_MS as f64)).floor() as i64;
            let days_of_stock_left = if daily_average > 0.0 {
                Some((remaining as f64) / daily_average)
            } else {
                None
            };

            let has_scheduled_successor = ranges.iter().any(|other| {
                other.status == "scheduled"
                    && other.site_id == range.site_id
                    && other.kind == range.kind
                    && other.id != range.id
                    && other.current_number < other.to_number
                    && validity_boundary_ms(&other.valid_from, false)
                        .is_some_and(|s| s <= range_end_ms + 1)
                    && validity_boundary_ms(&other.valid_until, true)
                        .is_some_and(|e| e > range_end_ms)
            });

            let alert = if alerts_on {
                classify_alert(
                    remaining_ratio,
                    days_until_expiry,
                    days_of_stock_left,
                    business_days_between(&now_iso, &range.valid_until),
                )
            } else {
                None
            };

            NumberingRangeUsageDto {
                range_id: range.id.clone(),
                site_id: range.site_id.clone(),
                site_name: site_names.get(&range.site_id).cloned().unwrap_or_default(),
                kind: range.kind.clone(),
                remaining,
                remaining_ratio,
                days_until_expiry,
                daily_average,
                days_of_stock_left,
                has_scheduled_successor,
                alert,
            }
        })
        .collect())
}

pub struct CreateNumberingRangeArgs<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub site_id: &'a str,
    pub kind: &'a str,
    pub resolution_number: &'a str,
    pub resolution_date: &'a str,
    pub prefix: &'a str,
    pub from_number: i64,
    pub to_number: i64,
    pub valid_from: &'a str,
    pub valid_until: &'a str,
    pub technical_key: Option<&'a str>,
    pub environment: &'a str,
    pub last_issued_number: Option<i64>,
    pub opening_reason: Option<&'a str>,
    pub tenant_environment_override: Option<&'a str>,
}

pub fn create_numbering_range_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &CreateNumberingRangeArgs<'_>,
) -> Result<NumberingRangeIdStatusDto, FiscalNumberingError> {
    if !ensure_tenant_site(tx, args.tenant_id, args.site_id)? {
        return Err(FiscalNumberingError::NotFound {
            error_code: None,
            message: "Site not found for this tenant".to_string(),
        });
    }

    let now = now_iso_utc();
    let resolution_date = to_colombian_day_boundary(args.resolution_date, false)
        .unwrap_or_else(|| args.resolution_date.to_string());
    let valid_from = to_colombian_day_boundary(args.valid_from, false)
        .unwrap_or_else(|| args.valid_from.to_string());
    let valid_until = to_colombian_day_boundary(args.valid_until, true)
        .unwrap_or_else(|| args.valid_until.to_string());

    let prefix = args.prefix.trim().to_ascii_uppercase();
    if prefix.is_empty() {
        let active_sites: i64 = tx.query_row(
            "SELECT count(*) FROM sites WHERE tenant_id = ?1 AND is_active = 1",
            params![args.tenant_id],
            |r| r.get(0),
        )?;
        if active_sites > 1 {
            return Err(invalid("prefix", "required_with_multiple_sites"));
        }
    } else if prefix.len() > 4
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(invalid("prefix", "format"));
    }

    let resolution_number = args.resolution_number.trim();
    if resolution_number.is_empty() {
        return Err(invalid("resolutionNumber", "required"));
    }
    if args.from_number < 1 {
        return Err(invalid("fromNumber", "min"));
    }
    if args.to_number < args.from_number {
        return Err(invalid("toNumber", "below_from"));
    }

    let res_ms = DateTime::parse_from_rfc3339(&resolution_date).ok();
    let from_ms = DateTime::parse_from_rfc3339(&valid_from)
        .ok()
        .map(|d| d.timestamp_millis());
    let until_ms = DateTime::parse_from_rfc3339(&valid_until)
        .ok()
        .map(|d| d.timestamp_millis());
    if res_ms.is_none() {
        return Err(invalid("resolutionDate", "format"));
    }
    let Some(f_ms) = from_ms else {
        return Err(invalid("validFrom", "format"));
    };
    let Some(u_ms) = until_ms else {
        return Err(invalid("validUntil", "format"));
    };
    if u_ms <= f_ms {
        return Err(invalid("validUntil", "not_after_valid_from"));
    }
    if !within_max_validity(&valid_from, &valid_until) {
        return Err(invalid("validUntil", "longer_than_two_years"));
    }

    let technical_key: Option<String> = if args.kind == "FEV" {
        let k = args.technical_key.map(str::trim).unwrap_or("");
        if k.is_empty() {
            return Err(invalid("technicalKey", "required_for_fev"));
        }
        Some(k.to_string())
    } else {
        None
    };

    let current_number = if let Some(last) = args.last_issued_number {
        if last < args.from_number || last >= args.to_number {
            return Err(invalid("lastIssuedNumber", "outside_range"));
        }
        if args.opening_reason.map(str::trim).is_none_or(str::is_empty) {
            return Err(invalid("openingReason", "required"));
        }
        last
    } else {
        args.from_number - 1
    };

    let ours = PrefixedInterval {
        prefix: &prefix,
        from: current_number + 1,
        to: args.to_number,
    };
    assert_registry_free(tx, args.tenant_id, &ours)?;

    let settings = read_tenant_settings_json(tx, args.tenant_id)?;
    if let Some((c_prefix, c_from, c_to)) = read_contingency_interval(&settings) {
        if c_prefix == prefix {
            if ours.from <= c_to && c_from <= ours.to {
                return Err(overlap(json!({ "conflictingRange": "contingency" })));
            }
        } else {
            let cont = PrefixedInterval {
                prefix: &c_prefix,
                from: c_from,
                to: c_to,
            };
            if let Some(shared) = first_shared_number(&ours, &cont) {
                return Err(overlap(json!({
                    "conflictingRange": "contingency",
                    "documentNumber": shared,
                })));
            }
        }
    }

    let id = nanoid_21();
    let mut draft = NumberingRangeRow {
        id: id.clone(),
        tenant_id: args.tenant_id.to_string(),
        site_id: args.site_id.to_string(),
        kind: args.kind.to_string(),
        resolution_number: resolution_number.to_string(),
        resolution_date: Some(resolution_date),
        prefix,
        from_number: args.from_number,
        to_number: args.to_number,
        current_number,
        technical_key,
        environment: args.environment.to_string(),
        valid_from,
        valid_until,
        status: "scheduled".to_string(),
        created_at: now.clone(),
        retired_at: None,
        retire_reason: None,
    };

    let tenant_env = args
        .tenant_environment_override
        .unwrap_or_else(|| read_co_environment(&settings));
    let goes_live = args.environment == tenant_env
        && active_range_of(tx, &draft)?.is_none()
        && check_resolution_usable(&draft, &now).is_ok();
    if goes_live {
        draft.status = "active".to_string();
    }
    let is_active = i64::from(goes_live);

    tx.execute(
        "INSERT INTO fiscal_numbering_resolutions (
            id, tenant_id, site_id, kind, resolution_number, resolution_date,
            prefix, from_number, to_number, current_number, technical_key,
            environment, valid_from, valid_until, status, is_active,
            created_by, retired_by, retired_at, retire_reason, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, NULL, NULL, NULL, ?18, ?18)",
        params![
            draft.id,
            draft.tenant_id,
            draft.site_id,
            draft.kind,
            draft.resolution_number,
            draft.resolution_date,
            draft.prefix,
            draft.from_number,
            draft.to_number,
            draft.current_number,
            draft.technical_key,
            draft.environment,
            draft.valid_from,
            draft.valid_until,
            draft.status,
            is_active,
            args.actor_id,
            now,
        ],
    )?;

    let after_val = audit_snapshot(&draft);
    let meta = args
        .opening_reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| json!({ "openingReason": r, "lastIssuedNumber": current_number }));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "fiscal_numbering.create",
            resource_type: "fiscal_numbering_range",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: meta.as_ref(),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(NumberingRangeIdStatusDto {
        id,
        status: draft.status,
    })
}

pub fn activate_numbering_range_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<NumberingRangeIdStatusDto, FiscalNumberingError> {
    let now = now_iso_utc();
    let range = load_range(tx, tenant_id, id)?;
    if range.status != "scheduled" {
        return Err(locked("not_scheduled", json!({ "status": range.status })));
    }
    let settings = read_tenant_settings_json(tx, tenant_id)?;
    let tenant_env = read_co_environment(&settings);
    if range.environment != tenant_env {
        return Err(locked(
            "environment_mismatch",
            json!({ "environment": range.environment }),
        ));
    }
    if let Err((reason, details)) = check_resolution_usable(&range, &now) {
        return Err(locked(reason, details));
    }

    let previous = active_range_of(tx, &range)?;
    if let Some(ref prev) = previous {
        tx.execute(
            "UPDATE fiscal_numbering_resolutions
             SET status = 'retired', is_active = 0, retired_by = ?1, retired_at = ?2,
                 retire_reason = 'replaced', updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'active'",
            params![actor_id, now, prev.id, tenant_id],
        )?;
    }

    tx.execute(
        "UPDATE fiscal_numbering_resolutions
         SET status = 'active', is_active = 1, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![now, range.id, tenant_id],
    )?;

    let before_val = json!({
        "status": range.status,
        "replacedRangeId": previous.as_ref().map(|p| p.id.as_str()),
    });
    let after_val = json!({ "status": "active" });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal_numbering.activate",
            resource_type: "fiscal_numbering_range",
            resource_id: &range.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(NumberingRangeIdStatusDto {
        id: range.id,
        status: "active".to_string(),
    })
}

pub fn retire_numbering_range_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
    reason_raw: &str,
) -> Result<NumberingRangeIdStatusDto, FiscalNumberingError> {
    let reason = reason_raw.trim();
    if reason.is_empty() {
        return Err(invalid("reason", "required"));
    }
    let now = now_iso_utc();
    let range = load_range(tx, tenant_id, id)?;
    if range.status != "scheduled" && range.status != "active" {
        return Err(locked("already_closed", json!({ "status": range.status })));
    }

    tx.execute(
        "UPDATE fiscal_numbering_resolutions
         SET status = 'retired', is_active = 0, retired_by = ?1, retired_at = ?2,
             retire_reason = ?3, updated_at = ?2
         WHERE id = ?4 AND tenant_id = ?5",
        params![actor_id, now, reason, range.id, tenant_id],
    )?;

    let before_val = json!({ "status": range.status });
    let after_val = json!({ "status": "retired" });
    let meta = json!({ "reason": reason });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal_numbering.retire",
            resource_type: "fiscal_numbering_range",
            resource_id: &range.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(NumberingRangeIdStatusDto {
        id: range.id,
        status: "retired".to_string(),
    })
}

pub fn remove_numbering_range_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<(), FiscalNumberingError> {
    let range = load_range(tx, tenant_id, id)?;
    let referenced: Option<String> = tx
        .query_row(
            "SELECT id FROM fiscal_documents WHERE tenant_id = ?1 AND resolution_id = ?2 LIMIT 1",
            params![tenant_id, range.id],
            |r| r.get(0),
        )
        .optional()?;
    if range.current_number != range.from_number - 1 || referenced.is_some() {
        return Err(locked(
            "numbers_issued",
            json!({ "currentNumber": range.current_number }),
        ));
    }

    tx.execute(
        "DELETE FROM fiscal_numbering_resolutions WHERE id = ?1 AND tenant_id = ?2",
        params![range.id, tenant_id],
    )?;

    let before_val = audit_snapshot(&range);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal_numbering.delete",
            resource_type: "fiscal_numbering_range",
            resource_id: &range.id,
            before: Some(&before_val),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_prefix_digit_extension_overlap_and_two_year_validity() {
        let a = PrefixedInterval {
            prefix: "P",
            from: 1,
            to: 20,
        };
        let b = PrefixedInterval {
            prefix: "P1",
            from: 1,
            to: 5,
        };
        assert_eq!(first_shared_number(&a, &b).as_deref(), Some("P11"));
        assert!(within_max_validity("2026-01-01", "2028-01-01"));
        assert!(!within_max_validity("2026-01-01", "2028-01-02"));
    }
}
