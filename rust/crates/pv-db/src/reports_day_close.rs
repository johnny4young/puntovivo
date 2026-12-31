//! Comprehensive day-close preview, anomaly detection, immutable sign-off,
//! and pure-Rust A4 PDF evidence generator.
//! Mirrors `packages/server/src/services/reports/comprehensive-day-close.ts`,
//! `packages/server/src/services/reports/day-close-signoff.ts`,
//! `packages/server/src/services/reports/day-close-pdf.ts`, and
//! `packages/server/src/services/ai/anomalyDetection/*`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, SecondsFormat, Timelike, Utc};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::currency_format::{CurrencyStyle, currency_style};
use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::idempotency::hash_canonical_input;
use crate::locale::{ResolvedLocale, resolve_tenant_locale};
use crate::money::round_money;
use crate::reports::{DayClosePdfArtifactOutput, DayCloseSignerDto, DayCloseSignoffMetadataOutput};
use crate::{DbError, nanoid_21, now_iso_utc};

const CASH_OVER_SHORT_EPSILON: f64 = 0.009;
const PAYMENT_SUM_EPSILON: f64 = 0.01;
const ANOMALY_BASELINE_DAYS: i64 = 30;
const DAY_CLOSE_SIGNOFF_SCHEMA_VERSION: i64 = 1;
const DAY_CLOSE_PDF_RENDERER_VERSION: i64 = 1;
const DAY_CLOSE_PDF_MIME_TYPE: &str = "application/pdf";
const MAX_DAY_CLOSE_PDF_BYTES: usize = 2 * 1024 * 1024;

const MAHALANOBIS_THRESHOLD: f64 = 3.0;
const HIGH_SEVERITY_THRESHOLD: f64 = 4.5;
const MIN_SAMPLE_SIZE: usize = 5;
const REFUND_TOP_K: usize = 10;
const MIN_NOSALE_DURATION_MS: f64 = 30.0 * 60.0 * 1000.0;
const MIN_PERSONAL_HOURS: usize = 5;
const LOO_EXTREME_DISTANCE: f64 = 99.0;

const DEPOSIT_AUDIT_ACTION: &str = "sale_payment.transfer_manual_confirmed";
const RESOLUTION_AUDIT_ACTION: &str = "sale_payment.transfer_reconciliation_resolved";

#[derive(Debug)]
pub enum DayCloseActionError {
    InvalidCalendarDay,
    TenantTimezoneInvalid,
    FutureDate {
        date: String,
        time_zone: String,
    },
    AlreadySigned {
        date: String,
        signoff_id: Option<String>,
    },
    SignerNotFound,
    NotReady {
        date: String,
        blockers: Vec<String>,
    },
    Internal(String),
    Db(DbError),
}

impl From<DbError> for DayCloseActionError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for DayCloseActionError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// Output DTOs (exact parity with `comprehensiveDayCloseReportOutput`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseWindowDto {
    pub start: String,
    pub end_exclusive: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseSalesDto {
    pub count: i64,
    pub subtotal: f64,
    pub discounts: f64,
    pub taxes: f64,
    pub tips: f64,
    pub service_charges: f64,
    pub gross_revenue: f64,
    pub refund_amount: f64,
    pub net_revenue: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayClosePaymentDto {
    pub method: String,
    pub amount: f64,
    pub transaction_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotAppliedDepositBucketDto {
    pub count: usize,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotAppliedByReasonDto {
    pub tender_rejected: NotAppliedDepositBucketDto,
    pub tender_cancelled: NotAppliedDepositBucketDto,
    pub other: NotAppliedDepositBucketDto,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotAppliedDepositsDto {
    pub count: usize,
    pub amount: f64,
    pub by_reason: NotAppliedByReasonDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferStatusCountsDto {
    pub pending: usize,
    pub customer_reported: usize,
    pub manual_confirmed: usize,
    pub provider_confirmed: usize,
    pub rejected: usize,
    pub needs_reconciliation: usize,
    pub cancelled: usize,
    pub legacy: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDestinationSummaryDto {
    pub destination_id: Option<String>,
    pub label: Option<String>,
    pub kind: Option<String>,
    pub confirmed: f64,
    pub pending: f64,
    pub count: usize,
    pub references: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferConfirmationsDto {
    pub sale_total: f64,
    pub reported: f64,
    pub confirmed: f64,
    pub pending: f64,
    pub rejected: f64,
    pub legacy: f64,
    pub superseded: f64,
    pub unapplied: f64,
    pub shortfall_accepted: f64,
    pub not_applied: NotAppliedDepositsDto,
    pub by_status: TransferStatusCountsDto,
    pub destinations: Vec<TransferDestinationSummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseCashierNoteDto {
    pub session_id: String,
    pub register_name: String,
    pub cashier_name: Option<String>,
    pub over_short: f64,
    pub note: String,
    pub recorded_at: String,
    pub difference_reason: Option<String>,
    pub difference_note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseCashDto {
    pub closed_sessions: usize,
    pub open_sessions: usize,
    pub expected: f64,
    pub counted: f64,
    pub over_short: f64,
    pub balanced_sessions: usize,
    pub discrepancy_sessions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cashier_notes: Option<Vec<DayCloseCashierNoteDto>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FiscalStatusCountsDto {
    pub pending: i64,
    pub sent: i64,
    pub accepted: i64,
    pub rejected: i64,
    pub contingency: i64,
    pub voided: i64,
    pub notified_correction: i64,
    pub partial_send: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseFiscalDto {
    pub total: i64,
    pub total_amount: f64,
    pub by_status: FiscalStatusCountsDto,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseEventSummaryDto {
    pub count: i64,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseAdjustmentsDto {
    pub voids: DayCloseEventSummaryDto,
    pub refunds: DayCloseEventSummaryDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discards: Option<DayCloseEventSummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyKindCountsDto {
    pub tickets_per_hour_spike: usize,
    pub void_rate: usize,
    pub refund_amount: usize,
    pub no_sale_sessions: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseAnomaliesDto {
    pub total: usize,
    pub high: usize,
    pub medium: usize,
    pub by_kind: AnomalyKindCountsDto,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseCapabilitiesDto {
    pub commissions: &'static str,
    pub waste: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayCloseReadinessDto {
    pub ready_to_sign: bool,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComprehensiveDayCloseReport {
    pub date: String,
    pub time_zone: String,
    pub currency_code: String,
    pub generated_at: String,
    pub window: DayCloseWindowDto,
    pub sales: DayCloseSalesDto,
    pub payments: Vec<DayClosePaymentDto>,
    pub transfer_confirmations: TransferConfirmationsDto,
    pub cash: DayCloseCashDto,
    pub fiscal: DayCloseFiscalDto,
    pub adjustments: DayCloseAdjustmentsDto,
    pub anomalies: DayCloseAnomaliesDto,
    pub capabilities: DayCloseCapabilitiesDto,
    pub readiness: DayCloseReadinessDto,
}

// ============================================================================
// Transfer deposit & confirmation evidence helpers
// ============================================================================

struct DepositRow {
    id: String,
    created_at: String,
    resource_id: Option<String>,
    after: Option<String>,
}

#[derive(Clone)]
struct ParsedMovement {
    id: String,
    created_at: String,
    sale_payment_id: String,
    verified_amount: f64,
    not_applied_reason: Option<String>,
    surplus_amount: f64,
}

fn parse_movement(row: &DepositRow) -> Option<ParsedMovement> {
    let val: Value = serde_json::from_str(row.after.as_deref()?).ok()?;
    let obj = val.as_object()?;
    let sale_payment_id = obj
        .get("salePaymentId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let verified = obj.get("verifiedAmount").and_then(Value::as_f64)?;
    if !verified.is_finite() {
        return None;
    }
    let verified_amount = round_money(verified);
    if verified_amount <= 0.0 {
        return None;
    }
    let not_applied_reason = obj
        .get("notAppliedReason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let surplus_amount = obj
        .get("surplusAmount")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(round_money)
        .unwrap_or(0.0);
    Some(ParsedMovement {
        id: row.id.clone(),
        created_at: row.created_at.clone(),
        sale_payment_id,
        verified_amount,
        not_applied_reason,
        surplus_amount,
    })
}

fn compare_movements(a: &ParsedMovement, b: &ParsedMovement) -> Ordering {
    let a_ms = DateTime::parse_from_rfc3339(&a.created_at)
        .ok()
        .map(|d| d.timestamp_millis());
    let b_ms = DateTime::parse_from_rfc3339(&b.created_at)
        .ok()
        .map(|d| d.timestamp_millis());
    if let (Some(am), Some(bm)) = (a_ms, b_ms)
        && am != bm
    {
        return am.cmp(&bm);
    }
    a.created_at
        .cmp(&b.created_at)
        .then_with(|| a.id.cmp(&b.id))
}

fn summarize_applied_deposits(tender_amount: f64, deposits: &[f64]) -> f64 {
    let target_cents = (round_money(tender_amount) * 100.0).round() as i64;
    if target_cents <= 0 {
        return 0.0;
    }
    let mut received_cents: i64 = 0;
    for &d in deposits {
        if d.is_finite() && d > 0.0 {
            let c = (round_money(d) * 100.0).round() as i64;
            if c > 0 {
                received_cents += c;
            }
        }
    }
    received_cents.min(target_cents) as f64 / 100.0
}

struct ResolutionEffects {
    voided_deposit_ids: HashSet<String>,
    surplus_resolved_tender_ids: HashSet<String>,
    accepted_shortfall_received: HashMap<String, f64>,
}

fn read_resolution_effects(
    conn: &Connection,
    tenant_id: &str,
    sale_ids: &[String],
    before: &str,
) -> Result<ResolutionEffects, DbError> {
    let mut effects = ResolutionEffects {
        voided_deposit_ids: HashSet::new(),
        surplus_resolved_tender_ids: HashSet::new(),
        accepted_shortfall_received: HashMap::new(),
    };
    const CHUNK: usize = 450;
    for chunk in sale_ids.chunks(CHUNK) {
        let ph: Vec<String> = (0..chunk.len()).map(|i| format!("?{}", i + 4)).collect();
        let mut p = Vec::with_capacity(chunk.len() + 3);
        p.push(SqlValue::Text(tenant_id.to_string()));
        p.push(SqlValue::Text(RESOLUTION_AUDIT_ACTION.to_string()));
        p.push(SqlValue::Text(before.to_string()));
        for id in chunk {
            p.push(SqlValue::Text(id.clone()));
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT after FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2 AND resource_type = 'sale'
               AND created_at < ?3 AND resource_id IN ({})",
            ph.join(",")
        ))?;
        for row in stmt.query_map(params_from_iter(p.iter()), |r| {
            r.get::<_, Option<String>>(0)
        })? {
            let Some(raw) = row? else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(obj) = val.as_object() else {
                continue;
            };
            let Some(sale_payment_id) = obj
                .get("salePaymentId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(resolution) = obj.get("resolution").and_then(Value::as_str) else {
                continue;
            };
            let Some(new_status) = obj.get("newStatus").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(
                new_status,
                "pending"
                    | "customer_reported"
                    | "manual_confirmed"
                    | "provider_confirmed"
                    | "rejected"
                    | "needs_reconciliation"
                    | "cancelled"
            ) {
                continue;
            }
            match resolution {
                "void_deposit" => {
                    if let Some(vid) = obj
                        .get("voidedAuditLogId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        effects.voided_deposit_ids.insert(vid.to_string());
                    }
                }
                "surplus_refunded" | "surplus_kept" => {
                    effects
                        .surplus_resolved_tender_ids
                        .insert(sale_payment_id.to_string());
                }
                "accept_shortfall" => {
                    let sf = obj
                        .get("shortfallAcceptedAmount")
                        .and_then(Value::as_f64)
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(0.0);
                    if sf > 0.0 {
                        let applied = obj
                            .get("appliedAmount")
                            .and_then(Value::as_f64)
                            .filter(|v| v.is_finite() && *v >= 0.0)
                            .map(round_money)
                            .unwrap_or(0.0);
                        effects
                            .accepted_shortfall_received
                            .insert(sale_payment_id.to_string(), applied);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(effects)
}

// ============================================================================
// Statistical local anomaly detection (4 detectors, 30-day rolling baseline)
// ============================================================================

struct AnomalyAlert {
    kind: &'static str,
    cashier_id: Option<String>,
    severity: &'static str,
    observed: f64,
    baseline_mean: f64,
    baseline_std_dev: f64,
    distance: f64,
    occurred_at: String,
    evidence_ref: Option<String>,
}

fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        0.0
    } else {
        xs.iter().sum::<f64>() / xs.len() as f64
    }
}

fn std_dev(xs: &[f64], m: f64) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let acc: f64 = xs.iter().map(|x| (x - m).powi(2)).sum();
    (acc / (xs.len() - 1) as f64).sqrt()
}

fn z_score(value: f64, m: f64, sd: f64) -> f64 {
    if sd == 0.0 { 0.0 } else { (value - m) / sd }
}

fn leave_one_out_z_score(idx: usize, pop: &[f64]) -> f64 {
    if pop.len() < 2 || idx >= pop.len() {
        return 0.0;
    }
    let others: Vec<f64> = pop
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != idx)
        .map(|(_, &v)| v)
        .collect();
    let m = mean(&others);
    let sd = std_dev(&others, m);
    let val = pop[idx];
    if sd == 0.0 {
        if (val - m).abs() < f64::EPSILON {
            0.0
        } else {
            LOO_EXTREME_DISTANCE
        }
    } else {
        (val - m) / sd
    }
}

fn severity_from_distance(distance: f64) -> Option<&'static str> {
    let abs = distance.abs();
    if abs < MAHALANOBIS_THRESHOLD {
        None
    } else if abs >= HIGH_SEVERITY_THRESHOLD {
        Some("high")
    } else {
        Some("medium")
    }
}

fn snooze_key(kind: &str, cashier_id: Option<&str>, evidence_ref: Option<&str>) -> String {
    format!(
        "{kind}|{}|{}",
        cashier_id.unwrap_or(""),
        evidence_ref.unwrap_or("")
    )
}

fn detect_anomalies_for_window(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_iso: &str,
    now_iso: &str,
) -> Result<Vec<AnomalyAlert>, DbError> {
    let mut all_alerts: Vec<AnomalyAlert> = Vec::new();

    // 1. Tickets per hour spikes
    {
        let mut stmt = conn.prepare(
            "SELECT created_by, substr(created_at, 1, 13) AS hour_bucket, count(*)
             FROM sales
             WHERE tenant_id = ?1 AND status = 'completed'
               AND created_at >= ?2 AND created_at <= ?3
             GROUP BY created_by, substr(created_at, 1, 13)",
        )?;
        let mut by_cashier: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        for row in stmt.query_map(params![tenant_id, from_iso, to_iso], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as f64,
            ))
        })? {
            let (cid, bucket, cnt) = row?;
            if let Some(cashier_id) = cid
                && !cashier_id.is_empty()
            {
                by_cashier
                    .entry(cashier_id)
                    .or_default()
                    .push((bucket, cnt));
            }
        }
        for (cashier_id, counts) in by_cashier {
            if counts.len() < MIN_PERSONAL_HOURS {
                continue;
            }
            let values: Vec<f64> = counts.iter().map(|(_, c)| *c).collect();
            let pm = mean(&values);
            let psd = std_dev(&values, pm);
            if psd == 0.0 {
                continue;
            }
            for (hour_bucket, cnt) in counts {
                let z = z_score(cnt, pm, psd);
                if z < 0.0 {
                    continue;
                }
                if let Some(sev) = severity_from_distance(z) {
                    all_alerts.push(AnomalyAlert {
                        kind: "ticketsPerHourSpike",
                        cashier_id: Some(cashier_id.clone()),
                        severity: sev,
                        observed: cnt,
                        baseline_mean: pm,
                        baseline_std_dev: psd,
                        distance: z,
                        occurred_at: format!("{hour_bucket}:00:00.000Z"),
                        evidence_ref: None,
                    });
                }
            }
        }
    }

    // 2. Void rate outliers
    {
        let mut v_stmt = conn.prepare(
            "SELECT actor_id, count(*)
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = 'sale.void'
               AND created_at >= ?2 AND created_at <= ?3
             GROUP BY actor_id",
        )?;
        let mut voids_by: HashMap<String, f64> = HashMap::new();
        for row in v_stmt.query_map(params![tenant_id, from_iso, to_iso], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as f64))
        })? {
            let (cid, cnt) = row?;
            voids_by.insert(cid, cnt);
        }

        let mut s_stmt = conn.prepare(
            "SELECT created_by, count(*)
             FROM sales
             WHERE tenant_id = ?1 AND status = 'completed'
               AND created_at >= ?2 AND created_at <= ?3
             GROUP BY created_by",
        )?;
        let mut sales_by: HashMap<String, f64> = HashMap::new();
        for row in s_stmt.query_map(params![tenant_id, from_iso, to_iso], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as f64))
        })? {
            let (cid, cnt) = row?;
            sales_by.insert(cid, cnt);
        }

        let mut cashiers: BTreeSet<String> = BTreeSet::new();
        cashiers.extend(voids_by.keys().cloned());
        cashiers.extend(sales_by.keys().cloned());
        if cashiers.len() >= MIN_SAMPLE_SIZE {
            let entries: Vec<(String, f64)> = cashiers
                .into_iter()
                .map(|cid| {
                    let v = voids_by.get(&cid).copied().unwrap_or(0.0);
                    let s = sales_by.get(&cid).copied().unwrap_or(0.0);
                    let ratio = if s > 0.0 {
                        v / s
                    } else if v > 0.0 {
                        1.0
                    } else {
                        0.0
                    };
                    (cid, ratio)
                })
                .collect();
            let ratios: Vec<f64> = entries.iter().map(|(_, r)| *r).collect();
            let pm = mean(&ratios);
            let psd = std_dev(&ratios, pm);
            for (idx, (cid, ratio)) in entries.into_iter().enumerate() {
                let z = leave_one_out_z_score(idx, &ratios);
                if z < 0.0 {
                    continue;
                }
                if let Some(sev) = severity_from_distance(z) {
                    all_alerts.push(AnomalyAlert {
                        kind: "voidRate",
                        cashier_id: Some(cid),
                        severity: sev,
                        observed: ratio,
                        baseline_mean: pm,
                        baseline_std_dev: psd,
                        distance: z,
                        occurred_at: to_iso.to_string(),
                        evidence_ref: None,
                    });
                }
            }
        }
    }

    // 3. Refund amount outliers
    {
        let mut r_stmt = conn.prepare(
            "SELECT sale_id, created_by, refund_amount, created_at
             FROM sale_returns
             WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        )?;
        let rows: Vec<(String, Option<String>, f64, String)> = r_stmt
            .query_map(params![tenant_id, from_iso, to_iso], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.len() >= MIN_SAMPLE_SIZE {
            let amounts: Vec<f64> = rows.iter().map(|(_, _, a, _)| *a).collect();
            let am = mean(&amounts);
            let asd = std_dev(&amounts, am);
            let mut refund_alerts = Vec::new();
            for (sale_id, cid, amt, created_at) in rows {
                let z = z_score(amt, am, asd);
                if z < 0.0 {
                    continue;
                }
                if let Some(sev) = severity_from_distance(z) {
                    refund_alerts.push(AnomalyAlert {
                        kind: "refundAmount",
                        cashier_id: cid,
                        severity: sev,
                        observed: amt,
                        baseline_mean: am,
                        baseline_std_dev: asd,
                        distance: z,
                        occurred_at: created_at,
                        evidence_ref: Some(sale_id),
                    });
                }
            }
            refund_alerts.sort_by(|a, b| {
                b.distance
                    .partial_cmp(&a.distance)
                    .unwrap_or(Ordering::Equal)
            });
            refund_alerts.truncate(REFUND_TOP_K);
            all_alerts.extend(refund_alerts);
        }
    }

    // 4. No-sale sessions outliers
    {
        let mut n_stmt = conn.prepare(
            "SELECT cs.cashier_id,
                    (strftime('%s', cs.closed_at) - strftime('%s', cs.opened_at)) * 1000 AS duration_ms,
                    (SELECT count(*) FROM sales s
                     WHERE s.cash_session_id = cs.id AND s.tenant_id = ?1 AND s.status = 'completed') AS sale_cnt
             FROM cash_sessions cs
             WHERE cs.tenant_id = ?1 AND cs.status = 'closed'
               AND cs.opened_at >= ?2 AND cs.opened_at <= ?3",
        )?;
        let mut no_sale_by: BTreeMap<String, f64> = BTreeMap::new();
        for row in n_stmt.query_map(params![tenant_id, from_iso, to_iso], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<f64>>(1)?.unwrap_or(0.0),
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (cid, dur_ms, sale_cnt) = row?;
            let entry = no_sale_by.entry(cid).or_insert(0.0);
            if dur_ms >= MIN_NOSALE_DURATION_MS && sale_cnt == 0 {
                *entry += 1.0;
            }
        }
        if no_sale_by.len() >= MIN_SAMPLE_SIZE {
            let entries: Vec<(String, f64)> = no_sale_by.into_iter().collect();
            let counts: Vec<f64> = entries.iter().map(|(_, c)| *c).collect();
            let pm = mean(&counts);
            let psd = std_dev(&counts, pm);
            for (idx, (cid, cnt)) in entries.into_iter().enumerate() {
                let z = leave_one_out_z_score(idx, &counts);
                if z < 0.0 {
                    continue;
                }
                if let Some(sev) = severity_from_distance(z) {
                    all_alerts.push(AnomalyAlert {
                        kind: "noSaleSessions",
                        cashier_id: Some(cid),
                        severity: sev,
                        observed: cnt,
                        baseline_mean: pm,
                        baseline_std_dev: psd,
                        distance: z,
                        occurred_at: to_iso.to_string(),
                        evidence_ref: None,
                    });
                }
            }
        }
    }

    // Active snooze filter
    let mut snooze_keys: HashSet<String> = HashSet::new();
    let mut sn_stmt = conn.prepare(
        "SELECT kind, cashier_id, evidence_ref
         FROM ai_anomaly_snoozes
         WHERE tenant_id = ?1 AND snoozed_until > ?2",
    )?;
    for row in sn_stmt.query_map(params![tenant_id, now_iso], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (k, cid, ev) = row?;
        snooze_keys.insert(snooze_key(&k, cid.as_deref(), ev.as_deref()));
    }

    let mut alerts: Vec<AnomalyAlert> = all_alerts
        .into_iter()
        .filter(|a| {
            !snooze_keys.contains(&snooze_key(
                a.kind,
                a.cashier_id.as_deref(),
                a.evidence_ref.as_deref(),
            )) && !snooze_keys.contains(&snooze_key(a.kind, a.cashier_id.as_deref(), None))
        })
        .collect();
    // The audit row of a kind, cashier and day keeps the first alert, so the worst goes first.
    alerts.sort_by(|a, b| {
        (b.severity == "high")
            .cmp(&(a.severity == "high"))
            .then_with(|| b.distance.total_cmp(&a.distance))
    });

    Ok(alerts)
}

fn persist_anomaly_audit_logs_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    alerts: &[AnomalyAlert],
    audit_key: Option<&AuditAnchorKey>,
) {
    for alert in alerts {
        let Some(actor_id) = alert.cashier_id.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let day: String = alert.occurred_at.chars().take(10).collect();
        let id = format!(
            "anomaly:{}:{}:{}:{}",
            alert.kind,
            actor_id,
            day,
            alert.evidence_ref.as_deref().unwrap_or("")
        );
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM audit_logs WHERE id = ?1",
                params![&id],
                |_| Ok(true),
            )
            .optional()
            .ok()
            .flatten()
            .unwrap_or(false);
        if exists {
            continue;
        }
        let meta = json!({
            "detectedBy": "ai.anomaly.detector",
            "kind": alert.kind,
            "severity": alert.severity,
            "observed": alert.observed,
            "baselineMean": alert.baseline_mean,
            "baselineStdDev": alert.baseline_std_dev,
            "distance": alert.distance,
            "evidenceRef": alert.evidence_ref,
        });
        let _ = write_audit_log_in_tx(
            tx,
            audit_key,
            &WriteAuditLogArgs {
                id: Some(&id),
                tenant_id,
                actor_id,
                action: "ai.anomaly.detected",
                resource_type: "user",
                resource_id: actor_id,
                before: None,
                after: None,
                metadata: Some(&meta),
                operation_id: None,
                created_at: Some(&alert.occurred_at),
            },
        );
    }
}

fn persist_anomaly_audit_logs_best_effort(
    conn: &mut Connection,
    tenant_id: &str,
    alerts: &[AnomalyAlert],
    audit_key: Option<&AuditAnchorKey>,
) {
    let has_insertable = alerts
        .iter()
        .any(|a| a.cashier_id.as_deref().is_some_and(|s| !s.is_empty()));
    if !has_insertable {
        return;
    }
    let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) else {
        return;
    };
    persist_anomaly_audit_logs_in_tx(&tx, tenant_id, alerts, audit_key);
    let _ = tx.commit();
}

// ============================================================================
// reports.dayClose.preview
// ============================================================================

pub fn compute_comprehensive_day_close_report(
    conn: &mut Connection,
    tenant_id: &str,
    date: &str,
    audit_key: Option<&AuditAnchorKey>,
) -> Result<(ComprehensiveDayCloseReport, ResolvedLocale), DayCloseActionError> {
    let (report, locale, alerts) =
        compute_comprehensive_day_close_report_in_conn(conn, tenant_id, date)?;
    persist_anomaly_audit_logs_best_effort(conn, tenant_id, &alerts, audit_key);
    Ok((report, locale))
}

fn compute_comprehensive_day_close_report_in_conn(
    conn: &Connection,
    tenant_id: &str,
    date: &str,
) -> Result<
    (
        ComprehensiveDayCloseReport,
        ResolvedLocale,
        Vec<AnomalyAlert>,
    ),
    DayCloseActionError,
> {
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map_err(|_| DayCloseActionError::InvalidCalendarDay)?;
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tz = parse_supported_timezone(&locale.timezone)
        .ok_or(DayCloseActionError::TenantTimezoneInvalid)?;
    let today_in_tz = now.with_timezone(&tz).format("%Y-%m-%d").to_string();
    if date > today_in_tz.as_str() {
        return Err(DayCloseActionError::FutureDate {
            date: date.to_string(),
            time_zone: locale.timezone.clone(),
        });
    }
    let window =
        resolve_utc_day_window(day, tz).ok_or(DayCloseActionError::TenantTimezoneInvalid)?;
    let start_iso = window.start_iso;
    let end_exclusive_iso = window.end_exclusive_iso;

    let occurred_at = "COALESCE(s.checkout_completed_at, s.created_at)";

    // 1. Gross sales aggregate
    let (sale_count, subtotal, discounts, taxes, tips, service_charges, total): (
        i64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
    ) = conn.query_row(
        &format!(
            "SELECT count(*),
                    COALESCE(SUM(s.subtotal), 0),
                    COALESCE(SUM(s.discount_amount), 0),
                    COALESCE(SUM(s.tax_amount), 0),
                    COALESCE(SUM(s.tip_amount), 0),
                    COALESCE(SUM(s.service_charge_amount), 0),
                    COALESCE(ROUND(SUM(s.total), 2), 0)
             FROM sales s
             WHERE s.tenant_id = ?1
               AND s.status IN ('completed', 'voided')
               AND {occurred_at} >= ?2
               AND {occurred_at} < ?3"
        ),
        params![tenant_id, &start_iso, &end_exclusive_iso],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        },
    )?;

    // 2. Payment settlement
    let payments: Vec<DayClosePaymentDto> = {
        let mut pay_stmt = conn.prepare(&format!(
            "SELECT sp.method, COALESCE(ROUND(SUM(sp.amount), 2), 0), count(*)
             FROM sale_payments sp
             INNER JOIN sales s ON sp.sale_id = s.id
             WHERE sp.tenant_id = ?1
               AND s.tenant_id = ?1
               AND s.status IN ('completed', 'voided')
               AND {occurred_at} >= ?2
               AND {occurred_at} < ?3
             GROUP BY sp.method
             ORDER BY sp.method ASC"
        ))?;
        pay_stmt
            .query_map(params![tenant_id, &start_iso, &end_exclusive_iso], |r| {
                Ok(DayClosePaymentDto {
                    method: r.get(0)?,
                    amount: round_money(r.get(1)?),
                    transaction_count: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    // 3. Transfer confirmations evidence
    struct TenderRow {
        id: String,
        sale_id: String,
        method: String,
        amount: f64,
        reference: Option<String>,
        confirmation_status: Option<String>,
        destination_snapshot: Option<String>,
        transfer_destination_id: Option<String>,
        sale_total: f64,
        sale_status: String,
    }
    let tender_rows: Vec<TenderRow> = {
        let mut tender_stmt = conn.prepare(&format!(
            "SELECT sp.id, sp.sale_id, sp.method, sp.amount, sp.reference,
                    sp.confirmation_status, sp.destination_snapshot,
                    sp.transfer_destination_id, s.total, s.status
             FROM sale_payments sp
             INNER JOIN sales s ON sp.sale_id = s.id AND s.tenant_id = ?1
             WHERE sp.tenant_id = ?1
               AND s.status IN ('completed', 'voided')
               AND {occurred_at} >= ?2
               AND {occurred_at} < ?3
             ORDER BY sp.created_at ASC, sp.id ASC"
        ))?;
        tender_stmt
            .query_map(params![tenant_id, &start_iso, &end_exclusive_iso], |r| {
                Ok(TenderRow {
                    id: r.get(0)?,
                    sale_id: r.get(1)?,
                    method: r.get(2)?,
                    amount: r.get(3)?,
                    reference: r.get(4)?,
                    confirmation_status: r.get(5)?,
                    destination_snapshot: r.get(6)?,
                    transfer_destination_id: r.get(7)?,
                    sale_total: r.get(8)?,
                    sale_status: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    let day_deposit_rows: Vec<DepositRow> = {
        let mut day_dep_stmt = conn.prepare(
            "SELECT id, created_at, resource_id, after
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2
               AND created_at >= ?3 AND created_at < ?4
             ORDER BY created_at ASC, id ASC",
        )?;
        day_dep_stmt
            .query_map(
                params![
                    tenant_id,
                    DEPOSIT_AUDIT_ACTION,
                    &start_iso,
                    &end_exclusive_iso
                ],
                |r| {
                    Ok(DepositRow {
                        id: r.get(0)?,
                        created_at: r.get(1)?,
                        resource_id: r.get(2)?,
                        after: r.get(3)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut history_sale_id_set: HashSet<String> = HashSet::new();
    for t in &tender_rows {
        if t.method == "transfer" {
            history_sale_id_set.insert(t.sale_id.clone());
        }
    }
    for d in &day_deposit_rows {
        if let Some(ref rid) = d.resource_id
            && !rid.is_empty()
        {
            history_sale_id_set.insert(rid.clone());
        }
    }
    let history_sale_ids: Vec<String> = history_sale_id_set.into_iter().collect();

    let mut tender_history_rows: Vec<DepositRow> = Vec::new();
    const CHUNK: usize = 450;
    for chunk in history_sale_ids.chunks(CHUNK) {
        let ph: Vec<String> = (0..chunk.len()).map(|i| format!("?{}", i + 4)).collect();
        let mut p = Vec::with_capacity(chunk.len() + 3);
        p.push(SqlValue::Text(tenant_id.to_string()));
        p.push(SqlValue::Text(DEPOSIT_AUDIT_ACTION.to_string()));
        p.push(SqlValue::Text(end_exclusive_iso.clone()));
        for id in chunk {
            p.push(SqlValue::Text(id.clone()));
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT id, created_at, resource_id, after
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2 AND resource_type = 'sale'
               AND created_at < ?3 AND resource_id IN ({})
             ORDER BY created_at ASC, id ASC",
            ph.join(",")
        ))?;
        let chunk_rows = stmt
            .query_map(params_from_iter(p.iter()), |r| {
                Ok(DepositRow {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    resource_id: r.get(2)?,
                    after: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        tender_history_rows.extend(chunk_rows);
    }

    let resolution_effects =
        read_resolution_effects(conn, tenant_id, &history_sale_ids, &end_exclusive_iso)?;

    let live_day_deposits: Vec<&DepositRow> = day_deposit_rows
        .iter()
        .filter(|r| !resolution_effects.voided_deposit_ids.contains(&r.id))
        .collect();
    let live_history_deposits: Vec<&DepositRow> = tender_history_rows
        .iter()
        .filter(|r| !resolution_effects.voided_deposit_ids.contains(&r.id))
        .collect();

    // Summarize deposit evidence
    let mut merged_by_id: HashMap<String, ParsedMovement> = HashMap::new();
    for row in live_history_deposits.iter().chain(live_day_deposits.iter()) {
        if let Some(m) = parse_movement(row) {
            merged_by_id.entry(m.id.clone()).or_insert(m);
        }
    }
    let mut history: Vec<ParsedMovement> = merged_by_id.into_values().collect();
    history.sort_by(compare_movements);

    let mut dead_tender_ids: HashSet<String> = HashSet::new();
    let mut applied_by_tender: HashMap<String, Vec<ParsedMovement>> = HashMap::new();
    let mut surplus_delta_by_id: HashMap<String, f64> = HashMap::new();
    let mut running_surplus: HashMap<String, f64> = HashMap::new();

    for m in history {
        if m.not_applied_reason.is_some() {
            dead_tender_ids.insert(m.sale_payment_id.clone());
            continue;
        }
        let prior = running_surplus
            .get(&m.sale_payment_id)
            .copied()
            .unwrap_or(0.0);
        surplus_delta_by_id.insert(
            m.id.clone(),
            round_money((m.surplus_amount - prior).max(0.0)),
        );
        running_surplus.insert(m.sale_payment_id.clone(), prior.max(m.surplus_amount));
        applied_by_tender
            .entry(m.sale_payment_id.clone())
            .or_default()
            .push(m);
    }

    let mut of_day: Vec<ParsedMovement> = live_day_deposits
        .iter()
        .filter_map(|r| parse_movement(r))
        .collect();
    of_day.sort_by(compare_movements);

    let mut unapplied = 0.0;
    let mut not_applied = NotAppliedDepositsDto {
        count: 0,
        amount: 0.0,
        by_reason: NotAppliedByReasonDto {
            tender_rejected: NotAppliedDepositBucketDto {
                count: 0,
                amount: 0.0,
            },
            tender_cancelled: NotAppliedDepositBucketDto {
                count: 0,
                amount: 0.0,
            },
            other: NotAppliedDepositBucketDto {
                count: 0,
                amount: 0.0,
            },
        },
    };
    for m in &of_day {
        if let Some(ref reason) = m.not_applied_reason {
            let applied_later = applied_by_tender
                .get(&m.sale_payment_id)
                .is_some_and(|list| {
                    list.iter()
                        .any(|a| compare_movements(a, m) == Ordering::Greater)
                });
            if applied_later {
                continue;
            }
            not_applied.count += 1;
            not_applied.amount = round_money(not_applied.amount + m.verified_amount);
            let bucket = match reason.as_str() {
                "tender_rejected" => &mut not_applied.by_reason.tender_rejected,
                "tender_cancelled" => &mut not_applied.by_reason.tender_cancelled,
                _ => &mut not_applied.by_reason.other,
            };
            bucket.count += 1;
            bucket.amount = round_money(bucket.amount + m.verified_amount);
        } else {
            if resolution_effects
                .surplus_resolved_tender_ids
                .contains(&m.sale_payment_id)
            {
                continue;
            }
            let delta = surplus_delta_by_id
                .get(&m.id)
                .copied()
                .unwrap_or(m.surplus_amount);
            unapplied = round_money(unapplied + delta);
        }
    }

    // Summarize transfer confirmations (2-pass supersession)
    struct SaleDist {
        sale_total: f64,
        live_total: f64,
        candidates: Vec<(String, f64, Option<String>, usize)>,
    }
    let mut per_sale: HashMap<String, SaleDist> = HashMap::new();
    for (idx, row) in tender_rows.iter().enumerate() {
        let amt = round_money(row.amount);
        let agg = per_sale
            .entry(row.sale_id.clone())
            .or_insert_with(|| SaleDist {
                sale_total: round_money(row.sale_total),
                live_total: 0.0,
                candidates: Vec::new(),
            });
        let is_cand = row.method == "transfer"
            && row.confirmation_status.is_some()
            && !matches!(
                row.confirmation_status.as_deref(),
                Some("manual_confirmed" | "provider_confirmed")
            )
            && (matches!(
                row.confirmation_status.as_deref(),
                Some("rejected" | "cancelled" | "needs_reconciliation")
            ) || dead_tender_ids.contains(&row.id));
        if is_cand {
            agg.candidates
                .push((row.id.clone(), amt, row.confirmation_status.clone(), idx));
        } else {
            agg.live_total = round_money(agg.live_total + amt);
        }
    }
    let mut superseded_ids: HashSet<String> = HashSet::new();
    for mut agg in per_sale.into_values() {
        if agg.candidates.is_empty() || agg.sale_total <= 0.0 {
            continue;
        }
        agg.candidates.sort_by(|a, b| {
            let pa = if a.2.as_deref() == Some("needs_reconciliation") {
                0
            } else {
                1
            };
            let pb = if b.2.as_deref() == Some("needs_reconciliation") {
                0
            } else {
                1
            };
            pa.cmp(&pb).then_with(|| a.3.cmp(&b.3))
        });
        let mut live_total = agg.live_total;
        for (cid, camt, _, _) in agg.candidates {
            let covered = live_total + PAYMENT_SUM_EPSILON >= agg.sale_total;
            let no_room = live_total + camt > agg.sale_total + PAYMENT_SUM_EPSILON;
            if covered || no_room {
                superseded_ids.insert(cid);
            } else {
                live_total = round_money(live_total + camt);
            }
        }
    }

    let mut by_status = TransferStatusCountsDto {
        pending: 0,
        customer_reported: 0,
        manual_confirmed: 0,
        provider_confirmed: 0,
        rejected: 0,
        needs_reconciliation: 0,
        cancelled: 0,
        legacy: 0,
    };
    let mut sale_totals: HashMap<String, f64> = HashMap::new();
    let mut destinations: HashMap<String, TransferDestinationSummaryDto> = HashMap::new();
    let mut refs_by_dest: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut reported = 0.0;
    let mut confirmed = 0.0;
    let mut pending = 0.0;
    let mut rejected = 0.0;
    let mut legacy = 0.0;
    let mut superseded = 0.0;
    let mut shortfall_accepted = 0.0;

    let bump_status = |counts: &mut TransferStatusCountsDto, status: Option<&str>| match status {
        Some("pending") => counts.pending += 1,
        Some("customer_reported") => counts.customer_reported += 1,
        Some("manual_confirmed") => counts.manual_confirmed += 1,
        Some("provider_confirmed") => counts.provider_confirmed += 1,
        Some("rejected") => counts.rejected += 1,
        Some("needs_reconciliation") => counts.needs_reconciliation += 1,
        Some("cancelled") => counts.cancelled += 1,
        _ => counts.legacy += 1,
    };

    for row in &tender_rows {
        if row.method != "transfer" {
            continue;
        }
        let amount = round_money(row.amount);
        let status = row.confirmation_status.as_deref();
        let is_known = matches!(
            status,
            Some(
                "pending"
                    | "customer_reported"
                    | "manual_confirmed"
                    | "provider_confirmed"
                    | "rejected"
                    | "needs_reconciliation"
                    | "cancelled"
            )
        );
        let is_confirmed = matches!(status, Some("manual_confirmed" | "provider_confirmed"));
        let is_pending = matches!(
            status,
            Some("pending" | "customer_reported" | "needs_reconciliation")
        );
        let is_rejected = matches!(status, Some("rejected" | "cancelled"));

        if row.sale_status == "voided" && is_known && !is_confirmed {
            continue;
        }
        sale_totals.insert(row.sale_id.clone(), round_money(row.sale_total));
        let applied = if is_pending {
            let deps: Vec<f64> = applied_by_tender
                .get(&row.id)
                .map(|list| list.iter().map(|m| m.verified_amount).collect())
                .unwrap_or_default();
            round_money(summarize_applied_deposits(amount, &deps))
        } else {
            0.0
        };
        if superseded_ids.contains(&row.id) {
            bump_status(&mut by_status, if is_known { status } else { None });
            superseded = round_money(superseded + amount);
            continue;
        }

        reported = round_money(reported + amount);
        let received = resolution_effects
            .accepted_shortfall_received
            .get(&row.id)
            .map(|&r| amount.min(r))
            .unwrap_or(amount);

        if !is_known {
            legacy = round_money(legacy + amount);
            by_status.legacy += 1;
        } else {
            bump_status(&mut by_status, status);
            if is_confirmed {
                confirmed = round_money(confirmed + received);
                shortfall_accepted = round_money(shortfall_accepted + amount - received);
            } else if is_pending {
                confirmed = round_money(confirmed + applied);
                pending = round_money(pending + amount - applied);
            } else if is_rejected {
                rejected = round_money(rejected + amount);
            }
        }

        let snap: Option<Value> = row
            .destination_snapshot
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let snap_id = snap
            .as_ref()
            .and_then(|v| v.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let snap_label = snap
            .as_ref()
            .and_then(|v| v.get("label").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let snap_kind = snap
            .as_ref()
            .and_then(|v| v.get("kind").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let dest_id = row
            .transfer_destination_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(snap_id)
            .map(ToString::to_string);
        let key = dest_id
            .clone()
            .unwrap_or_else(|| "snapshotless".to_string());
        let group =
            destinations
                .entry(key.clone())
                .or_insert_with(|| TransferDestinationSummaryDto {
                    destination_id: dest_id,
                    label: snap_label.clone(),
                    kind: snap_kind.clone(),
                    confirmed: 0.0,
                    pending: 0.0,
                    count: 0,
                    references: Vec::new(),
                });
        if group.label.is_none() && snap_label.is_some() {
            group.label = snap_label;
        }
        if group.kind.is_none() && snap_kind.is_some() {
            group.kind = snap_kind;
        }
        group.count += 1;
        if is_confirmed {
            group.confirmed = round_money(group.confirmed + received);
        } else if is_pending {
            group.confirmed = round_money(group.confirmed + applied);
            group.pending = round_money(group.pending + amount - applied);
        }
        if let Some(ref_text) = row
            .reference
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            refs_by_dest
                .entry(key)
                .or_default()
                .insert(ref_text.to_string());
        }
    }

    let mut destination_rows: Vec<TransferDestinationSummaryDto> = destinations
        .into_iter()
        .map(|(k, mut g)| {
            g.references = refs_by_dest
                .remove(&k)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default();
            g
        })
        .collect();
    destination_rows.sort_by(|a, b| {
        let la = a.label.as_deref().unwrap_or("\u{ffff}");
        let lb = b.label.as_deref().unwrap_or("\u{ffff}");
        la.cmp(lb).then_with(|| {
            a.destination_id
                .as_deref()
                .unwrap_or("")
                .cmp(b.destination_id.as_deref().unwrap_or(""))
        })
    });
    let transfer_sale_total = sale_totals
        .values()
        .fold(0.0, |sum, &t| round_money(sum + t));

    let transfer_confirmations = TransferConfirmationsDto {
        sale_total: transfer_sale_total,
        reported,
        confirmed,
        pending,
        rejected,
        legacy,
        superseded,
        unapplied: round_money(unapplied),
        shortfall_accepted,
        not_applied,
        by_status,
        destinations: destination_rows,
    };

    // 4. Cash sessions
    struct ClosedCashRow {
        id: String,
        register_name: String,
        cashier_name: Option<String>,
        expected: f64,
        counted: Option<f64>,
        over_short: Option<f64>,
        difference_reason: Option<String>,
        difference_note: Option<String>,
        cashier_closing_note: Option<String>,
        cashier_closing_note_at: Option<String>,
    }
    let closed_sessions: Vec<ClosedCashRow> = {
        let mut cs_stmt = conn.prepare(
            "SELECT cs.id, cs.register_name, u.name, cs.expected_balance, cs.actual_count,
                    cs.over_short, cs.difference_reason, cs.difference_note,
                    cs.cashier_closing_note, cs.cashier_closing_note_at
             FROM cash_sessions cs
             LEFT JOIN users u ON u.id = cs.cashier_id
             WHERE cs.tenant_id = ?1 AND cs.status = 'closed'
               AND cs.closed_at >= ?2 AND cs.closed_at < ?3
             ORDER BY cs.closed_at ASC, cs.id ASC",
        )?;
        cs_stmt
            .query_map(params![tenant_id, &start_iso, &end_exclusive_iso], |r| {
                Ok(ClosedCashRow {
                    id: r.get(0)?,
                    register_name: r.get(1)?,
                    cashier_name: r.get(2)?,
                    expected: r.get(3)?,
                    counted: r.get(4)?,
                    over_short: r.get(5)?,
                    difference_reason: r.get(6)?,
                    difference_note: r.get(7)?,
                    cashier_closing_note: r.get(8)?,
                    cashier_closing_note_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };

    let open_at_day_end: i64 = conn.query_row(
        "SELECT count(*) FROM cash_sessions
         WHERE tenant_id = ?1 AND opened_at < ?2 AND (closed_at IS NULL OR closed_at >= ?2)",
        params![tenant_id, &end_exclusive_iso],
        |r| r.get(0),
    )?;

    let unresolved_drafts: i64 = conn.query_row(
        "SELECT count(*) FROM sales
         WHERE tenant_id = ?1 AND status = 'draft'
           AND suspended_at IS NOT NULL AND table_id IS NULL
           AND suspended_at < ?3
           AND NOT (carried_over_at IS NOT NULL AND carried_over_at >= suspended_at
                    AND carried_over_at >= ?2)",
        params![tenant_id, &start_iso, &end_exclusive_iso],
        |r| r.get(0),
    )?;

    // 5. Fiscal documents in window
    let mut fiscal_by_status = FiscalStatusCountsDto {
        pending: 0,
        sent: 0,
        accepted: 0,
        rejected: 0,
        contingency: 0,
        voided: 0,
        notified_correction: 0,
        partial_send: 0,
    };
    let mut fiscal_total: i64 = 0;
    let mut fiscal_total_amount = 0.0;
    {
        let mut f_stmt = conn.prepare(
            "SELECT status, source, count(*), COALESCE(SUM(total_amount), 0)
             FROM fiscal_documents
             WHERE tenant_id = ?1 AND emitted_at >= ?2 AND emitted_at < ?3
             GROUP BY status, source",
        )?;
        for row in f_stmt.query_map(params![tenant_id, &start_iso, &end_exclusive_iso], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, f64>(3)?,
            ))
        })? {
            let (st, src, cnt, amt) = row?;
            match st.as_str() {
                "pending" => fiscal_by_status.pending += cnt,
                "sent" => fiscal_by_status.sent += cnt,
                "accepted" => fiscal_by_status.accepted += cnt,
                "rejected" => fiscal_by_status.rejected += cnt,
                "contingency" => fiscal_by_status.contingency += cnt,
                "voided" => fiscal_by_status.voided += cnt,
                "notified_correction" => fiscal_by_status.notified_correction += cnt,
                "partial_send" => fiscal_by_status.partial_send += cnt,
                _ => {}
            }
            fiscal_total += cnt;
            fiscal_total_amount =
                round_money(fiscal_total_amount + if src == "sale" { amt } else { -amt });
        }
    }

    // 6. Adjustments: refunds, voids, controlled discards
    let (refund_count, refund_amount_raw): (i64, f64) = conn.query_row(
        "SELECT count(*), COALESCE(ROUND(SUM(refund_amount), 2), 0)
         FROM sale_returns
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at < ?3",
        params![tenant_id, &start_iso, &end_exclusive_iso],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (void_count, void_amount_raw): (i64, f64) = conn.query_row(
        "SELECT count(*), COALESCE(ROUND(SUM(s.total), 2), 0)
         FROM audit_logs al
         LEFT JOIN sales s ON al.resource_id = s.id AND s.tenant_id = ?1
         WHERE al.tenant_id = ?1 AND al.action = 'sale.void'
           AND al.created_at >= ?2 AND al.created_at < ?3",
        params![tenant_id, &start_iso, &end_exclusive_iso],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (discard_count, discard_amount_raw): (i64, f64) = conn.query_row(
        "SELECT count(*), COALESCE(ROUND(SUM(s.total), 2), 0)
         FROM audit_logs al
         LEFT JOIN sales s ON al.resource_id = s.id AND s.tenant_id = ?1
         WHERE al.tenant_id = ?1 AND al.action = 'sale.discard'
           AND json_extract(al.metadata, '$.controlled') = 1
           AND al.created_at >= ?2 AND al.created_at < ?3",
        params![tenant_id, &start_iso, &end_exclusive_iso],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    // 7. Anomalies (30-day rolling baseline ending at endExclusive - 1ms)
    let start_dt = DateTime::parse_from_rfc3339(&start_iso)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(now);
    let end_dt = DateTime::parse_from_rfc3339(&end_exclusive_iso)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(now);
    let anomaly_to =
        (end_dt - Duration::milliseconds(1)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let anomaly_from = (start_dt - Duration::days(ANOMALY_BASELINE_DAYS - 1))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let alerts =
        detect_anomalies_for_window(conn, tenant_id, &anomaly_from, &anomaly_to, &now_iso)?;

    let mut anomalies_by_kind = AnomalyKindCountsDto {
        tickets_per_hour_spike: 0,
        void_rate: 0,
        refund_amount: 0,
        no_sale_sessions: 0,
    };
    let mut day_alert_total = 0_usize;
    let mut high_anomalies = 0_usize;
    for alert in &alerts {
        if alert.occurred_at >= start_iso && alert.occurred_at < end_exclusive_iso {
            day_alert_total += 1;
            if alert.severity == "high" {
                high_anomalies += 1;
            }
            match alert.kind {
                "ticketsPerHourSpike" => anomalies_by_kind.tickets_per_hour_spike += 1,
                "voidRate" => anomalies_by_kind.void_rate += 1,
                "refundAmount" => anomalies_by_kind.refund_amount += 1,
                "noSaleSessions" => anomalies_by_kind.no_sale_sessions += 1,
                _ => {}
            }
        }
    }

    // Assemble cash & readiness
    let mut expected = 0.0;
    let mut counted = 0.0;
    let mut over_short = 0.0;
    let mut balanced_sessions = 0_usize;
    let mut unexplained_diff = false;
    let mut cashier_notes = Vec::new();
    for row in &closed_sessions {
        expected = round_money(expected + row.expected);
        counted = round_money(counted + row.counted.unwrap_or(0.0));
        over_short = round_money(over_short + row.over_short.unwrap_or(0.0));
        let has_diff = row
            .over_short
            .is_some_and(|v| v.abs() > CASH_OVER_SHORT_EPSILON);
        if row.counted.is_some() && row.over_short.is_some() && !has_diff {
            balanced_sessions += 1;
        }
        if has_diff && row.difference_reason.is_none() {
            unexplained_diff = true;
        }
        if let (Some(note), Some(rec_at)) =
            (&row.cashier_closing_note, &row.cashier_closing_note_at)
        {
            cashier_notes.push(DayCloseCashierNoteDto {
                session_id: row.id.clone(),
                register_name: row.register_name.clone(),
                cashier_name: row.cashier_name.clone(),
                over_short: round_money(row.over_short.unwrap_or(0.0)),
                note: note.clone(),
                recorded_at: rec_at.clone(),
                difference_reason: row.difference_reason.clone(),
                difference_note: row.difference_note.clone(),
            });
        }
    }
    let discrepancy_sessions = closed_sessions.len() - balanced_sessions;
    let fiscal_in_progress = fiscal_by_status.pending
        + fiscal_by_status.sent
        + fiscal_by_status.contingency
        + fiscal_by_status.notified_correction
        + fiscal_by_status.partial_send;

    let mut blockers = Vec::new();
    let mut warnings = Vec::new();
    if open_at_day_end > 0 {
        blockers.push("open_sessions".to_string());
    }
    if unexplained_diff {
        blockers.push("unexplained_differences".to_string());
    }
    if unresolved_drafts > 0 {
        blockers.push("unresolved_drafts".to_string());
    }
    if discrepancy_sessions > 0 {
        warnings.push("cash_discrepancies".to_string());
    }
    if fiscal_in_progress > 0 {
        warnings.push("fiscal_pending".to_string());
    }
    if fiscal_by_status.rejected > 0 {
        warnings.push("fiscal_rejected".to_string());
    }
    if high_anomalies > 0 {
        warnings.push("high_anomalies".to_string());
    }
    if transfer_confirmations.pending > 0.0 {
        warnings.push("transfers_pending".to_string());
    }
    if transfer_confirmations.rejected > 0.0 {
        warnings.push("transfers_rejected".to_string());
    }
    if transfer_confirmations.not_applied.count > 0 {
        warnings.push("transfer_deposits_not_applied".to_string());
    }
    warnings.push("commissions_not_tracked".to_string());
    warnings.push("waste_not_tracked".to_string());

    let gross_revenue = round_money(total);
    let refund_amount = round_money(refund_amount_raw);
    let void_amount = round_money(void_amount_raw);

    let report = ComprehensiveDayCloseReport {
        date: date.to_string(),
        time_zone: locale.timezone.clone(),
        currency_code: locale.currency.clone(),
        generated_at: now_iso,
        window: DayCloseWindowDto {
            start: start_iso,
            end_exclusive: end_exclusive_iso,
        },
        sales: DayCloseSalesDto {
            count: sale_count,
            subtotal: round_money(subtotal),
            discounts: round_money(discounts),
            taxes: round_money(taxes),
            tips: round_money(tips),
            service_charges: round_money(service_charges),
            gross_revenue,
            refund_amount,
            net_revenue: round_money(gross_revenue - refund_amount - void_amount),
        },
        payments,
        transfer_confirmations,
        cash: DayCloseCashDto {
            closed_sessions: closed_sessions.len(),
            open_sessions: open_at_day_end.max(0) as usize,
            expected,
            counted,
            over_short,
            balanced_sessions,
            discrepancy_sessions,
            cashier_notes: (!cashier_notes.is_empty()).then_some(cashier_notes),
        },
        fiscal: DayCloseFiscalDto {
            total: fiscal_total,
            total_amount: fiscal_total_amount,
            by_status: fiscal_by_status,
        },
        adjustments: DayCloseAdjustmentsDto {
            voids: DayCloseEventSummaryDto {
                count: void_count,
                amount: void_amount,
            },
            refunds: DayCloseEventSummaryDto {
                count: refund_count,
                amount: refund_amount,
            },
            discards: (discard_count > 0).then(|| DayCloseEventSummaryDto {
                count: discard_count,
                amount: round_money(discard_amount_raw),
            }),
        },
        anomalies: DayCloseAnomaliesDto {
            total: day_alert_total,
            high: high_anomalies,
            medium: day_alert_total - high_anomalies,
            by_kind: anomalies_by_kind,
        },
        capabilities: DayCloseCapabilitiesDto {
            commissions: "not_tracked",
            waste: "not_tracked",
        },
        readiness: DayCloseReadinessDto {
            ready_to_sign: blockers.is_empty(),
            blockers,
            warnings,
        },
    };

    Ok((report, locale, alerts))
}

// ============================================================================
// Pure-Rust multipage A4 PDF renderer for immutable day-close evidence
// ============================================================================

fn winansi_code(ch: char) -> Option<u8> {
    let code = ch as u32;
    if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
        return Some(code as u8);
    }
    match ch {
        '€' => Some(0x80),
        '‚' => Some(0x82),
        'ƒ' => Some(0x83),
        '„' => Some(0x84),
        '…' => Some(0x85),
        '†' => Some(0x86),
        '‡' => Some(0x87),
        'ˆ' => Some(0x88),
        '‰' => Some(0x89),
        'Š' => Some(0x8A),
        '‹' => Some(0x8B),
        'Œ' => Some(0x8C),
        'Ž' => Some(0x8E),
        '‘' => Some(0x91),
        '’' => Some(0x92),
        '“' => Some(0x93),
        '”' => Some(0x94),
        '•' => Some(0x95),
        '–' => Some(0x96),
        '—' => Some(0x97),
        '˜' => Some(0x98),
        '™' => Some(0x99),
        'š' => Some(0x9A),
        '›' => Some(0x9B),
        'œ' => Some(0x9C),
        'ž' => Some(0x9E),
        'Ÿ' => Some(0x9F),
        _ => None,
    }
}

/// Normalize free text to one NFC paragraph fitted to WinAnsi built-in fonts.
fn to_pdf_text(value: &str) -> String {
    let collapsed = value.nfc().collect::<String>();
    let mut out = String::with_capacity(collapsed.len());
    let mut prev_ws = true;
    for ch in collapsed.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
            continue;
        }
        prev_ws = false;
        if winansi_code(ch).is_some() {
            out.push(ch);
            continue;
        }
        let base = ch
            .nfd()
            .next()
            .filter(|b| !matches!(*b as u32, 0x0300..=0x036F | 0x200B..=0x200F | 0xFEFF));
        if let Some(b) = base
            && winansi_code(b).is_some()
        {
            out.push(b);
        } else {
            out.push('?');
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn escape_pdf_winansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\\' || ch == '(' || ch == ')' {
            out.push('\\');
            out.push(ch);
        } else if let Some(byte) = winansi_code(ch) {
            if (0x20..=0x7E).contains(&byte) {
                out.push(byte as char);
            } else {
                out.push_str(&format!("\\{byte:03o}"));
            }
        } else if ch.is_whitespace() {
            out.push(' ');
        } else {
            out.push('?');
        }
    }
    out
}

fn format_money_pdf(currency: &str, amount: f64, locale: &ResolvedLocale) -> String {
    if !amount.is_finite() {
        return format!("{currency} 0");
    }
    let decimals = locale.display_decimals.clamp(0, 6) as usize;
    // The built-in font has no narrow space or minus sign, nor every symbol and digit.
    let print = |style: CurrencyStyle| {
        let text = style.format(amount, decimals);
        text.replace('\u{202f}', "\u{a0}").replace('\u{2212}', "-")
    };
    let encodable = |text: &String| text.chars().all(|ch| winansi_code(ch).is_some());
    let own = print(currency_style(&locale.locale, currency));
    if encodable(&own) {
        return own;
    }
    let spelled = print(currency_style(&locale.locale, currency).spell_code(currency));
    if encodable(&spelled) {
        return spelled;
    }
    print(currency_style("en-US", currency).spell_code(currency))
}

fn format_datetime_pdf(iso: &str, time_zone: &str, is_es: bool) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string();
    };
    let utc = parsed.with_timezone(&Utc);
    let Some(tz) = parse_supported_timezone(time_zone) else {
        return iso.to_string();
    };
    let local = utc.with_timezone(&tz);
    let months_es = [
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
    ];
    let months_en = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_idx = (local.month().saturating_sub(1) as usize).min(11);
    if is_es {
        format!(
            "{} {} {}, {:02}:{:02}:{:02}",
            local.day(),
            months_es[month_idx],
            local.year(),
            local.hour(),
            local.minute(),
            local.second()
        )
    } else {
        format!(
            "{} {}, {}, {:02}:{:02}:{:02}",
            months_en[month_idx],
            local.day(),
            local.year(),
            local.hour(),
            local.minute(),
            local.second()
        )
    }
}

fn pdf_creation_date(iso: &str) -> String {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(iso) {
        let utc = parsed.with_timezone(&Utc);
        return format!("D:{}Z", utc.format("%Y%m%d%H%M%S"));
    }
    let now = Utc::now();
    format!("D:{}Z", now.format("%Y%m%d%H%M%S"))
}

fn wrap_pdf_lines(value: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in value.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut current = String::new();
        for word in trimmed.split_whitespace() {
            let word_len = word.chars().count();
            if current.is_empty() {
                if word_len <= max_chars {
                    current.push_str(word);
                } else {
                    let chars: Vec<char> = word.chars().collect();
                    for chunk in chars.chunks(max_chars) {
                        let part: String = chunk.iter().collect();
                        if chunk.len() == max_chars {
                            out.push(part);
                        } else {
                            current = part;
                        }
                    }
                }
            } else if current.chars().count() + 1 + word_len <= max_chars {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                if word_len <= max_chars {
                    current.push_str(word);
                } else {
                    let chars: Vec<char> = word.chars().collect();
                    for chunk in chars.chunks(max_chars) {
                        let part: String = chunk.iter().collect();
                        if chunk.len() == max_chars {
                            out.push(part);
                        } else {
                            current = part;
                        }
                    }
                }
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn payment_method_label_pdf(method: &str, is_es: bool) -> &'static str {
    match (is_es, method) {
        (true, "cash") => "Efectivo",
        (true, "card") => "Tarjeta",
        (true, "transfer") => "Transferencia",
        (true, "credit") => "Crédito",
        (true, "loyalty") => "Puntos",
        (true, "store_credit") => "Crédito de tienda",
        (true, _) => "Otro",
        (false, "cash") => "Cash",
        (false, "card") => "Card",
        (false, "transfer") => "Transfer",
        (false, "credit") => "Credit",
        (false, "loyalty") => "Loyalty points",
        (false, "store_credit") => "Store credit",
        (false, _) => "Other",
    }
}

fn difference_reason_label_pdf(reason: &str, is_es: bool) -> String {
    match (is_es, reason) {
        (true, "wrong_change") => "Cambio mal entregado".to_string(),
        (true, "unrecorded_withdrawal") => "Retiro sin registrar".to_string(),
        (true, "other") => "Otro".to_string(),
        (false, "wrong_change") => "Wrong change given".to_string(),
        (false, "unrecorded_withdrawal") => "Unrecorded withdrawal".to_string(),
        (false, "other") => "Other".to_string(),
        (_, other) => other.to_string(),
    }
}

fn readiness_label_pdf(code: &str, is_es: bool) -> String {
    match (is_es, code) {
        (true, "open_sessions") => "Sesiones de caja abiertas".to_string(),
        (true, "unexplained_differences") => "Diferencias de caja sin motivo".to_string(),
        (true, "unresolved_drafts") => "Ventas suspendidas por resolver".to_string(),
        (true, "cash_discrepancies") => "Diferencias de caja".to_string(),
        (true, "fiscal_pending") => "Documentos fiscales en proceso".to_string(),
        (true, "fiscal_rejected") => "Documentos fiscales rechazados".to_string(),
        (true, "high_anomalies") => "Anomalías de severidad alta".to_string(),
        (true, "transfers_pending") => "Transferencias pendientes de confirmar".to_string(),
        (true, "transfers_rejected") => "Transferencias rechazadas".to_string(),
        (true, "transfer_deposits_not_applied") => "Abonos sin aplicar".to_string(),
        (true, "commissions_not_tracked") => "Las comisiones aún no se registran".to_string(),
        (true, "waste_not_tracked") => "Las mermas aún no se registran".to_string(),
        (false, "open_sessions") => "Open cash sessions".to_string(),
        (false, "unexplained_differences") => "Cash differences without a reason".to_string(),
        (false, "unresolved_drafts") => "Suspended sales to resolve".to_string(),
        (false, "cash_discrepancies") => "Cash discrepancies".to_string(),
        (false, "fiscal_pending") => "Fiscal documents in progress".to_string(),
        (false, "fiscal_rejected") => "Rejected fiscal documents".to_string(),
        (false, "high_anomalies") => "High-severity anomalies".to_string(),
        (false, "transfers_pending") => "Pending transfer confirmations".to_string(),
        (false, "transfers_rejected") => "Rejected transfers".to_string(),
        (false, "transfer_deposits_not_applied") => "Unapplied transfer deposits".to_string(),
        (false, "commissions_not_tracked") => "Commissions are not tracked yet".to_string(),
        (false, "waste_not_tracked") => "Waste is not tracked yet".to_string(),
        (_, other) => other.to_string(),
    }
}

fn render_day_close_pdf(
    tenant_name: &str,
    report: &ComprehensiveDayCloseReport,
    report_hash: &str,
    signed_by_name: &str,
    signed_at: &str,
    signature_method: &str,
    locale: &ResolvedLocale,
) -> Vec<u8> {
    let is_es = locale.language == "es";
    let cur = &report.currency_code;
    let tz = &report.time_zone;
    let event_summary =
        |count: usize, amount: f64| format!("{count} · {}", format_money_pdf(cur, amount, locale));

    let mut rows: Vec<(bool, String, String)> = Vec::new();
    let title = if is_es {
        "Reporte firmado de cierre del día"
    } else {
        "Signed day-close report"
    };
    let subtitle = if is_es {
        "Evidencia inmutable del responsable"
    } else {
        "Immutable manager evidence"
    };
    let sig_label = match (is_es, signature_method) {
        (true, "pin") => "PIN del responsable",
        (true, "drawn") => "Firma en la pantalla",
        (true, _) => "Sesión iniciada",
        (false, "pin") => "Staff PIN",
        (false, "drawn") => "Signature drawn on screen",
        (false, _) => "Signed-in session",
    };

    rows.push((
        false,
        if is_es { "Negocio" } else { "Business" }.into(),
        to_pdf_text(tenant_name),
    ));
    rows.push((
        false,
        if is_es {
            "Día comercial"
        } else {
            "Business day"
        }
        .into(),
        report.date.clone(),
    ));
    rows.push((
        false,
        if is_es {
            "Reporte generado"
        } else {
            "Report generated"
        }
        .into(),
        format_datetime_pdf(&report.generated_at, tz, is_es),
    ));
    rows.push((
        false,
        if is_es { "Firmado por" } else { "Signed by" }.into(),
        to_pdf_text(signed_by_name),
    ));
    rows.push((
        false,
        if is_es { "Fecha de firma" } else { "Signed at" }.into(),
        format_datetime_pdf(signed_at, tz, is_es),
    ));
    rows.push((
        false,
        if is_es { "Firmado con" } else { "Signed with" }.into(),
        sig_label.into(),
    ));
    rows.push((
        false,
        if is_es { "Zona horaria" } else { "Time zone" }.into(),
        report.time_zone.clone(),
    ));
    rows.push((
        false,
        if is_es {
            "Huella SHA-256 del reporte"
        } else {
            "SHA-256 report hash"
        }
        .into(),
        report_hash.into(),
    ));

    // Sales summary
    rows.push((
        true,
        if is_es {
            "Resumen de ventas"
        } else {
            "Sales summary"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es {
            "Ventas brutas"
        } else {
            "Gross sales"
        }
        .into(),
        report.sales.count.to_string(),
    ));
    rows.push((
        false,
        "Subtotal".into(),
        format_money_pdf(cur, report.sales.subtotal, locale),
    ));
    rows.push((
        false,
        if is_es { "Descuentos" } else { "Discounts" }.into(),
        format_money_pdf(cur, report.sales.discounts, locale),
    ));
    rows.push((
        false,
        if is_es { "Impuestos" } else { "Taxes" }.into(),
        format_money_pdf(cur, report.sales.taxes, locale),
    ));
    rows.push((
        false,
        if is_es { "Propinas" } else { "Tips" }.into(),
        format_money_pdf(cur, report.sales.tips, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Cargos por servicio"
        } else {
            "Service charges"
        }
        .into(),
        format_money_pdf(cur, report.sales.service_charges, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Ingresos brutos"
        } else {
            "Gross revenue"
        }
        .into(),
        format_money_pdf(cur, report.sales.gross_revenue, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Monto devuelto"
        } else {
            "Refund amount"
        }
        .into(),
        format_money_pdf(cur, report.sales.refund_amount, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Ingresos netos"
        } else {
            "Net revenue"
        }
        .into(),
        format_money_pdf(cur, report.sales.net_revenue, locale),
    ));

    // Payment settlement
    let payments_title = if is_es {
        "Conciliación de pagos"
    } else {
        "Payment settlement"
    };
    rows.push((true, payments_title.into(), String::new()));
    if report.payments.is_empty() {
        rows.push((
            false,
            payments_title.into(),
            if is_es {
                "No se registraron pagos elegibles"
            } else {
                "No eligible payments recorded"
            }
            .into(),
        ));
    } else {
        let tx_word = if is_es {
            "transacciones"
        } else {
            "transactions"
        };
        for p in &report.payments {
            rows.push((
                false,
                payment_method_label_pdf(&p.method, is_es).into(),
                format!(
                    "{} · {} {tx_word}",
                    format_money_pdf(cur, p.amount, locale),
                    p.transaction_count
                ),
            ));
        }
    }

    // Transfer confirmations
    let transfers_title = if is_es {
        "Confirmaciones por transferencia"
    } else {
        "Transfer confirmations"
    };
    let tc = &report.transfer_confirmations;
    rows.push((true, transfers_title.into(), String::new()));
    rows.push((
        false,
        if is_es { "Confirmado" } else { "Confirmed" }.into(),
        format_money_pdf(cur, tc.confirmed, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Pendiente de confirmación"
        } else {
            "Pending confirmation"
        }
        .into(),
        format_money_pdf(cur, tc.pending, locale),
    ));
    rows.push((
        false,
        if is_es { "Rechazado" } else { "Rejected" }.into(),
        format_money_pdf(cur, tc.rejected, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Dinero no aplicado (excedente)"
        } else {
            "Unapplied surplus"
        }
        .into(),
        format_money_pdf(cur, tc.unapplied, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Abonos no absorbidos"
        } else {
            "Unabsorbed deposits"
        }
        .into(),
        event_summary(tc.not_applied.count, tc.not_applied.amount),
    ));
    if tc.destinations.is_empty() {
        rows.push((
            false,
            transfers_title.into(),
            if is_es {
                "Sin destinos de transferencia registrados"
            } else {
                "No transfer destinations recorded"
            }
            .into(),
        ));
    } else {
        let unit = if is_es { "transferencias" } else { "transfers" };
        let conf_lbl = if is_es { "Confirmado" } else { "Confirmed" };
        let pend_lbl = if is_es {
            "Pendiente de confirmación"
        } else {
            "Pending confirmation"
        };
        for dest in &tc.destinations {
            let dest_label = dest
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(if is_es {
                    "Destino sin asignar"
                } else {
                    "Unassigned destination"
                });
            rows.push((
                false,
                to_pdf_text(dest_label),
                format!(
                    "{} {unit} · {conf_lbl}: {} · {pend_lbl}: {}",
                    dest.count,
                    format_money_pdf(cur, dest.confirmed, locale),
                    format_money_pdf(cur, dest.pending, locale),
                ),
            ));
        }
    }

    // Cash reconciliation
    rows.push((
        true,
        if is_es {
            "Conciliación de caja"
        } else {
            "Cash reconciliation"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es {
            "Sesiones cerradas"
        } else {
            "Closed sessions"
        }
        .into(),
        report.cash.closed_sessions.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Abiertas al terminar el día"
        } else {
            "Open at day end"
        }
        .into(),
        report.cash.open_sessions.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Efectivo esperado"
        } else {
            "Expected cash"
        }
        .into(),
        format_money_pdf(cur, report.cash.expected, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Efectivo contado"
        } else {
            "Counted cash"
        }
        .into(),
        format_money_pdf(cur, report.cash.counted, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Diferencia de caja"
        } else {
            "Over / short"
        }
        .into(),
        format_money_pdf(cur, report.cash.over_short, locale),
    ));
    rows.push((
        false,
        if is_es {
            "Sesiones cuadradas"
        } else {
            "Balanced sessions"
        }
        .into(),
        report.cash.balanced_sessions.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Sesiones con diferencia"
        } else {
            "Sessions with discrepancy"
        }
        .into(),
        report.cash.discrepancy_sessions.to_string(),
    ));
    if let Some(ref notes) = report.cash.cashier_notes
        && !notes.is_empty()
    {
        rows.push((
            false,
            if is_es {
                "Notas de cierre del cajero"
            } else {
                "Cashier closing notes"
            }
            .into(),
            notes.len().to_string(),
        ));
        for item in notes {
            let mut who_parts = vec![item.register_name.as_str()];
            if let Some(ref name) = item.cashier_name
                && !name.is_empty()
            {
                who_parts.push(name.as_str());
            }
            let who = who_parts.join(" · ");
            let recorded = format!(
                "{} · {}",
                format_datetime_pdf(&item.recorded_at, tz, is_es),
                format_money_pdf(cur, item.over_short, locale)
            );
            rows.push((
                false,
                if is_es { "Cajero" } else { "Cashier" }.into(),
                format!("{}\n{}", to_pdf_text(&who), to_pdf_text(&recorded)),
            ));
            rows.push((
                false,
                if is_es {
                    "Nota del cajero"
                } else {
                    "Cashier note"
                }
                .into(),
                to_pdf_text(&item.note),
            ));
            let mut verdict_parts = Vec::new();
            if let Some(ref r) = item.difference_reason
                && !r.is_empty()
            {
                verdict_parts.push(difference_reason_label_pdf(r, is_es));
            }
            if let Some(ref dn) = item.difference_note
                && !dn.trim().is_empty()
            {
                verdict_parts.push(dn.clone());
            }
            if !verdict_parts.is_empty() {
                rows.push((
                    false,
                    if is_es {
                        "Dictamen del encargado"
                    } else {
                        "Manager reason"
                    }
                    .into(),
                    to_pdf_text(&verdict_parts.join(" — ")),
                ));
            }
        }
    }

    // Fiscal documents
    rows.push((
        true,
        if is_es {
            "Documentos fiscales"
        } else {
            "Fiscal documents"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es { "Documentos" } else { "Documents" }.into(),
        report.fiscal.total.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Monto fiscal neto"
        } else {
            "Net fiscal amount"
        }
        .into(),
        format_money_pdf(cur, report.fiscal.total_amount, locale),
    ));
    let fs = &report.fiscal.by_status;
    let fiscal_statuses: [(&str, &str, i64); 8] = [
        ("Pendientes", "Pending", fs.pending),
        ("Enviados", "Sent", fs.sent),
        ("Aceptados", "Accepted", fs.accepted),
        ("Rechazados", "Rejected", fs.rejected),
        ("Contingencia", "Contingency", fs.contingency),
        ("Anulados", "Voided", fs.voided),
        (
            "Corrección solicitada",
            "Correction requested",
            fs.notified_correction,
        ),
        ("Envío parcial", "Partially sent", fs.partial_send),
    ];
    for (lbl_es, lbl_en, count) in fiscal_statuses {
        if count > 0 {
            rows.push((
                false,
                if is_es { lbl_es } else { lbl_en }.into(),
                count.to_string(),
            ));
        }
    }

    // Voids, refunds and discards
    rows.push((
        true,
        if is_es {
            "Anulaciones y devoluciones"
        } else {
            "Voids and refunds"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es { "Anulaciones" } else { "Voids" }.into(),
        event_summary(
            report.adjustments.voids.count.max(0) as usize,
            report.adjustments.voids.amount,
        ),
    ));
    rows.push((
        false,
        if is_es { "Devoluciones" } else { "Refunds" }.into(),
        event_summary(
            report.adjustments.refunds.count.max(0) as usize,
            report.adjustments.refunds.amount,
        ),
    ));
    if let Some(ref discards) = report.adjustments.discards {
        rows.push((
            false,
            if is_es {
                "Cuentas descartadas"
            } else {
                "Discarded checks"
            }
            .into(),
            event_summary(discards.count.max(0) as usize, discards.amount),
        ));
    }

    // Anomaly summary
    rows.push((
        true,
        if is_es {
            "Resumen de anomalías"
        } else {
            "Anomaly summary"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es {
            "Señales totales"
        } else {
            "Total signals"
        }
        .into(),
        report.anomalies.total.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Severidad alta"
        } else {
            "High severity"
        }
        .into(),
        report.anomalies.high.to_string(),
    ));
    rows.push((
        false,
        if is_es {
            "Severidad media"
        } else {
            "Medium severity"
        }
        .into(),
        report.anomalies.medium.to_string(),
    ));
    let ak = &report.anomalies.by_kind;
    let anomaly_kinds: [(&str, &str, usize); 4] = [
        (
            "Tickets por hora",
            "Tickets per hour",
            ak.tickets_per_hour_spike,
        ),
        ("Tasa de anulaciones", "Void rate", ak.void_rate),
        ("Monto de devoluciones", "Refund amount", ak.refund_amount),
        (
            "Sesiones sin venta",
            "No-sale sessions",
            ak.no_sale_sessions,
        ),
    ];
    for (lbl_es, lbl_en, count) in anomaly_kinds {
        if count > 0 {
            rows.push((
                false,
                if is_es { lbl_es } else { lbl_en }.into(),
                count.to_string(),
            ));
        }
    }

    // Coverage and readiness
    rows.push((
        true,
        if is_es {
            "Cobertura y preparación"
        } else {
            "Coverage and readiness"
        }
        .into(),
        String::new(),
    ));
    rows.push((
        false,
        if is_es {
            "Listo al firmar"
        } else {
            "Ready at signing"
        }
        .into(),
        if report.readiness.ready_to_sign {
            if is_es { "Sí" } else { "Yes" }
        } else {
            "No"
        }
        .into(),
    ));
    let none_lbl = if is_es { "Ninguno" } else { "None" };
    let blockers_text = if report.readiness.blockers.is_empty() {
        none_lbl.to_string()
    } else {
        report
            .readiness
            .blockers
            .iter()
            .map(|c| readiness_label_pdf(c, is_es))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let warnings_text = if report.readiness.warnings.is_empty() {
        none_lbl.to_string()
    } else {
        report
            .readiness
            .warnings
            .iter()
            .map(|c| readiness_label_pdf(c, is_es))
            .collect::<Vec<_>>()
            .join(", ")
    };
    rows.push((
        false,
        if is_es { "Bloqueos" } else { "Blockers" }.into(),
        blockers_text,
    ));
    rows.push((
        false,
        if is_es { "Advertencias" } else { "Warnings" }.into(),
        warnings_text,
    ));
    rows.push((
        false,
        if is_es { "Comisiones" } else { "Commissions" }.into(),
        if is_es {
            "Las comisiones aún no se registran"
        } else {
            "Commissions are not tracked yet"
        }
        .into(),
    ));
    rows.push((
        false,
        if is_es { "Mermas" } else { "Waste" }.into(),
        if is_es {
            "Las mermas aún no se registran"
        } else {
            "Waste is not tracked yet"
        }
        .into(),
    ));

    // Build multipage A4 PDF 1.4 streams (595.28 x 841.89 pt)
    let mut pages: Vec<String> = Vec::new();
    let mut stream = String::new();
    // First-page header banner
    stream.push_str("0.118 0.369 0.647 rg 40 725 515 77 re f\n");
    stream.push_str(&format!(
        "1 1 1 rg BT /F2 17 Tf 54 772 Td ({}) Tj ET\n",
        escape_pdf_winansi(title)
    ));
    stream.push_str(&format!(
        "1 1 1 rg BT /F1 9 Tf 54 748 Td ({}) Tj ET\n",
        escape_pdf_winansi(subtitle)
    ));
    let mut y = 706.0_f64;

    for (is_section, label, value) in rows {
        if is_section {
            if y - 34.0 < 48.0 {
                pages.push(std::mem::take(&mut stream));
                y = 796.0;
            }
            y -= 6.0;
            stream.push_str(&format!(
                "0.945 0.961 0.976 rg 40 {:.1} 515 20 re f\n",
                y - 5.0
            ));
            stream.push_str(&format!(
                "0.118 0.227 0.373 rg BT /F2 10 Tf 48 {:.1} Td ({}) Tj ET\n",
                y + 2.0,
                escape_pdf_winansi(&label)
            ));
            y -= 22.0;
        } else {
            let wrapped = wrap_pdf_lines(&value, 56);
            let row_height = (wrapped.len() as f64 * 12.0).max(14.0);
            if y - row_height < 48.0 {
                pages.push(std::mem::take(&mut stream));
                y = 796.0;
            }
            stream.push_str(&format!(
                "0.329 0.369 0.439 rg BT /F1 9 Tf 40 {:.1} Td ({}) Tj ET\n",
                y,
                escape_pdf_winansi(&label)
            ));
            for (line_idx, line_text) in wrapped.iter().enumerate() {
                let ly = y - (line_idx as f64 * 12.0);
                stream.push_str(&format!(
                    "0.078 0.118 0.188 rg BT /F1 9 Tf 230 {:.1} Td ({}) Tj ET\n",
                    ly,
                    escape_pdf_winansi(line_text)
                ));
            }
            y -= row_height;
        }
    }
    pages.push(stream);

    let footer = if is_es {
        "Evidencia inmutable de cierre de Puntovivo"
    } else {
        "Puntovivo immutable day-close evidence"
    };
    let total_pages = pages.len();
    for (idx, page_stream) in pages.iter_mut().enumerate() {
        page_stream.push_str(&format!(
            "0.392 0.455 0.545 rg BT /F1 7.5 Tf 40 24 Td ({}) Tj ET\n",
            escape_pdf_winansi(footer)
        ));
        page_stream.push_str(&format!(
            "0.392 0.455 0.545 rg BT /F1 7.5 Tf 535 24 Td ({}/{total_pages}) Tj ET\n",
            idx + 1
        ));
    }

    // Object layout: 1=Catalog, 2=Pages, 3=F1, 4=F2, 5=Info, then (Page, Content) pairs
    let mut page_obj_ids = Vec::with_capacity(total_pages);
    let mut objects = Vec::with_capacity(5 + total_pages * 2);
    objects.push("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string());
    let kids_placeholder = 1; // replaced below
    objects.push(String::new());
    objects.push(
        "3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n"
            .to_string(),
    );
    objects.push(
        "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>\nendobj\n"
            .to_string(),
    );
    let info_title = format!("{title} {}", report.date);
    objects.push(format!(
        "5 0 obj\n<< /Title ({}) /Subject ({}) /Author ({}) /Creator (Puntovivo) /CreationDate ({}) >>\nendobj\n",
        escape_pdf_winansi(&info_title),
        escape_pdf_winansi(subtitle),
        escape_pdf_winansi(&to_pdf_text(tenant_name)),
        pdf_creation_date(signed_at),
    ));

    let mut next_id = 6usize;
    for page_stream in &pages {
        let page_id = next_id;
        let content_id = next_id + 1;
        next_id += 2;
        page_obj_ids.push(format!("{page_id} 0 R"));
        objects.push(format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        ));
        let bytes = page_stream.as_bytes();
        objects.push(format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            bytes.len(),
            page_stream
        ));
    }
    objects[kids_placeholder] = format!(
        "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {total_pages} >>\nendobj\n",
        page_obj_ids.join(" ")
    );

    let mut pdf = Vec::with_capacity(4096);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    let file_id: String = report_hash
        .chars()
        .take(32)
        .collect::<String>()
        .to_uppercase();
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R /ID [<{file_id}><{file_id}>] >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// Only Fastify holds VAPID keys and delivers owner push notifications.
pub fn has_day_sealed_push_subscriber(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
) -> Result<bool, DbError> {
    if !crate::modules::is_module_active_for_tenant(conn, tenant_id, "companion")? {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM push_subscriptions ps
            INNER JOIN users u ON u.id = ps.user_id AND u.tenant_id = ps.tenant_id
            WHERE ps.tenant_id = ?1
              AND ps.user_id <> ?2
              AND COALESCE(u.is_active, 1) = 1
              AND u.role IN ('admin', 'manager')
        )",
        params![tenant_id, actor_id],
        |r| r.get(0),
    )?)
}

// ============================================================================
// reports.dayClose.signOff
// ============================================================================

#[derive(Debug, Clone)]
pub struct SignerInfo {
    pub id: String,
    pub name: String,
    pub tenant_name: String,
    pub staff_pin_hash: Option<String>,
}

pub fn load_day_close_signer(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
    date: &str,
) -> Result<SignerInfo, DayCloseActionError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM day_close_signoffs WHERE tenant_id = ?1 AND business_date = ?2",
            params![tenant_id, date],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(signoff_id) = existing {
        return Err(DayCloseActionError::AlreadySigned {
            date: date.to_string(),
            signoff_id: Some(signoff_id),
        });
    }

    let signer = conn
        .query_row(
            "SELECT u.id, u.name, t.name, u.staff_pin_hash
             FROM users u
             INNER JOIN tenants t ON u.tenant_id = t.id
             WHERE u.id = ?1 AND u.tenant_id = ?2",
            params![actor_id, tenant_id],
            |r| {
                Ok(SignerInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    tenant_name: r.get(2)?,
                    staff_pin_hash: r.get(3)?,
                })
            },
        )
        .optional()?;
    signer.ok_or(DayCloseActionError::SignerNotFound)
}

#[allow(clippy::too_many_arguments)]
pub fn sign_day_close_tx(
    conn: &mut Connection,
    tenant_id: &str,
    signer: &SignerInfo,
    date: &str,
    operation_id: &str,
    signature_method: &str,
    signature_path: Option<&str>,
    audit_key: Option<&AuditAnchorKey>,
) -> Result<DayCloseSignoffMetadataOutput, DayCloseActionError> {
    // Open IMMEDIATE before reading readiness/snapshot so no concurrent sale,
    // void, return, or session reopen can slip in before the immutable seal.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let concurrent: Option<String> = tx
        .query_row(
            "SELECT id FROM day_close_signoffs WHERE tenant_id = ?1 AND business_date = ?2",
            params![tenant_id, date],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(signoff_id) = concurrent {
        return Err(DayCloseActionError::AlreadySigned {
            date: date.to_string(),
            signoff_id: Some(signoff_id),
        });
    }

    let (report, locale, alerts) =
        compute_comprehensive_day_close_report_in_conn(&tx, tenant_id, date)?;
    if !report.readiness.ready_to_sign {
        return Err(DayCloseActionError::NotReady {
            date: date.to_string(),
            blockers: report.readiness.blockers,
        });
    }

    let signed_at = now_iso_utc();
    let report_snapshot = serde_json::to_value(&report)
        .map_err(|e| DayCloseActionError::Internal(format!("serialize day close snapshot: {e}")))?;
    let report_hash = hash_canonical_input(&report_snapshot);
    let report_snapshot_json = serde_json::to_string(&report_snapshot)
        .map_err(|e| DayCloseActionError::Internal(format!("stringify day close snapshot: {e}")))?;

    let pdf_bytes = render_day_close_pdf(
        &signer.tenant_name,
        &report,
        &report_hash,
        &signer.name,
        &signed_at,
        signature_method,
        &locale,
    );
    if pdf_bytes.len() > MAX_DAY_CLOSE_PDF_BYTES {
        return Err(DayCloseActionError::Internal(format!(
            "Day-close PDF exceeds {MAX_DAY_CLOSE_PDF_BYTES} bytes"
        )));
    }

    let id = nanoid_21();
    let artifact_id = nanoid_21();
    let payload_hash = hex::encode(Sha256::digest(&pdf_bytes));
    let hash_prefix: String = report_hash.chars().take(8).collect();
    let filename = format!("puntovivo-cierre-{date}-{hash_prefix}.pdf");
    let byte_size = pdf_bytes.len() as i64;

    let insert_res = tx.execute(
        "INSERT INTO day_close_signoffs (
            id, tenant_id, business_date, schema_version, time_zone, currency_code,
            report_snapshot, report_hash, signed_by_user_id, signed_by_name, signed_at,
            signature_method, signature_path
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13
         )",
        params![
            &id,
            tenant_id,
            date,
            DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
            &report.time_zone,
            &report.currency_code,
            &report_snapshot_json,
            &report_hash,
            &signer.id,
            &signer.name,
            &signed_at,
            signature_method,
            signature_path,
        ],
    );
    if let Err(err) = insert_res {
        let msg = err.to_string();
        if msg.contains("UNIQUE")
            && msg.contains("day_close_signoffs.tenant_id")
            && msg.contains("day_close_signoffs.business_date")
        {
            return Err(DayCloseActionError::AlreadySigned {
                date: date.to_string(),
                signoff_id: None,
            });
        }
        return Err(DayCloseActionError::from(err));
    }

    tx.execute(
        "INSERT INTO day_close_artifacts (
            id, tenant_id, signoff_id, renderer_version, locale, filename,
            mime_type, byte_size, payload_hash, report_hash, payload, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12
         )",
        params![
            &artifact_id,
            tenant_id,
            &id,
            DAY_CLOSE_PDF_RENDERER_VERSION,
            &locale.locale,
            &filename,
            DAY_CLOSE_PDF_MIME_TYPE,
            byte_size,
            &payload_hash,
            &report_hash,
            &pdf_bytes,
            &signed_at,
        ],
    )?;

    let after_audit = json!({
        "businessDate": date,
        "schemaVersion": DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
        "timeZone": report.time_zone,
        "currencyCode": report.currency_code,
        "reportHash": report_hash,
        "signedAt": signed_at,
        "pdfArtifactId": artifact_id,
        "pdfPayloadHash": payload_hash,
        "pdfByteSize": byte_size,
        "pdfFilename": filename,
        "signatureMethod": signature_method,
    });
    let meta = json!({ "attestationAccepted": true });
    persist_anomaly_audit_logs_in_tx(&tx, tenant_id, &alerts, audit_key);
    write_audit_log_in_tx(
        &tx,
        audit_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id: &signer.id,
            action: "day_close.sign_off",
            resource_type: "day_close_signoff",
            resource_id: &id,
            before: None,
            after: Some(&after_audit),
            metadata: Some(&meta),
            operation_id: Some(operation_id),
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(DayCloseSignoffMetadataOutput {
        id,
        date: date.to_string(),
        schema_version: DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
        time_zone: report.time_zone,
        currency_code: report.currency_code,
        report_hash,
        signed_at: signed_at.clone(),
        signed_by: DayCloseSignerDto {
            id: signer.id.clone(),
            name: signer.name.clone(),
        },
        pdf: Some(DayClosePdfArtifactOutput {
            id: artifact_id,
            renderer_version: DAY_CLOSE_PDF_RENDERER_VERSION,
            locale: locale.locale,
            filename,
            mime_type: DAY_CLOSE_PDF_MIME_TYPE.to_string(),
            byte_size,
            payload_hash,
            created_at: signed_at,
        }),
        signature_method: signature_method.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_locale_es() -> ResolvedLocale {
        ResolvedLocale {
            locale: "es-CO".to_string(),
            language: "es".to_string(),
            country_code: "CO".to_string(),
            currency: "COP".to_string(),
            currency_symbol: "$".to_string(),
            legal_decimals: 2,
            display_decimals: 0,
            timezone: "America/Bogota".to_string(),
            first_day_of_week: 0,
            date_format_short: String::new(),
            locale_override: None,
            currency_override: None,
            timezone_override: None,
            first_day_of_week_override: None,
            version: 1,
            ui_locale_ready: true,
            is_fallback: false,
        }
    }

    #[test]
    fn pdf_money_matches_intl_and_stays_encodable() {
        for (tag, currency, decimals, amount, expected) in [
            ("es-CO", "COP", 0, 1234.5, "$\u{a0}1.235"),
            ("es-CL", "CLP", 0, -1234.5, "$-1.235"),
            ("es-PY", "PYG", 0, -1234.5, "Gs.\u{a0}-1.235"),
            ("es-GT", "GTQ", 2, 1234.5, "Q\u{a0}1,234.50"),
            ("es-HN", "HNL", 2, -1234.5, "-L\u{a0}1,234.50"),
            ("es-NI", "NIO", 2, 1234.5, "C$1,234.50"),
            ("es-DO", "DOP", 2, 1234.5, "RD$1,234.50"),
            ("es-VE", "VES", 2, -1234.5, "Bs.S-1.234,50"),
            ("es-BO", "BOB", 2, 1234.5, "Bs\u{a0}1.234,50"),
            ("es-PA", "PAB", 2, 1234.5, "B/.\u{a0}1,234.50"),
            ("es-EC", "USD", 2, 1234.5, "$1.234,50"),
            ("en-US", "USD", 2, 1234.5, "$1,234.50"),
            ("es-CO", "USD", 2, 1234.5, "US$\u{a0}1.234,50"),
            ("en-US", "COP", 0, 1234.5, "COP\u{a0}1,235"),
            ("es", "COP", 0, 1234.5, "1235\u{a0}COP"),
            // The built-in PDF font has no colon sign, narrow space or Arabic digits.
            ("es-CR", "CRC", 2, -1234.5, "-CRC\u{a0}1\u{a0}234,50"),
            ("fr-FR", "USD", 2, 1234.5, "1\u{a0}234,50\u{a0}$US"),
            ("ar-EG", "USD", 2, -1234.5, "-USD\u{a0}1,234.50"),
        ] {
            let locale = ResolvedLocale {
                locale: tag.to_string(),
                currency: currency.to_string(),
                display_decimals: decimals,
                ..sample_locale_es()
            };
            let text = format_money_pdf(currency, amount, &locale);
            assert_eq!(text, expected, "{tag} {currency}");
            assert!(text.chars().all(|c| winansi_code(c).is_some()));
        }
    }

    #[test]
    fn render_day_close_pdf_includes_all_sections_winansi_info_and_paginates() {
        let notes: Vec<DayCloseCashierNoteDto> = (0..18)
            .map(|i| DayCloseCashierNoteDto {
                session_id: format!("cs-{i}"),
                register_name: format!("Caja {i}"),
                cashier_name: Some("Ana María".to_string()),
                over_short: -1500.0,
                note: "Faltante por “cambio”… €10 • prueba — ok".to_string(),
                recorded_at: "2026-05-10T20:30:00.000Z".to_string(),
                difference_reason: Some("wrong_change".to_string()),
                difference_note: Some("Verificado con arqueo ‘final’".to_string()),
            })
            .collect();
        let report = ComprehensiveDayCloseReport {
            date: "2026-05-10".to_string(),
            time_zone: "America/Bogota".to_string(),
            currency_code: "COP".to_string(),
            generated_at: "2026-05-10T20:30:00.000Z".to_string(),
            window: DayCloseWindowDto {
                start: "2026-05-10T05:00:00.000Z".to_string(),
                end_exclusive: "2026-05-11T05:00:00.000Z".to_string(),
            },
            sales: DayCloseSalesDto {
                count: 5,
                subtotal: 10000.0,
                discounts: 500.0,
                taxes: 1805.0,
                tips: 1000.0,
                service_charges: 800.0,
                gross_revenue: 13105.0,
                refund_amount: 1000.0,
                net_revenue: 12105.0,
            },
            payments: vec![DayClosePaymentDto {
                method: "cash".to_string(),
                amount: 13105.0,
                transaction_count: 5,
            }],
            transfer_confirmations: TransferConfirmationsDto {
                sale_total: 0.0,
                reported: 0.0,
                confirmed: 0.0,
                pending: 0.0,
                rejected: 0.0,
                legacy: 0.0,
                superseded: 0.0,
                unapplied: 0.0,
                shortfall_accepted: 0.0,
                not_applied: NotAppliedDepositsDto {
                    count: 1,
                    amount: 500.0,
                    by_reason: NotAppliedByReasonDto {
                        tender_rejected: NotAppliedDepositBucketDto {
                            count: 0,
                            amount: 0.0,
                        },
                        tender_cancelled: NotAppliedDepositBucketDto {
                            count: 0,
                            amount: 0.0,
                        },
                        other: NotAppliedDepositBucketDto {
                            count: 1,
                            amount: 500.0,
                        },
                    },
                },
                by_status: TransferStatusCountsDto {
                    pending: 0,
                    customer_reported: 0,
                    manual_confirmed: 0,
                    provider_confirmed: 0,
                    rejected: 0,
                    needs_reconciliation: 0,
                    cancelled: 0,
                    legacy: 0,
                },
                destinations: vec![],
            },
            cash: DayCloseCashDto {
                closed_sessions: 1,
                open_sessions: 0,
                expected: 10000.0,
                counted: 8500.0,
                over_short: -1500.0,
                balanced_sessions: 0,
                discrepancy_sessions: 1,
                cashier_notes: Some(notes),
            },
            fiscal: DayCloseFiscalDto {
                total: 2,
                total_amount: 13105.0,
                by_status: FiscalStatusCountsDto {
                    pending: 0,
                    sent: 0,
                    accepted: 2,
                    rejected: 0,
                    contingency: 0,
                    voided: 0,
                    notified_correction: 0,
                    partial_send: 0,
                },
            },
            adjustments: DayCloseAdjustmentsDto {
                voids: DayCloseEventSummaryDto {
                    count: 1,
                    amount: 500.0,
                },
                refunds: DayCloseEventSummaryDto {
                    count: 1,
                    amount: 1000.0,
                },
                discards: Some(DayCloseEventSummaryDto {
                    count: 1,
                    amount: 300.0,
                }),
            },
            anomalies: DayCloseAnomaliesDto {
                total: 1,
                high: 1,
                medium: 0,
                by_kind: AnomalyKindCountsDto {
                    tickets_per_hour_spike: 1,
                    void_rate: 0,
                    refund_amount: 0,
                    no_sale_sessions: 0,
                },
            },
            capabilities: DayCloseCapabilitiesDto {
                commissions: "not_tracked",
                waste: "not_tracked",
            },
            readiness: DayCloseReadinessDto {
                ready_to_sign: true,
                blockers: vec![],
                warnings: vec!["commissions_not_tracked".to_string()],
            },
        };

        let pdf = render_day_close_pdf(
            "Tienda Central",
            &report,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "Laura Pérez",
            "2026-05-10T20:30:00.000Z",
            "pin",
            &sample_locale_es(),
        );
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Info 5 0 R"));
        assert!(text.contains("/Creator (Puntovivo)"));
        assert!(text.contains("/CreationDate (D:20260510203000Z)"));
        // Multipage (18 cashier notes overflow a single A4 page)
        assert!(
            text.contains("/Count 2") || text.contains("/Count 3"),
            "pdf={text}"
        );
        assert!(text.contains("(1/"), "missing page 1 footer");
        // Local Bogota time (20:30 UTC -> 15:30 America/Bogota), never raw ISO UTC
        assert!(text.contains("10 may 2026, 15:30:00"), "missing local time");
        assert!(!text.contains("2026-05-10T20:30:00.000Z"));
        // All sections present
        for needle in [
            "Resumen de ventas",
            "Propinas",
            "Cargos por servicio",
            "Conciliaci\\363n de pagos",
            "Confirmaciones por transferencia",
            "Conciliaci\\363n de caja",
            "Notas de cierre del cajero",
            "Dictamen del encargado",
            "Documentos fiscales",
            "Aceptados",
            "Anulaciones y devoluciones",
            "Cuentas descartadas",
            "Resumen de anomal\\355as",
            "Tickets por hora",
            "Cobertura y preparaci\\363n",
            "Comisiones",
            "Mermas",
        ] {
            assert!(text.contains(needle), "missing PDF needle: {needle}");
        }
        // WinAnsi punctuation preserved as octal escapes, not '?'
        for oct in [
            "\\223", "\\224", "\\205", "\\200", "\\225", "\\227", "\\221", "\\222",
        ] {
            assert!(text.contains(oct), "missing WinAnsi escape {oct}");
        }
    }
}
