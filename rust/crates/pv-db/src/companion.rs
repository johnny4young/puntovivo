//! Companion snapshot & shared Operations "Needs attention" aggregator.

use std::collections::HashSet;

use chrono::NaiveDate;
use chrono_tz::Tz;
use rusqlite::{Connection, params};
use serde::Serialize;

use crate::dashboard::resolve_utc_day_window;
use crate::fiscal_numbering::{FiscalNumberingError, get_numbering_usage};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::reports::{DayCloseReportError, DayCloseSignoffMetadataOutput, get_day_close_signoff};
use crate::setup_readiness::{count_fiscal_outbox_failures, read_sync_backlog};
use crate::{DbError, now_iso_utc};

const SYNC_BACKLOG_WARNING_THRESHOLD: i64 = 25;
const RECENT_SALE_LIMIT: i64 = 12;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsAttentionEntry {
    pub area: &'static str,
    pub severity: &'static str,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationsNeedsAttention {
    pub areas: Vec<OperationsAttentionEntry>,
    pub total_count: i64,
    pub highest_severity: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStats {
    pub revenue: f64,
    pub orders: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionRecentSale {
    pub id: String,
    pub sale_number: String,
    pub total: f64,
    pub completed_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionSnapshot {
    pub business_date: String,
    pub generated_at: String,
    pub stats: CompanionStats,
    pub recent_sales: Vec<CompanionRecentSale>,
    pub attention: OperationsNeedsAttention,
    pub day_close: Option<DayCloseSignoffMetadataOutput>,
}

#[derive(Debug)]
pub enum CompanionError {
    InvalidDate(String),
    InvalidTimezone,
    DayCloseIntegrity { signoff_id: String, date: String },
    Db(DbError),
}

impl From<DbError> for CompanionError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CompanionError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn count_fiscal_intent_failures(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(id) FROM fiscal_emission_intents
         WHERE tenant_id = ?1 AND status IN ('blocked', 'retrying', 'dead_letter')",
        params![tenant_id],
        |r| r.get(0),
    )?)
}

fn count_hardware_outbox_failures(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(id) FROM hardware_outbox
         WHERE tenant_id = ?1 AND status IN ('failed', 'retrying', 'dead_letter')",
        params![tenant_id],
        |r| r.get(0),
    )?)
}

fn count_payment_outbox_failures(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(id) FROM payment_outbox
         WHERE tenant_id = ?1
           AND kind != 'presentation'
           AND status IN ('declined', 'timeout', 'retrying', 'dead_letter')
           AND COALESCE(json_extract(last_error, '$.kind'), '') != 'CANCELLED'",
        params![tenant_id],
        |r| r.get(0),
    )?)
}

pub fn compute_needs_attention(
    conn: &Connection,
    tenant_id: &str,
) -> Result<OperationsNeedsAttention, DbError> {
    let backlog = read_sync_backlog(conn, tenant_id)?;
    let fiscal_outbox_failures = count_fiscal_outbox_failures(conn, tenant_id)?;
    let fiscal_intent_failures = count_fiscal_intent_failures(conn, tenant_id)?;
    let hardware_failures = count_hardware_outbox_failures(conn, tenant_id)?;
    let payment_failures = count_payment_outbox_failures(conn, tenant_id)?;
    let fiscal_failures = fiscal_outbox_failures + fiscal_intent_failures;

    let mut areas = Vec::new();
    if backlog.conflicts > 0 {
        areas.push(OperationsAttentionEntry {
            area: "sync",
            severity: "danger",
            count: backlog.conflicts,
        });
    } else if backlog.pending > SYNC_BACKLOG_WARNING_THRESHOLD {
        areas.push(OperationsAttentionEntry {
            area: "sync",
            severity: "warning",
            count: backlog.pending,
        });
    }

    let mut active_sites_stmt =
        conn.prepare("SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1")?;
    let active_site_ids: HashSet<String> = active_sites_stmt
        .query_map(params![tenant_id], |r| r.get(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    drop(active_sites_stmt);

    let usage_entries = match get_numbering_usage(conn, tenant_id, None) {
        Ok(list) => list,
        Err(FiscalNumberingError::Db(e)) => return Err(e),
        Err(_) => Vec::new(),
    };
    let mut alert_count = 0i64;
    let mut has_critical_alert = false;
    for entry in usage_entries {
        if let Some(alert) = entry.alert
            && !entry.has_scheduled_successor
            && active_site_ids.contains(&entry.site_id)
        {
            alert_count += 1;
            if alert.level == "critical" {
                has_critical_alert = true;
            }
        }
    }

    if fiscal_failures > 0 || alert_count > 0 {
        areas.push(OperationsAttentionEntry {
            area: "fiscal",
            severity: if fiscal_failures > 0 || has_critical_alert {
                "danger"
            } else {
                "warning"
            },
            count: fiscal_failures + alert_count,
        });
    }
    if hardware_failures > 0 {
        areas.push(OperationsAttentionEntry {
            area: "device",
            severity: "danger",
            count: hardware_failures,
        });
    }
    if payment_failures > 0 {
        areas.push(OperationsAttentionEntry {
            area: "payments",
            severity: "danger",
            count: payment_failures,
        });
    }

    let total_count: i64 = areas.iter().map(|a| a.count).sum();
    let highest_severity = if areas.iter().any(|a| a.severity == "danger") {
        Some("danger")
    } else if !areas.is_empty() {
        Some("warning")
    } else {
        None
    };

    Ok(OperationsNeedsAttention {
        areas,
        total_count,
        highest_severity,
    })
}

pub fn get_companion_snapshot(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
) -> Result<CompanionSnapshot, CompanionError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| CompanionError::InvalidDate(date.to_string()))?;
    let tz: Tz = crate::dashboard::parse_supported_timezone(&locale.timezone)
        .ok_or(CompanionError::InvalidTimezone)?;
    let window = resolve_utc_day_window(day, tz)
        .ok_or_else(|| CompanionError::InvalidDate(date.to_string()))?;
    let start_iso = window.start_iso;
    let end_exclusive_iso = window.end_exclusive_iso;

    let (revenue_raw, orders): (f64, i64) = conn.query_row(
        "SELECT
            ROUND(
              COALESCE(SUM(s.total), 0) - COALESCE((
                SELECT SUM(sr.refund_amount)
                FROM sale_returns sr
                INNER JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
                WHERE sr.tenant_id = ?1
                  AND s2.status = 'completed'
                  AND sr.created_at >= ?2
                  AND sr.created_at < ?3
              ), 0),
              2
            ),
            COALESCE(SUM(CASE WHEN s.return_state IS NULL OR s.return_state != 'refunded' THEN 1 ELSE 0 END), 0)
         FROM sales s
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND COALESCE(s.checkout_completed_at, s.created_at) >= ?2
           AND COALESCE(s.checkout_completed_at, s.created_at) < ?3",
        params![tenant_id, start_iso, end_exclusive_iso],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    let mut recent_stmt = conn.prepare(
        "SELECT
            s.id,
            s.sale_number,
            MAX(0.0, ROUND(s.total - COALESCE((
              SELECT SUM(sr.refund_amount)
              FROM sale_returns sr
              WHERE sr.tenant_id = ?1 AND sr.sale_id = s.id
            ), 0), 2)),
            COALESCE(s.checkout_completed_at, s.created_at) AS completed_at
         FROM sales s
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state != 'refunded')
           AND COALESCE(s.checkout_completed_at, s.created_at) >= ?2
           AND COALESCE(s.checkout_completed_at, s.created_at) < ?3
         ORDER BY completed_at DESC
         LIMIT ?4",
    )?;
    let recent_sales: Vec<CompanionRecentSale> = recent_stmt
        .query_map(
            params![tenant_id, start_iso, end_exclusive_iso, RECENT_SALE_LIMIT],
            |r| {
                Ok(CompanionRecentSale {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    total: r.get(2)?,
                    completed_at: r.get(3)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(recent_stmt);

    let attention = compute_needs_attention(conn, tenant_id)?;

    let day_close = match get_day_close_signoff(conn, tenant_id, date) {
        Ok(opt) => opt.map(|s| s.metadata),
        Err(DayCloseReportError::IntegrityFailed { signoff_id, date }) => {
            return Err(CompanionError::DayCloseIntegrity { signoff_id, date });
        }
        Err(
            DayCloseReportError::InvalidCalendarDay | DayCloseReportError::TenantTimezoneInvalid,
        ) => {
            return Err(CompanionError::InvalidDate(date.to_string()));
        }
        Err(DayCloseReportError::Db(e)) => return Err(CompanionError::Db(e)),
    };

    Ok(CompanionSnapshot {
        business_date: date.to_string(),
        generated_at: now_iso_utc(),
        stats: CompanionStats {
            revenue: round_money(revenue_raw),
            orders,
        },
        recent_sales,
        attention,
        day_close,
    })
}
