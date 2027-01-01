//! Local statistical anomaly detection (4 detectors) + snooze persistence,
//! mirroring `packages/server/src/services/ai/anomalyDetection/*` except for the
//! site scope, which Fastify applies to the cashiers and not to the transactions.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ai::AiDbError;
use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::{DbError, DbPool, nanoid_21};

pub const ANALYSIS_WINDOW_DAYS: i64 = 30;
pub const MAHALANOBIS_THRESHOLD: f64 = 3.0;
pub const HIGH_SEVERITY_THRESHOLD: f64 = 4.5;
pub const MIN_SAMPLE_SIZE: usize = 5;
pub const REFUND_TOP_K: usize = 10;
pub const MIN_NOSALE_DURATION_MS: f64 = (30 * 60 * 1000) as f64;
pub const MIN_PERSONAL_HOURS: usize = 5;
const LOO_EXTREME_DISTANCE: f64 = 99.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnomalyKind {
    TicketsPerHourSpike,
    VoidRate,
    RefundAmount,
    NoSaleSessions,
}

impl AnomalyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TicketsPerHourSpike => "ticketsPerHourSpike",
            Self::VoidRate => "voidRate",
            Self::RefundAmount => "refundAmount",
            Self::NoSaleSessions => "noSaleSessions",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnomalySeverity {
    Medium,
    High,
}

impl AnomalySeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyAlertDto {
    pub id: String,
    pub kind: AnomalyKind,
    pub cashier_id: Option<String>,
    pub cashier_name: Option<String>,
    pub severity: AnomalySeverity,
    pub observed: f64,
    pub baseline_mean: f64,
    pub baseline_std_dev: f64,
    pub distance: f64,
    pub occurred_at: String,
    pub evidence_ref: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalySeverityCountsDto {
    pub medium: usize,
    pub high: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyKindCountsDto {
    pub tickets_per_hour_spike: usize,
    pub void_rate: usize,
    pub refund_amount: usize,
    pub no_sale_sessions: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomalyDetectionResultDto {
    pub alerts: Vec<AnomalyAlertDto>,
    pub total_count: usize,
    pub severity_counts: AnomalySeverityCountsDto,
    pub kind_counts: AnomalyKindCountsDto,
}

// ============================================================================
// Pure Statistics
// ============================================================================

pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().sum::<f64>() / xs.len() as f64
}

pub fn std_dev(xs: &[f64], xs_mean: f64) -> f64 {
    if xs.len() < 2 {
        return 0.0;
    }
    let acc: f64 = xs
        .iter()
        .map(|&x| {
            let d = x - xs_mean;
            d * d
        })
        .sum();
    (acc / (xs.len() - 1) as f64).sqrt()
}

pub fn z_score(value: f64, xs_mean: f64, sd: f64) -> f64 {
    if sd == 0.0 {
        0.0
    } else {
        (value - xs_mean) / sd
    }
}

pub fn leave_one_out_z_score(idx: usize, population: &[f64]) -> f64 {
    if population.len() < 2 || idx >= population.len() {
        return 0.0;
    }
    let others: Vec<f64> = population
        .iter()
        .enumerate()
        .filter_map(|(i, &v)| (i != idx).then_some(v))
        .collect();
    let m = mean(&others);
    let sd = std_dev(&others, m);
    let value = population[idx];
    if sd == 0.0 {
        if value == m {
            0.0
        } else {
            LOO_EXTREME_DISTANCE
        }
    } else {
        (value - m) / sd
    }
}

pub fn severity_from_distance(distance: f64) -> Option<AnomalySeverity> {
    if !distance.is_finite() {
        return None;
    }
    let abs = distance.abs();
    if abs < MAHALANOBIS_THRESHOLD {
        None
    } else if abs >= HIGH_SEVERITY_THRESHOLD {
        Some(AnomalySeverity::High)
    } else {
        Some(AnomalySeverity::Medium)
    }
}

// ============================================================================
// Snoozes & Site Scoping
// ============================================================================

/// A snooze made at one site stores that site in `evidence_ref`. A reader that knows nothing of
/// sites then matches no alert, instead of hiding those of every site.
fn snoozed_evidence(site_id: Option<&str>, evidence_ref: Option<&str>) -> Option<String> {
    match site_id {
        Some(site) => Some(format!("site:{site}:{}", evidence_ref.unwrap_or(""))),
        None => evidence_ref.map(ToString::to_string),
    }
}

fn snooze_key(kind: &str, cashier_id: Option<&str>, evidence_ref: Option<&str>) -> String {
    format!(
        "{kind}|{}|{}",
        cashier_id.unwrap_or(""),
        evidence_ref.unwrap_or("")
    )
}

/// The tenant's snoozes in force, matched the same way by the alert list and the day close.
pub(crate) struct ActiveSnoozes {
    keys: HashSet<String>,
    /// The only active site: what was silenced there is silenced for the whole business.
    only_site: Option<String>,
}

impl ActiveSnoozes {
    pub(crate) fn load(conn: &Connection, tenant_id: &str, now_iso: &str) -> Result<Self, DbError> {
        let keys = conn
            .prepare(
                "SELECT kind, cashier_id, evidence_ref
                 FROM ai_anomaly_snoozes
                 WHERE tenant_id = ?1 AND snoozed_until > ?2",
            )?
            .query_map(params![tenant_id, now_iso], |r| {
                let (cashier, evidence): (Option<String>, Option<String>) = (r.get(1)?, r.get(2)?);
                let kind: String = r.get(0)?;
                Ok(snooze_key(&kind, cashier.as_deref(), evidence.as_deref()))
            })?
            .collect::<Result<_, _>>()?;
        let only_site = conn.query_row(
            "SELECT CASE WHEN COUNT(*) = 1 THEN MIN(id) END
             FROM sites WHERE tenant_id = ?1 AND is_active = 1",
            [tenant_id],
            |r| r.get(0),
        )?;
        Ok(Self { keys, only_site })
    }

    /// A snooze without a site covers every site; one made at a site covers that site only.
    pub(crate) fn cover(
        &self,
        kind: &str,
        cashier_id: Option<&str>,
        evidence_ref: Option<&str>,
        site_id: Option<&str>,
    ) -> bool {
        let site_id = site_id.or(self.only_site.as_deref());
        [None, site_id].into_iter().any(|site| {
            [evidence_ref, None].into_iter().any(|evidence| {
                let evidence = snoozed_evidence(site, evidence);
                self.keys
                    .contains(&snooze_key(kind, cashier_id, evidence.as_deref()))
            })
        })
    }
}

/// Keeps a sale `s` only when its cash session belongs to site `?4`, if there is one.
/// A cashier can work at several sites, so the site comes from the transaction.
const SALE_AT_SITE: &str = "(?4 IS NULL OR EXISTS (
    SELECT 1 FROM cash_sessions site_cs
    WHERE site_cs.id = s.cash_session_id
      AND site_cs.tenant_id = ?1
      AND site_cs.site_id = ?4))";

// ============================================================================
// Sub-detectors
// ============================================================================

fn detect_tickets_per_hour_spikes(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_iso: &str,
    site_id: Option<&str>,
) -> Result<Vec<AnomalyAlertDto>, DbError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT s.created_by, u.name, substr(s.created_at, 1, 13) AS hour_bucket, COUNT(*)
         FROM sales s
         LEFT JOIN users u ON s.created_by = u.id
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND s.created_at >= ?2
           AND s.created_at <= ?3
           AND {SALE_AT_SITE}
         GROUP BY s.created_by, u.name, substr(s.created_at, 1, 13)"
    ))?;
    let rows: Vec<(String, Option<String>, String, f64)> = stmt
        .query_map(params![tenant_id, from_iso, to_iso, site_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as f64))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    struct CashierBuckets {
        name: Option<String>,
        counts: Vec<(String, f64)>,
    }
    let mut by_cashier: HashMap<String, CashierBuckets> = HashMap::new();
    for (cid, name, hour_bucket, count) in rows {
        if cid.is_empty() {
            continue;
        }
        by_cashier
            .entry(cid)
            .or_insert_with(|| CashierBuckets {
                name,
                counts: Vec::new(),
            })
            .counts
            .push((hour_bucket, count));
    }

    let mut alerts = Vec::new();
    for (cashier_id, CashierBuckets { name, counts }) in by_cashier {
        if counts.len() < MIN_PERSONAL_HOURS {
            continue;
        }
        let values: Vec<f64> = counts.iter().map(|(_, c)| *c).collect();
        let personal_mean = mean(&values);
        let personal_sd = std_dev(&values, personal_mean);
        if personal_sd == 0.0 {
            continue;
        }
        for (hour_bucket, count) in counts {
            let z = z_score(count, personal_mean, personal_sd);
            let Some(severity) = severity_from_distance(z) else {
                continue;
            };
            if z < 0.0 {
                continue;
            }
            alerts.push(AnomalyAlertDto {
                id: nanoid_21(),
                kind: AnomalyKind::TicketsPerHourSpike,
                cashier_id: Some(cashier_id.clone()),
                cashier_name: name.clone(),
                severity,
                observed: count,
                baseline_mean: personal_mean,
                baseline_std_dev: personal_sd,
                distance: z,
                occurred_at: format!("{hour_bucket}:00:00.000Z"),
                evidence_ref: None,
            });
        }
    }
    Ok(alerts)
}

fn detect_void_rate_outliers(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_iso: &str,
    site_id: Option<&str>,
) -> Result<Vec<AnomalyAlertDto>, DbError> {
    let mut v_stmt = conn.prepare(&format!(
        "SELECT al.actor_id, u.name, COUNT(*)
         FROM audit_logs al
         LEFT JOIN users u ON al.actor_id = u.id
         WHERE al.tenant_id = ?1
           AND al.action = 'sale.void'
           AND al.created_at >= ?2
           AND al.created_at <= ?3
           AND (?4 IS NULL OR EXISTS (
                SELECT 1 FROM sales s
                WHERE s.id = al.resource_id AND s.tenant_id = ?1 AND {SALE_AT_SITE}))
         GROUP BY al.actor_id, u.name"
    ))?;
    let void_rows: Vec<(String, Option<String>, f64)> = v_stmt
        .query_map(params![tenant_id, from_iso, to_iso, site_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as f64))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut s_stmt = conn.prepare(&format!(
        "SELECT s.created_by, COUNT(*)
         FROM sales s
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND s.created_at >= ?2
           AND s.created_at <= ?3
           AND {SALE_AT_SITE}
         GROUP BY s.created_by"
    ))?;
    let sale_rows: Vec<(String, f64)> = s_stmt
        .query_map(params![tenant_id, from_iso, to_iso, site_id], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as f64))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut sale_by_cashier: HashMap<String, f64> = HashMap::new();
    for (cid, cnt) in sale_rows {
        sale_by_cashier.insert(cid, cnt);
    }
    let mut void_by_cashier: HashMap<String, (Option<String>, f64)> = HashMap::new();
    for (cid, name, cnt) in void_rows {
        void_by_cashier.insert(cid, (name, cnt));
    }

    let mut all_cashiers: HashSet<String> = HashSet::new();
    all_cashiers.extend(sale_by_cashier.keys().cloned());
    all_cashiers.extend(void_by_cashier.keys().cloned());

    let mut universe: Vec<(String, Option<String>, f64)> = Vec::with_capacity(all_cashiers.len());
    for cid in all_cashiers {
        let sale_count = *sale_by_cashier.get(&cid).unwrap_or(&0.0);
        let (cname, void_count) = void_by_cashier.get(&cid).cloned().unwrap_or((None, 0.0));
        let ratio = if sale_count > 0.0 {
            void_count / sale_count
        } else if void_count > 0.0 {
            1.0
        } else {
            0.0
        };
        universe.push((cid, cname, ratio));
    }

    if universe.len() < MIN_SAMPLE_SIZE {
        return Ok(Vec::new());
    }

    let ratios: Vec<f64> = universe.iter().map(|(_, _, r)| *r).collect();
    let pop_mean = mean(&ratios);
    let pop_sd = std_dev(&ratios, pop_mean);

    let mut alerts = Vec::new();
    for (idx, (cid, cname, ratio)) in universe.into_iter().enumerate() {
        let z = leave_one_out_z_score(idx, &ratios);
        let Some(severity) = severity_from_distance(z) else {
            continue;
        };
        if z < 0.0 {
            continue;
        }
        alerts.push(AnomalyAlertDto {
            id: nanoid_21(),
            kind: AnomalyKind::VoidRate,
            cashier_id: Some(cid),
            cashier_name: cname,
            severity,
            observed: ratio,
            baseline_mean: pop_mean,
            baseline_std_dev: pop_sd,
            distance: z,
            occurred_at: to_iso.to_string(),
            evidence_ref: None,
        });
    }
    Ok(alerts)
}

fn detect_refund_amount_outliers(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_iso: &str,
    site_id: Option<&str>,
) -> Result<Vec<AnomalyAlertDto>, DbError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT sr.sale_id, sr.created_by, u.name, sr.refund_amount, sr.created_at
         FROM sale_returns sr
         LEFT JOIN users u ON sr.created_by = u.id
         WHERE sr.tenant_id = ?1
           AND sr.created_at >= ?2
           AND sr.created_at <= ?3
           AND (?4 IS NULL OR EXISTS (
                SELECT 1 FROM sales s
                WHERE s.id = sr.sale_id AND s.tenant_id = ?1 AND {SALE_AT_SITE}))"
    ))?;
    struct RefundRow {
        sale_id: String,
        cashier_id: Option<String>,
        cashier_name: Option<String>,
        refund_amount: f64,
        created_at: String,
    }
    let rows: Vec<RefundRow> = stmt
        .query_map(params![tenant_id, from_iso, to_iso, site_id], |r| {
            Ok(RefundRow {
                sale_id: r.get(0)?,
                cashier_id: r.get(1)?,
                cashier_name: r.get(2)?,
                refund_amount: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.len() < MIN_SAMPLE_SIZE {
        return Ok(Vec::new());
    }

    let amounts: Vec<f64> = rows.iter().map(|r| r.refund_amount).collect();
    let amount_mean = mean(&amounts);
    let amount_sd = std_dev(&amounts, amount_mean);

    let mut alerts = Vec::new();
    for row in rows {
        let z = z_score(row.refund_amount, amount_mean, amount_sd);
        let Some(severity) = severity_from_distance(z) else {
            continue;
        };
        if z < 0.0 {
            continue;
        }
        alerts.push(AnomalyAlertDto {
            id: nanoid_21(),
            kind: AnomalyKind::RefundAmount,
            cashier_id: row.cashier_id,
            cashier_name: row.cashier_name,
            severity,
            observed: row.refund_amount,
            baseline_mean: amount_mean,
            baseline_std_dev: amount_sd,
            distance: z,
            occurred_at: row.created_at,
            evidence_ref: Some(row.sale_id),
        });
    }

    alerts.sort_by(|a, b| b.distance.total_cmp(&a.distance));
    alerts.truncate(REFUND_TOP_K);
    Ok(alerts)
}

fn detect_no_sale_sessions_outliers(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_iso: &str,
    site_id: Option<&str>,
) -> Result<Vec<AnomalyAlertDto>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT cs.cashier_id,
                u.name,
                (strftime('%s', cs.closed_at) - strftime('%s', cs.opened_at)) * 1000,
                (SELECT COUNT(*) FROM sales s
                 WHERE s.cash_session_id = cs.id
                   AND s.tenant_id = ?1
                   AND s.status = 'completed')
         FROM cash_sessions cs
         LEFT JOIN users u ON cs.cashier_id = u.id
         WHERE cs.tenant_id = ?1
           AND cs.status = 'closed'
           AND cs.opened_at >= ?2
           AND cs.opened_at <= ?3
           AND (?4 IS NULL OR cs.site_id = ?4)",
    )?;
    let rows: Vec<(String, Option<String>, Option<f64>, i64)> = stmt
        .query_map(params![tenant_id, from_iso, to_iso, site_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut no_sale_by_cashier: HashMap<String, (Option<String>, f64)> = HashMap::new();
    let mut known_cashiers: HashSet<String> = HashSet::new();
    for (cid, cname, duration_ms, sale_count) in rows {
        known_cashiers.insert(cid.clone());
        let is_long = duration_ms.unwrap_or(0.0) >= MIN_NOSALE_DURATION_MS;
        let is_empty = sale_count == 0;
        let entry = no_sale_by_cashier.entry(cid).or_insert((cname, 0.0));
        if is_long && is_empty {
            entry.1 += 1.0;
        }
    }

    if known_cashiers.len() < MIN_SAMPLE_SIZE {
        return Ok(Vec::new());
    }

    let entries: Vec<(String, Option<String>, f64)> = no_sale_by_cashier
        .into_iter()
        .map(|(cid, (name, cnt))| (cid, name, cnt))
        .collect();
    let counts: Vec<f64> = entries.iter().map(|(_, _, c)| *c).collect();
    let pop_mean = mean(&counts);
    let pop_sd = std_dev(&counts, pop_mean);

    let mut alerts = Vec::new();
    for (idx, (cid, cname, cnt)) in entries.into_iter().enumerate() {
        let z = leave_one_out_z_score(idx, &counts);
        let Some(severity) = severity_from_distance(z) else {
            continue;
        };
        if z < 0.0 {
            continue;
        }
        alerts.push(AnomalyAlertDto {
            id: nanoid_21(),
            kind: AnomalyKind::NoSaleSessions,
            cashier_id: Some(cid),
            cashier_name: cname,
            severity,
            observed: cnt,
            baseline_mean: pop_mean,
            baseline_std_dev: pop_sd,
            distance: z,
            occurred_at: to_iso.to_string(),
            evidence_ref: None,
        });
    }
    Ok(alerts)
}

fn persist_anomaly_audit_logs(
    pool: &DbPool,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: Option<&str>,
    alerts: &[AnomalyAlertDto],
) -> Result<(), DbError> {
    let insertable: Vec<&AnomalyAlertDto> =
        alerts.iter().filter(|a| a.cashier_id.is_some()).collect();
    if insertable.is_empty() {
        return Ok(());
    }
    pool.with_immediate_tx(|tx| {
        for alert in insertable {
            let Some(actor_id) = alert.cashier_id.as_deref() else {
                continue;
            };
            let day = alert.occurred_at.get(..10).unwrap_or(&alert.occurred_at);
            // A site has its own baseline, so its row must not replace the business one.
            let id = format!(
                "anomaly:{}:{}:{day}:{}{}",
                alert.kind.as_str(),
                actor_id,
                alert.evidence_ref.as_deref().unwrap_or(""),
                site_id.map(|site| format!(":{site}")).unwrap_or_default()
            );
            let mut meta = json!({
                "detectedBy": "ai.anomaly.detector",
                "kind": alert.kind.as_str(),
                "severity": alert.severity.as_str(),
                "observed": alert.observed,
                "baselineMean": alert.baseline_mean,
                "baselineStdDev": alert.baseline_std_dev,
                "distance": alert.distance,
                "evidenceRef": alert.evidence_ref,
            });
            if let Some(site) = site_id {
                meta["siteId"] = json!(site);
            }
            write_audit_log_in_tx(
                tx,
                anchor_key,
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
            )?;
        }
        Ok(())
    })
}

/// With a `site_id`, both the observed values and their baseline use only that site's
/// transactions: a shared baseline would reveal figures of other sites. Without one,
/// the whole business is compared.
pub fn detect_anomalies(
    pool: &DbPool,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    site_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<AnomalyDetectionResultDto, DbError> {
    let from_iso = from.to_rfc3339_opts(SecondsFormat::Millis, true);
    let to_iso = to.to_rfc3339_opts(SecondsFormat::Millis, true);
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);

    let (mut all_alerts, snoozes) = pool.with_conn(|conn| {
        let mut alerts = Vec::new();
        alerts.extend(detect_tickets_per_hour_spikes(
            conn, tenant_id, &from_iso, &to_iso, site_id,
        )?);
        alerts.extend(detect_void_rate_outliers(
            conn, tenant_id, &from_iso, &to_iso, site_id,
        )?);
        alerts.extend(detect_refund_amount_outliers(
            conn, tenant_id, &from_iso, &to_iso, site_id,
        )?);
        alerts.extend(detect_no_sale_sessions_outliers(
            conn, tenant_id, &from_iso, &to_iso, site_id,
        )?);
        let snoozes = ActiveSnoozes::load(conn, tenant_id, &now_iso)?;
        Ok::<_, DbError>((alerts, snoozes))
    })?;

    all_alerts.retain(|alert| {
        !snoozes.cover(
            alert.kind.as_str(),
            alert.cashier_id.as_deref(),
            alert.evidence_ref.as_deref(),
            site_id,
        )
    });

    all_alerts.sort_by(|a, b| {
        if a.severity != b.severity {
            return if a.severity == AnomalySeverity::High {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        b.distance.total_cmp(&a.distance)
    });

    let mut severity_counts = AnomalySeverityCountsDto::default();
    let mut kind_counts = AnomalyKindCountsDto::default();
    for alert in &all_alerts {
        match alert.severity {
            AnomalySeverity::Medium => severity_counts.medium += 1,
            AnomalySeverity::High => severity_counts.high += 1,
        }
        match alert.kind {
            AnomalyKind::TicketsPerHourSpike => kind_counts.tickets_per_hour_spike += 1,
            AnomalyKind::VoidRate => kind_counts.void_rate += 1,
            AnomalyKind::RefundAmount => kind_counts.refund_amount += 1,
            AnomalyKind::NoSaleSessions => kind_counts.no_sale_sessions += 1,
        }
    }

    // Best-effort persistence: never fail the dashboard tile if audit write fails.
    let _ = persist_anomaly_audit_logs(pool, anchor_key, tenant_id, site_id, &all_alerts);

    let total_count = all_alerts.len();
    Ok(AnomalyDetectionResultDto {
        alerts: all_alerts,
        total_count,
        severity_counts,
        kind_counts,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn snooze_anomaly_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    user_id: &str,
    site_id: Option<&str>,
    kind: AnomalyKind,
    cashier_id: Option<&str>,
    evidence_ref: Option<&str>,
    duration_days: i64,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> Result<String, AiDbError> {
    if let Some(cid) = cashier_id {
        let found: Option<String> = tx
            .query_row(
                "SELECT id FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(AiDbError::bad_request(
                "Cannot snooze an anomaly for a cashier outside the active tenant",
            ));
        }
    }

    let snoozed_until =
        (now + chrono::Duration::days(duration_days)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let created_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let snooze_id = nanoid_21();

    tx.execute(
        "INSERT INTO ai_anomaly_snoozes (
            id, tenant_id, kind, cashier_id, evidence_ref,
            snoozed_until, snoozed_by, reason, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            snooze_id,
            tenant_id,
            kind.as_str(),
            cashier_id,
            snoozed_evidence(site_id, evidence_ref),
            snoozed_until,
            user_id,
            reason,
            created_at,
        ],
    )?;

    let mut meta = json!({
        "kind": kind.as_str(),
        "cashierId": cashier_id,
        "evidenceRef": evidence_ref,
        "durationDays": duration_days,
        "snoozedUntil": snoozed_until,
        "reason": reason,
    });
    if let Some(site) = site_id {
        meta["siteId"] = json!(site);
    }
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id: user_id,
            action: "ai.anomaly.silenced",
            resource_type: "ai_feature",
            resource_id: &snooze_id,
            before: None,
            after: None,
            metadata: Some(&meta),
            operation_id: None,
            created_at: None,
        },
    )?;

    Ok(snoozed_until)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_and_loo_detect_outlier() {
        let pop = [0.01, 0.02, 0.01, 0.02, 0.01, 0.45];
        let z = leave_one_out_z_score(5, &pop);
        assert!(z > HIGH_SEVERITY_THRESHOLD);
        assert_eq!(severity_from_distance(z), Some(AnomalySeverity::High));
        assert_eq!(severity_from_distance(2.5), None);
        assert_eq!(severity_from_distance(3.5), Some(AnomalySeverity::Medium));

        let flat_plus_one = [0.0, 0.0, 0.0, 0.0, 5.0];
        assert_eq!(
            leave_one_out_z_score(4, &flat_plus_one),
            LOO_EXTREME_DISTANCE
        );
        // Regression: non-finite distances must never emit alerts.
        assert_eq!(severity_from_distance(f64::NAN), None);
        assert_eq!(severity_from_distance(f64::INFINITY), None);
        assert_eq!(severity_from_distance(f64::NEG_INFINITY), None);
    }
}
