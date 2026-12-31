//! Cash-session read projections and day-close ritual summary mirroring:
//! - `packages/server/src/services/reports/cashier-pace.ts` (`cashSessions.myPace`)
//! - `packages/server/src/services/cashier-pace.ts` (`cashSessions.pace`)
//! - `packages/server/src/services/reports/shift-summary.ts` (`cashSessions.myShiftSummary`)
//! - `packages/server/src/services/reports/day-close.ts` (`cashSessions.dayCloseSummary`)
//! - `packages/server/src/application/cash-sessions/cashierClosingNoteEligibility.ts`

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::DbError;
use crate::cash_sessions::{calculate_cashier_items_per_minute, get_active_cash_session_id};
use crate::money::round_money;

pub const DAY_CLOSE_BALANCED_EPSILON: f64 = 0.009;
pub const CASHIER_CLOSING_NOTE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_CHECKOUT_DURATION_MS: i64 = 4 * 60 * 60 * 1000;
const PERSONAL_BEST_MIN_SALES: i64 = 3;
const PERSONAL_BEST_LOOKBACK_DAYS: i64 = 90;
const SHIFT_SUMMARY_SLICES: usize = 12;
const STREAK_LOOKBACK_DAYS: i64 = 90;
const DAY_CLOSE_TOP_PRODUCT_LIMIT: usize = 3;
const PULSE_COMPARISON_DAYS: i64 = 7;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashierPaceMetrics {
    pub session_id: String,
    pub completed_sales: i64,
    pub item_count: f64,
    pub items_per_minute: f64,
    pub average_checkout_seconds: Option<i64>,
    pub personal_best_items_per_minute: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashierPaceHud {
    pub session_id: String,
    pub session_minutes: i64,
    pub sales_count: i64,
    pub items_qty: f64,
    pub items_per_minute: f64,
    pub avg_seconds_between_sales: Option<i64>,
    pub personal_best_items_per_minute: Option<f64>,
    pub is_personal_best: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSummary {
    pub session_id: String,
    pub opened_at: String,
    pub sales_count: i64,
    pub revenue: f64,
    pub slices: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSessionView {
    pub register_name: String,
    pub closed_at: String,
    pub actual_count: Option<f64>,
    pub over_short: Option<f64>,
    pub balanced: bool,
    pub cashier_closing_note: Option<String>,
    pub cashier_closing_note_at: Option<String>,
    pub can_submit_cashier_closing_note: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseDayView {
    pub date: String,
    pub sales_count: i64,
    pub revenue: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayClosePulseView {
    pub average_ticket: f64,
    pub previous_week_revenue: f64,
    pub revenue_change_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayClosePreviousWeekView {
    pub revenue: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseTopProduct {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub revenue: f64,
    pub gross_profit: Option<f64>,
    pub gross_margin_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseMarginView {
    pub gross_profit: f64,
    pub gross_margin_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSummary {
    pub session: DayCloseSessionView,
    pub previous_week: Option<DayClosePreviousWeekView>,
    pub day: DayCloseDayView,
    pub pulse: Option<DayClosePulseView>,
    pub top_products: Vec<DayCloseTopProduct>,
    pub margin: Option<DayCloseMarginView>,
    pub streak_days: i64,
}

#[derive(Debug)]
pub enum DayCloseSummaryError {
    NotFound { session_id: String },
    NotClosed { session_id: String },
    Db(DbError),
}

impl From<DbError> for DayCloseSummaryError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl From<rusqlite::Error> for DayCloseSummaryError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(DbError::from(err))
    }
}

pub enum CashierClosingNoteEligibility {
    Eligible { business_date: String },
    Denied { reason_code: &'static str },
}

pub struct ClosingNoteSessionRef<'a> {
    pub id: &'a str,
    pub cashier_id: &'a str,
    pub status: &'a str,
    pub closed_at: Option<&'a str>,
    pub over_short: Option<f64>,
    pub cashier_closing_note: Option<&'a str>,
    pub difference_reason: Option<&'a str>,
}

fn parse_ts_ms(raw: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp_millis());
    }
    if !raw.contains('T') {
        let normalized = format!("{}Z", raw.replace(' ', "T"));
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return Some(dt.timestamp_millis());
        }
    }
    None
}

fn round_quantity_3(value: f64) -> f64 {
    let r = (value * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn round_rate_1(value: f64) -> f64 {
    let r = (value * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

fn calendar_day_in_tz(ts_ms: i64, time_zone: &str) -> String {
    let utc = DateTime::<Utc>::from_timestamp_millis(ts_ms).unwrap_or_else(Utc::now);
    let tz: Tz = Tz::from_str_insensitive(time_zone.trim()).unwrap_or(chrono_tz::UTC);
    utc.with_timezone(&tz).format("%Y-%m-%d").to_string()
}

/// Single source of truth shared by `dayCloseSummary` and `submitCashierClosingNote`.
pub fn evaluate_cashier_closing_note_eligibility(
    conn: &Connection,
    tenant_id: &str,
    session: &ClosingNoteSessionRef<'_>,
    actor_user_id: &str,
    time_zone: &str,
    now_ms: i64,
) -> Result<CashierClosingNoteEligibility, DbError> {
    if session.cashier_id != actor_user_id {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_NOT_ALLOWED",
        });
    }
    if session.status != "closed" {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_NOT_ALLOWED",
        });
    }
    let Some(closed_at) = session.closed_at else {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_NOT_ALLOWED",
        });
    };
    if session.over_short.unwrap_or(0.0).abs() <= DAY_CLOSE_BALANCED_EPSILON {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_NOT_ALLOWED",
        });
    }

    let has_handoff = conn
        .query_row(
            "SELECT id FROM cash_session_handoffs
             WHERE tenant_id = ?1 AND from_session_id = ?2
             LIMIT 1",
            params![tenant_id, session.id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if has_handoff {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_NOT_ALLOWED",
        });
    }

    if session.cashier_closing_note.is_some() {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_ALREADY_RECORDED",
        });
    }
    if session.difference_reason.is_some() {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_WINDOW_EXPIRED",
        });
    }

    let Some(closed_at_ms) = parse_ts_ms(closed_at) else {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_WINDOW_EXPIRED",
        });
    };
    if now_ms - closed_at_ms > CASHIER_CLOSING_NOTE_WINDOW_MS {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_WINDOW_EXPIRED",
        });
    }

    let business_date = calendar_day_in_tz(closed_at_ms, time_zone);
    let has_signoff = conn
        .query_row(
            "SELECT id FROM day_close_signoffs
             WHERE tenant_id = ?1 AND business_date = ?2
             LIMIT 1",
            params![tenant_id, business_date],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if has_signoff {
        return Ok(CashierClosingNoteEligibility::Denied {
            reason_code: "CASHIER_CLOSING_NOTE_WINDOW_EXPIRED",
        });
    }

    Ok(CashierClosingNoteEligibility::Eligible { business_date })
}

/// Mirrors `computeCashierPace` in `services/reports/cashier-pace.ts` (`cashSessions.myPace`).
pub fn compute_cashier_pace_timing(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
) -> Result<Option<CashierPaceMetrics>, DbError> {
    let active: Option<(String, String)> = conn
        .query_row(
            "SELECT id, opened_at FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, cashier_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((session_id, opened_at)) = active else {
        return Ok(None);
    };

    let (completed_sales, raw_item_count): (i64, f64) = conn.query_row(
        "SELECT
            COUNT(DISTINCT s.id),
            ROUND(COALESCE(SUM(
                MAX(0, ROUND(
                    si.quantity - COALESCE((
                        SELECT SUM(sri.quantity)
                        FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    3
                ))
            ), 0), 3)
         FROM sales s
         LEFT JOIN sale_items si ON si.sale_id = s.id
         WHERE s.tenant_id = ?1
           AND s.cash_session_id = ?2
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state != 'refunded')",
        params![tenant_id, session_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    let now_ms = crate::now_epoch_ms();
    let Some(opened_ms) = parse_ts_ms(&opened_at) else {
        return Ok(None);
    };
    let duration_ms = now_ms - opened_ms;
    if duration_ms <= 0 {
        return Ok(None);
    }
    let Some(live_rate) = calculate_cashier_items_per_minute(raw_item_count, duration_ms as f64)
    else {
        return Ok(None);
    };

    let personal_best: Option<f64> = conn
        .query_row(
            "SELECT MAX(pace_items_per_minute)
             FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'closed'",
            params![tenant_id, site_id, cashier_id],
            |r| r.get::<_, Option<f64>>(0),
        )?
        .filter(|v| v.is_finite() && *v > 0.0);

    let mut stmt = conn.prepare(
        "SELECT checkout_started_at, checkout_completed_at
         FROM sales
         WHERE tenant_id = ?1
           AND cash_session_id = ?2
           AND status = 'completed'
           AND (return_state IS NULL OR return_state != 'refunded')",
    )?;
    let mut durations = Vec::new();
    let rows = stmt.query_map(params![tenant_id, session_id], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
        ))
    })?;
    for row in rows {
        let (started, completed) = row?;
        if let (Some(s), Some(c)) = (started, completed)
            && let (Some(s_ms), Some(c_ms)) = (parse_ts_ms(&s), parse_ts_ms(&c))
        {
            let diff = c_ms - s_ms;
            if (0..=MAX_CHECKOUT_DURATION_MS).contains(&diff) {
                durations.push(diff as f64);
            }
        }
    }
    let average_checkout_seconds = if durations.is_empty() {
        None
    } else {
        let avg_ms = durations.iter().sum::<f64>() / (durations.len() as f64);
        Some((avg_ms / 1000.0).round() as i64)
    };

    Ok(Some(CashierPaceMetrics {
        session_id,
        completed_sales,
        item_count: (raw_item_count * 100.0).round() / 100.0,
        items_per_minute: live_rate,
        average_checkout_seconds,
        personal_best_items_per_minute: personal_best,
    }))
}

/// Mirrors `computeCashierPace` in `services/cashier-pace.ts` (`cashSessions.pace`).
pub fn compute_cashier_pace_hud(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
) -> Result<Option<CashierPaceHud>, DbError> {
    let active: Option<(String, String)> = conn
        .query_row(
            "SELECT id, opened_at FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, cashier_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((session_id, opened_at)) = active else {
        return Ok(None);
    };

    let now_ms = crate::now_epoch_ms();
    let opened_ms = parse_ts_ms(&opened_at).unwrap_or(now_ms);
    let session_minutes = (((now_ms - opened_ms) as f64) / 60_000.0).max(1.0);

    let (sales_count, items_qty, first_sale_at, last_sale_at): (
        i64,
        f64,
        Option<String>,
        Option<String>,
    ) = conn.query_row(
        "SELECT
            COUNT(DISTINCT s.id),
            ROUND(COALESCE(SUM(
                MAX(0, ROUND(
                    (si.quantity * si.unit_equivalence) - COALESCE((
                        SELECT SUM(sri.base_quantity)
                        FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    3
                ))
            ), 0), 3),
            MIN(s.created_at),
            MAX(s.created_at)
         FROM sales s
         LEFT JOIN sale_items si ON si.sale_id = s.id
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state != 'refunded')
           AND s.cash_session_id = ?2",
        params![tenant_id, session_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;

    let items_per_minute = round_rate_1(items_qty / session_minutes);
    let avg_seconds_between_sales = if sales_count >= 2
        && let (Some(first), Some(last)) = (first_sale_at.as_deref(), last_sale_at.as_deref())
        && let (Some(first_ms), Some(last_ms)) = (parse_ts_ms(first), parse_ts_ms(last))
    {
        let diff_secs = ((last_ms - first_ms) as f64) / 1000.0 / ((sales_count - 1) as f64);
        Some(diff_secs.round() as i64)
    } else {
        None
    };

    let lookback_start =
        crate::epoch_ms_to_iso_utc(now_ms - PERSONAL_BEST_LOOKBACK_DAYS * 86_400_000);
    let mut hist_stmt = conn.prepare(
        "SELECT
            cs.opened_at,
            cs.closed_at,
            COUNT(DISTINCT s.id),
            ROUND(COALESCE(SUM(
                MAX(0, ROUND(
                    (si.quantity * si.unit_equivalence) - COALESCE((
                        SELECT SUM(sri.base_quantity)
                        FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    3
                ))
            ), 0), 3)
         FROM cash_sessions cs
         INNER JOIN sales s
            ON s.cash_session_id = cs.id
           AND s.tenant_id = ?1
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state != 'refunded')
         LEFT JOIN sale_items si ON si.sale_id = s.id
         WHERE cs.tenant_id = ?1
           AND cs.cashier_id = ?2
           AND cs.status = 'closed'
           AND cs.closed_at >= ?3
         GROUP BY cs.id, cs.opened_at, cs.closed_at",
    )?;
    let mut personal_best: Option<f64> = None;
    let hist_rows = hist_stmt.query_map(params![tenant_id, cashier_id, lookback_start], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, f64>(3)?,
        ))
    })?;
    for row in hist_rows {
        let (h_open, h_close, h_sales, h_qty) = row?;
        let Some(h_close) = h_close else { continue };
        if h_sales < PERSONAL_BEST_MIN_SALES {
            continue;
        }
        let (Some(o_ms), Some(c_ms)) = (parse_ts_ms(&h_open), parse_ts_ms(&h_close)) else {
            continue;
        };
        let mins = (((c_ms - o_ms) as f64) / 60_000.0).max(1.0);
        let rate = round_rate_1(h_qty / mins);
        if personal_best.is_none_or(|best| rate > best) {
            personal_best = Some(rate);
        }
    }

    let is_personal_best = personal_best
        .is_some_and(|best| sales_count >= PERSONAL_BEST_MIN_SALES && items_per_minute >= best);

    Ok(Some(CashierPaceHud {
        session_id,
        session_minutes: session_minutes.round() as i64,
        sales_count,
        items_qty,
        items_per_minute,
        avg_seconds_between_sales,
        personal_best_items_per_minute: personal_best,
        is_personal_best,
    }))
}

/// Mirrors `computeShiftSummary` in `services/reports/shift-summary.ts` (`cashSessions.myShiftSummary`).
pub fn compute_shift_summary(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
) -> Result<Option<ShiftSummary>, DbError> {
    let active_id = get_active_cash_session_id(conn, tenant_id, site_id, cashier_id)?;
    let Some(session_id) = active_id else {
        return Ok(None);
    };
    let opened_at: String = conn.query_row(
        "SELECT opened_at FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        params![session_id, tenant_id],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(
        "SELECT
            COALESCE(s.checkout_completed_at, s.created_at),
            MAX(0, ROUND(s.total - COALESCE((
                SELECT SUM(sr.refund_amount)
                FROM sale_returns sr
                WHERE sr.tenant_id = ?1 AND sr.sale_id = s.id
            ), 0), 2))
         FROM sales s
         WHERE s.tenant_id = ?1
           AND s.cash_session_id = ?2
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state != 'refunded')
         ORDER BY s.created_at ASC",
    )?;
    let rows: Vec<(String, f64)> = stmt
        .query_map(params![tenant_id, session_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let now_ms = crate::now_epoch_ms();
    let start_ms = parse_ts_ms(&opened_at).unwrap_or(now_ms);
    let span = ((now_ms - start_ms).max(1)) as f64;
    let mut slices = vec![0.0; SHIFT_SUMMARY_SLICES];
    let mut revenue = 0.0;

    for (at_raw, total) in &rows {
        revenue = round_money(revenue + *total);
        let offset = match parse_ts_ms(at_raw) {
            Some(at_ms) => ((at_ms - start_ms) as f64) / span,
            None => 1.0,
        };
        let raw_idx = (offset * (SHIFT_SUMMARY_SLICES as f64)).floor() as isize;
        let idx = raw_idx.clamp(0, (SHIFT_SUMMARY_SLICES as isize) - 1) as usize;
        slices[idx] = round_money(slices[idx] + *total);
    }

    Ok(Some(ShiftSummary {
        session_id,
        opened_at,
        sales_count: rows.len() as i64,
        revenue,
        slices,
    }))
}

fn utc_day_offset(day: &str, offset_days: i64) -> String {
    let parsed =
        NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap_or_else(|_| Utc::now().date_naive());
    (parsed + Duration::days(offset_days))
        .format("%Y-%m-%d")
        .to_string()
}

fn percentage_change(current: f64, previous: f64) -> Option<f64> {
    if previous <= 0.0 {
        return None;
    }
    let rounded = ((((current - previous) / previous) * 1000.0) + 0.5).floor() / 10.0;
    Some(if rounded == 0.0 { 0.0 } else { rounded })
}

pub(crate) fn margin_pct(profit: f64, revenue: f64) -> f64 {
    if revenue <= 0.0 {
        return 0.0;
    }
    round_money((profit / revenue) * 100.0)
}

fn js_locale_compare_name(a: &str, b: &str) -> Ordering {
    for (ca, cb) in a.chars().zip(b.chars()) {
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        if la != lb {
            return la.cmp(&lb);
        }
    }
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn compute_day_profit_and_top_products(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
) -> Result<(Vec<DayCloseTopProduct>, DayCloseMarginView), DbError> {
    // Eligible sales: completed in [from_date, to_date] OR completed <= to_date with a return in [from_date, to_date].
    let mut id_set = HashSet::<String>::new();
    {
        let mut s1 = conn.prepare(
            "SELECT id FROM sales
             WHERE tenant_id = ?1
               AND status = 'completed'
               AND COALESCE(checkout_completed_at, created_at) >= ?2
               AND COALESCE(checkout_completed_at, created_at) <= ?3",
        )?;
        for row in s1.query_map(params![tenant_id, from_date, to_date], |r| {
            r.get::<_, String>(0)
        })? {
            id_set.insert(row?);
        }
        let mut s2 = conn.prepare(
            "SELECT DISTINCT s.id
             FROM sale_returns sr
             INNER JOIN sales s ON s.id = sr.sale_id AND s.tenant_id = ?1
             WHERE sr.tenant_id = ?1
               AND s.status = 'completed'
               AND COALESCE(s.checkout_completed_at, s.created_at) <= ?3
               AND sr.created_at >= ?2
               AND sr.created_at <= ?3",
        )?;
        for row in s2.query_map(params![tenant_id, from_date, to_date], |r| {
            r.get::<_, String>(0)
        })? {
            id_set.insert(row?);
        }
    }

    if id_set.is_empty() {
        return Ok((
            Vec::new(),
            DayCloseMarginView {
                gross_profit: 0.0,
                gross_margin_pct: 0.0,
            },
        ));
    }

    let mut sale_ids: Vec<String> = id_set.into_iter().collect();
    sale_ids.sort();
    let batch_json = serde_json::to_string(&sale_ids).expect("sale ids json");

    struct LineRow {
        sale_item_id: String,
        sale_id: String,
        product_id: String,
        name: String,
        sku: String,
        original_quantity: f64,
        unit_equivalence: f64,
        total: f64,
        tax_amount: f64,
        discount_amount: f64,
        completed_at: String,
        cost_at_sale: f64,
        cogs_cost_cents: Option<i64>,
    }

    let mut lines_stmt = conn.prepare(
        "SELECT
            si.id, si.sale_id, si.product_id, p.name, p.sku,
            si.quantity, si.unit_equivalence, si.total, si.tax_amount,
            COALESCE(s.discount_amount, 0),
            COALESCE(s.checkout_completed_at, s.created_at),
            si.cost_at_sale, si.cogs_cost_cents
         FROM (SELECT value AS id FROM json_each(?2)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_items si
         INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?1
           AND s.status = 'completed'
           AND si.sale_id = s.id
         ORDER BY s.id ASC, si.id ASC",
    )?;
    let lines: Vec<LineRow> = lines_stmt
        .query_map(params![tenant_id, batch_json], |r| {
            Ok(LineRow {
                sale_item_id: r.get(0)?,
                sale_id: r.get(1)?,
                product_id: r.get(2)?,
                name: r.get(3)?,
                sku: r.get(4)?,
                original_quantity: r.get(5)?,
                unit_equivalence: r.get(6)?,
                total: r.get(7)?,
                tax_amount: r.get(8)?,
                discount_amount: r.get(9)?,
                completed_at: r.get(10)?,
                cost_at_sale: r.get(11)?,
                cogs_cost_cents: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut lot_stmt = conn.prepare(
        "SELECT
            sil.sale_item_id,
            COALESCE(SUM(COALESCE(sil.total_cost_cents / 100.0, sil.quantity * sil.unit_cost)), 0)
         FROM (SELECT value AS id FROM json_each(?2)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_items si
         CROSS JOIN sale_item_lots sil
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?1
           AND s.status = 'completed'
           AND si.sale_id = s.id
           AND sil.sale_item_id = si.id
           AND +sil.tenant_id = ?1
         GROUP BY sil.sale_item_id",
    )?;
    let mut lot_cost_by_item = HashMap::<String, f64>::new();
    for row in lot_stmt.query_map(params![tenant_id, batch_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (item_id, cost) = row?;
        lot_cost_by_item.insert(item_id, cost);
    }

    struct ReturnLineRow {
        return_id: String,
        sale_id: String,
        sale_item_id: String,
        created_at: String,
        discount_amount: f64,
        base_quantity: f64,
        total: f64,
        tax_amount: f64,
        cost_amount: f64,
    }
    let mut ret_stmt = conn.prepare(
        "SELECT
            sr.id, sr.sale_id, sri.sale_item_id, sr.created_at,
            sr.discount_amount, sri.base_quantity, sri.total, sri.tax_amount, sri.cost_amount
         FROM (SELECT value AS id FROM json_each(?2)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_returns sr
         CROSS JOIN sale_return_items sri
         INNER JOIN sale_items si
            ON sri.sale_item_id = si.id
           AND si.sale_id = sr.sale_id
           AND si.product_id = sri.product_id
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?1
           AND s.status = 'completed'
           AND sr.sale_id = s.id
           AND +sr.tenant_id = ?1
           AND sr.created_at <= ?3
           AND sri.sale_return_id = sr.id
           AND sri.tenant_id = ?1",
    )?;
    let returns: Vec<ReturnLineRow> = ret_stmt
        .query_map(params![tenant_id, batch_json, to_date], |r| {
            Ok(ReturnLineRow {
                return_id: r.get(0)?,
                sale_id: r.get(1)?,
                sale_item_id: r.get(2)?,
                created_at: r.get(3)?,
                discount_amount: r.get(4)?,
                base_quantity: r.get(5)?,
                total: r.get(6)?,
                tax_amount: r.get(7)?,
                cost_amount: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    #[derive(Clone, Copy)]
    struct Pos {
        quantity: f64,
        gross: f64,
        revenue: f64,
        cogs: f64,
    }
    struct Ticket {
        line_indices: Vec<usize>,
        opening_discount: f64,
        closing_discount: f64,
    }

    let mut positions = HashMap::<String, (Pos, Pos)>::new();
    let mut tickets = HashMap::<String, Ticket>::new();

    for (idx, line) in lines.iter().enumerate() {
        let qty = round_quantity_3(line.original_quantity * line.unit_equivalence);
        let cogs = match line.cogs_cost_cents {
            Some(cents) => (cents as f64) / 100.0,
            None => match lot_cost_by_item.get(&line.sale_item_id) {
                Some(&lc) => round_money(lc),
                None => round_money(line.cost_at_sale * qty),
            },
        };
        let closing = Pos {
            quantity: qty,
            gross: line.total,
            revenue: round_money(line.total - line.tax_amount),
            cogs,
        };
        let existed_at_opening = line.completed_at.as_str() < from_date;
        let opening = if existed_at_opening {
            closing
        } else {
            Pos {
                quantity: 0.0,
                gross: 0.0,
                revenue: 0.0,
                cogs: 0.0,
            }
        };
        positions.insert(line.sale_item_id.clone(), (opening, closing));
        tickets
            .entry(line.sale_id.clone())
            .and_modify(|t| t.line_indices.push(idx))
            .or_insert_with(|| Ticket {
                line_indices: vec![idx],
                opening_discount: if existed_at_opening {
                    line.discount_amount
                } else {
                    0.0
                },
                closing_discount: line.discount_amount,
            });
    }

    let mut seen_returns = HashSet::<String>::new();
    for ret in &returns {
        let Some((opening, closing)) = positions.get_mut(&ret.sale_item_id) else {
            continue;
        };
        let Some(ticket) = tickets.get_mut(&ret.sale_id) else {
            continue;
        };
        let sub = |p: &mut Pos| {
            p.quantity = round_quantity_3(p.quantity - ret.base_quantity);
            p.gross = round_money(p.gross - ret.total);
            p.revenue = round_money(p.revenue - round_money(ret.total - ret.tax_amount));
            p.cogs = round_money(p.cogs - ret.cost_amount);
        };
        sub(closing);
        if ret.created_at.as_str() < from_date {
            sub(opening);
        }
        if seen_returns.insert(ret.return_id.clone()) {
            ticket.closing_discount = round_money(ticket.closing_discount - ret.discount_amount);
            if ret.created_at.as_str() < from_date {
                ticket.opening_discount =
                    round_money(ticket.opening_discount - ret.discount_amount);
            }
        }
    }

    // Allocate header discounts proportionally across ticket lines at both boundaries.
    for ticket in tickets.values() {
        for is_closing in [false, true] {
            let discount = if is_closing {
                ticket.closing_discount
            } else {
                ticket.opening_discount
            };
            let gross: f64 = ticket.line_indices.iter().fold(0.0, |sum, &i| {
                let item_id = &lines[i].sale_item_id;
                let g = positions
                    .get(item_id)
                    .map_or(0.0, |(o, c)| if is_closing { c.gross } else { o.gross });
                round_money(sum + g)
            });
            let mut cum_gross = 0.0;
            let mut alloc_disc = 0.0;
            for &i in &ticket.line_indices {
                let item_id = &lines[i].sale_item_id;
                if let Some((o, c)) = positions.get_mut(item_id) {
                    let pos = if is_closing { c } else { o };
                    cum_gross = round_money(cum_gross + pos.gross);
                    let target = if gross > 0.0 {
                        round_money((discount * cum_gross) / gross)
                    } else {
                        0.0
                    };
                    pos.revenue = round_money(pos.revenue - round_money(target - alloc_disc));
                    alloc_disc = target;
                }
            }
        }
    }

    struct ProdAgg {
        product_id: String,
        name: String,
        sku: String,
        quantity: f64,
        revenue: f64,
        cogs: f64,
    }
    let mut per_product = HashMap::<String, ProdAgg>::new();
    let mut total_revenue = 0.0;
    let mut total_cogs_lots = 0.0;
    let mut total_cogs_snap = 0.0;

    for line in &lines {
        let Some(&(opening, closing)) = positions.get(&line.sale_item_id) else {
            continue;
        };
        let line_rev = round_money(closing.revenue - opening.revenue);
        let line_cogs = round_money(closing.cogs - opening.cogs);
        let base_qty = round_quantity_3(closing.quantity - opening.quantity);

        total_revenue = round_money(total_revenue + line_rev);
        if lot_cost_by_item.contains_key(&line.sale_item_id) {
            total_cogs_lots = round_money(total_cogs_lots + line_cogs);
        } else {
            total_cogs_snap = round_money(total_cogs_snap + line_cogs);
        }

        per_product
            .entry(line.product_id.clone())
            .and_modify(|agg| {
                agg.quantity = round_quantity_3(agg.quantity + base_qty);
                agg.revenue = round_money(agg.revenue + line_rev);
                agg.cogs = round_money(agg.cogs + line_cogs);
            })
            .or_insert_with(|| ProdAgg {
                product_id: line.product_id.clone(),
                name: line.name.clone(),
                sku: line.sku.clone(),
                quantity: base_qty,
                revenue: line_rev,
                cogs: line_cogs,
            });
    }

    let mut rows: Vec<(DayCloseTopProduct, f64)> = per_product
        .into_values()
        .filter(|r| r.quantity != 0.0 || r.revenue != 0.0 || r.cogs != 0.0)
        .map(|r| {
            let gp = round_money(r.revenue - r.cogs);
            let gm = margin_pct(gp, r.revenue);
            (
                DayCloseTopProduct {
                    product_id: r.product_id,
                    name: r.name,
                    sku: r.sku,
                    revenue: r.revenue,
                    gross_profit: Some(gp),
                    gross_margin_pct: Some(gm),
                },
                gp,
            )
        })
        .collect();
    rows.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| js_locale_compare_name(&a.0.name, &b.0.name))
    });
    let top_products: Vec<DayCloseTopProduct> = rows
        .into_iter()
        .take(DAY_CLOSE_TOP_PRODUCT_LIMIT)
        .map(|(p, _)| p)
        .collect();

    let total_cogs = round_money(total_cogs_lots + total_cogs_snap);
    let gross_profit = round_money(total_revenue - total_cogs);
    let gross_margin_pct = margin_pct(gross_profit, total_revenue);

    Ok((
        top_products,
        DayCloseMarginView {
            gross_profit,
            gross_margin_pct,
        },
    ))
}

fn compute_day_cashier_top_products(
    conn: &Connection,
    tenant_id: &str,
    day_start: &str,
    day_end: &str,
) -> Result<Vec<DayCloseTopProduct>, DbError> {
    let mut stmt = conn.prepare(
        "WITH report_ticket_returns AS (
            SELECT sr.sale_id, SUM(sr.discount_amount) AS returned_discount
            FROM sale_returns sr
            INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
            WHERE sr.tenant_id = ?1
              AND s.tenant_id = ?1
              AND s.status = 'completed'
              AND (s.return_state IS NULL OR s.return_state != 'refunded')
              AND s.created_at >= ?2
              AND s.created_at <= ?3
            GROUP BY sr.sale_id
        ),
        report_revenue_lines AS (
            SELECT
                si.id AS line_id,
                si.sale_id AS sale_id,
                si.product_id AS product_id,
                MAX(0, ROUND(
                    (si.quantity * si.unit_equivalence) - COALESCE((
                        SELECT SUM(sri.base_quantity)
                        FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    3
                )) AS net_base_quantity,
                MAX(0, ROUND(
                    (si.total - si.tax_amount) - COALESCE((
                        SELECT SUM(sri.total - sri.tax_amount)
                        FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    2
                )) AS before_discount,
                CAST(ROUND(
                    MAX(0, ROUND(
                        si.total - COALESCE((
                            SELECT SUM(sri.total)
                            FROM sale_return_items sri
                            WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                        ), 0),
                        2
                    )) * 100,
                    0
                ) AS INTEGER) AS gross_cents,
                CAST(ROUND((COALESCE(s.discount_amount, 0) - COALESCE(rtr.returned_discount, 0)) * 100, 0) AS INTEGER) AS discount_cents
            FROM sale_items si
            INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
            LEFT JOIN report_ticket_returns rtr ON rtr.sale_id = s.id
            WHERE s.tenant_id = ?1
              AND s.status = 'completed'
              AND (s.return_state IS NULL OR s.return_state != 'refunded')
              AND s.created_at >= ?2
              AND s.created_at <= ?3
        ),
        report_revenue_weights AS (
            SELECT
                line_id,
                sale_id,
                product_id,
                net_base_quantity,
                before_discount,
                gross_cents,
                discount_cents,
                SUM(gross_cents) OVER (PARTITION BY sale_id) AS sale_gross_cents,
                SUM(gross_cents) OVER (
                    PARTITION BY sale_id ORDER BY line_id
                    ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
                ) AS cumulative_gross_cents
            FROM report_revenue_lines
        )
        SELECT
            w.product_id,
            p.name,
            p.sku,
            ROUND(COALESCE(SUM(
                ROUND(w.before_discount - CASE
                    WHEN w.sale_gross_cents > 0 THEN (
                        ROUND(w.discount_cents * (1.0 * w.cumulative_gross_cents / w.sale_gross_cents), 0)
                        - ROUND(w.discount_cents * (1.0 * (w.cumulative_gross_cents - w.gross_cents) / w.sale_gross_cents), 0)
                    ) / 100.0
                    ELSE 0
                END, 2)
            ), 0), 2) AS product_revenue
        FROM report_revenue_weights w
        INNER JOIN products p ON w.product_id = p.id AND p.tenant_id = ?1
        WHERE w.net_base_quantity > 0
        GROUP BY w.product_id, p.name, p.sku
        ORDER BY product_revenue DESC, p.name ASC, w.product_id ASC
        LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(
            params![
                tenant_id,
                day_start,
                day_end,
                DAY_CLOSE_TOP_PRODUCT_LIMIT as i64
            ],
            |r| {
                Ok(DayCloseTopProduct {
                    product_id: r.get(0)?,
                    name: r.get(1)?,
                    sku: r.get(2)?,
                    revenue: round_money(r.get::<_, f64>(3)?),
                    gross_profit: None,
                    gross_margin_pct: None,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn read_dated_day_stats(
    conn: &Connection,
    tenant_id: &str,
    day_start: &str,
    day_end: &str,
    day_end_exclusive: &str,
) -> Result<(i64, f64), DbError> {
    let (sales_count, revenue): (i64, f64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN s.return_state IS NULL OR s.return_state != 'refunded' THEN 1 ELSE 0 END), 0),
            ROUND(COALESCE(SUM(s.total), 0) - COALESCE((
                SELECT SUM(sr.refund_amount)
                FROM sale_returns sr
                INNER JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
                WHERE sr.tenant_id = ?1
                  AND s2.status = 'completed'
                  AND sr.created_at >= ?2
                  AND sr.created_at < ?4
            ), 0), 2)
         FROM sales s
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND s.created_at >= ?2
           AND s.created_at <= ?3",
        params![tenant_id, day_start, day_end, day_end_exclusive],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((sales_count, round_money(revenue)))
}

/// Mirrors `computeDayCloseSummary` in `services/reports/day-close.ts` (`cashSessions.dayCloseSummary`).
#[allow(clippy::too_many_arguments)]
pub fn compute_day_close_summary(
    conn: &Connection,
    tenant_id: &str,
    session_id: &str,
    viewer_user_id: &str,
    include_profit: bool,
    can_view_any_cashier_session: bool,
    time_zone: &str,
) -> Result<DayCloseSummary, DayCloseSummaryError> {
    struct SessionRow {
        register_name: String,
        cashier_id: String,
        status: String,
        closed_at: Option<String>,
        actual_count: Option<f64>,
        over_short: Option<f64>,
        difference_reason: Option<String>,
        cashier_closing_note: Option<String>,
        cashier_closing_note_at: Option<String>,
    }

    let session = conn
        .query_row(
            "SELECT register_name, cashier_id, status, closed_at, actual_count,
                    over_short, difference_reason, cashier_closing_note, cashier_closing_note_at
             FROM cash_sessions
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, session_id],
            |r| {
                Ok(SessionRow {
                    register_name: r.get(0)?,
                    cashier_id: r.get(1)?,
                    status: r.get(2)?,
                    closed_at: r.get(3)?,
                    actual_count: r.get(4)?,
                    over_short: r.get(5)?,
                    difference_reason: r.get(6)?,
                    cashier_closing_note: r.get(7)?,
                    cashier_closing_note_at: r.get(8)?,
                })
            },
        )
        .optional()?;

    let Some(session) = session else {
        return Err(DayCloseSummaryError::NotFound {
            session_id: session_id.to_string(),
        });
    };
    if !can_view_any_cashier_session && session.cashier_id != viewer_user_id {
        return Err(DayCloseSummaryError::NotFound {
            session_id: session_id.to_string(),
        });
    }
    let Some(ref closed_at) = session.closed_at else {
        return Err(DayCloseSummaryError::NotClosed {
            session_id: session_id.to_string(),
        });
    };
    if session.status != "closed" {
        return Err(DayCloseSummaryError::NotClosed {
            session_id: session_id.to_string(),
        });
    }

    let day = closed_at[..closed_at.len().min(10)].to_string();
    let day_start = format!("{day}T00:00:00.000Z");
    let day_end = format!("{day}T23:59:59.999Z");
    let day_end_exclusive = format!("{}T00:00:00.000Z", utc_day_offset(&day, 1));

    let (sales_count, revenue) =
        read_dated_day_stats(conn, tenant_id, &day_start, &day_end, &day_end_exclusive)?;

    let prev_week_day = utc_day_offset(&day, -PULSE_COMPARISON_DAYS);
    let prev_week_start = format!("{prev_week_day}T00:00:00.000Z");
    let prev_week_end = format!("{prev_week_day}T23:59:59.999Z");
    let prev_week_end_excl = format!("{}T00:00:00.000Z", utc_day_offset(&prev_week_day, 1));
    let (prev_sales_count, prev_week_revenue) = read_dated_day_stats(
        conn,
        tenant_id,
        &prev_week_start,
        &prev_week_end,
        &prev_week_end_excl,
    )?;
    let previous_week = if prev_sales_count > 0 {
        Some(DayClosePreviousWeekView {
            revenue: prev_week_revenue,
        })
    } else {
        None
    };

    let (top_products, margin, pulse) = if include_profit {
        let (prods, margin_view) =
            compute_day_profit_and_top_products(conn, tenant_id, &day_start, &day_end)?;
        let pulse_view = DayClosePulseView {
            average_ticket: if sales_count > 0 {
                round_money(revenue / (sales_count as f64))
            } else {
                0.0
            },
            previous_week_revenue: prev_week_revenue,
            revenue_change_pct: percentage_change(revenue, prev_week_revenue),
        };
        (prods, Some(margin_view), Some(pulse_view))
    } else {
        let prods = compute_day_cashier_top_products(conn, tenant_id, &day_start, &day_end)?;
        (prods, None, None)
    };

    // Streak: consecutive calendar days ending on `day` where every closed session was balanced.
    let lookback_start = format!(
        "{}T00:00:00.000Z",
        utc_day_offset(&day, -(STREAK_LOOKBACK_DAYS - 1))
    );
    let mut streak_stmt = conn.prepare(
        "SELECT date(closed_at), MAX(ABS(COALESCE(over_short, 0)))
         FROM cash_sessions
         WHERE tenant_id = ?1
           AND status = 'closed'
           AND closed_at IS NOT NULL
           AND closed_at >= ?2
           AND closed_at <= ?3
         GROUP BY date(closed_at)",
    )?;
    let mut balanced_by_day = HashMap::<String, bool>::new();
    for row in streak_stmt.query_map(params![tenant_id, lookback_start, day_end], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (d, max_abs) = row?;
        balanced_by_day.insert(d, max_abs <= DAY_CLOSE_BALANCED_EPSILON);
    }

    let mut streak_days = 0i64;
    for i in 0..STREAK_LOOKBACK_DAYS {
        let cursor_day = utc_day_offset(&day, -i);
        match balanced_by_day.get(&cursor_day) {
            Some(false) => break,
            Some(true) => streak_days += 1,
            None => {}
        }
    }

    let eligibility = evaluate_cashier_closing_note_eligibility(
        conn,
        tenant_id,
        &ClosingNoteSessionRef {
            id: session_id,
            cashier_id: &session.cashier_id,
            status: &session.status,
            closed_at: Some(closed_at.as_str()),
            over_short: session.over_short,
            cashier_closing_note: session.cashier_closing_note.as_deref(),
            difference_reason: session.difference_reason.as_deref(),
        },
        viewer_user_id,
        time_zone,
        crate::now_epoch_ms(),
    )?;

    let can_submit = matches!(eligibility, CashierClosingNoteEligibility::Eligible { .. });
    Ok(DayCloseSummary {
        session: DayCloseSessionView {
            register_name: session.register_name,
            closed_at: closed_at.clone(),
            actual_count: session.actual_count,
            over_short: session.over_short,
            balanced: session.over_short.unwrap_or(0.0).abs() <= DAY_CLOSE_BALANCED_EPSILON,
            cashier_closing_note: session.cashier_closing_note,
            cashier_closing_note_at: session.cashier_closing_note_at,
            can_submit_cashier_closing_note: can_submit,
        },
        previous_week,
        day: DayCloseDayView {
            date: day,
            sales_count,
            revenue,
        },
        pulse,
        top_products,
        margin,
        streak_days,
    })
}
