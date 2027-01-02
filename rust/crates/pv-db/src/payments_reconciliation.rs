//! Payment reconciliation report, AI proposal review, and transfer
//! reconciliation mirroring:
//! - `packages/server/src/services/payments/reconciliation/{report,proposals,review}.ts`
//! - `packages/server/src/services/payments/transfer-reconciliation.ts`
//! - `packages/server/src/application/sales/{transfer-adjustment,transfer-confirmation}.ts`

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, serialize_js_canonical_json, sha256_hex,
    write_audit_log_in_tx,
};
use crate::money::round_money;
use crate::payments::{PROVIDER_RAIL_IDS, PaymentError};
use crate::{DbError, epoch_ms_to_iso_utc, now_epoch_ms, now_iso_utc};

pub const RECONCILIATION_WINDOW_DAYS: i64 = 30;
pub const AMOUNT_EPSILON: f64 = 0.009;

const DEPOSIT_AUDIT_ACTION: &str = "sale_payment.transfer_manual_confirmed";
const RESOLUTION_AUDIT_ACTION: &str = "sale_payment.transfer_reconciliation_resolved";

fn is_provider_issue_status(status: &str) -> bool {
    matches!(status, "declined" | "timeout" | "retrying" | "dead_letter")
}

fn is_rail_candidate_method(method: &str) -> bool {
    matches!(method, "card" | "transfer" | "other")
}

fn to_cents(value: f64) -> Option<i64> {
    if !value.is_finite() {
        return None;
    }
    let c = (round_money(value) * 100.0).round();
    if !c.is_finite() {
        return None;
    }
    Some(c as i64)
}

// ---------------------------------------------------------------------------
// Payment reconciliation report (`payments.reconciliation`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentReconciliationSummary {
    pub window_days: i64,
    pub tenders_scanned: usize,
    pub outbox_rows: usize,
    pub matched: usize,
    pub mismatches: usize,
    pub missing_provider_references: usize,
    pub provider_issues: usize,
    pub total_tender_amount: f64,
    pub unmatched_amount: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentReconciliationRailSummary {
    pub rail_id: String,
    pub outbox_rows: usize,
    pub amount: f64,
    pub issues: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentReconciliationMismatch {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub rail_id: Option<String>,
    pub sale_payment_id: Option<String>,
    pub payment_outbox_id: Option<String>,
    pub reference: Option<String>,
    pub provider_transaction_id: Option<String>,
    pub amount: f64,
    pub provider_amount: Option<f64>,
    pub status: Option<String>,
    pub created_at: String,
    pub suggested_action: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentReconciliationResult {
    pub summary: PaymentReconciliationSummary,
    pub by_rail: Vec<PaymentReconciliationRailSummary>,
    pub mismatches: Vec<PaymentReconciliationMismatch>,
}

struct TenderSnap {
    id: String,
    method: String,
    amount: f64,
    reference: Option<String>,
    created_at: String,
}

struct OutboxSnap {
    id: String,
    rail_id: String,
    status: String,
    sale_payment_id: Option<String>,
    amount: f64,
    reference: String,
    provider_transaction_id: Option<String>,
    created_at: String,
}

pub fn get_payment_reconciliation(
    conn: &Connection,
    tenant_id: &str,
    limit: usize,
) -> Result<PaymentReconciliationResult, DbError> {
    let since = epoch_ms_to_iso_utc(now_epoch_ms() - RECONCILIATION_WINDOW_DAYS * 86_400_000);

    let mut t_stmt = conn.prepare(
        "SELECT id, method, amount, reference, created_at
         FROM sale_payments
         WHERE tenant_id = ?1 AND created_at >= ?2",
    )?;
    let tenders: Vec<TenderSnap> = t_stmt
        .query_map(params![tenant_id, since], |r| {
            Ok(TenderSnap {
                id: r.get(0)?,
                method: r.get(1)?,
                amount: r.get(2)?,
                reference: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut o_stmt = conn.prepare(
        "SELECT id, rail_id, status, sale_payment_id, amount, reference, provider_transaction_id, created_at
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind != 'presentation' AND created_at >= ?2
           AND COALESCE(json_extract(last_error, '$.kind'), '') != 'CANCELLED'",
    )?;
    let outbox_rows: Vec<OutboxSnap> = o_stmt
        .query_map(params![tenant_id, since], |r| {
            Ok(OutboxSnap {
                id: r.get(0)?,
                rail_id: r.get(1)?,
                status: r.get(2)?,
                sale_payment_id: r.get(3)?,
                amount: r.get(4)?,
                reference: r.get(5)?,
                provider_transaction_id: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut rows_by_sale_payment: HashMap<&str, Vec<&OutboxSnap>> = HashMap::new();
    for row in &outbox_rows {
        if let Some(ref sp_id) = row.sale_payment_id {
            rows_by_sale_payment
                .entry(sp_id.as_str())
                .or_default()
                .push(row);
        }
    }

    let mut rail_order: Vec<PaymentReconciliationRailSummary> = PROVIDER_RAIL_IDS
        .iter()
        .map(|&rail_id| PaymentReconciliationRailSummary {
            rail_id: rail_id.to_string(),
            outbox_rows: 0,
            amount: 0.0,
            issues: 0,
        })
        .collect();
    let mut rail_idx: HashMap<&str, usize> = PROVIDER_RAIL_IDS
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();
    let mut issue_row_ids: HashSet<&str> = HashSet::new();

    for row in &outbox_rows {
        if let Some(&idx) = rail_idx.get(row.rail_id.as_str()) {
            let stats = &mut rail_order[idx];
            stats.outbox_rows += 1;
            stats.amount = round_money(stats.amount + row.amount);
            if is_provider_issue_status(&row.status) {
                stats.issues += 1;
                issue_row_ids.insert(row.id.as_str());
            }
        }
    }
    let _ = &mut rail_idx;

    let rail_candidate_tenders: Vec<&TenderSnap> = tenders
        .iter()
        .filter(|t| is_rail_candidate_method(&t.method))
        .collect();

    let mut mismatches: Vec<PaymentReconciliationMismatch> = Vec::new();
    for tender in &rail_candidate_tenders {
        let Some(provider_rows) = rows_by_sale_payment.get(tender.id.as_str()) else {
            mismatches.push(PaymentReconciliationMismatch {
                kind: "missing_provider_reference",
                rail_id: None,
                sale_payment_id: Some(tender.id.clone()),
                payment_outbox_id: None,
                reference: tender.reference.clone(),
                provider_transaction_id: None,
                amount: tender.amount,
                provider_amount: None,
                status: None,
                created_at: tender.created_at.clone(),
                suggested_action: "queue_charge",
            });
            continue;
        };
        for row in provider_rows {
            let effective_ref = if !row.reference.is_empty() {
                Some(row.reference.clone())
            } else {
                tender.reference.clone()
            };
            if is_provider_issue_status(&row.status) {
                mismatches.push(PaymentReconciliationMismatch {
                    kind: "provider_issue",
                    rail_id: Some(row.rail_id.clone()),
                    sale_payment_id: Some(tender.id.clone()),
                    payment_outbox_id: Some(row.id.clone()),
                    reference: effective_ref.clone(),
                    provider_transaction_id: row.provider_transaction_id.clone(),
                    amount: tender.amount,
                    provider_amount: Some(row.amount),
                    status: Some(row.status.clone()),
                    created_at: row.created_at.clone(),
                    suggested_action: "review_provider",
                });
            }
            if (row.amount - tender.amount).abs() > AMOUNT_EPSILON {
                mismatches.push(PaymentReconciliationMismatch {
                    kind: "amount_mismatch",
                    rail_id: Some(row.rail_id.clone()),
                    sale_payment_id: Some(tender.id.clone()),
                    payment_outbox_id: Some(row.id.clone()),
                    reference: effective_ref,
                    provider_transaction_id: row.provider_transaction_id.clone(),
                    amount: tender.amount,
                    provider_amount: Some(row.amount),
                    status: Some(row.status.clone()),
                    created_at: row.created_at.clone(),
                    suggested_action: "adjust_amount",
                });
            }
        }
    }

    for row in &outbox_rows {
        if row.sale_payment_id.is_some() {
            continue;
        }
        mismatches.push(PaymentReconciliationMismatch {
            kind: "orphan_provider_row",
            rail_id: Some(row.rail_id.clone()),
            sale_payment_id: None,
            payment_outbox_id: Some(row.id.clone()),
            reference: Some(row.reference.clone()),
            provider_transaction_id: row.provider_transaction_id.clone(),
            amount: row.amount,
            provider_amount: Some(row.amount),
            status: Some(row.status.clone()),
            created_at: row.created_at.clone(),
            suggested_action: "link_tender",
        });
    }

    // Deduplicated review amount across ALL mismatches before slicing.
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut unmatched_sum = 0.0;
    for m in &mismatches {
        let key = m
            .sale_payment_id
            .clone()
            .or_else(|| m.payment_outbox_id.clone())
            .unwrap_or_else(|| {
                let fallback = m
                    .reference
                    .as_deref()
                    .or(m.provider_transaction_id.as_deref())
                    .unwrap_or("unknown");
                format!("{}:{fallback}", m.kind)
            });
        if seen_keys.insert(key) {
            unmatched_sum += m.amount;
        }
    }
    let unmatched_amount = round_money(unmatched_sum);

    let total_mismatches = mismatches.len();
    let missing_refs = mismatches
        .iter()
        .filter(|m| m.kind == "missing_provider_reference")
        .count();
    let matched = rail_candidate_tenders
        .iter()
        .filter(|t| rows_by_sale_payment.contains_key(t.id.as_str()))
        .count();
    let total_tender_amount = round_money(rail_candidate_tenders.iter().map(|t| t.amount).sum());

    mismatches.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    mismatches.truncate(limit);

    Ok(PaymentReconciliationResult {
        summary: PaymentReconciliationSummary {
            window_days: RECONCILIATION_WINDOW_DAYS,
            tenders_scanned: rail_candidate_tenders.len(),
            outbox_rows: outbox_rows.len(),
            matched,
            mismatches: total_mismatches,
            missing_provider_references: missing_refs,
            provider_issues: issue_row_ids.len(),
            total_tender_amount,
            unmatched_amount,
        },
        by_rail: rail_order,
        mismatches,
    })
}

// ---------------------------------------------------------------------------
// AI payment reconciliation proposals (`listProposals`, `reviewProposal`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentProposalRowDto {
    pub id: String,
    pub tenant_id: String,
    pub rail_id: String,
    pub statement_key: String,
    pub selected_outbox_id: String,
    pub status: String,
    pub evidence: Value,
    pub created_at: String,
    pub reviewed_at: Option<String>,
    pub reviewed_by: Option<String>,
}

pub fn list_payment_proposals(
    conn: &Connection,
    tenant_id: &str,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<PaymentProposalRowDto>, DbError> {
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PaymentProposalRowDto> {
        let ev_raw: String = r.get(6)?;
        let evidence: Value = serde_json::from_str(&ev_raw).unwrap_or_else(|_| json!({}));
        Ok(PaymentProposalRowDto {
            id: r.get(0)?,
            tenant_id: r.get(1)?,
            rail_id: r.get(2)?,
            statement_key: r.get(3)?,
            selected_outbox_id: r.get(4)?,
            status: r.get(5)?,
            evidence,
            created_at: r.get(7)?,
            reviewed_at: r.get(8)?,
            reviewed_by: r.get(9)?,
        })
    };
    let rows = if let Some(st) = status {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, rail_id, statement_key, selected_outbox_id, status,
                    evidence, created_at, reviewed_at, reviewed_by
             FROM payment_reconciliation_proposals
             WHERE tenant_id = ?1 AND status = ?2
             ORDER BY created_at DESC
             LIMIT ?3",
        )?;
        stmt.query_map(params![tenant_id, st, limit], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, rail_id, statement_key, selected_outbox_id, status,
                    evidence, created_at, reviewed_at, reviewed_by
             FROM payment_reconciliation_proposals
             WHERE tenant_id = ?1
             ORDER BY created_at DESC
             LIMIT ?2",
        )?;
        stmt.query_map(params![tenant_id, limit], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(rows)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProposalStatementEvidence {
    rail_id: String,
    reference: String,
    provider_transaction_id: String,
    amount: f64,
    currency_code: String,
    status: String,
    settled_at: String,
    fee: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProposalCandidateEvidence {
    outbox_id: String,
    sale_payment_id: Option<String>,
    reference: String,
    provider_transaction_id: Option<String>,
    amount: f64,
    currency_code: String,
    #[allow(dead_code)]
    kind: String,
    #[allow(dead_code)]
    status: String,
    created_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProposalEvidence {
    statement: ProposalStatementEvidence,
    candidates: Vec<ProposalCandidateEvidence>,
    recommended_outbox_id: String,
    ai_audit_log_id: String,
}

fn compute_statement_key(stmt: &ProposalStatementEvidence) -> String {
    let val = normalize_js_json(&json!([
        stmt.rail_id,
        stmt.reference,
        stmt.provider_transaction_id,
        stmt.amount,
        stmt.currency_code,
        stmt.status,
        stmt.settled_at,
        stmt.fee,
    ]));
    let mut buf = String::new();
    serialize_js_canonical_json(&val, &mut buf);
    sha256_hex(&buf)
}

fn stale_proposal_err() -> PaymentError {
    PaymentError::Conflict {
        error_code: Some("PAYMENT_PROPOSAL_STALE"),
        message: "Payment proposal evidence no longer matches the current outbox row".to_string(),
        details: None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewProposalResult {
    pub proposal_id: String,
    pub status: &'static str,
}

pub fn review_payment_proposal_tx(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    proposal_id: &str,
    decision: &str,
    anchor: Option<&AuditAnchorKey>,
) -> Result<ReviewProposalResult, PaymentError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type PropRow = (String, String, String, String, String, String);
    let found: Option<PropRow> = tx
        .query_row(
            "SELECT id, rail_id, statement_key, selected_outbox_id, status, evidence
             FROM payment_reconciliation_proposals
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, proposal_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((_, prop_rail_id, prop_stmt_key, selected_outbox_id, prop_status, evidence_raw)) =
        found
    else {
        return Err(PaymentError::NotFound {
            error_code: Some("PAYMENT_PROPOSAL_NOT_FOUND"),
            message: "Payment proposal not found for this tenant".to_string(),
            details: None,
        });
    };

    let desired = if decision == "approve" {
        "approved"
    } else {
        "rejected"
    };
    if prop_status == desired {
        return Ok(ReviewProposalResult {
            proposal_id: proposal_id.to_string(),
            status: desired,
        });
    }
    if prop_status != "pending" {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PROPOSAL_NOT_PENDING"),
            message: "Payment proposal was already reviewed with a different decision".to_string(),
            details: None,
        });
    }

    let reviewed_at = now_iso_utc();
    if decision == "reject" {
        let updated = tx.execute(
            "UPDATE payment_reconciliation_proposals
             SET status = 'rejected', reviewed_at = ?1, reviewed_by = ?2
             WHERE tenant_id = ?3 AND id = ?4 AND status = 'pending'",
            params![reviewed_at, actor_id, tenant_id, proposal_id],
        )?;
        if updated != 1 {
            return Err(stale_proposal_err());
        }
        let before = json!({ "status": "pending" });
        let after = json!({ "status": "rejected", "reviewedAt": reviewed_at });
        let meta = json!({ "selectedOutboxId": selected_outbox_id });
        write_audit_log_in_tx(
            &tx,
            anchor,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "payment.proposal_rejected",
                resource_type: "payment_reconciliation_proposal",
                resource_id: proposal_id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
        tx.commit()?;
        return Ok(ReviewProposalResult {
            proposal_id: proposal_id.to_string(),
            status: "rejected",
        });
    }

    let evidence: ProposalEvidence =
        serde_json::from_str(&evidence_raw).map_err(|_| stale_proposal_err())?;
    let statement = &evidence.statement;
    let Some(selected) = evidence
        .candidates
        .iter()
        .find(|c| c.outbox_id == selected_outbox_id)
    else {
        return Err(stale_proposal_err());
    };
    if evidence.recommended_outbox_id != selected_outbox_id
        || statement.status != "settled"
        || statement.rail_id != prop_rail_id
        || compute_statement_key(statement) != prop_stmt_key
        || statement.provider_transaction_id.trim().is_empty()
    {
        return Err(stale_proposal_err());
    }

    type OutboxRow = (
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        f64,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    let outbox: Option<OutboxRow> = tx
        .query_row(
            "SELECT id, rail_id, kind, status, sale_payment_id, reference, provider_transaction_id,
                    amount, currency_code, claim_token, locked_at, created_at
             FROM payment_outbox
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, selected_outbox_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ))
            },
        )
        .optional()?;
    let Some((
        o_id,
        o_rail_id,
        o_kind,
        o_status,
        o_sp_id,
        o_ref,
        o_prov_txn,
        o_amount,
        o_currency,
        o_claim,
        o_locked,
        o_created,
    )) = outbox
    else {
        return Err(stale_proposal_err());
    };

    let proposable = statement.status == "settled"
        && !statement.provider_transaction_id.trim().is_empty()
        && o_kind == "charge"
        && o_status == "approved"
        && o_claim.is_none()
        && o_locked.is_none()
        && o_rail_id == statement.rail_id
        && o_currency == statement.currency_code
        && (o_amount - statement.amount).abs() <= AMOUNT_EPSILON
        && (o_prov_txn.is_none()
            || o_prov_txn.as_deref() == Some(statement.provider_transaction_id.as_str()));

    if !proposable
        || o_sp_id != selected.sale_payment_id
        || o_ref != selected.reference
        || o_prov_txn != selected.provider_transaction_id
        || o_created != selected.created_at
        || o_amount != selected.amount
        || o_currency != selected.currency_code
    {
        return Err(stale_proposal_err());
    }

    let prior_settlement: Option<String> = tx
        .query_row(
            "SELECT id FROM payment_outbox
             WHERE tenant_id = ?1 AND rail_id = ?2
               AND provider_transaction_id = ?3
               AND status = 'settled' AND id != ?4
             LIMIT 1",
            params![
                tenant_id,
                prop_rail_id,
                statement.provider_transaction_id,
                o_id
            ],
            |r| r.get(0),
        )
        .optional()?;
    if prior_settlement.is_some() {
        return Err(stale_proposal_err());
    }

    let outbox_write = tx.execute(
        "UPDATE payment_outbox
         SET status = 'settled', provider_transaction_id = ?1,
             claim_token = NULL, locked_at = NULL, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4 AND status = 'approved'
           AND claim_token IS NULL AND locked_at IS NULL",
        params![
            statement.provider_transaction_id,
            reviewed_at,
            tenant_id,
            o_id
        ],
    )?;
    if outbox_write != 1 {
        return Err(stale_proposal_err());
    }

    let proposal_write = tx.execute(
        "UPDATE payment_reconciliation_proposals
         SET status = 'approved', reviewed_at = ?1, reviewed_by = ?2
         WHERE tenant_id = ?3 AND id = ?4 AND status = 'pending'",
        params![reviewed_at, actor_id, tenant_id, proposal_id],
    )?;
    if proposal_write != 1 {
        return Err(stale_proposal_err());
    }

    let before_outbox = json!({ "status": o_status, "providerTransactionId": o_prov_txn });
    let after_outbox =
        json!({ "status": "settled", "providerTransactionId": statement.provider_transaction_id });
    let meta_outbox = json!({
        "railId": o_rail_id,
        "proposalId": proposal_id,
        "source": "human_ai_proposal_review",
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.mark_settled",
            resource_type: "payment_outbox",
            resource_id: &o_id,
            before: Some(&before_outbox),
            after: Some(&after_outbox),
            metadata: Some(&meta_outbox),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let before_prop = json!({ "status": "pending" });
    let after_prop = json!({ "status": "approved", "reviewedAt": reviewed_at });
    let meta_prop = json!({
        "selectedOutboxId": o_id,
        "aiAuditLogId": evidence.ai_audit_log_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.proposal_approved",
            resource_type: "payment_reconciliation_proposal",
            resource_id: proposal_id,
            before: Some(&before_prop),
            after: Some(&after_prop),
            metadata: Some(&meta_prop),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(ReviewProposalResult {
        proposal_id: proposal_id.to_string(),
        status: "approved",
    })
}

// ---------------------------------------------------------------------------
// Transfer confirmation & deposit accumulation domain helpers
// ---------------------------------------------------------------------------

pub const TRANSFER_CONFIRMATION_STATUSES: &[&str] = &[
    "pending",
    "customer_reported",
    "manual_confirmed",
    "provider_confirmed",
    "rejected",
    "needs_reconciliation",
    "cancelled",
];

pub const TRANSFER_RESOLUTIONS: &[&str] = &[
    "accept_shortfall",
    "surplus_refunded",
    "surplus_kept",
    "reject",
    "void_deposit",
];

fn is_transfer_confirmed(status: Option<&str>) -> bool {
    match status {
        None => true,
        Some("manual_confirmed" | "provider_confirmed") => true,
        Some(_) => false,
    }
}

fn not_applied_reason_for(status: Option<&str>) -> Option<&'static str> {
    match status {
        Some("rejected") => Some("tender_rejected"),
        Some("cancelled") => Some("tender_cancelled"),
        _ => None,
    }
}

fn can_transition_transfer(from: Option<&str>, to: &str) -> bool {
    let Some(f) = from else {
        return false;
    };
    if f == to {
        return false;
    }
    match f {
        "pending" => matches!(
            to,
            "customer_reported"
                | "manual_confirmed"
                | "provider_confirmed"
                | "needs_reconciliation"
                | "rejected"
                | "cancelled"
        ),
        "customer_reported" => matches!(
            to,
            "manual_confirmed" | "provider_confirmed" | "rejected" | "needs_reconciliation"
        ),
        "needs_reconciliation" => matches!(
            to,
            "manual_confirmed" | "provider_confirmed" | "rejected" | "pending"
        ),
        "rejected" | "cancelled" => to == "needs_reconciliation",
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct DepositAccumulation {
    applied_amount: f64,
    remaining_amount: f64,
    surplus_amount: f64,
    status: &'static str,
}

fn summarize_deposits(tender_amount: f64, deposits: &[f64]) -> DepositAccumulation {
    let mut received_cents: i64 = 0;
    for &d in deposits {
        if let Some(c) = to_cents(d)
            && c > 0
        {
            received_cents = received_cents.saturating_add(c);
        }
    }
    let Some(target_cents) = to_cents(tender_amount).filter(|&c| c > 0) else {
        return DepositAccumulation {
            applied_amount: 0.0,
            remaining_amount: 0.0,
            surplus_amount: received_cents as f64 / 100.0,
            status: "needs_reconciliation",
        };
    };
    let applied_cents = received_cents.min(target_cents);
    let remaining_cents = (target_cents - received_cents).max(0);
    let surplus_cents = (received_cents - target_cents).max(0);
    let exact = received_cents >= target_cents && surplus_cents == 0;
    DepositAccumulation {
        applied_amount: applied_cents as f64 / 100.0,
        remaining_amount: remaining_cents as f64 / 100.0,
        surplus_amount: surplus_cents as f64 / 100.0,
        status: if exact {
            "manual_confirmed"
        } else {
            "needs_reconciliation"
        },
    }
}

#[derive(Debug, Clone)]
struct RecordedDeposit {
    audit_log_id: String,
    sale_payment_id: String,
    verified_amount: f64,
    applied_amount: f64,
    surplus_amount: f64,
    status: &'static str,
    idempotency_key: Option<String>,
    reference: Option<String>,
    not_applied_reason: Option<String>,
    recorded_at: String,
}

fn read_deposit_payload(
    after: &Value,
    audit_log_id: &str,
    recorded_at: &str,
) -> Option<RecordedDeposit> {
    let obj = after.as_object()?;
    let sp_id = obj
        .get("salePaymentId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let raw_verified = obj.get("verifiedAmount").and_then(Value::as_f64)?;
    let verified_amount = round_money(raw_verified);
    if !verified_amount.is_finite() || verified_amount <= 0.0 {
        return None;
    }
    let applied_amount = obj
        .get("appliedAmount")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(round_money)
        .unwrap_or(verified_amount);
    let surplus_amount = obj
        .get("surplusAmount")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(round_money)
        .unwrap_or(0.0);
    let status = if obj.get("status").and_then(Value::as_str) == Some("manual_confirmed") {
        "manual_confirmed"
    } else {
        "needs_reconciliation"
    };
    let idempotency_key = obj
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let reference = obj
        .get("reference")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let not_applied_reason = obj
        .get("notAppliedReason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some(RecordedDeposit {
        audit_log_id: audit_log_id.to_string(),
        sale_payment_id: sp_id.to_string(),
        verified_amount,
        applied_amount,
        surplus_amount,
        status,
        idempotency_key,
        reference,
        not_applied_reason,
        recorded_at: recorded_at.to_string(),
    })
}

#[derive(Debug, Clone)]
struct RecordedResolution {
    sale_id: String,
    sale_payment_id: String,
    resolution: String,
    new_status: String,
    applied_amount: f64,
    remaining_amount: f64,
    surplus_amount: f64,
    shortfall_accepted_amount: f64,
    idempotency_key: Option<String>,
    voided_deposit_key: Option<String>,
    voided_audit_log_id: Option<String>,
}

fn read_resolution_payload(after: &Value, sale_id: &str) -> Option<RecordedResolution> {
    let obj = after.as_object()?;
    let sp_id = obj
        .get("salePaymentId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let resolution = obj.get("resolution").and_then(Value::as_str)?;
    if !TRANSFER_RESOLUTIONS.contains(&resolution) {
        return None;
    }
    let new_status = obj.get("newStatus").and_then(Value::as_str)?;
    if !TRANSFER_CONFIRMATION_STATUSES.contains(&new_status) {
        return None;
    }
    let num_nonneg = |key: &str| {
        obj.get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(round_money)
            .unwrap_or(0.0)
    };
    let shortfall = obj
        .get("shortfallAcceptedAmount")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(round_money)
        .unwrap_or(0.0);
    let non_empty_str = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    Some(RecordedResolution {
        sale_id: sale_id.to_string(),
        sale_payment_id: sp_id.to_string(),
        resolution: resolution.to_string(),
        new_status: new_status.to_string(),
        applied_amount: num_nonneg("appliedAmount"),
        remaining_amount: num_nonneg("remainingAmount"),
        surplus_amount: num_nonneg("surplusAmount"),
        shortfall_accepted_amount: shortfall,
        idempotency_key: non_empty_str("idempotencyKey"),
        voided_deposit_key: non_empty_str("voidedDepositKey"),
        voided_audit_log_id: non_empty_str("voidedAuditLogId"),
    })
}

fn read_recorded_deposits(
    conn: &Connection,
    tenant_id: &str,
    sale_ids: &[String],
) -> Result<Vec<RecordedDeposit>, DbError> {
    if sale_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(sale_ids).unwrap_or_else(|_| "[]".into());
    let mut stmt = conn.prepare(
        "SELECT id, after, created_at
         FROM audit_logs
         WHERE tenant_id = ?1 AND action = ?2 AND resource_type = 'sale'
           AND resource_id IN (SELECT value FROM json_each(?3))
         ORDER BY created_at ASC",
    )?;
    let mut out = Vec::new();
    let rows = stmt.query_map(params![tenant_id, DEPOSIT_AUDIT_ACTION, ids_json], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, after_raw, created_at) = row?;
        if let Some(raw) = after_raw
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && let Some(dep) = read_deposit_payload(&val, &id, &created_at)
        {
            out.push(dep);
        }
    }
    Ok(out)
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
) -> Result<ResolutionEffects, DbError> {
    let mut effects = ResolutionEffects {
        voided_deposit_ids: HashSet::new(),
        surplus_resolved_tender_ids: HashSet::new(),
        accepted_shortfall_received: HashMap::new(),
    };
    if sale_ids.is_empty() {
        return Ok(effects);
    }
    let ids_json = serde_json::to_string(sale_ids).unwrap_or_else(|_| "[]".into());
    let mut stmt = conn.prepare(
        "SELECT resource_id, after
         FROM audit_logs
         WHERE tenant_id = ?1 AND action = ?2 AND resource_type = 'sale'
           AND resource_id IN (SELECT value FROM json_each(?3))",
    )?;
    let rows = stmt.query_map(params![tenant_id, RESOLUTION_AUDIT_ACTION, ids_json], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
        ))
    })?;
    for row in rows {
        let (res_id, after_raw) = row?;
        let Some(sale_id) = res_id else { continue };
        let Some(raw) = after_raw else { continue };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(parsed) = read_resolution_payload(&val, &sale_id) else {
            continue;
        };
        if parsed.resolution == "void_deposit" {
            if let Some(vid) = parsed.voided_audit_log_id {
                effects.voided_deposit_ids.insert(vid);
            }
        } else if parsed.resolution == "surplus_refunded" || parsed.resolution == "surplus_kept" {
            effects
                .surplus_resolved_tender_ids
                .insert(parsed.sale_payment_id);
        } else if parsed.resolution == "accept_shortfall" && parsed.shortfall_accepted_amount > 0.0
        {
            effects
                .accepted_shortfall_received
                .insert(parsed.sale_payment_id, parsed.applied_amount);
        }
    }
    Ok(effects)
}

fn find_recorded_deposit_by_key(
    conn: &Connection,
    tenant_id: &str,
    idempotency_key: &str,
) -> Result<Option<RecordedDeposit>, DbError> {
    let found: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT id, after, created_at
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2
               AND json_extract(after, '$.idempotencyKey') = ?3
             ORDER BY created_at ASC
             LIMIT 1",
            params![tenant_id, DEPOSIT_AUDIT_ACTION, idempotency_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, Some(raw), created_at)) = found else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(dep) = read_deposit_payload(&val, &id, &created_at) else {
        return Ok(None);
    };
    if dep.idempotency_key.as_deref() != Some(idempotency_key) {
        return Ok(None);
    }
    Ok(Some(dep))
}

fn find_recorded_resolution_by_key(
    conn: &Connection,
    tenant_id: &str,
    idempotency_key: &str,
) -> Result<Option<RecordedResolution>, DbError> {
    let found: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT resource_id, after
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2
               AND json_extract(after, '$.idempotencyKey') = ?3
             ORDER BY created_at ASC
             LIMIT 1",
            params![tenant_id, RESOLUTION_AUDIT_ACTION, idempotency_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(sale_id), Some(raw))) = found else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(res) = read_resolution_payload(&val, &sale_id) else {
        return Ok(None);
    };
    if res.idempotency_key.as_deref() != Some(idempotency_key) {
        return Ok(None);
    }
    Ok(Some(res))
}

fn is_active_deposit(deposit: &RecordedDeposit, voided_ids: &HashSet<String>) -> bool {
    deposit.not_applied_reason.is_none() && !voided_ids.contains(&deposit.audit_log_id)
}

fn received_transfer_amount(
    tender_id: &str,
    tender_amount: f64,
    accepted_shortfall_received: &HashMap<String, f64>,
) -> f64 {
    let amount = round_money(tender_amount);
    match accepted_shortfall_received.get(tender_id) {
        Some(&received) => amount.min(received),
        None => amount,
    }
}

pub(crate) struct SaleTenderRef<'a> {
    pub id: &'a str,
    pub amount: f64,
    pub confirmation_status: Option<&'a str>,
}

pub(crate) struct SaleDepositSummary {
    pub applied_amount: f64,
    pub surplus_amount: f64,
}

/// Mirrors `accumulateSaleDeposits` in `services/payments/transfer-reconciliation.ts`.
pub(crate) fn accumulate_sale_deposits(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    tenders: &[SaleTenderRef<'_>],
) -> Result<HashMap<String, SaleDepositSummary>, DbError> {
    let mut out = HashMap::new();
    if tenders.is_empty() {
        return Ok(out);
    }

    let sale_ids = [sale_id.to_string()];
    let effects = read_resolution_effects(conn, tenant_id, &sale_ids)?;
    let recorded = read_recorded_deposits(conn, tenant_id, &sale_ids)?;
    let mut amounts_by_tender: HashMap<String, Vec<f64>> = HashMap::new();
    for dep in &recorded {
        if is_active_deposit(dep, &effects.voided_deposit_ids) {
            amounts_by_tender
                .entry(dep.sale_payment_id.clone())
                .or_default()
                .push(dep.verified_amount);
        }
    }

    for tender in tenders {
        if not_applied_reason_for(tender.confirmation_status).is_some() {
            continue;
        }
        let Some(deposits) = amounts_by_tender.get(tender.id) else {
            continue;
        };
        let acc = summarize_deposits(tender.amount, deposits);
        if is_transfer_confirmed(tender.confirmation_status) {
            out.insert(
                tender.id.to_string(),
                SaleDepositSummary {
                    applied_amount: received_transfer_amount(
                        tender.id,
                        tender.amount,
                        &effects.accepted_shortfall_received,
                    ),
                    surplus_amount: 0.0,
                },
            );
            continue;
        }
        out.insert(
            tender.id.to_string(),
            SaleDepositSummary {
                applied_amount: acc.applied_amount,
                surplus_amount: acc.surplus_amount,
            },
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Pending transfers & transfer reconciliation queries
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTransferDepositDto {
    pub audit_log_id: String,
    pub verified_amount: f64,
    pub reference: Option<String>,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationSnapshotDto {
    pub id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTransferRowDto {
    pub sale_payment_id: String,
    pub sale_id: String,
    pub sale_number: Option<String>,
    pub site_id: Option<String>,
    pub amount: f64,
    pub reference: Option<String>,
    pub confirmation_status: Option<String>,
    pub confirmation_source: Option<String>,
    pub confirmed_at: Option<String>,
    pub destination_snapshot: Option<DestinationSnapshotDto>,
    pub created_at: String,
    pub presentation_id: Option<String>,
    pub applied_amount: f64,
    pub surplus_amount: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deposits: Option<Vec<PendingTransferDepositDto>>,
}

pub struct ListPendingTransfersArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: Option<&'a str>,
    pub status: Option<&'a str>,
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub limit: i64,
    pub include_deposits: bool,
}

pub fn list_pending_transfers(
    conn: &Connection,
    args: &ListPendingTransfersArgs<'_>,
) -> Result<Vec<PendingTransferRowDto>, DbError> {
    struct RawRow {
        sale_payment_id: String,
        sale_id: String,
        sale_number: Option<String>,
        site_id: Option<String>,
        amount: f64,
        reference: Option<String>,
        confirmation_status: Option<String>,
        confirmation_source: Option<String>,
        confirmed_at: Option<String>,
        destination_snapshot: Option<DestinationSnapshotDto>,
        created_at: String,
    }

    let mut stmt = conn.prepare(
        "SELECT sp.id, sp.sale_id, s.sale_number,
                COALESCE(cs.site_id, std.site_id) AS resolved_site_id,
                sp.amount, sp.reference, sp.confirmation_status,
                sp.confirmation_source, sp.confirmed_at,
                sp.destination_snapshot, sp.created_at
         FROM sale_payments sp
         INNER JOIN sales s
           ON s.id = sp.sale_id AND s.tenant_id = ?1
         LEFT JOIN cash_sessions cs
           ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
         LEFT JOIN site_transfer_destinations std
           ON std.id = sp.transfer_destination_id AND std.tenant_id = ?1
         WHERE sp.tenant_id = ?1
           AND sp.method = 'transfer'
           AND s.status NOT IN ('voided', 'cancelled')
           AND (
                (?2 IS NOT NULL AND sp.confirmation_status = ?2)
                OR (?2 IS NULL AND sp.confirmation_status IN ('pending', 'customer_reported', 'needs_reconciliation'))
           )
           AND (?3 IS NULL OR sp.created_at >= ?3)
           AND (?4 IS NULL OR sp.created_at <= ?4)
           AND (?5 IS NULL OR COALESCE(cs.site_id, std.site_id) = ?5)
         ORDER BY sp.created_at DESC
         LIMIT ?6",
    )?;
    let rows: Vec<RawRow> = stmt
        .query_map(
            params![
                args.tenant_id,
                args.status,
                args.from,
                args.to,
                args.site_id,
                args.limit
            ],
            |r| {
                let raw_snap: Option<String> = r.get(9)?;
                let destination_snapshot = raw_snap
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| {
                        let o = v.as_object()?;
                        Some(DestinationSnapshotDto {
                            id: o.get("id")?.as_str()?.to_string(),
                            label: o.get("label")?.as_str()?.to_string(),
                            kind: o.get("kind")?.as_str()?.to_string(),
                        })
                    });
                Ok(RawRow {
                    sale_payment_id: r.get(0)?,
                    sale_id: r.get(1)?,
                    sale_number: r.get(2)?,
                    site_id: r.get(3)?,
                    amount: r.get(4)?,
                    reference: r.get(5)?,
                    confirmation_status: r.get(6)?,
                    confirmation_source: r.get(7)?,
                    confirmed_at: r.get(8)?,
                    destination_snapshot,
                    created_at: r.get(10)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let unique_sale_ids: Vec<String> = rows
        .iter()
        .map(|r| r.sale_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let recorded_deposits = read_recorded_deposits(conn, args.tenant_id, &unique_sale_ids)?;
    let effects = read_resolution_effects(conn, args.tenant_id, &unique_sale_ids)?;

    let mut applied_by_tender: HashMap<&str, Vec<f64>> = HashMap::new();
    let mut details_by_tender: HashMap<&str, Vec<PendingTransferDepositDto>> = HashMap::new();
    for dep in &recorded_deposits {
        if !is_active_deposit(dep, &effects.voided_deposit_ids) {
            continue;
        }
        applied_by_tender
            .entry(dep.sale_payment_id.as_str())
            .or_default()
            .push(dep.verified_amount);
        details_by_tender
            .entry(dep.sale_payment_id.as_str())
            .or_default()
            .push(PendingTransferDepositDto {
                audit_log_id: dep.audit_log_id.clone(),
                verified_amount: dep.verified_amount,
                reference: dep.reference.clone(),
                recorded_at: dep.recorded_at.clone(),
            });
    }

    let sp_ids: Vec<String> = rows.iter().map(|r| r.sale_payment_id.clone()).collect();
    let sp_ids_json = serde_json::to_string(&sp_ids).unwrap_or_else(|_| "[]".into());
    let mut pres_stmt = conn.prepare(
        "SELECT id, sale_payment_id
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind = 'presentation'
           AND sale_payment_id IN (SELECT value FROM json_each(?2))
         ORDER BY created_at DESC",
    )?;
    let mut presentation_by_tender: HashMap<String, String> = HashMap::new();
    let pres_rows = pres_stmt.query_map(params![args.tenant_id, sp_ids_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    for pr in pres_rows {
        let (pid, sp_opt) = pr?;
        if let Some(sp) = sp_opt {
            presentation_by_tender.entry(sp).or_insert(pid);
        }
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let presentation_id = presentation_by_tender.get(&row.sale_payment_id).cloned();
        let dead = not_applied_reason_for(row.confirmation_status.as_deref()).is_some();
        if dead {
            out.push(PendingTransferRowDto {
                sale_payment_id: row.sale_payment_id,
                sale_id: row.sale_id,
                sale_number: row.sale_number,
                site_id: row.site_id,
                amount: row.amount,
                reference: row.reference,
                confirmation_status: row.confirmation_status,
                confirmation_source: row.confirmation_source,
                confirmed_at: row.confirmed_at,
                destination_snapshot: row.destination_snapshot,
                created_at: row.created_at,
                presentation_id,
                applied_amount: 0.0,
                surplus_amount: 0.0,
                deposits: None,
            });
            continue;
        }
        let amounts = applied_by_tender
            .get(row.sale_payment_id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let acc = summarize_deposits(row.amount, amounts);
        let settled = is_transfer_confirmed(row.confirmation_status.as_deref());
        let applied_amount = if settled {
            received_transfer_amount(
                &row.sale_payment_id,
                row.amount,
                &effects.accepted_shortfall_received,
            )
        } else {
            acc.applied_amount
        };
        let surplus_amount = if settled { 0.0 } else { acc.surplus_amount };
        let deposits = if args.include_deposits {
            Some(
                details_by_tender
                    .get(row.sale_payment_id.as_str())
                    .cloned()
                    .unwrap_or_default(),
            )
        } else {
            None
        };
        out.push(PendingTransferRowDto {
            sale_payment_id: row.sale_payment_id,
            sale_id: row.sale_id,
            sale_number: row.sale_number,
            site_id: row.site_id,
            amount: row.amount,
            reference: row.reference,
            confirmation_status: row.confirmation_status,
            confirmation_source: row.confirmation_source,
            confirmed_at: row.confirmed_at,
            destination_snapshot: row.destination_snapshot,
            created_at: row.created_at,
            presentation_id,
            applied_amount,
            surplus_amount,
            deposits,
        });
    }

    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentationReconciliationCounters {
    pub open: i64,
    pub expired: i64,
    pub unlinked: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDepositMetrics {
    pub partial_or_multiple_deposits: i64,
    pub excess_tenders: i64,
    pub unapplied_amount: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferReconciliationDto {
    pub counters: BTreeMap<String, i64>,
    pub presentation_counters: PresentationReconciliationCounters,
    pub deposit_metrics: TransferDepositMetrics,
    pub rows: Vec<PendingTransferRowDto>,
}

pub fn transfer_reconciliation_counters(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<BTreeMap<String, i64>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT sp.confirmation_status, COUNT(*)
         FROM sale_payments sp
         INNER JOIN sales s
           ON s.id = sp.sale_id AND s.tenant_id = ?1
         LEFT JOIN cash_sessions cs
           ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
         LEFT JOIN site_transfer_destinations std
           ON std.id = sp.transfer_destination_id AND std.tenant_id = ?1
         WHERE sp.tenant_id = ?1
           AND sp.method = 'transfer'
           AND s.status NOT IN ('voided', 'cancelled')
           AND (?2 IS NULL OR COALESCE(cs.site_id, std.site_id) = ?2)
           AND (?3 IS NULL OR sp.created_at >= ?3)
           AND (?4 IS NULL OR sp.created_at <= ?4)
         GROUP BY sp.confirmation_status",
    )?;
    let mut counters = BTreeMap::new();
    let rows = stmt.query_map(params![tenant_id, site_id, from, to], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (st, cnt) = row?;
        counters.insert(st.unwrap_or_else(|| "legacy_null".to_string()), cnt);
    }
    Ok(counters)
}

pub fn presentation_reconciliation_counters(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<PresentationReconciliationCounters, DbError> {
    let open: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind = 'presentation' AND status = 'presented'
           AND (?2 IS NULL OR json_extract(payload, '$.siteId') = ?2)",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?;
    let (expired, unlinked): (i64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN status = 'timeout' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN status NOT IN ('presented', 'linked') AND sale_payment_id IS NULL THEN 1 ELSE 0 END), 0)
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind = 'presentation'
           AND (?2 IS NULL OR json_extract(payload, '$.siteId') = ?2)
           AND (?3 IS NULL OR created_at >= ?3)
           AND (?4 IS NULL OR created_at <= ?4)",
        params![tenant_id, site_id, from, to],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(PresentationReconciliationCounters {
        open,
        expired,
        unlinked,
    })
}

pub fn transfer_deposit_metrics(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<TransferDepositMetrics, DbError> {
    let windowed = from.is_some() || to.is_some();
    let in_window = |recorded_at: &str| -> bool {
        !windowed || (from.is_none_or(|f| recorded_at >= f) && to.is_none_or(|t| recorded_at <= t))
    };

    let window_sale_ids_json: Option<String> = if windowed {
        let mut s_stmt = conn.prepare(
            "SELECT DISTINCT resource_id
             FROM audit_logs
             WHERE tenant_id = ?1 AND action = ?2 AND resource_type = 'sale'
               AND resource_id IS NOT NULL
               AND (?3 IS NULL OR created_at >= ?3)
               AND (?4 IS NULL OR created_at <= ?4)",
        )?;
        let ids: Vec<String> = s_stmt
            .query_map(params![tenant_id, DEPOSIT_AUDIT_ACTION, from, to], |r| {
                r.get(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            return Ok(TransferDepositMetrics {
                partial_or_multiple_deposits: 0,
                excess_tenders: 0,
                unapplied_amount: 0.0,
            });
        }
        Some(serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into()))
    } else {
        None
    };

    let mut t_stmt = conn.prepare(
        "SELECT sp.id, sp.sale_id, sp.amount, sp.confirmation_status
         FROM sale_payments sp
         INNER JOIN sales s
           ON s.id = sp.sale_id AND s.tenant_id = ?1
         LEFT JOIN cash_sessions cs
           ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
         LEFT JOIN site_transfer_destinations std
           ON std.id = sp.transfer_destination_id AND std.tenant_id = ?1
         WHERE sp.tenant_id = ?1
           AND sp.method = 'transfer'
           AND s.status NOT IN ('voided', 'cancelled')
           AND (?2 IS NULL OR COALESCE(cs.site_id, std.site_id) = ?2)
           AND (?3 IS NULL OR sp.sale_id IN (SELECT value FROM json_each(?3)))",
    )?;
    let tenders: Vec<(String, String, f64, Option<String>)> = t_stmt
        .query_map(params![tenant_id, site_id, window_sale_ids_json], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if tenders.is_empty() {
        return Ok(TransferDepositMetrics {
            partial_or_multiple_deposits: 0,
            excess_tenders: 0,
            unapplied_amount: 0.0,
        });
    }

    let unique_sale_ids: Vec<String> = tenders
        .iter()
        .map(|t| t.1.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let deposits = read_recorded_deposits(conn, tenant_id, &unique_sale_ids)?;
    let effects = read_resolution_effects(conn, tenant_id, &unique_sale_ids)?;

    let mut applied_by_tender: HashMap<&str, Vec<f64>> = HashMap::new();
    let mut touched_in_window: HashSet<&str> = HashSet::new();
    let mut dead_money_by_tender: HashMap<&str, f64> = HashMap::new();

    for dep in &deposits {
        if is_active_deposit(dep, &effects.voided_deposit_ids) {
            applied_by_tender
                .entry(dep.sale_payment_id.as_str())
                .or_default()
                .push(dep.verified_amount);
        }
        if in_window(&dep.recorded_at) && !effects.voided_deposit_ids.contains(&dep.audit_log_id) {
            touched_in_window.insert(dep.sale_payment_id.as_str());
        }
        if dep.not_applied_reason.is_some() && in_window(&dep.recorded_at) {
            let entry = dead_money_by_tender
                .entry(dep.sale_payment_id.as_str())
                .or_insert(0.0);
            *entry = round_money(*entry + dep.verified_amount);
        }
    }

    let mut partial_or_multiple_deposits = 0i64;
    let mut excess_tenders = 0i64;
    let mut unapplied_amount = 0.0f64;

    for (tender_id, _, amount, status) in &tenders {
        if !touched_in_window.contains(tender_id.as_str()) {
            continue;
        }
        if not_applied_reason_for(status.as_deref()).is_some() {
            let dead_money = dead_money_by_tender
                .get(tender_id.as_str())
                .copied()
                .unwrap_or(0.0);
            if dead_money > 0.0 {
                excess_tenders += 1;
                unapplied_amount = round_money(unapplied_amount + dead_money);
            }
            continue;
        }
        if status.as_deref() == Some("provider_confirmed") {
            continue;
        }
        let Some(applied) = applied_by_tender.get(tender_id.as_str()) else {
            continue;
        };
        if applied.is_empty() {
            continue;
        }
        let acc = summarize_deposits(*amount, applied);
        let expected = round_money(*amount);
        if applied.len() >= 2 || (acc.applied_amount > 0.0 && acc.applied_amount < expected) {
            partial_or_multiple_deposits += 1;
        }
        if !effects
            .surplus_resolved_tender_ids
            .contains(tender_id.as_str())
            && acc.surplus_amount > 0.0
        {
            excess_tenders += 1;
            unapplied_amount = round_money(unapplied_amount + acc.surplus_amount);
        }
    }

    Ok(TransferDepositMetrics {
        partial_or_multiple_deposits,
        excess_tenders,
        unapplied_amount: round_money(unapplied_amount),
    })
}

// ---------------------------------------------------------------------------
// Site-scoped transfer tender loader + mutations
// ---------------------------------------------------------------------------

struct LoadedSiteTender {
    sale_status: String,
    method: String,
    amount: f64,
    reference: Option<String>,
    confirmation_status: Option<String>,
}

fn load_site_transfer_tender(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
    sale_payment_id: &str,
) -> Result<LoadedSiteTender, PaymentError> {
    let sale: Option<(Option<String>, String)> = conn
        .query_row(
            "SELECT cash_session_id, status FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cash_session_id, sale_status)) = sale else {
        return Err(PaymentError::NotFound {
            error_code: None,
            message: "Sale not found".to_string(),
            details: None,
        });
    };

    let sale_site_id: Option<String> = match cash_session_id {
        Some(ref cs_id) => conn
            .query_row(
                "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cs_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    if let Some(ref ss) = sale_site_id
        && ss != site_id
    {
        return Err(PaymentError::Conflict {
            error_code: None,
            message: "The sale belongs to another site".to_string(),
            details: None,
        });
    }

    type TenderRow = (String, f64, Option<String>, Option<String>, Option<String>);
    let target: Option<TenderRow> = conn
        .query_row(
            "SELECT method, amount, reference, confirmation_status, transfer_destination_id
             FROM sale_payments
             WHERE id = ?1 AND sale_id = ?2 AND tenant_id = ?3
             LIMIT 1",
            params![sale_payment_id, sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((method, amount, reference, confirmation_status, transfer_dest_id)) = target else {
        return Err(PaymentError::NotFound {
            error_code: None,
            message: "Transfer tender not found".to_string(),
            details: None,
        });
    };

    if sale_site_id.is_none()
        && let Some(ref dest_id) = transfer_dest_id
    {
        let dest_site: Option<String> = conn
            .query_row(
                "SELECT site_id FROM site_transfer_destinations
                 WHERE id = ?1 AND tenant_id = ?2
                 LIMIT 1",
                params![dest_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ref ds) = dest_site
            && ds != site_id
        {
            return Err(PaymentError::Conflict {
                error_code: None,
                message: "The sale belongs to another site".to_string(),
                details: None,
            });
        }
    }

    Ok(LoadedSiteTender {
        sale_status,
        method,
        amount,
        reference,
        confirmation_status,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterManualDepositResult {
    pub applied_amount: f64,
    pub surplus_amount: f64,
    pub status: String,
}

pub struct RegisterManualDepositArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub sale_id: &'a str,
    pub sale_payment_id: &'a str,
    pub verified_amount: f64,
    pub reference: Option<&'a str>,
    pub value_date: Option<&'a str>,
    pub note: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
}

pub fn register_manual_deposit_tx(
    conn: &mut Connection,
    args: &RegisterManualDepositArgs<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<RegisterManualDepositResult, PaymentError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let target = load_site_transfer_tender(
        &tx,
        args.tenant_id,
        args.site_id,
        args.sale_id,
        args.sale_payment_id,
    )?;
    if target.sale_status == "voided" || target.sale_status == "cancelled" {
        return Err(PaymentError::Conflict {
            error_code: None,
            message: "Cannot record a deposit on a voided or cancelled sale".to_string(),
            details: None,
        });
    }
    if target.method != "transfer" {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "Only transfer tenders take a deposit".to_string(),
            details: None,
        });
    }
    let verified_amount = round_money(args.verified_amount);
    if !verified_amount.is_finite() || verified_amount <= 0.0 {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "A deposit requires a positive verified amount".to_string(),
            details: None,
        });
    }

    if let Some(idem_key) = args.idempotency_key
        && let Some(replay) = find_recorded_deposit_by_key(&tx, args.tenant_id, idem_key)?
    {
        let same_movement = replay.sale_payment_id == args.sale_payment_id
            && round_money(replay.verified_amount) == verified_amount;
        if !same_movement {
            return Err(PaymentError::Conflict {
                error_code: None,
                message: "This idempotency key already recorded a different deposit".to_string(),
                details: None,
            });
        }
        return Ok(RegisterManualDepositResult {
            applied_amount: replay.applied_amount,
            surplus_amount: replay.surplus_amount,
            status: replay.status.to_string(),
        });
    }

    if target.confirmation_status.as_deref() == Some("provider_confirmed") {
        return Err(PaymentError::Conflict {
            error_code: None,
            message: "This transfer was already confirmed by the provider".to_string(),
            details: None,
        });
    }
    if is_transfer_confirmed(target.confirmation_status.as_deref()) {
        return Err(PaymentError::Conflict {
            error_code: None,
            message: "This transfer is already closed; record the movement through reconciliation instead of reopening it".to_string(),
            details: None,
        });
    }

    let sale_ids = vec![args.sale_id.to_string()];
    let recorded: Vec<RecordedDeposit> = read_recorded_deposits(&tx, args.tenant_id, &sale_ids)?
        .into_iter()
        .filter(|d| d.sale_payment_id == args.sale_payment_id)
        .collect();

    if let Some(not_applied_reason) = not_applied_reason_for(target.confirmation_status.as_deref())
    {
        let before = json!({
            "confirmationStatus": target.confirmation_status,
            "amount": target.amount,
            "reference": target.reference,
        });
        let after = json!({
            "salePaymentId": args.sale_payment_id,
            "verifiedAmount": verified_amount,
            "appliedAmount": 0,
            "surplusAmount": 0,
            "status": "needs_reconciliation",
            "notAppliedReason": not_applied_reason,
            "reference": args.reference.or(target.reference.as_deref()),
            "valueDate": args.value_date,
            "note": args.note,
            "idempotencyKey": args.idempotency_key,
        });
        write_audit_log_in_tx(
            &tx,
            anchor,
            &WriteAuditLogArgs {
                tenant_id: args.tenant_id,
                actor_id: args.actor_id,
                action: DEPOSIT_AUDIT_ACTION,
                resource_type: "sale",
                resource_id: args.sale_id,
                before: Some(&before),
                after: Some(&after),
                metadata: None,
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
        tx.commit()?;
        return Ok(RegisterManualDepositResult {
            applied_amount: 0.0,
            surplus_amount: 0.0,
            status: "needs_reconciliation".to_string(),
        });
    }

    let voided_ids = read_resolution_effects(&tx, args.tenant_id, &sale_ids)?.voided_deposit_ids;
    let mut amounts: Vec<f64> = recorded
        .iter()
        .filter(|d| is_active_deposit(d, &voided_ids))
        .map(|d| d.verified_amount)
        .collect();
    amounts.push(verified_amount);
    let acc = summarize_deposits(target.amount, &amounts);
    let next_ref = args.reference.or(target.reference.as_deref());

    if acc.status == "manual_confirmed" {
        tx.execute(
            "UPDATE sale_payments
             SET reference = ?1, confirmation_status = ?2,
                 confirmation_source = 'operator', confirmed_by = ?3, confirmed_at = ?4
             WHERE id = ?5 AND tenant_id = ?6",
            params![
                next_ref,
                acc.status,
                args.actor_id,
                now,
                args.sale_payment_id,
                args.tenant_id
            ],
        )?;
    } else {
        tx.execute(
            "UPDATE sale_payments
             SET reference = ?1, confirmation_status = ?2
             WHERE id = ?3 AND tenant_id = ?4",
            params![next_ref, acc.status, args.sale_payment_id, args.tenant_id],
        )?;
    }

    let before = json!({
        "confirmationStatus": target.confirmation_status,
        "amount": target.amount,
        "reference": target.reference,
    });
    let after = json!({
        "salePaymentId": args.sale_payment_id,
        "verifiedAmount": verified_amount,
        "appliedAmount": acc.applied_amount,
        "surplusAmount": acc.surplus_amount,
        "status": acc.status,
        "reference": next_ref,
        "valueDate": args.value_date,
        "note": args.note,
        "idempotencyKey": args.idempotency_key,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: DEPOSIT_AUDIT_ACTION,
            resource_type: "sale",
            resource_id: args.sale_id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(RegisterManualDepositResult {
        applied_amount: acc.applied_amount,
        surplus_amount: acc.surplus_amount,
        status: acc.status.to_string(),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveTransferReconciliationResult {
    pub sale_payment_id: String,
    pub resolution: String,
    pub status: String,
    pub applied_amount: f64,
    pub remaining_amount: f64,
    pub surplus_amount: f64,
    pub replayed: bool,
}

pub struct ResolveTransferReconciliationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub sale_id: &'a str,
    pub sale_payment_id: &'a str,
    pub resolution: &'a str,
    pub note: &'a str,
    pub idempotency_key: &'a str,
    pub void_deposit_key: Option<&'a str>,
}

pub fn resolve_transfer_reconciliation_tx(
    conn: &mut Connection,
    args: &ResolveTransferReconciliationArgs<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<ResolveTransferReconciliationResult, PaymentError> {
    let now = now_iso_utc();
    let note = args.note.trim();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let target = load_site_transfer_tender(
        &tx,
        args.tenant_id,
        args.site_id,
        args.sale_id,
        args.sale_payment_id,
    )?;

    if let Some(replay) =
        find_recorded_resolution_by_key(&tx, args.tenant_id, args.idempotency_key)?
    {
        let same_decision = replay.sale_id == args.sale_id
            && replay.sale_payment_id == args.sale_payment_id
            && replay.resolution == args.resolution
            && (args.resolution != "void_deposit"
                || replay.voided_deposit_key.as_deref() == args.void_deposit_key
                || replay.voided_audit_log_id.as_deref() == args.void_deposit_key);
        if !same_decision {
            return Err(PaymentError::Conflict {
                error_code: Some("TRANSFER_RESOLUTION_IDEMPOTENCY_CONFLICT"),
                message: "This idempotency key already recorded a different transfer resolution"
                    .to_string(),
                details: None,
            });
        }
        return Ok(ResolveTransferReconciliationResult {
            sale_payment_id: replay.sale_payment_id,
            resolution: replay.resolution,
            status: replay.new_status,
            applied_amount: replay.applied_amount,
            remaining_amount: replay.remaining_amount,
            surplus_amount: replay.surplus_amount,
            replayed: true,
        });
    }

    if target.sale_status == "voided" || target.sale_status == "cancelled" {
        return Err(PaymentError::Conflict {
            error_code: Some("TRANSFER_RECONCILIATION_INVALID_STATE"),
            message: "Cannot resolve a transfer on a voided or cancelled sale".to_string(),
            details: None,
        });
    }
    if target.method != "transfer" {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "Only transfer tenders can be resolved".to_string(),
            details: None,
        });
    }
    if target.confirmation_status.as_deref() != Some("needs_reconciliation") {
        let st_display = target.confirmation_status.as_deref().unwrap_or("null");
        return Err(PaymentError::Conflict {
            error_code: Some("TRANSFER_RECONCILIATION_INVALID_STATE"),
            message: format!("Transfer tender in status '{st_display}' cannot be resolved"),
            details: Some(json!({ "status": target.confirmation_status })),
        });
    }

    let sale_ids = vec![args.sale_id.to_string()];
    let recorded: Vec<RecordedDeposit> = read_recorded_deposits(&tx, args.tenant_id, &sale_ids)?
        .into_iter()
        .filter(|d| d.sale_payment_id == args.sale_payment_id)
        .collect();
    let voided_ids = read_resolution_effects(&tx, args.tenant_id, &sale_ids)?.voided_deposit_ids;
    let active_deposits: Vec<RecordedDeposit> = recorded
        .into_iter()
        .filter(|d| is_active_deposit(d, &voided_ids))
        .collect();
    let active_amounts: Vec<f64> = active_deposits.iter().map(|d| d.verified_amount).collect();
    let current_acc = summarize_deposits(target.amount, &active_amounts);

    let next_status: &str;
    let mut next_applied = current_acc.applied_amount;
    let mut next_remaining = current_acc.remaining_amount;
    let mut next_surplus = current_acc.surplus_amount;
    let mut voided_deposit: Option<&RecordedDeposit> = None;
    let mut shortfall_accepted_amount = 0.0;
    let mut surplus_resolved_amount = 0.0;

    match args.resolution {
        "accept_shortfall" => {
            if current_acc.remaining_amount <= 0.0 || current_acc.applied_amount <= 0.0 {
                return Err(PaymentError::BadRequest {
                    error_code: None,
                    message:
                        "accept_shortfall requires a received deposit and a positive shortfall"
                            .to_string(),
                    details: None,
                });
            }
            next_status = "manual_confirmed";
            shortfall_accepted_amount = current_acc.remaining_amount;
            next_remaining = 0.0;
        }
        "surplus_refunded" | "surplus_kept" => {
            if current_acc.surplus_amount <= 0.0 {
                return Err(PaymentError::BadRequest {
                    error_code: None,
                    message: format!("{} requires a positive surplus amount", args.resolution),
                    details: None,
                });
            }
            next_status = "manual_confirmed";
            surplus_resolved_amount = current_acc.surplus_amount;
            next_surplus = 0.0;
        }
        "reject" => {
            if !active_deposits.is_empty() {
                return Err(PaymentError::BadRequest {
                    error_code: None,
                    message: "Void the recorded deposits before rejecting this transfer"
                        .to_string(),
                    details: None,
                });
            }
            next_status = "rejected";
            next_applied = 0.0;
            next_remaining = round_money(target.amount);
            next_surplus = 0.0;
        }
        "void_deposit" => {
            let key = args.void_deposit_key.map(str::trim).unwrap_or("");
            let found = active_deposits
                .iter()
                .find(|d| d.idempotency_key.as_deref() == Some(key) || d.audit_log_id == key);
            let Some(vd) = found else {
                return Err(PaymentError::BadRequest {
                    error_code: None,
                    message: "The specified deposit was not found or was already voided"
                        .to_string(),
                    details: None,
                });
            };
            voided_deposit = Some(vd);
            let remaining_amounts: Vec<f64> = active_deposits
                .iter()
                .filter(|d| d.audit_log_id != vd.audit_log_id)
                .map(|d| d.verified_amount)
                .collect();
            if remaining_amounts.is_empty() {
                next_status = "pending";
                next_applied = 0.0;
                next_remaining = round_money(target.amount);
                next_surplus = 0.0;
            } else {
                let recalc = summarize_deposits(target.amount, &remaining_amounts);
                next_status = recalc.status;
                next_applied = recalc.applied_amount;
                next_remaining = recalc.remaining_amount;
                next_surplus = recalc.surplus_amount;
            }
        }
        _ => {
            return Err(PaymentError::BadRequest {
                error_code: None,
                message: "Invalid transfer resolution".to_string(),
                details: None,
            });
        }
    }

    if Some(next_status) != target.confirmation_status.as_deref() {
        if !can_transition_transfer(target.confirmation_status.as_deref(), next_status) {
            let from_disp = target.confirmation_status.as_deref().unwrap_or("null");
            return Err(PaymentError::Conflict {
                error_code: Some("TRANSFER_RECONCILIATION_INVALID_STATE"),
                message: format!("Transition from {from_disp} to {next_status} is not permitted"),
                details: None,
            });
        }
        if next_status == "manual_confirmed" {
            tx.execute(
                "UPDATE sale_payments
                 SET confirmation_status = ?1, confirmation_source = 'operator',
                     confirmed_by = ?2, confirmed_at = ?3
                 WHERE id = ?4 AND tenant_id = ?5",
                params![
                    next_status,
                    args.actor_id,
                    now,
                    args.sale_payment_id,
                    args.tenant_id
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE sale_payments
                 SET confirmation_status = ?1, confirmation_source = NULL,
                     confirmed_by = NULL, confirmed_at = NULL
                 WHERE id = ?2 AND tenant_id = ?3",
                params![next_status, args.sale_payment_id, args.tenant_id],
            )?;
        }
    }

    let before = json!({
        "salePaymentId": args.sale_payment_id,
        "confirmationStatus": target.confirmation_status,
        "expectedAmount": round_money(target.amount),
        "appliedAmount": current_acc.applied_amount,
        "remainingAmount": current_acc.remaining_amount,
        "surplusAmount": current_acc.surplus_amount,
    });
    let after = json!({
        "salePaymentId": args.sale_payment_id,
        "resolution": args.resolution,
        "note": note,
        "idempotencyKey": args.idempotency_key,
        "previousStatus": target.confirmation_status,
        "newStatus": next_status,
        "expectedAmount": round_money(target.amount),
        "appliedAmount": next_applied,
        "remainingAmount": next_remaining,
        "surplusAmount": next_surplus,
        "shortfallAcceptedAmount": shortfall_accepted_amount,
        "surplusResolvedAmount": surplus_resolved_amount,
        "voidedDepositKey": voided_deposit.and_then(|d| d.idempotency_key.as_deref()),
        "voidedAuditLogId": voided_deposit.map(|d| d.audit_log_id.as_str()),
        "voidedAmount": voided_deposit.map(|d| d.verified_amount).unwrap_or(0.0),
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: RESOLUTION_AUDIT_ACTION,
            resource_type: "sale",
            resource_id: args.sale_id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(ResolveTransferReconciliationResult {
        sale_payment_id: args.sale_payment_id.to_string(),
        resolution: args.resolution.to_string(),
        status: next_status.to_string(),
        applied_amount: next_applied,
        remaining_amount: next_remaining,
        surplus_amount: next_surplus,
        replayed: false,
    })
}
