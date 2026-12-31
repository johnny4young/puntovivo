//! Operational and regulatory report repositories:
//! - `reports.cash.reconciliation`
//! - `reports.receivables.negativeBalances`
//! - `reports.dayClose.{checklist,signoff,signoffMetadata}`
//! - `reports.fiscal.{listIntents,list}`
//!
//! Note: fiscal report queries read frozen snapshot columns on `fiscal_documents`
//! directly and never join mutable `customers` or `products` tables.

use std::collections::HashMap;

use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::DbError;
use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::idempotency::hash_canonical_input;
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;

const CASH_OVER_SHORT_EPSILON: f64 = 0.009;
const RECENT_CLOSURE_WINDOW_DAYS: i64 = 30;
const DAY_CLOSE_SIGNOFF_SCHEMA_VERSION: i64 = 1;
const DAY_CLOSE_PDF_RENDERER_VERSION: i64 = 1;
const DAY_CLOSE_PDF_MIME_TYPE: &str = "application/pdf";
const DIAN_CONTINGENCY_WINDOW_HOURS: i64 = 48;

/// Returns `true` when `paired_site_id` is set and the tenant has another active
/// site, matching `assertNotPairedDeviceForTenantWideAction`.
pub fn has_other_active_site(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: &str,
) -> Result<bool, DbError> {
    let row: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2 LIMIT 1",
            params![tenant_id, paired_site_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.is_some())
}

// ============================================================================
// reports.cash.reconciliation
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashReconciliationSummary {
    pub open_session_count: usize,
    pub closed_recent_count: usize,
    pub review_count: usize,
    pub net_over_short: f64,
    pub largest_discrepancy: f64,
    pub window_days: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashReconciliationBySite {
    pub site_id: String,
    pub site_name: String,
    pub open_sessions: usize,
    pub closed_sessions: usize,
    pub net_over_short: f64,
    pub over_short_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashReconciliationDiscrepancy {
    pub session_id: String,
    pub site_id: String,
    pub site_name: String,
    pub register_name: String,
    pub cashier_name: String,
    pub closed_at: String,
    pub expected_balance: f64,
    pub actual_count: f64,
    pub over_short: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashReconciliationReport {
    pub summary: CashReconciliationSummary,
    pub by_site: Vec<CashReconciliationBySite>,
    pub recent_discrepancies: Vec<CashReconciliationDiscrepancy>,
}

pub fn get_cash_reconciliation(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    limit: usize,
) -> Result<CashReconciliationReport, DbError> {
    let since_iso = (Utc::now() - Duration::days(RECENT_CLOSURE_WINDOW_DAYS))
        .to_rfc3339_opts(SecondsFormat::Millis, true);

    // 1. Open sessions
    let mut open_params = vec![SqlValue::Text(tenant_id.to_string())];
    let open_site_clause = match paired_site_id {
        Some(sid) => {
            open_params.push(SqlValue::Text(sid.to_string()));
            format!(" AND cs.site_id = ?{}", open_params.len())
        }
        None => String::new(),
    };
    let mut open_stmt = conn.prepare(&format!(
        "SELECT cs.site_id, s.name
         FROM cash_sessions cs
         INNER JOIN sites s ON cs.site_id = s.id
         WHERE cs.tenant_id = ?1 AND cs.status = 'open'{open_site_clause}"
    ))?;
    let open_rows: Vec<(String, String)> = open_stmt
        .query_map(params_from_iter(open_params.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // 2. Closed sessions in window
    let mut closed_params = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(since_iso),
    ];
    let closed_site_clause = match paired_site_id {
        Some(sid) => {
            closed_params.push(SqlValue::Text(sid.to_string()));
            format!(" AND cs.site_id = ?{}", closed_params.len())
        }
        None => String::new(),
    };
    struct ClosedRow {
        id: String,
        site_id: String,
        site_name: String,
        register_name: String,
        cashier_name: String,
        expected_balance: f64,
        actual_count: Option<f64>,
        over_short: Option<f64>,
        closed_at: Option<String>,
    }
    let mut closed_stmt = conn.prepare(&format!(
        "SELECT cs.id, cs.site_id, s.name, cs.register_name, u.name,
                cs.expected_balance, cs.actual_count, cs.over_short, cs.closed_at
         FROM cash_sessions cs
         INNER JOIN sites s ON cs.site_id = s.id
         INNER JOIN users u ON cs.cashier_id = u.id
         WHERE cs.tenant_id = ?1
           AND cs.status = 'closed'
           AND cs.closed_at >= ?2{closed_site_clause}"
    ))?;
    let closed_rows: Vec<ClosedRow> = closed_stmt
        .query_map(params_from_iter(closed_params.iter()), |r| {
            Ok(ClosedRow {
                id: r.get(0)?,
                site_id: r.get(1)?,
                site_name: r.get(2)?,
                register_name: r.get(3)?,
                cashier_name: r.get(4)?,
                expected_balance: r.get(5)?,
                actual_count: r.get(6)?,
                over_short: r.get(7)?,
                closed_at: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut review_count = 0usize;
    let mut raw_net_over_short = 0.0_f64;
    let mut raw_largest = 0.0_f64;
    let mut by_site_map: HashMap<String, CashReconciliationBySite> = HashMap::new();

    for (site_id, site_name) in &open_rows {
        let entry =
            by_site_map
                .entry(site_id.clone())
                .or_insert_with(|| CashReconciliationBySite {
                    site_id: site_id.clone(),
                    site_name: site_name.clone(),
                    open_sessions: 0,
                    closed_sessions: 0,
                    net_over_short: 0.0,
                    over_short_count: 0,
                });
        entry.open_sessions += 1;
    }

    let mut recent_discrepancies: Vec<CashReconciliationDiscrepancy> = Vec::new();
    for row in &closed_rows {
        let os = row.over_short.unwrap_or(0.0);
        raw_net_over_short += os;
        if os.abs() > raw_largest {
            raw_largest = os.abs();
        }
        let is_review = os.abs() > CASH_OVER_SHORT_EPSILON;
        if is_review {
            review_count += 1;
            recent_discrepancies.push(CashReconciliationDiscrepancy {
                session_id: row.id.clone(),
                site_id: row.site_id.clone(),
                site_name: row.site_name.clone(),
                register_name: row.register_name.clone(),
                cashier_name: row.cashier_name.clone(),
                closed_at: row.closed_at.clone().unwrap_or_default(),
                expected_balance: row.expected_balance,
                actual_count: row.actual_count.unwrap_or(0.0),
                over_short: os,
            });
        }
        let entry =
            by_site_map
                .entry(row.site_id.clone())
                .or_insert_with(|| CashReconciliationBySite {
                    site_id: row.site_id.clone(),
                    site_name: row.site_name.clone(),
                    open_sessions: 0,
                    closed_sessions: 0,
                    net_over_short: 0.0,
                    over_short_count: 0,
                });
        entry.closed_sessions += 1;
        entry.net_over_short += os;
        if is_review {
            entry.over_short_count += 1;
        }
    }

    let mut by_site: Vec<CashReconciliationBySite> = by_site_map
        .into_values()
        .map(|mut s| {
            s.net_over_short = round_money(s.net_over_short);
            s
        })
        .collect();
    by_site.sort_by_key(|a| a.site_name.to_lowercase());

    recent_discrepancies.sort_by(|a, b| {
        b.over_short
            .abs()
            .partial_cmp(&a.over_short.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    recent_discrepancies.truncate(limit);

    Ok(CashReconciliationReport {
        summary: CashReconciliationSummary {
            open_session_count: open_rows.len(),
            closed_recent_count: closed_rows.len(),
            review_count,
            net_over_short: round_money(raw_net_over_short),
            largest_discrepancy: round_money(raw_largest),
            window_days: RECENT_CLOSURE_WINDOW_DAYS,
        },
        by_site,
        recent_discrepancies,
    })
}

// ============================================================================
// reports.receivables.negativeBalances
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NegativeBalanceSummary {
    pub customer_count: usize,
    pub total_balance: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NegativeBalanceRow {
    pub customer_id: String,
    pub customer_name: String,
    pub customer_tax_id: Option<String>,
    pub balance: f64,
    pub last_entry_at: String,
    pub last_entry_kind: String,
    pub includes_sale_reversal: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NegativeBalancesReport {
    pub summary: NegativeBalanceSummary,
    pub rows: Vec<NegativeBalanceRow>,
}

pub(crate) fn fold_spanish_base(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn list_negative_customer_balances(
    conn: &Connection,
    tenant_id: &str,
    limit: Option<usize>,
) -> Result<NegativeBalancesReport, DbError> {
    struct RawRow {
        customer_id: String,
        customer_name: String,
        customer_tax_id: Option<String>,
        balance_cents: i64,
        last_entry_at: String,
        last_entry_kind: String,
        last_entry_is_reversal: bool,
        includes_sale_reversal: bool,
    }

    let mut stmt = conn.prepare(
        "WITH negative AS (
            SELECT customer_id
            FROM customer_ledger_entries
            WHERE tenant_id = ?1
            GROUP BY customer_id
            HAVING ROUND(SUM(amount), 2) < 0
         ),
         running AS (
            SELECT
                e.customer_id,
                e.kind,
                e.occurred_at,
                (e.kind = 'adjustment' AND e.reference_sale_id IS NOT NULL AND e.amount < 0) AS is_reversal,
                CAST(ROUND(ROUND(SUM(e.amount) OVER (
                    PARTITION BY e.customer_id
                    ORDER BY julianday(e.occurred_at), e.rowid
                    ROWS UNBOUNDED PRECEDING
                ), 2) * 100) AS INTEGER) AS running_cents,
                ROW_NUMBER() OVER (
                    PARTITION BY e.customer_id
                    ORDER BY julianday(e.occurred_at), e.rowid
                ) AS seq,
                COUNT(*) OVER (PARTITION BY e.customer_id) AS entry_count
            FROM customer_ledger_entries e
            JOIN negative n ON n.customer_id = e.customer_id
            WHERE e.tenant_id = ?1
         ),
         ordered AS (
            SELECT
                *,
                LAG(running_cents, 1, 0) OVER (PARTITION BY customer_id ORDER BY seq) AS previous_cents
            FROM running
         ),
         latest AS (
            SELECT * FROM ordered WHERE seq = entry_count AND running_cents < 0
         ),
         run_start AS (
            SELECT o.customer_id, MAX(o.seq) AS start_seq
            FROM ordered o
            JOIN latest l ON l.customer_id = o.customer_id
            WHERE o.running_cents < 0 AND o.previous_cents >= 0
            GROUP BY o.customer_id
         )
         SELECT
            l.customer_id,
            c.name AS customer_name,
            NULLIF(TRIM(c.tax_id), '') AS customer_tax_id,
            l.running_cents AS balance_cents,
            strftime('%Y-%m-%dT%H:%M:%SZ', l.occurred_at) AS last_entry_at,
            l.kind AS last_entry_kind,
            l.is_reversal AS last_entry_is_reversal,
            EXISTS (
                SELECT 1 FROM ordered o
                WHERE o.customer_id = l.customer_id AND o.seq >= r.start_seq AND o.is_reversal
            ) AS includes_sale_reversal
         FROM latest l
         JOIN run_start r ON r.customer_id = l.customer_id
         JOIN customers c ON c.id = l.customer_id AND c.tenant_id = ?1",
    )?;

    let mut raw: Vec<RawRow> = stmt
        .query_map(params![tenant_id], |r| {
            Ok(RawRow {
                customer_id: r.get(0)?,
                customer_name: r.get(1)?,
                customer_tax_id: r.get(2)?,
                balance_cents: r.get(3)?,
                last_entry_at: r.get(4)?,
                last_entry_kind: r.get(5)?,
                last_entry_is_reversal: r.get::<_, i64>(6)? != 0,
                includes_sale_reversal: r.get::<_, i64>(7)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    raw.sort_by(|a, b| {
        a.balance_cents
            .cmp(&b.balance_cents)
            .then_with(|| {
                fold_spanish_base(&a.customer_name).cmp(&fold_spanish_base(&b.customer_name))
            })
            .then_with(|| a.customer_id.cmp(&b.customer_id))
    });

    let customer_count = raw.len();
    let total_cents: i64 = raw.iter().map(|r| r.balance_cents).sum();
    let slice_len = limit.map_or(raw.len(), |l| l.min(raw.len()));

    let rows = raw
        .into_iter()
        .take(slice_len)
        .map(|row| NegativeBalanceRow {
            customer_id: row.customer_id,
            customer_name: row.customer_name,
            customer_tax_id: row.customer_tax_id,
            balance: round_money(row.balance_cents as f64 / 100.0),
            last_entry_at: row.last_entry_at,
            last_entry_kind: if row.last_entry_is_reversal {
                "sale_reversal".to_string()
            } else {
                row.last_entry_kind
            },
            includes_sale_reversal: row.includes_sale_reversal,
        })
        .collect();

    Ok(NegativeBalancesReport {
        summary: NegativeBalanceSummary {
            customer_count,
            total_balance: round_money(total_cents as f64 / 100.0),
        },
        rows,
    })
}

// ============================================================================
// reports.dayClose.{checklist,signoff,signoffMetadata}
// ============================================================================

#[derive(Debug)]
pub enum DayCloseReportError {
    InvalidCalendarDay,
    TenantTimezoneInvalid,
    IntegrityFailed { signoff_id: String, date: String },
    Db(DbError),
}

impl From<DbError> for DayCloseReportError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for DayCloseReportError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseChecklistSession {
    pub id: String,
    pub site_id: String,
    pub register_name: String,
    pub cashier_name: String,
    pub status: &'static str,
    pub closed_at: Option<String>,
    pub counted: bool,
    pub opening_float: f64,
    pub over_short: Option<f64>,
    pub has_difference: bool,
    pub difference_reason: Option<String>,
    pub difference_note: Option<String>,
    pub cashier_closing_note: Option<String>,
    pub cashier_closing_note_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseChecklistDraft {
    pub id: String,
    pub sale_number: String,
    pub label: Option<String>,
    pub total: f64,
    pub suspended_at: String,
    pub carried_over: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseChecklistOutput {
    pub date: String,
    pub sessions: Vec<DayCloseChecklistSession>,
    pub drafts: Vec<DayCloseChecklistDraft>,
}

pub fn compute_day_close_checklist(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
) -> Result<DayCloseChecklistOutput, DayCloseReportError> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| DayCloseReportError::InvalidCalendarDay)?;
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tz = parse_supported_timezone(&locale.timezone)
        .ok_or(DayCloseReportError::TenantTimezoneInvalid)?;
    let window =
        resolve_utc_day_window(day, tz).ok_or(DayCloseReportError::TenantTimezoneInvalid)?;

    let mut sess_stmt = conn.prepare(
        "SELECT
            cs.id, cs.site_id, cs.status, cs.register_name, u.name,
            cs.closed_at, cs.actual_count, cs.opening_float, cs.over_short,
            cs.difference_reason, cs.difference_note,
            cs.cashier_closing_note, cs.cashier_closing_note_at
         FROM cash_sessions cs
         INNER JOIN users u ON u.id = cs.cashier_id
         WHERE (cs.tenant_id = ?1 AND cs.status = 'closed' AND cs.closed_at >= ?2 AND cs.closed_at < ?3)
            OR (cs.tenant_id = ?1 AND cs.opened_at < ?3 AND (cs.closed_at IS NULL OR cs.closed_at >= ?3))
         ORDER BY cs.opened_at ASC",
    )?;
    let sessions: Vec<DayCloseChecklistSession> = sess_stmt
        .query_map(
            params![tenant_id, window.start_iso, window.end_exclusive_iso],
            |r| {
                let status: String = r.get(2)?;
                let closed_at: Option<String> = r.get(5)?;
                let actual_count: Option<f64> = r.get(6)?;
                let over_short: Option<f64> = r.get(8)?;
                let difference_reason: Option<String> = r.get(9)?;
                let difference_note: Option<String> = r.get(10)?;
                let cashier_closing_note: Option<String> = r.get(11)?;
                let cashier_closing_note_at: Option<String> = r.get(12)?;

                let closed_in_window = status == "closed"
                    && closed_at
                        .as_deref()
                        .is_some_and(|c| c < window.end_exclusive_iso.as_str());
                let has_diff = closed_in_window
                    && over_short.is_some_and(|v| v.abs() > CASH_OVER_SHORT_EPSILON);

                Ok(DayCloseChecklistSession {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    register_name: r.get(3)?,
                    cashier_name: r.get(4)?,
                    status: if closed_in_window { "closed" } else { "open" },
                    closed_at: if closed_in_window { closed_at } else { None },
                    counted: closed_in_window && actual_count.is_some(),
                    opening_float: r.get(7)?,
                    over_short: if closed_in_window { over_short } else { None },
                    has_difference: has_diff,
                    difference_reason: if closed_in_window {
                        difference_reason
                    } else {
                        None
                    },
                    difference_note: if closed_in_window {
                        difference_note
                    } else {
                        None
                    },
                    cashier_closing_note: if closed_in_window {
                        cashier_closing_note
                    } else {
                        None
                    },
                    cashier_closing_note_at: if closed_in_window {
                        cashier_closing_note_at
                    } else {
                        None
                    },
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut draft_stmt = conn.prepare(
        "SELECT
            id, sale_number, suspended_label, total, suspended_at,
            ((carried_over_at IS NOT NULL AND carried_over_at >= suspended_at) AND carried_over_at >= ?2) AS carried_over
         FROM sales
         WHERE tenant_id = ?1
           AND status = 'draft'
           AND suspended_at IS NOT NULL
           AND table_id IS NULL
           AND suspended_at < ?3
         ORDER BY suspended_at ASC",
    )?;
    let drafts: Vec<DayCloseChecklistDraft> = draft_stmt
        .query_map(
            params![tenant_id, window.start_iso, window.end_exclusive_iso],
            |r| {
                Ok(DayCloseChecklistDraft {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    label: r.get(2)?,
                    total: r.get(3)?,
                    suspended_at: r.get(4)?,
                    carried_over: r.get::<_, i64>(5)? != 0,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(DayCloseChecklistOutput {
        date: date.to_string(),
        sessions,
        drafts,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayClosePdfArtifactOutput {
    pub id: String,
    pub renderer_version: i64,
    pub locale: String,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub payload_hash: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSignerDto {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSignoffMetadataOutput {
    pub id: String,
    pub date: String,
    pub schema_version: i64,
    pub time_zone: String,
    pub currency_code: String,
    pub report_hash: String,
    pub signed_at: String,
    pub signed_by: DayCloseSignerDto,
    pub pdf: Option<DayClosePdfArtifactOutput>,
    pub signature_method: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSignoffOutput {
    #[serde(flatten)]
    pub metadata: DayCloseSignoffMetadataOutput,
    pub report: Value,
    pub signature_path: Option<String>,
}

pub fn get_day_close_signoff(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
) -> Result<Option<DayCloseSignoffOutput>, DayCloseReportError> {
    struct SignoffRow {
        id: String,
        business_date: String,
        schema_version: i64,
        time_zone: String,
        currency_code: String,
        report_snapshot_raw: String,
        report_hash: String,
        signed_by_user_id: String,
        signed_by_name: String,
        signed_at: String,
        signature_method: String,
        signature_path: Option<String>,
        artifact_id: Option<String>,
        artifact_renderer_version: Option<i64>,
        artifact_locale: Option<String>,
        artifact_filename: Option<String>,
        artifact_mime_type: Option<String>,
        artifact_byte_size: Option<i64>,
        artifact_payload_hash: Option<String>,
        artifact_report_hash: Option<String>,
        artifact_payload: Option<Vec<u8>>,
        artifact_created_at: Option<String>,
    }

    let row = conn
        .query_row(
            "SELECT
                s.id, s.business_date, s.schema_version, s.time_zone, s.currency_code,
                s.report_snapshot, s.report_hash, s.signed_by_user_id, s.signed_by_name,
                s.signed_at, s.signature_method, s.signature_path,
                a.id, a.renderer_version, a.locale, a.filename, a.mime_type,
                a.byte_size, a.payload_hash, a.report_hash, a.payload, a.created_at
             FROM day_close_signoffs s
             LEFT JOIN day_close_artifacts a
               ON a.tenant_id = s.tenant_id AND a.signoff_id = s.id
             WHERE s.tenant_id = ?1 AND s.business_date = ?2
             LIMIT 1",
            params![tenant_id, date],
            |r| {
                Ok(SignoffRow {
                    id: r.get(0)?,
                    business_date: r.get(1)?,
                    schema_version: r.get(2)?,
                    time_zone: r.get(3)?,
                    currency_code: r.get(4)?,
                    report_snapshot_raw: r.get(5)?,
                    report_hash: r.get(6)?,
                    signed_by_user_id: r.get(7)?,
                    signed_by_name: r.get(8)?,
                    signed_at: r.get(9)?,
                    signature_method: r.get(10)?,
                    signature_path: r.get(11)?,
                    artifact_id: r.get(12)?,
                    artifact_renderer_version: r.get(13)?,
                    artifact_locale: r.get(14)?,
                    artifact_filename: r.get(15)?,
                    artifact_mime_type: r.get(16)?,
                    artifact_byte_size: r.get(17)?,
                    artifact_payload_hash: r.get(18)?,
                    artifact_report_hash: r.get(19)?,
                    artifact_payload: r.get(20)?,
                    artifact_created_at: r.get(21)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        return Ok(None);
    };

    let integrity_err = || DayCloseReportError::IntegrityFailed {
        signoff_id: row.id.clone(),
        date: row.business_date.clone(),
    };

    if row.schema_version != DAY_CLOSE_SIGNOFF_SCHEMA_VERSION {
        return Err(integrity_err());
    }

    let report_snapshot: Value =
        serde_json::from_str(&row.report_snapshot_raw).map_err(|_| integrity_err())?;
    if !report_snapshot.is_object() {
        return Err(integrity_err());
    }
    if hash_canonical_input(&report_snapshot) != row.report_hash {
        return Err(integrity_err());
    }

    let snap_date = report_snapshot.get("date").and_then(Value::as_str);
    let snap_tz = report_snapshot.get("timeZone").and_then(Value::as_str);
    let snap_curr = report_snapshot.get("currencyCode").and_then(Value::as_str);
    if snap_date != Some(row.business_date.as_str())
        || snap_tz != Some(row.time_zone.as_str())
        || snap_curr != Some(row.currency_code.as_str())
    {
        return Err(integrity_err());
    }

    let all_artifact_none = row.artifact_id.is_none()
        && row.artifact_renderer_version.is_none()
        && row.artifact_locale.is_none()
        && row.artifact_filename.is_none()
        && row.artifact_mime_type.is_none()
        && row.artifact_byte_size.is_none()
        && row.artifact_payload_hash.is_none()
        && row.artifact_report_hash.is_none()
        && row.artifact_payload.is_none()
        && row.artifact_created_at.is_none();

    let pdf = if all_artifact_none {
        None
    } else {
        let (
            Some(aid),
            Some(rv),
            Some(loc),
            Some(fname),
            Some(mime),
            Some(bsize),
            Some(phash),
            Some(rhash),
            Some(payload),
            Some(cat),
        ) = (
            row.artifact_id,
            row.artifact_renderer_version,
            row.artifact_locale,
            row.artifact_filename,
            row.artifact_mime_type,
            row.artifact_byte_size,
            row.artifact_payload_hash,
            row.artifact_report_hash,
            row.artifact_payload,
            row.artifact_created_at,
        )
        else {
            return Err(integrity_err());
        };
        if rv != DAY_CLOSE_PDF_RENDERER_VERSION
            || mime != DAY_CLOSE_PDF_MIME_TYPE
            || rhash != row.report_hash
            || bsize <= 0
            || payload.len() as i64 != bsize
            || hex::encode(Sha256::digest(&payload)) != phash
        {
            return Err(integrity_err());
        }
        Some(DayClosePdfArtifactOutput {
            id: aid,
            renderer_version: DAY_CLOSE_PDF_RENDERER_VERSION,
            locale: loc,
            filename: fname,
            mime_type: mime,
            byte_size: bsize,
            payload_hash: phash,
            created_at: cat,
        })
    };

    Ok(Some(DayCloseSignoffOutput {
        metadata: DayCloseSignoffMetadataOutput {
            id: row.id,
            date: row.business_date,
            schema_version: DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
            time_zone: row.time_zone,
            currency_code: row.currency_code,
            report_hash: row.report_hash,
            signed_at: row.signed_at,
            signed_by: DayCloseSignerDto {
                id: row.signed_by_user_id,
                name: row.signed_by_name,
            },
            pdf,
            signature_method: row.signature_method,
        },
        report: report_snapshot,
        signature_path: row.signature_path,
    }))
}

// ============================================================================
// reports.fiscal.{listIntents,list}
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalIntentListItem {
    pub id: String,
    pub source: String,
    pub source_id: String,
    pub sale_id: String,
    pub sale_number: String,
    pub kind: String,
    pub status: String,
    pub attempts: i64,
    pub created_at: String,
    pub updated_at: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListFiscalIntentsResponse {
    pub items: Vec<FiscalIntentListItem>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

fn safe_fiscal_intent_reason(raw_json: Option<&str>) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw_json?).ok()?;
    let obj = parsed.as_object()?;
    let text = obj
        .get("reason")
        .and_then(Value::as_str)
        .or_else(|| obj.get("code").and_then(Value::as_str))?;
    Some(text.chars().take(120).collect())
}

pub fn list_fiscal_emission_intents(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<ListFiscalIntentsResponse, DbError> {
    let mut params_vec: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    let mut clauses = vec!["fei.tenant_id = ?1".to_string()];

    if let Some(st) = status {
        params_vec.push(SqlValue::Text(st.to_string()));
        clauses.push(format!("fei.status = ?{}", params_vec.len()));
    } else {
        clauses.push(
            "fei.status IN ('queued', 'materializing', 'blocked', 'retrying', 'dead_letter')"
                .to_string(),
        );
    }

    let paired_join = if let Some(psid) = paired_site_id {
        params_vec.push(SqlValue::Text(psid.to_string()));
        clauses.push(format!("cs.site_id = ?{}", params_vec.len()));
        " INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1"
    } else {
        ""
    };

    let where_sql = clauses.join(" AND ");
    let total_sql = if paired_site_id.is_some() {
        format!(
            "SELECT count(*)
             FROM fiscal_emission_intents fei
             INNER JOIN sales s ON s.id = fei.sale_id AND s.tenant_id = fei.tenant_id
             {paired_join}
             WHERE {where_sql}"
        )
    } else {
        format!("SELECT count(*) FROM fiscal_emission_intents fei WHERE {where_sql}")
    };
    let total: i64 = conn.query_row(&total_sql, params_from_iter(params_vec.iter()), |r| {
        r.get(0)
    })?;

    let mut list_params = params_vec;
    list_params.push(SqlValue::Integer(limit));
    let lim_idx = list_params.len();
    list_params.push(SqlValue::Integer(offset));
    let off_idx = list_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            fei.id, fei.source, fei.source_id, fei.sale_id, s.sale_number,
            fei.kind, fei.status, fei.attempts, fei.last_error,
            fei.created_at, fei.updated_at
         FROM fiscal_emission_intents fei
         INNER JOIN sales s ON s.id = fei.sale_id AND s.tenant_id = fei.tenant_id
         {paired_join}
         WHERE {where_sql}
         ORDER BY fei.created_at DESC, fei.id DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;
    let items = stmt
        .query_map(params_from_iter(list_params.iter()), |r| {
            let last_error: Option<String> = r.get(8)?;
            Ok(FiscalIntentListItem {
                id: r.get(0)?,
                source: r.get(1)?,
                source_id: r.get(2)?,
                sale_id: r.get(3)?,
                sale_number: r.get(4)?,
                kind: r.get(5)?,
                status: r.get(6)?,
                attempts: r.get(7)?,
                reason: safe_fiscal_intent_reason(last_error.as_deref()),
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ListFiscalIntentsResponse {
        items,
        total,
        limit,
        offset,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalContingencySummary {
    pub type_code: &'static str,
    pub cause: &'static str,
    pub started_at: String,
    pub service_restored_at: Option<String>,
    pub deadline_at: Option<String>,
    pub is_expired: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalDocumentListItem {
    pub id: String,
    pub source: String,
    pub source_id: String,
    pub kind: String,
    pub document_number: String,
    pub ordinary_document_number: Option<String>,
    pub consecutive: i64,
    pub cufe: String,
    pub status: String,
    pub buyer_tax_id: String,
    pub buyer_tax_id_type_code: String,
    pub buyer_name: String,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total_amount: f64,
    pub currency_code: String,
    pub emitted_at: String,
    pub provider_id: Option<String>,
    pub retries: i64,
    pub resolution_number: String,
    pub xml_ref: bool,
    pub maturity: &'static str,
    pub contingency: Option<FiscalContingencySummary>,
}

#[derive(Debug, Clone)]
pub struct ListFiscalDocumentsInput {
    pub limit: i64,
    pub offset: i64,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub source: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListFiscalDocumentsResponse {
    pub items: Vec<FiscalDocumentListItem>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

pub(crate) fn maturity_for_provider(provider_id: Option<&str>) -> &'static str {
    match provider_id {
        Some("dian-co-direct" | "cfdi-mx" | "sii-cl") => "draft",
        _ => "mock",
    }
}

pub(crate) fn parse_contingency_summary(
    status: &str,
    emitted_at: &str,
    provider_response_raw: Option<&str>,
) -> Option<FiscalContingencySummary> {
    let parsed: Value = serde_json::from_str(provider_response_raw?).ok()?;
    let obj = parsed.as_object()?;
    let raw_type = obj.get("contingencyType").and_then(Value::as_str)?;
    if !matches!(raw_type, "03" | "04" | "08") {
        return None;
    }
    let cause = match obj.get("contingencyCause").and_then(Value::as_str) {
        Some("issuer_outage") => "issuer_outage",
        Some("dian_outage") => "dian_outage",
        _ => "unknown",
    };
    let read_text = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let started_at = read_text("contingencyStartedAt").unwrap_or_else(|| emitted_at.to_string());
    let service_restored_at = read_text("serviceRestoredAt");

    let deadline_dt: Option<DateTime<Utc>> = service_restored_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .or_else(|| DateTime::parse_from_rfc3339(&started_at).ok())
        .map(|dt| dt.with_timezone(&Utc) + Duration::hours(DIAN_CONTINGENCY_WINDOW_HOURS));

    let deadline_at = deadline_dt.map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true));
    let is_expired = status == "contingency"
        && service_restored_at.is_some()
        && deadline_dt.is_some_and(|dl| dl < Utc::now());

    let type_code = match (raw_type, cause) {
        ("08", "unknown") => "legacy_08",
        ("03", _) => "03",
        ("04", _) => "04",
        _ => "08",
    };

    Some(FiscalContingencySummary {
        type_code,
        cause,
        started_at,
        service_restored_at,
        deadline_at,
        is_expired,
    })
}

pub fn list_fiscal_documents(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListFiscalDocumentsInput,
) -> Result<ListFiscalDocumentsResponse, DbError> {
    let mut params_vec = vec![SqlValue::Text(tenant_id.to_string())];
    let mut clauses = vec!["fd.tenant_id = ?1".to_string()];

    if let Some(ref k) = input.kind {
        params_vec.push(SqlValue::Text(k.clone()));
        clauses.push(format!("fd.kind = ?{}", params_vec.len()));
    }
    if let Some(ref s) = input.status {
        params_vec.push(SqlValue::Text(s.clone()));
        clauses.push(format!("fd.status = ?{}", params_vec.len()));
    }
    if let Some(ref src) = input.source {
        params_vec.push(SqlValue::Text(src.clone()));
        clauses.push(format!("fd.source = ?{}", params_vec.len()));
    }
    if let Some(ref from) = input.from_date {
        params_vec.push(SqlValue::Text(from.clone()));
        clauses.push(format!("fd.emitted_at >= ?{}", params_vec.len()));
    }
    if let Some(ref to) = input.to_date {
        params_vec.push(SqlValue::Text(to.clone()));
        clauses.push(format!("fd.emitted_at <= ?{}", params_vec.len()));
    }
    if let Some(psid) = paired_site_id {
        params_vec.push(SqlValue::Text(psid.to_string()));
        clauses.push(format!("fnr.site_id = ?{}", params_vec.len()));
    }

    let where_sql = clauses.join(" AND ");
    let total: i64 = conn.query_row(
        &format!(
            "SELECT count(*)
             FROM fiscal_documents fd
             INNER JOIN fiscal_numbering_resolutions fnr
               ON fnr.id = fd.resolution_id AND fnr.tenant_id = ?1
             WHERE {where_sql}"
        ),
        params_from_iter(params_vec.iter()),
        |r| r.get(0),
    )?;

    let mut list_params = params_vec;
    list_params.push(SqlValue::Integer(input.limit));
    let lim_idx = list_params.len();
    list_params.push(SqlValue::Integer(input.offset));
    let off_idx = list_params.len();

    let ordinary_num_sql = "NULLIF((
        SELECT json_extract(fo.payload, '$.adapterInput.resolution.documentNumber')
        FROM fiscal_outbox fo
        WHERE fo.fiscal_document_id = fd.id AND fo.tenant_id = fd.tenant_id
        ORDER BY fo.created_at
        LIMIT 1
    ), fd.document_number)";

    let mut stmt = conn.prepare(&format!(
        "SELECT
            fd.id, fd.source, fd.source_id, fd.kind, fd.document_number,
            {ordinary_num_sql} AS ordinary_document_number,
            fd.consecutive, fd.cufe, fd.status,
            fd.buyer_tax_id, fd.buyer_tax_id_type_code, fd.buyer_name,
            fd.subtotal, fd.tax_amount, fd.total_amount, fd.currency_code,
            fd.emitted_at, fd.provider_id, fd.provider_response, fd.retries,
            CASE WHEN {ordinary_num_sql} IS NULL
                 THEN fnr.resolution_number
                 ELSE COALESCE(json_extract(fd.provider_response, '$.contingencyResolutionNumber'), fnr.resolution_number)
            END AS resolution_number,
            (fd.xml_ref IS NOT NULL) AS xml_ref
         FROM fiscal_documents fd
         INNER JOIN fiscal_numbering_resolutions fnr
           ON fnr.id = fd.resolution_id AND fnr.tenant_id = ?1
         WHERE {where_sql}
         ORDER BY fd.emitted_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let items = stmt
        .query_map(params_from_iter(list_params.iter()), |r| {
            let status: String = r.get(8)?;
            let emitted_at: String = r.get(16)?;
            let provider_id: Option<String> = r.get(17)?;
            let provider_response: Option<String> = r.get(18)?;
            let maturity = maturity_for_provider(provider_id.as_deref());
            let contingency =
                parse_contingency_summary(&status, &emitted_at, provider_response.as_deref());
            Ok(FiscalDocumentListItem {
                id: r.get(0)?,
                source: r.get(1)?,
                source_id: r.get(2)?,
                kind: r.get(3)?,
                document_number: r.get(4)?,
                ordinary_document_number: r.get(5)?,
                consecutive: r.get(6)?,
                cufe: r.get(7)?,
                status,
                buyer_tax_id: r.get(9)?,
                buyer_tax_id_type_code: r.get(10)?,
                buyer_name: r.get(11)?,
                subtotal: r.get(12)?,
                tax_amount: r.get(13)?,
                total_amount: r.get(14)?,
                currency_code: r.get(15)?,
                emitted_at,
                provider_id,
                retries: r.get(19)?,
                resolution_number: r.get(20)?,
                xml_ref: r.get::<_, i64>(21)? != 0,
                maturity,
                contingency,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ListFiscalDocumentsResponse {
        items,
        total,
        limit: input.limit,
        offset: input.offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fiscal_contingency_and_provider_maturity() {
        assert_eq!(maturity_for_provider(Some("dian-co-direct")), "draft");
        assert_eq!(maturity_for_provider(Some("cfdi-mx")), "draft");
        assert_eq!(maturity_for_provider(Some("sii-cl")), "draft");
        assert_eq!(maturity_for_provider(Some("mock-co")), "mock");
        assert_eq!(maturity_for_provider(None), "mock");

        let c = parse_contingency_summary(
            "contingency",
            "2026-05-01T10:00:00.000Z",
            Some(r#"{"contingencyType":"08","contingencyCause":"unknown"}"#),
        )
        .expect("legacy 08 contingency");
        assert_eq!(c.type_code, "legacy_08");
        assert_eq!(c.cause, "unknown");
        assert_eq!(c.deadline_at.as_deref(), Some("2026-05-03T10:00:00.000Z"));
        assert!(!c.is_expired);
    }

    #[test]
    fn folds_spanish_diacritics_for_receivables_sorting() {
        assert_eq!(fold_spanish_base("Álvarez"), "alvarez");
        assert!(fold_spanish_base("Ángel") < fold_spanish_base("Beatriz"));
    }
}
