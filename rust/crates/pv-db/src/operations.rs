//! Operations center queries and alert lifecycle mutations:
//! - `operations.needsAttention` (reuses `companion::compute_needs_attention`)
//! - `operations.today`
//! - `operations.dayCurve`
//! - `operations.morningRecap`
//! - `operations.alertsOverview`
//! - `operations.acknowledgeAlert`
//! - `operations.retryAlertDelivery`
//!
//! Mirrors `packages/server/src/trpc/routers/operations.ts` and
//! `services/operations/{today,morning,alerts,backup-status}.ts`,
//! plus `services/customers/receivables-aging.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::{is_dian_flag_on, read_tenant_settings_json};
use crate::companion::{OperationsNeedsAttention, compute_needs_attention};
use crate::dashboard::resolve_utc_day_window;
use crate::locale::{BusinessClockError, add_calendar_days, resolve_tenant_business_clock};
use crate::money::round_money;
use crate::register_incidents::{RegisterIncidentRowDto, list_open_register_incidents};
use crate::reports::{DayCloseReportError, get_day_close_signoff};
use crate::{DbError, nanoid_21};

const CHECKOUT_APPROVAL_RESOURCE_TYPE: &str = "sale_checkout";
const RECEIVER_WINDOW_MS: i64 = 60 * 60_000;
const BALANCE_EPSILON: f64 = 0.005;
const BACKUP_STATUS_SETTING_KEY: &str = "backup_snapshot_status";
const DAILY_BACKUP_MS: i64 = 24 * 3_600_000;
const WEEKLY_BACKUP_MS: i64 = 7 * 24 * 3_600_000;

pub const OPERATIONAL_ALERT_ATTEMPT_RETENTION_DAYS: i64 = 90;
pub const OPERATIONAL_ALERT_HISTORY_RETENTION_DAYS: i64 = 365;

const OPERATIONAL_ALERT_EVENT_TYPES: &[&str] = &[
    "operational_alert.opened",
    "operational_alert.escalated",
    "operational_alert.acknowledged",
    "operational_alert.resolved",
];

const FISCAL_IN_PROGRESS_STATUSES: &[&str] = &[
    "pending",
    "sent",
    "contingency",
    "notified_correction",
    "partial_send",
];

#[derive(Debug)]
pub enum OperationsError {
    InvalidDate(String),
    InvalidTimezone,
    NotFound(&'static str),
    Conflict(&'static str),
    DayCloseIntegrity { signoff_id: String, date: String },
    Db(DbError),
}

impl From<DbError> for OperationsError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for OperationsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

impl From<BusinessClockError> for OperationsError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::InvalidTimezone => Self::InvalidTimezone,
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict("STALE_VERSION")
            }
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

// ============================================================================
// Shared hourly revenue curve
// ============================================================================

struct HourBucket {
    hour: i64,
    start_iso: String,
    end_exclusive_iso: String,
}

fn hour_windows(date: &str, tz: Tz) -> Result<(String, Vec<HourBucket>), OperationsError> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| OperationsError::InvalidDate(date.to_string()))?;
    let window = resolve_utc_day_window(day, tz)
        .ok_or_else(|| OperationsError::InvalidDate(date.to_string()))?;
    let start_ms = DateTime::parse_from_rfc3339(&window.start_iso)
        .map_err(|_| OperationsError::InvalidDate(date.to_string()))?
        .timestamp_millis();
    let end_ms = DateTime::parse_from_rfc3339(&window.end_exclusive_iso)
        .map_err(|_| OperationsError::InvalidDate(date.to_string()))?
        .timestamp_millis();
    let hours = ((end_ms - start_ms) as f64 / 3_600_000.0).round().max(0.0) as i64;
    let mut out = Vec::with_capacity(hours as usize);
    for h in 0..hours {
        let s = start_ms + h * 3_600_000;
        let e = (start_ms + (h + 1) * 3_600_000).min(end_ms);
        let s_iso = DateTime::from_timestamp_millis(s)
            .unwrap_or_else(Utc::now)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let e_iso = DateTime::from_timestamp_millis(e)
            .unwrap_or_else(Utc::now)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        out.push(HourBucket {
            hour: h,
            start_iso: s_iso,
            end_exclusive_iso: e_iso,
        });
    }
    Ok((window.start_iso, out))
}

type HourlyRevenueResult = (String, Vec<HourBucket>, HashMap<i64, (f64, i64)>);

fn revenue_by_hour(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
    tz: Tz,
    site_id: Option<&str>,
) -> Result<HourlyRevenueResult, OperationsError> {
    let (day_start_iso, buckets) = hour_windows(date, tz)?;
    if buckets.is_empty() {
        return Ok((day_start_iso, buckets, HashMap::new()));
    }
    let first_start = buckets.first().unwrap().start_iso.clone();
    let last_end = buckets.last().unwrap().end_exclusive_iso.clone();

    let mut params_vec: Vec<SqlValue> = Vec::new();
    let mut case_sql = String::from("CASE");
    for b in &buckets {
        params_vec.push(SqlValue::Text(b.start_iso.clone()));
        let s_idx = params_vec.len();
        params_vec.push(SqlValue::Text(b.end_exclusive_iso.clone()));
        let e_idx = params_vec.len();
        params_vec.push(SqlValue::Integer(b.hour));
        let h_idx = params_vec.len();
        case_sql.push_str(&format!(
            " WHEN e.event_at >= ?{s_idx} AND e.event_at < ?{e_idx} THEN ?{h_idx}"
        ));
    }
    case_sql.push_str(" END");

    params_vec.push(SqlValue::Text(tenant_id.to_string()));
    let tid_idx = params_vec.len();
    params_vec.push(SqlValue::Text(first_start));
    let fs_idx = params_vec.len();
    params_vec.push(SqlValue::Text(last_end));
    let le_idx = params_vec.len();

    let (site_filter_s, site_filter_s2) = if let Some(sid) = site_id {
        params_vec.push(SqlValue::Text(sid.to_string()));
        let sid_idx = params_vec.len();
        (
            format!(
                " AND s.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{tid_idx} AND cs.site_id = ?{sid_idx})"
            ),
            format!(
                " AND s2.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{tid_idx} AND cs.site_id = ?{sid_idx})"
            ),
        )
    } else {
        (String::new(), String::new())
    };

    let sql = format!(
        "SELECT
            {case_sql} AS hour_bucket,
            ROUND(COALESCE(SUM(e.amount), 0), 2) AS revenue,
            COALESCE(SUM(e.orders), 0) AS orders
         FROM (
            SELECT
                COALESCE(s.checkout_completed_at, s.created_at) AS event_at,
                s.total AS amount,
                CASE WHEN s.return_state IS NULL OR s.return_state != 'refunded' THEN 1 ELSE 0 END AS orders
            FROM sales s
            WHERE s.tenant_id = ?{tid_idx}
              AND s.status = 'completed'
              AND COALESCE(s.checkout_completed_at, s.created_at) >= ?{fs_idx}
              AND COALESCE(s.checkout_completed_at, s.created_at) < ?{le_idx}
              {site_filter_s}
            UNION ALL
            SELECT
                sr.created_at AS event_at,
                -sr.refund_amount AS amount,
                0 AS orders
            FROM sale_returns sr
            INNER JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
            WHERE sr.tenant_id = ?{tid_idx}
              AND s2.status = 'completed'
              AND sr.created_at >= ?{fs_idx}
              AND sr.created_at < ?{le_idx}
              {site_filter_s2}
         ) e
         GROUP BY hour_bucket
         ORDER BY hour_bucket ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut map = HashMap::new();
    let rows = stmt.query_map(params_from_iter(params_vec.iter()), |r| {
        Ok((
            r.get::<_, Option<i64>>(0)?,
            r.get::<_, f64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        let (bucket_opt, rev, ord) = row?;
        if let Some(h) = bucket_opt {
            map.insert(h, (rev, ord));
        }
    }
    Ok((day_start_iso, buckets, map))
}

fn day_revenue_total(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
    tz: Tz,
) -> Result<f64, OperationsError> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| OperationsError::InvalidDate(date.to_string()))?;
    let window = resolve_utc_day_window(day, tz)
        .ok_or_else(|| OperationsError::InvalidDate(date.to_string()))?;
    let rev: f64 = conn.query_row(
        "SELECT ROUND(COALESCE(SUM(e.amount), 0), 2)
         FROM (
            SELECT s.total AS amount
            FROM sales s
            WHERE s.tenant_id = ?1
              AND s.status = 'completed'
              AND COALESCE(s.checkout_completed_at, s.created_at) >= ?2
              AND COALESCE(s.checkout_completed_at, s.created_at) < ?3
            UNION ALL
            SELECT -sr.refund_amount AS amount
            FROM sale_returns sr
            INNER JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
            WHERE sr.tenant_id = ?1
              AND s2.status = 'completed'
              AND sr.created_at >= ?2
              AND sr.created_at < ?3
         ) e",
        params![tenant_id, window.start_iso, window.end_exclusive_iso],
        |r| r.get(0),
    )?;
    Ok(round_money(rev))
}

// ============================================================================
// 1. operations.needsAttention
// ============================================================================

pub fn get_needs_attention(
    conn: &Connection,
    tenant_id: &str,
) -> Result<OperationsNeedsAttention, DbError> {
    compute_needs_attention(conn, tenant_id)
}

// ============================================================================
// 2. operations.dayCurve
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCurvePoint {
    pub hour: i64,
    pub revenue: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCurve {
    pub date: String,
    pub day_start_iso: String,
    pub hourly: Vec<DayCurvePoint>,
}

pub fn compute_day_curve(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
    site_id: Option<&str>,
) -> Result<DayCurve, OperationsError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tz: Tz = crate::dashboard::parse_supported_timezone(&clock.timezone)
        .ok_or(OperationsError::InvalidTimezone)?;
    compute_day_curve_in(conn, tenant_id, date, tz, site_id)
}

fn compute_day_curve_in(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
    tz: Tz,
    site_id: Option<&str>,
) -> Result<DayCurve, OperationsError> {
    let (day_start_iso, buckets, by_hour) = revenue_by_hour(conn, tenant_id, date, tz, site_id)?;
    let hourly = buckets
        .iter()
        .map(|b| DayCurvePoint {
            hour: b.hour,
            revenue: by_hour.get(&b.hour).map_or(0.0, |v| v.0),
        })
        .collect();
    Ok(DayCurve {
        date: date.to_string(),
        day_start_iso,
        hourly,
    })
}

// ============================================================================
// 3. operations.today (+ deterministic FIFO receivables summary)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodaySalesSummary {
    pub total: f64,
    pub orders: i64,
    pub average_ticket: f64,
    pub comparison_date: String,
    pub comparison_total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayHourlyPoint {
    pub hour: i64,
    pub today: f64,
    pub comparison: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayLastHandoff {
    pub received_at: String,
    pub from_user_name: String,
    pub count_difference: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayRegister {
    pub session_id: String,
    pub register_name: String,
    pub cashier_id: String,
    pub cashier_name: String,
    pub site_id: String,
    pub site_name: String,
    pub opened_at: String,
    pub opened_before_today: bool,
    pub sales_total: f64,
    pub sales_count: i64,
    pub scheduled_end_at: Option<String>,
    pub last_handoff: Option<TodayLastHandoff>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayAwaitingHandoff {
    pub id: String,
    pub site_id: String,
    pub register_name: String,
    pub from_user_name: String,
    pub to_user_name: Option<String>,
    pub handed_over_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayShift {
    pub user_id: String,
    pub user_name: String,
    pub site_id: String,
    pub starts_at: String,
    pub ends_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayNextHandoff {
    pub at: String,
    pub register_name: Option<String>,
    pub from_user_name: String,
    pub to_user_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverdueCustomerSummary {
    pub customer_id: String,
    pub customer_name: String,
    pub total_balance: f64,
    pub overdue_amount: f64,
    pub oldest_overdue_days: i64,
    pub phone: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivablesSummary {
    pub total_receivable: f64,
    pub active_customer_count: i64,
    pub overdue_amount: f64,
    pub overdue_customer_count: i64,
    pub top_overdue_customers: Vec<OverdueCustomerSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsToday {
    pub business_date: String,
    pub timezone: String,
    pub day_start_iso: String,
    pub generated_at: String,
    pub sales: TodaySalesSummary,
    pub hourly: Vec<TodayHourlyPoint>,
    pub registers: Vec<TodayRegister>,
    pub shifts: Vec<TodayShift>,
    pub next_handoff: Option<TodayNextHandoff>,
    pub awaiting_handoffs: Vec<TodayAwaitingHandoff>,
    pub pending: Vec<Value>,
    pub fiscal_enabled: bool,
    pub receivables_summary: ReceivablesSummary,
}

fn is_valid_iso_day(s: &str) -> bool {
    s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

fn calendar_days_between(from_day: &str, to_day: &str) -> i64 {
    let (Ok(f), Ok(t)) = (
        NaiveDate::parse_from_str(from_day, "%Y-%m-%d"),
        NaiveDate::parse_from_str(to_day, "%Y-%m-%d"),
    ) else {
        return 0;
    };
    (t - f).num_days()
}

struct LedgerAgingEntry {
    amount: f64,
    due_date: Option<String>,
    reference_sale_id: Option<String>,
}

fn compute_customer_fifo_aging(
    entries: &[LedgerAgingEntry],
    business_date: &str,
) -> (f64, f64, i64) {
    struct Charge {
        remaining: f64,
        due_date: Option<String>,
        reference_sale_id: Option<String>,
    }
    struct Credit {
        amount: f64,
        reference_sale_id: Option<String>,
    }
    let mut charges: Vec<Charge> = Vec::new();
    let mut credits: Vec<Credit> = Vec::new();
    let mut credits_pool = 0.0_f64;

    for e in entries {
        if !e.amount.is_finite() || e.amount == 0.0 {
            continue;
        }
        if e.amount > 0.0 {
            let valid_due = e
                .due_date
                .as_deref()
                .filter(|d| is_valid_iso_day(d))
                .map(ToString::to_string);
            charges.push(Charge {
                remaining: round_money(e.amount),
                due_date: valid_due,
                reference_sale_id: e.reference_sale_id.clone(),
            });
        } else {
            credits.push(Credit {
                amount: round_money(e.amount.abs()),
                reference_sale_id: e.reference_sale_id.clone(),
            });
        }
    }

    for credit in &credits {
        let mut unapplied = credit.amount;
        if let Some(ref sid) = credit.reference_sale_id
            && let Some(own) = charges
                .iter_mut()
                .find(|c| c.reference_sale_id.as_deref() == Some(sid.as_str()))
        {
            let applied = own.remaining.min(unapplied);
            own.remaining = round_money(own.remaining - applied);
            unapplied = round_money(unapplied - applied);
        }
        credits_pool = round_money(credits_pool + unapplied);
    }

    for charge in &mut charges {
        if credits_pool <= BALANCE_EPSILON {
            break;
        }
        let applied = charge.remaining.min(credits_pool);
        charge.remaining = round_money(charge.remaining - applied);
        credits_pool = round_money(credits_pool - applied);
    }

    let mut total_balance = 0.0_f64;
    let mut overdue_amount = 0.0_f64;
    let mut oldest_overdue_days = 0_i64;
    for charge in &charges {
        if charge.remaining <= BALANCE_EPSILON {
            continue;
        }
        total_balance = round_money(total_balance + charge.remaining);
        if let Some(ref due) = charge.due_date
            && due.as_str() < business_date
        {
            overdue_amount = round_money(overdue_amount + charge.remaining);
            let days = calendar_days_between(due, business_date);
            if days > oldest_overdue_days {
                oldest_overdue_days = days;
            }
        }
    }

    (
        if total_balance > BALANCE_EPSILON {
            total_balance
        } else {
            0.0
        },
        if overdue_amount > BALANCE_EPSILON {
            overdue_amount
        } else {
            0.0
        },
        oldest_overdue_days,
    )
}

pub fn summarize_overdue_receivables(
    conn: &Connection,
    tenant_id: &str,
    business_date: &str,
    top_limit: usize,
) -> Result<ReceivablesSummary, DbError> {
    struct Row {
        customer_id: String,
        amount: f64,
        due_date: Option<String>,
        reference_sale_id: Option<String>,
        customer_name: String,
        phone: Option<String>,
        privacy_status: String,
    }
    let mut stmt = conn.prepare(
        "SELECT cle.customer_id, cle.amount, cle.due_date, cle.reference_sale_id,
                c.name, c.phone, c.privacy_status
         FROM customer_ledger_entries cle
         INNER JOIN customers c ON c.id = cle.customer_id AND c.tenant_id = ?1
         WHERE cle.tenant_id = ?1
           AND cle.customer_id IN (
               SELECT cle2.customer_id FROM customer_ledger_entries cle2
               WHERE cle2.tenant_id = ?1
               GROUP BY cle2.customer_id
               HAVING SUM(cle2.amount) > ?2
           )
         ORDER BY cle.customer_id ASC, cle.occurred_at ASC, cle.id ASC",
    )?;
    let rows: Vec<Row> = stmt
        .query_map(params![tenant_id, BALANCE_EPSILON], |r| {
            Ok(Row {
                customer_id: r.get(0)?,
                amount: r.get(1)?,
                due_date: r.get(2)?,
                reference_sale_id: r.get(3)?,
                customer_name: r.get(4)?,
                phone: r.get(5)?,
                privacy_status: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut total_receivable = 0.0_f64;
    let mut active_customer_count = 0_i64;
    let mut overdue_amount = 0.0_f64;
    let mut overdue_customer_count = 0_i64;
    let mut overdue_candidates: Vec<OverdueCustomerSummary> = Vec::new();

    let mut cur_id: Option<String> = None;
    let mut cur_meta: Option<(String, Option<String>, String)> = None;
    let mut cur_entries: Vec<LedgerAgingEntry> = Vec::new();

    let flush = |cid: &Option<String>,
                 meta: &Option<(String, Option<String>, String)>,
                 entries: &[LedgerAgingEntry],
                 total_rec: &mut f64,
                 active_cnt: &mut i64,
                 overdue_amt: &mut f64,
                 overdue_cnt: &mut i64,
                 cands: &mut Vec<OverdueCustomerSummary>| {
        let (Some(id), Some((name, phone, privacy))) = (cid, meta) else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let (tot, over, oldest) = compute_customer_fifo_aging(entries, business_date);
        if tot > BALANCE_EPSILON {
            *total_rec = round_money(*total_rec + tot);
            *active_cnt += 1;
        }
        if over > BALANCE_EPSILON {
            *overdue_amt = round_money(*overdue_amt + over);
            *overdue_cnt += 1;
            if privacy != "anonymized" {
                let clean_phone = phone
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                cands.push(OverdueCustomerSummary {
                    customer_id: id.clone(),
                    customer_name: name.clone(),
                    total_balance: tot,
                    overdue_amount: over,
                    oldest_overdue_days: oldest,
                    phone: clean_phone,
                });
            }
        }
    };

    for row in rows {
        if cur_id.as_deref() != Some(row.customer_id.as_str()) {
            flush(
                &cur_id,
                &cur_meta,
                &cur_entries,
                &mut total_receivable,
                &mut active_customer_count,
                &mut overdue_amount,
                &mut overdue_customer_count,
                &mut overdue_candidates,
            );
            cur_id = Some(row.customer_id);
            cur_meta = Some((row.customer_name, row.phone, row.privacy_status));
            cur_entries.clear();
        }
        cur_entries.push(LedgerAgingEntry {
            amount: row.amount,
            due_date: row.due_date,
            reference_sale_id: row.reference_sale_id,
        });
    }
    flush(
        &cur_id,
        &cur_meta,
        &cur_entries,
        &mut total_receivable,
        &mut active_customer_count,
        &mut overdue_amount,
        &mut overdue_customer_count,
        &mut overdue_candidates,
    );

    overdue_candidates.sort_by(|a, b| {
        b.overdue_amount
            .total_cmp(&a.overdue_amount)
            .then_with(|| b.oldest_overdue_days.cmp(&a.oldest_overdue_days))
            .then_with(|| a.customer_name.cmp(&b.customer_name))
    });
    overdue_candidates.truncate(top_limit);

    Ok(ReceivablesSummary {
        total_receivable,
        active_customer_count,
        overdue_amount,
        overdue_customer_count,
        top_overdue_customers: overdue_candidates,
    })
}

pub fn compute_operations_today(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<OperationsToday, OperationsError> {
    let now = Utc::now();
    let clock = resolve_tenant_business_clock(conn, tenant_id, now)?;
    let tz: Tz = crate::dashboard::parse_supported_timezone(&clock.timezone)
        .ok_or(OperationsError::InvalidTimezone)?;
    let comparison_date = add_calendar_days(&clock.business_date, -7)
        .ok_or_else(|| OperationsError::InvalidDate(clock.business_date.clone()))?;
    let today_day = NaiveDate::parse_from_str(&clock.business_date, "%Y-%m-%d")
        .map_err(|_| OperationsError::InvalidDate(clock.business_date.clone()))?;
    let today_win = resolve_utc_day_window(today_day, tz)
        .ok_or_else(|| OperationsError::InvalidDate(clock.business_date.clone()))?;

    let (_, today_hours, today_by_hour) =
        revenue_by_hour(conn, tenant_id, &clock.business_date, tz, site_id)?;
    let (_, _, cmp_by_hour) = revenue_by_hour(conn, tenant_id, &comparison_date, tz, site_id)?;

    let hourly: Vec<TodayHourlyPoint> = today_hours
        .iter()
        .map(|b| TodayHourlyPoint {
            hour: b.hour,
            today: today_by_hour.get(&b.hour).map_or(0.0, |v| v.0),
            comparison: cmp_by_hour.get(&b.hour).map_or(0.0, |v| v.0),
        })
        .collect();
    let total = round_money(hourly.iter().map(|h| h.today).sum());
    let orders: i64 = today_by_hour.values().map(|v| v.1).sum();
    let comparison_total = round_money(hourly.iter().map(|h| h.comparison).sum());

    // Open registers
    struct OpenSessRow {
        session_id: String,
        register_name: String,
        cashier_id: String,
        cashier_name: String,
        site_id: String,
        site_name: String,
        opened_at: String,
        handoff_received_at: Option<String>,
        handoff_from_name: Option<String>,
        handoff_outgoing_count: Option<f64>,
        handoff_received_count: Option<f64>,
    }
    let mut sess_sql = String::from(
        "SELECT cs.id, cs.register_name, cs.cashier_id, u.name, cs.site_id, s.name, cs.opened_at,
                h.received_at, fu.name, h.outgoing_count, h.received_count
         FROM cash_sessions cs
         INNER JOIN users u ON u.id = cs.cashier_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = cs.site_id AND s.tenant_id = ?1
         LEFT JOIN cash_session_handoffs h
           ON h.tenant_id = ?1 AND h.to_session_id = cs.id
         LEFT JOIN users fu ON fu.id = h.from_cashier_id AND fu.tenant_id = ?1
         WHERE cs.tenant_id = ?1 AND cs.status = 'open'",
    );
    let mut sess_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(sid) = site_id {
        sess_params.push(SqlValue::Text(sid.to_string()));
        sess_sql.push_str(&format!(" AND cs.site_id = ?{}", sess_params.len()));
    }
    sess_sql.push_str(" ORDER BY cs.register_name ASC");
    let mut sess_stmt = conn.prepare(&sess_sql)?;
    let session_rows: Vec<OpenSessRow> = sess_stmt
        .query_map(params_from_iter(sess_params.iter()), |r| {
            Ok(OpenSessRow {
                session_id: r.get(0)?,
                register_name: r.get(1)?,
                cashier_id: r.get(2)?,
                cashier_name: r.get(3)?,
                site_id: r.get(4)?,
                site_name: r.get(5)?,
                opened_at: r.get(6)?,
                handoff_received_at: r.get(7)?,
                handoff_from_name: r.get(8)?,
                handoff_outgoing_count: r.get(9)?,
                handoff_received_count: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut sales_by_session: HashMap<String, (f64, i64)> = HashMap::new();
    for srow in &session_rows {
        let (st, sc): (f64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(total), 0), COUNT(*)
             FROM sales
             WHERE tenant_id = ?1 AND status = 'completed' AND cash_session_id = ?2",
            params![tenant_id, srow.session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        sales_by_session.insert(srow.session_id.clone(), (st, sc));
    }

    // Scheduled shifts overlapping today
    let mut shift_sql = String::from(
        "SELECT ss.user_id, u.name, ss.site_id, ss.starts_at, ss.ends_at
         FROM scheduled_shifts ss
         INNER JOIN users u ON u.id = ss.user_id AND u.tenant_id = ?1
         WHERE ss.tenant_id = ?1
           AND ss.status != 'cancelled'
           AND ss.starts_at < ?2
           AND ss.ends_at >= ?3",
    );
    let mut shift_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(today_win.end_exclusive_iso.clone()),
        SqlValue::Text(today_win.start_iso.clone()),
    ];
    if let Some(sid) = site_id {
        shift_params.push(SqlValue::Text(sid.to_string()));
        shift_sql.push_str(&format!(" AND ss.site_id = ?{}", shift_params.len()));
    }
    shift_sql.push_str(" ORDER BY ss.starts_at ASC");
    let mut shift_stmt = conn.prepare(&shift_sql)?;
    let shifts: Vec<TodayShift> = shift_stmt
        .query_map(params_from_iter(shift_params.iter()), |r| {
            Ok(TodayShift {
                user_id: r.get(0)?,
                user_name: r.get(1)?,
                site_id: r.get(2)?,
                starts_at: r.get(3)?,
                ends_at: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Awaiting handoffs
    let mut aw_sql = String::from(
        "SELECT h.id, h.site_id, h.register_name, fu.name, tu.name, h.handed_over_at
         FROM cash_session_handoffs h
         INNER JOIN sites s ON s.id = h.site_id AND s.tenant_id = ?1
         INNER JOIN users fu ON fu.id = h.from_cashier_id AND fu.tenant_id = ?1
         LEFT JOIN users tu ON tu.id = h.to_cashier_id AND tu.tenant_id = ?1
         WHERE h.tenant_id = ?1 AND h.status = 'pending' AND s.is_active = 1",
    );
    let mut aw_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(sid) = site_id {
        aw_params.push(SqlValue::Text(sid.to_string()));
        aw_sql.push_str(&format!(" AND h.site_id = ?{}", aw_params.len()));
    }
    aw_sql.push_str(" ORDER BY h.handed_over_at DESC");
    let mut aw_stmt = conn.prepare(&aw_sql)?;
    let awaiting_handoffs: Vec<TodayAwaitingHandoff> = aw_stmt
        .query_map(params_from_iter(aw_params.iter()), |r| {
            Ok(TodayAwaitingHandoff {
                id: r.get(0)?,
                site_id: r.get(1)?,
                register_name: r.get(2)?,
                from_user_name: r.get(3)?,
                to_user_name: r.get(4)?,
                handed_over_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let now_iso = clock.now_iso.clone();
    let registers: Vec<TodayRegister> = session_rows
        .into_iter()
        .map(|row| {
            let (st, sc) = sales_by_session
                .get(&row.session_id)
                .copied()
                .unwrap_or((0.0, 0));
            let shift_end = shifts
                .iter()
                .find(|sh| sh.user_id == row.cashier_id && sh.ends_at > now_iso)
                .map(|sh| sh.ends_at.clone());
            let last_handoff = match (
                row.handoff_received_at,
                row.handoff_from_name,
                row.handoff_outgoing_count,
            ) {
                (Some(rec_at), Some(from_name), Some(out_cnt)) => Some(TodayLastHandoff {
                    received_at: rec_at,
                    from_user_name: from_name,
                    count_difference: row
                        .handoff_received_count
                        .map(|rc| round_money(rc - out_cnt)),
                }),
                _ => None,
            };
            TodayRegister {
                opened_before_today: row.opened_at < today_win.start_iso,
                session_id: row.session_id,
                register_name: row.register_name,
                cashier_id: row.cashier_id,
                cashier_name: row.cashier_name,
                site_id: row.site_id,
                site_name: row.site_name,
                opened_at: row.opened_at,
                sales_total: round_money(st),
                sales_count: sc,
                scheduled_end_at: shift_end,
                last_handoff,
            }
        })
        .collect();

    let next_handoff = registers
        .iter()
        .filter(|r| r.scheduled_end_at.is_some())
        .min_by(|a, b| a.scheduled_end_at.cmp(&b.scheduled_end_at))
        .map(|reg| {
            let at = reg.scheduled_end_at.clone().unwrap();
            let to_user = find_handoff_receiver(&shifts, reg, &registers);
            TodayNextHandoff {
                at,
                register_name: Some(reg.register_name.clone()),
                from_user_name: reg.cashier_name.clone(),
                to_user_name: to_user,
            }
        });

    let pending = collect_pending(conn, tenant_id, &now_iso, &registers, site_id)?;
    let tenant_settings = read_tenant_settings_json(conn, tenant_id)?;
    let fiscal_enabled = tenant_settings.as_object().is_some_and(is_dian_flag_on);
    let receivables_summary =
        summarize_overdue_receivables(conn, tenant_id, &clock.business_date, 5)?;

    Ok(OperationsToday {
        business_date: clock.business_date,
        timezone: clock.timezone,
        day_start_iso: today_win.start_iso,
        generated_at: now_iso,
        sales: TodaySalesSummary {
            total,
            orders,
            average_ticket: if orders > 0 {
                round_money(total / orders as f64)
            } else {
                0.0
            },
            comparison_date,
            comparison_total,
        },
        hourly,
        registers,
        shifts,
        next_handoff,
        awaiting_handoffs,
        pending,
        fiscal_enabled,
        receivables_summary,
    })
}

fn find_handoff_receiver(
    shifts: &[TodayShift],
    register: &TodayRegister,
    registers: &[TodayRegister],
) -> Option<String> {
    let at_ms = DateTime::parse_from_rfc3339(register.scheduled_end_at.as_deref()?)
        .ok()?
        .timestamp_millis();
    let busy: HashSet<&str> = registers.iter().map(|r| r.cashier_id.as_str()).collect();
    let mut best: Option<(&str, i64)> = None;
    for sh in shifts {
        if sh.site_id != register.site_id || busy.contains(sh.user_id.as_str()) {
            continue;
        }
        let Ok(st_dt) = DateTime::parse_from_rfc3339(&sh.starts_at) else {
            continue;
        };
        let dist = (st_dt.timestamp_millis() - at_ms).abs();
        if dist <= RECEIVER_WINDOW_MS && best.is_none_or(|(_, bd)| dist < bd) {
            best = Some((sh.user_name.as_str(), dist));
        }
    }
    best.map(|(name, _)| name.to_string())
}

fn collect_pending(
    conn: &Connection,
    tenant_id: &str,
    now_iso: &str,
    registers: &[TodayRegister],
    site_id: Option<&str>,
) -> Result<Vec<Value>, DbError> {
    // Store sort keys alongside JSON payload: (severity_order, is_call_desc_key, at)
    let mut items: Vec<(u8, u8, String, Value)> = Vec::new();

    // 1. Pending manager approvals
    let mut app_sql = String::from(
        "SELECT mar.id, mar.action, mar.resource_type, mar.summary, mar.reason,
                mar.requested_at, mar.requester_id, u.name, s.name
         FROM manager_approval_requests mar
         INNER JOIN users u ON u.id = mar.requester_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = mar.site_id AND s.tenant_id = ?1
         WHERE mar.tenant_id = ?1
           AND mar.status = 'pending'
           AND mar.expires_at >= ?2",
    );
    let mut app_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(now_iso.to_string()),
    ];
    if let Some(sid) = site_id {
        app_params.push(SqlValue::Text(sid.to_string()));
        app_sql.push_str(&format!(" AND mar.site_id = ?{}", app_params.len()));
    }
    app_sql.push_str(" ORDER BY mar.requested_at ASC");
    let mut app_stmt = conn.prepare(&app_sql)?;
    let approvals = app_stmt.query_map(params_from_iter(app_params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;
    for row in approvals {
        let (id, action, res_type, sum_raw, reason, req_at, req_id, req_name, site_name) = row?;
        let summary_val: Value = sum_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let label = if res_type == CHECKOUT_APPROVAL_RESOURCE_TYPE {
            Value::Null
        } else {
            summary_val.get("label").cloned().unwrap_or(Value::Null)
        };
        let amount = summary_val.get("amount").cloned().unwrap_or(Value::Null);
        items.push((
            0,
            1,
            req_at.clone(),
            json!({
                "kind": "approval",
                "id": id,
                "severity": "blocks",
                "origin": "cashier",
                "at": req_at,
                "action": action,
                "label": label,
                "amount": amount,
                "reason": reason,
                "requesterId": req_id,
                "requesterName": req_name,
                "siteName": site_name,
            }),
        ));
    }

    // 2. Stale sessions (opened before today)
    for reg in registers.iter().filter(|r| r.opened_before_today) {
        items.push((
            0,
            1,
            reg.opened_at.clone(),
            json!({
                "kind": "staleSession",
                "id": reg.session_id,
                "severity": "blocks",
                "origin": "system",
                "at": reg.opened_at,
                "registerName": reg.register_name,
                "cashierName": reg.cashier_name,
            }),
        ));
    }

    // 3. Open register incidents
    let incidents: Vec<RegisterIncidentRowDto> =
        list_open_register_incidents(conn, tenant_id, site_id)?;
    for inc in incidents {
        let is_call = if inc.kind == "call_manager" { 0 } else { 1 };
        let at = inc.created_at.clone();
        let inc_id = inc.id.clone();
        items.push((
            1,
            is_call,
            at.clone(),
            json!({
                "kind": "incident",
                "id": inc_id,
                "severity": "beforeClose",
                "origin": "cashier",
                "at": at,
                "incident": inc,
            }),
        ));
    }

    // 4. Needs-attention areas
    let attention = compute_needs_attention(conn, tenant_id)?;
    for entry in attention.areas {
        let (sev_str, sev_ord) = if entry.area == "fiscal" {
            ("beforeClose", 1)
        } else {
            ("whenPossible", 2)
        };
        items.push((
            sev_ord,
            1,
            now_iso.to_string(),
            json!({
                "kind": "attention",
                "id": format!("attention:{}", entry.area),
                "severity": sev_str,
                "origin": "system",
                "at": now_iso,
                "area": entry.area,
                "count": entry.count,
            }),
        ));
    }

    items.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    Ok(items.into_iter().map(|(_, _, _, v)| v).collect())
}

// ============================================================================
// 4. operations.morningRecap
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningYesterday {
    pub date: String,
    pub day_start_iso: String,
    pub hourly: Vec<DayCurvePoint>,
    pub total: f64,
    pub comparison_total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningSeal {
    pub signed_at: String,
    pub net_revenue: f64,
    pub sales_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningFiscal {
    pub accepted: i64,
    pub rejected: i64,
    pub in_progress: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerBackupStatus {
    pub state: &'static str,
    pub at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningRegisterToOpen {
    pub site_id: String,
    pub site_name: String,
    pub register_name: String,
    pub opening_float: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningCarriedSale {
    pub id: String,
    pub sale_number: String,
    pub label: Option<String>,
    pub total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MorningRecap {
    pub date: String,
    pub yesterday: MorningYesterday,
    pub seal: Option<MorningSeal>,
    pub fiscal: Option<MorningFiscal>,
    pub backup: Option<OwnerBackupStatus>,
    pub registers_to_open: Vec<MorningRegisterToOpen>,
    pub carried_sales: Vec<MorningCarriedSale>,
}

fn read_backup_status(
    conn: &Connection,
    tenant_id: &str,
    now_ms: i64,
) -> Result<Option<OwnerBackupStatus>, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1 LIMIT 1",
            params![BACKUP_STATUS_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(Value::Object(rec)) = root.get(tenant_id) else {
        return Ok(None);
    };
    let interval_ms = match rec.get("frequency").and_then(Value::as_str) {
        Some("daily") => DAILY_BACKUP_MS,
        Some("weekly") => WEEKLY_BACKUP_MS,
        _ => return Ok(None),
    };
    let valid_iso = |key: &str| -> Option<(String, i64)> {
        let s = rec.get(key)?.as_str()?;
        let dt = DateTime::parse_from_rfc3339(s).ok()?;
        Some((s.to_string(), dt.timestamp_millis()))
    };
    if rec.get("lastError").and_then(Value::as_str) == Some("snapshot_failed")
        && let Some((attempt_iso, _)) = valid_iso("lastAttemptAt")
    {
        return Ok(Some(OwnerBackupStatus {
            state: "failed",
            at: attempt_iso,
        }));
    }
    let Some((success_iso, success_ms)) = valid_iso("lastSuccessAt") else {
        return Ok(None);
    };
    let late = now_ms - success_ms > 2 * interval_ms;
    Ok(Some(OwnerBackupStatus {
        state: if late { "late" } else { "ok" },
        at: success_iso,
    }))
}

pub fn compute_morning_recap(
    conn: &Connection,
    tenant_id: &str,
) -> Result<MorningRecap, OperationsError> {
    let now = Utc::now();
    let clock = resolve_tenant_business_clock(conn, tenant_id, now)?;
    let tz: Tz = crate::dashboard::parse_supported_timezone(&clock.timezone)
        .ok_or(OperationsError::InvalidTimezone)?;
    let date = add_calendar_days(&clock.business_date, -1)
        .ok_or_else(|| OperationsError::InvalidDate(clock.business_date.clone()))?;
    let yday = NaiveDate::parse_from_str(&date, "%Y-%m-%d")
        .map_err(|_| OperationsError::InvalidDate(date.clone()))?;
    let tday = NaiveDate::parse_from_str(&clock.business_date, "%Y-%m-%d")
        .map_err(|_| OperationsError::InvalidDate(clock.business_date.clone()))?;
    let y_win = resolve_utc_day_window(yday, tz)
        .ok_or_else(|| OperationsError::InvalidDate(date.clone()))?;
    let t_win = resolve_utc_day_window(tday, tz)
        .ok_or_else(|| OperationsError::InvalidDate(clock.business_date.clone()))?;

    let curve = compute_day_curve_in(conn, tenant_id, &date, tz, None)?;
    let cmp_date =
        add_calendar_days(&date, -7).ok_or_else(|| OperationsError::InvalidDate(date.clone()))?;
    let comparison_total = day_revenue_total(conn, tenant_id, &cmp_date, tz)?;

    let signoff = match get_day_close_signoff(conn, tenant_id, &date) {
        Ok(s) => s,
        Err(DayCloseReportError::IntegrityFailed { signoff_id, date }) => {
            return Err(OperationsError::DayCloseIntegrity { signoff_id, date });
        }
        Err(DayCloseReportError::InvalidCalendarDay) => {
            return Err(OperationsError::InvalidDate(date));
        }
        Err(DayCloseReportError::TenantTimezoneInvalid) => {
            return Err(OperationsError::InvalidTimezone);
        }
        Err(DayCloseReportError::Db(e)) => return Err(OperationsError::Db(e)),
    };

    let (seal, fiscal) = if let Some(s) = signoff {
        let mut cur_counts: HashMap<String, i64> = HashMap::new();
        let mut f_stmt = conn.prepare(
            "SELECT status, COUNT(*) FROM fiscal_documents
             WHERE tenant_id = ?1 AND emitted_at >= ?2 AND emitted_at < ?3
             GROUP BY status",
        )?;
        let f_rows = f_stmt.query_map(
            params![tenant_id, y_win.start_iso, y_win.end_exclusive_iso],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?;
        for row in f_rows {
            let (st, cnt) = row?;
            cur_counts.insert(st, cnt);
        }
        let at_seal_accepted = s.report["fiscal"]["byStatus"]["accepted"]
            .as_i64()
            .unwrap_or(0);
        let at_seal_rejected = s.report["fiscal"]["byStatus"]["rejected"]
            .as_i64()
            .unwrap_or(0);
        let cur_accepted = cur_counts.get("accepted").copied().unwrap_or(0);
        let cur_rejected = cur_counts.get("rejected").copied().unwrap_or(0);
        let in_progress: i64 = FISCAL_IN_PROGRESS_STATUSES
            .iter()
            .map(|k| cur_counts.get(*k).copied().unwrap_or(0))
            .sum();

        (
            Some(MorningSeal {
                signed_at: s.metadata.signed_at,
                net_revenue: s.report["sales"]["netRevenue"].as_f64().unwrap_or(0.0),
                sales_count: s.report["sales"]["count"].as_i64().unwrap_or(0),
            }),
            Some(MorningFiscal {
                accepted: (cur_accepted - at_seal_accepted).max(0),
                rejected: (cur_rejected - at_seal_rejected).max(0),
                in_progress,
            }),
        )
    } else {
        (None, None)
    };

    // Registers to open
    let mut worked_stmt = conn.prepare(
        "SELECT cs.site_id, s.name, cs.register_name, cs.opening_float, dt.opening_float
         FROM cash_sessions cs
         INNER JOIN sites s ON s.id = cs.site_id AND s.tenant_id = ?1 AND s.is_active = 1
         LEFT JOIN denomination_templates dt
           ON dt.tenant_id = ?1
          AND dt.site_id = cs.site_id
          AND dt.register_name = cs.register_name
          AND dt.is_active = 1
         WHERE cs.tenant_id = ?1
           AND cs.status = 'closed'
           AND cs.closed_at >= ?2
           AND cs.closed_at < ?3
         ORDER BY s.name ASC, cs.register_name ASC, cs.closed_at DESC",
    )?;
    let worked: Vec<(String, String, String, f64, Option<f64>)> = worked_stmt
        .query_map(
            params![tenant_id, y_win.start_iso, t_win.end_exclusive_iso],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut live_keys: HashSet<String> = HashSet::new();
    let mut open_stmt = conn.prepare(
        "SELECT site_id, register_name FROM cash_sessions WHERE tenant_id = ?1 AND status = 'open'",
    )?;
    for row in open_stmt.query_map(params![tenant_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (sid, reg) = row?;
        live_keys.insert(format!("{sid}\0{reg}"));
    }
    let mut ph_stmt = conn.prepare(
        "SELECT site_id, register_name FROM cash_session_handoffs WHERE tenant_id = ?1 AND status = 'pending'",
    )?;
    for row in ph_stmt.query_map(params![tenant_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (sid, reg) = row?;
        live_keys.insert(format!("{sid}\0{reg}"));
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut registers_to_open = Vec::new();
    for (sid, sname, rname, last_float, std_float) in worked {
        let key = format!("{sid}\0{rname}");
        if seen_keys.contains(&key) || live_keys.contains(&key) {
            continue;
        }
        seen_keys.insert(key);
        let opening_float = match std_float {
            Some(sf) if sf != 0.0 => sf,
            _ => last_float,
        };
        registers_to_open.push(MorningRegisterToOpen {
            site_id: sid,
            site_name: sname,
            register_name: rname,
            opening_float,
        });
    }

    // Carried sales
    let mut carried_stmt = conn.prepare(
        "SELECT id, sale_number, suspended_label, total
         FROM sales
         WHERE tenant_id = ?1
           AND status = 'draft'
           AND suspended_at IS NOT NULL
           AND table_id IS NULL
           AND suspended_at < ?2
           AND carried_over_at IS NOT NULL
           AND carried_over_at >= suspended_at
           AND carried_over_at >= ?3
         ORDER BY suspended_at ASC",
    )?;
    let carried_sales: Vec<MorningCarriedSale> = carried_stmt
        .query_map(
            params![tenant_id, t_win.end_exclusive_iso, y_win.start_iso],
            |r| {
                Ok(MorningCarriedSale {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    label: r.get(2)?,
                    total: r.get(3)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let total = round_money(curve.hourly.iter().map(|h| h.revenue).sum());
    let backup = read_backup_status(conn, tenant_id, now.timestamp_millis())?;

    Ok(MorningRecap {
        date,
        yesterday: MorningYesterday {
            date: curve.date,
            day_start_iso: curve.day_start_iso,
            hourly: curve.hourly,
            total,
            comparison_total,
        },
        seal,
        fiscal,
        backup,
        registers_to_open,
        carried_sales,
    })
}

// ============================================================================
// 5-7. alertsOverview, acknowledgeAlert, retryAlertDelivery
// ============================================================================

fn is_operational_alert_event_type(s: &str) -> bool {
    OPERATIONAL_ALERT_EVENT_TYPES.contains(&s)
}

fn recovery_path_for_area(area: &str) -> &'static str {
    match area {
        "sync" => "/company?tab=data",
        "fiscal" => "/operations?tab=fiscal",
        "device" => "/operations?tab=device",
        "payments" => "/operations?tab=payments",
        _ => "/operations",
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertRetentionDto {
    pub attempt_days: i64,
    pub history_days: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertSubscriptionDto {
    pub id: String,
    pub name: String,
    pub event_types: Vec<String>,
    pub enabled: bool,
    pub revoked_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalAlertDto {
    pub id: String,
    pub area: String,
    pub severity: String,
    pub status: String,
    pub count: i64,
    pub first_observed_at: String,
    pub last_observed_at: String,
    pub acknowledged_at: Option<String>,
    pub resolved_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalAlertDeliveryDto {
    pub id: String,
    pub alert_id: String,
    pub subscription_id: String,
    pub subscription_name: String,
    pub transition: String,
    pub status: String,
    pub attempts: i64,
    pub response_status: Option<i64>,
    pub last_error_code: Option<String>,
    pub delivered_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalAlertAttemptDto {
    pub id: String,
    pub delivery_id: String,
    pub attempt_number: i64,
    pub outcome: String,
    pub response_status: Option<i64>,
    pub error_code: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationalAlertsOverview {
    pub provisioned: bool,
    pub retention: AlertRetentionDto,
    pub subscriptions: Vec<AlertSubscriptionDto>,
    pub alerts: Vec<OperationalAlertDto>,
    pub deliveries: Vec<OperationalAlertDeliveryDto>,
    pub attempts: Vec<OperationalAlertAttemptDto>,
}

pub fn list_operational_alerts_overview(
    conn: &Connection,
    tenant_id: &str,
) -> Result<OperationalAlertsOverview, DbError> {
    let mut sub_stmt = conn.prepare(
        "SELECT id, name, event_types, enabled, revoked_at, created_at, updated_at
         FROM webhook_subscriptions
         WHERE tenant_id = ?1
         ORDER BY updated_at DESC",
    )?;
    let subscriptions: Vec<AlertSubscriptionDto> = sub_stmt
        .query_map(params![tenant_id], |r| {
            let raw_et: String = r.get(2)?;
            let event_types: Vec<String> = serde_json::from_str(&raw_et).unwrap_or_default();
            Ok(AlertSubscriptionDto {
                id: r.get(0)?,
                name: r.get(1)?,
                event_types,
                enabled: r.get::<_, i64>(3)? != 0,
                revoked_at: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|sub| {
            sub.event_types
                .iter()
                .any(|et| is_operational_alert_event_type(et))
        })
        .collect();

    let mut alert_stmt = conn.prepare(
        "SELECT id, area, severity, status, count, first_observed_at, last_observed_at,
                acknowledged_at, resolved_at, updated_at
         FROM operational_alerts
         WHERE tenant_id = ?1
         ORDER BY updated_at DESC
         LIMIT 50",
    )?;
    let alerts: Vec<OperationalAlertDto> = alert_stmt
        .query_map(params![tenant_id], |r| {
            Ok(OperationalAlertDto {
                id: r.get(0)?,
                area: r.get(1)?,
                severity: r.get(2)?,
                status: r.get(3)?,
                count: r.get(4)?,
                first_observed_at: r.get(5)?,
                last_observed_at: r.get(6)?,
                acknowledged_at: r.get(7)?,
                resolved_at: r.get(8)?,
                updated_at: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut del_stmt = conn.prepare(
        "SELECT d.id, d.alert_id, d.subscription_id, ws.name, d.transition, d.status,
                d.attempts, d.response_status, d.last_error, d.delivered_at, d.updated_at
         FROM operational_alert_deliveries d
         INNER JOIN webhook_subscriptions ws
           ON ws.id = d.subscription_id AND ws.tenant_id = d.tenant_id
         WHERE d.tenant_id = ?1
         ORDER BY d.updated_at DESC
         LIMIT 100",
    )?;
    let deliveries: Vec<OperationalAlertDeliveryDto> = del_stmt
        .query_map(params![tenant_id], |r| {
            let last_err_raw: Option<String> = r.get(8)?;
            let last_error_code = last_err_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| {
                    v.get("errorCode")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                });
            Ok(OperationalAlertDeliveryDto {
                id: r.get(0)?,
                alert_id: r.get(1)?,
                subscription_id: r.get(2)?,
                subscription_name: r.get(3)?,
                transition: r.get(4)?,
                status: r.get(5)?,
                attempts: r.get(6)?,
                response_status: r.get(7)?,
                last_error_code,
                delivered_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let attempts = if deliveries.is_empty() {
        Vec::new()
    } else {
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        let placeholders: Vec<String> = deliveries
            .iter()
            .map(|d| {
                p.push(SqlValue::Text(d.id.clone()));
                format!("?{}", p.len())
            })
            .collect();
        let sql = format!(
            "SELECT id, delivery_id, attempt_number, outcome, response_status, error_code,
                    started_at, completed_at
             FROM operational_alert_delivery_attempts
             WHERE tenant_id = ?1 AND delivery_id IN ({})
             ORDER BY started_at DESC
             LIMIT 200",
            placeholders.join(", ")
        );
        let mut att_stmt = conn.prepare(&sql)?;
        att_stmt
            .query_map(params_from_iter(p.iter()), |r| {
                Ok(OperationalAlertAttemptDto {
                    id: r.get(0)?,
                    delivery_id: r.get(1)?,
                    attempt_number: r.get(2)?,
                    outcome: r.get(3)?,
                    response_status: r.get(4)?,
                    error_code: r.get(5)?,
                    started_at: r.get(6)?,
                    completed_at: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    let provisioned = subscriptions
        .iter()
        .any(|s| s.enabled && s.revoked_at.is_none());

    Ok(OperationalAlertsOverview {
        provisioned,
        retention: AlertRetentionDto {
            attempt_days: OPERATIONAL_ALERT_ATTEMPT_RETENTION_DAYS,
            history_days: OPERATIONAL_ALERT_HISTORY_RETENTION_DAYS,
        },
        subscriptions,
        alerts,
        deliveries,
        attempts,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcknowledgeOperationalAlertOutput {
    pub id: String,
    pub status: &'static str,
    pub acknowledged_at: String,
    pub deduped: bool,
}

pub fn acknowledge_operational_alert(
    conn: &mut Connection,
    tenant_id: &str,
    user_id: &str,
    alert_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<AcknowledgeOperationalAlertOutput, OperationsError> {
    let now_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct AlertRow {
        id: String,
        area: String,
        severity: String,
        status: String,
        sequence: i64,
        count: i64,
        acknowledged_at: Option<String>,
        resolved_at: Option<String>,
    }
    let alert = tx
        .query_row(
            "SELECT id, area, severity, status, sequence, count, acknowledged_at, resolved_at
             FROM operational_alerts
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![alert_id, tenant_id],
            |r| {
                Ok(AlertRow {
                    id: r.get(0)?,
                    area: r.get(1)?,
                    severity: r.get(2)?,
                    status: r.get(3)?,
                    sequence: r.get(4)?,
                    count: r.get(5)?,
                    acknowledged_at: r.get(6)?,
                    resolved_at: r.get(7)?,
                })
            },
        )
        .optional()?
        .ok_or(OperationsError::NotFound("OPERATIONAL_ALERT_NOT_FOUND"))?;

    if alert.status == "resolved" || alert.resolved_at.is_some() {
        return Err(OperationsError::Conflict("OPERATIONAL_ALERT_RESOLVED"));
    }
    if alert.status == "acknowledged"
        && let Some(ack_at) = alert.acknowledged_at
    {
        return Ok(AcknowledgeOperationalAlertOutput {
            id: alert.id,
            status: "acknowledged",
            acknowledged_at: ack_at,
            deduped: true,
        });
    }

    let next_sequence = alert.sequence + 1;
    let changed = tx.execute(
        "UPDATE operational_alerts
         SET status = 'acknowledged',
             sequence = ?1,
             acknowledged_at = ?2,
             acknowledged_by_user_id = ?3,
             updated_at = ?2
         WHERE id = ?4
           AND tenant_id = ?5
           AND sequence = ?6
           AND status != 'resolved'
           AND acknowledged_at IS NULL",
        params![
            next_sequence,
            now_iso,
            user_id,
            alert.id,
            tenant_id,
            alert.sequence
        ],
    )?;
    if changed == 0 {
        return Err(OperationsError::Conflict("OPERATIONAL_ALERT_CHANGED"));
    }

    let before_val = json!({
        "area": alert.area,
        "severity": alert.severity,
        "status": alert.status,
        "count": alert.count,
    });
    let after_val = json!({
        "area": alert.area,
        "severity": alert.severity,
        "status": "acknowledged",
        "count": alert.count,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id: user_id,
            action: "operational_alert.acknowledged",
            resource_type: "operational_alert",
            resource_id: &alert.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;

    // Queue `operational_alert.acknowledged` delivery for active subscriptions
    let payload_str = serde_json::to_string(&json!({
        "alertId": alert.id,
        "area": alert.area,
        "severity": alert.severity,
        "status": "acknowledged",
        "count": alert.count,
        "recoveryPath": recovery_path_for_area(&alert.area),
        "occurredAt": now_iso,
    }))
    .unwrap_or_else(|_| "{}".to_string());
    let priority = if alert.severity == "danger" { 200 } else { 100 };

    let mut sub_stmt = tx.prepare(
        "SELECT id, event_types FROM webhook_subscriptions
         WHERE tenant_id = ?1 AND enabled = 1 AND revoked_at IS NULL",
    )?;
    let subs: Vec<(String, Vec<String>)> = sub_stmt
        .query_map(params![tenant_id], |r| {
            let raw: String = r.get(1)?;
            let ets: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            Ok((r.get(0)?, ets))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(sub_stmt);

    for (sub_id, ets) in subs {
        if !ets.iter().any(|e| e == "operational_alert.acknowledged") {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO operational_alert_deliveries (
                id, tenant_id, alert_id, subscription_id, transition, alert_sequence,
                status, payload, payload_version, attempts, next_retry_at, last_error,
                response_status, priority, claim_token, locked_at, delivered_at,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 'acknowledged', ?5, 'queued', ?6, 1, 0,
                       NULL, NULL, NULL, ?7, NULL, NULL, NULL, ?8, ?8)",
            params![
                nanoid_21(),
                tenant_id,
                alert.id,
                sub_id,
                next_sequence,
                payload_str,
                priority,
                now_iso,
            ],
        )?;
    }

    tx.commit()?;
    Ok(AcknowledgeOperationalAlertOutput {
        id: alert.id,
        status: "acknowledged",
        acknowledged_at: now_iso,
        deduped: false,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryOperationalAlertDeliveryOutput {
    pub id: String,
    pub status: &'static str,
}

pub fn retry_operational_alert_delivery(
    conn: &mut Connection,
    tenant_id: &str,
    user_id: &str,
    delivery_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<RetryOperationalAlertDeliveryOutput, OperationsError> {
    let delivery: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT id, status, attempts FROM operational_alert_deliveries
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![delivery_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, status, attempts)) = delivery else {
        return Err(OperationsError::NotFound(
            "OPERATIONAL_ALERT_DELIVERY_NOT_FOUND",
        ));
    };
    if status != "dead_letter" {
        return Err(OperationsError::Conflict(
            "OPERATIONAL_ALERT_DELIVERY_NOT_DEAD_LETTER",
        ));
    }

    let now_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE operational_alert_deliveries
         SET status = 'queued',
             attempts = 0,
             next_retry_at = NULL,
             last_error = NULL,
             response_status = NULL,
             claim_token = NULL,
             locked_at = NULL,
             updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3 AND status = 'dead_letter'",
        params![now_iso, id, tenant_id],
    )?;
    if changed == 0 {
        return Err(OperationsError::Conflict(
            "OPERATIONAL_ALERT_DELIVERY_NOT_DEAD_LETTER",
        ));
    }

    let before_val = json!({ "status": status, "attempts": attempts });
    let after_val = json!({ "status": "queued", "attempts": 0 });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id: user_id,
            action: "operational_alert.delivery.retry",
            resource_type: "operational_alert_delivery",
            resource_id: &id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(RetryOperationalAlertDeliveryOutput {
        id,
        status: "queued",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_receivables_aging_settles_own_sale_then_oldest() {
        let entries = vec![
            LedgerAgingEntry {
                amount: 100.0,
                due_date: Some("2026-06-01".to_string()),
                reference_sale_id: Some("s1".to_string()),
            },
            LedgerAgingEntry {
                amount: 200.0,
                due_date: Some("2026-06-10".to_string()),
                reference_sale_id: Some("s2".to_string()),
            },
            // Return against s2 settles s2 first (50), not s1!
            LedgerAgingEntry {
                amount: -50.0,
                due_date: None,
                reference_sale_id: Some("s2".to_string()),
            },
            // General payment settles oldest (s1) first!
            LedgerAgingEntry {
                amount: -100.0,
                due_date: None,
                reference_sale_id: None,
            },
        ];
        let (total, overdue, oldest_days) = compute_customer_fifo_aging(&entries, "2026-06-15");
        assert_eq!(total, 150.0);
        assert_eq!(overdue, 150.0);
        assert_eq!(oldest_days, 5);
    }
}
