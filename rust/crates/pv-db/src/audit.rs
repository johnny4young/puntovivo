//! Tamper-evident audit-log hash chain and HMAC-SHA256 head anchoring,
//! cryptographically compatible with `packages/server/src/services/audit-logs.ts`
//! and `packages/server/src/services/audit-anchor.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hmac::{Hmac, Mac};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::{Serialize, de::IgnoredAny};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::audit_anchor::{AnchorPoint, AuditAnchorStore};
use crate::{DbError, nanoid_21, now_iso_utc};

type HmacSha256 = Hmac<Sha256>;

pub const AUDIT_CHAIN_GENESIS: &str = "genesis";

#[derive(Debug, Clone)]
pub struct WriteAuditLogArgs<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub action: &'a str,
    pub resource_type: &'a str,
    pub resource_id: &'a str,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
    pub metadata: Option<&'a Value>,
    pub operation_id: Option<&'a str>,
    pub id: Option<&'a str>,
    pub created_at: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct AuditAnchorKey {
    key: [u8; 32],
    store: Option<Arc<AuditAnchorStore>>,
}

impl AuditAnchorKey {
    /// Mirrors `deriveAuditAnchorKey(source)` in `services/audit-anchor.ts`.
    pub fn from_source(source: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"puntovivo:audit-anchor:v1");
        hasher.update(source.as_bytes());
        Self {
            key: hasher.finalize().into(),
            store: None,
        }
    }

    /// Also tracks the heads outside the database, as the desktop app does.
    pub fn with_store(mut self, store: AuditAnchorStore) -> Self {
        self.store = Some(Arc::new(store));
        self
    }

    pub fn compute_head_mac(&self, tenant_id: &str, head_hash: &str, counter: i64) -> String {
        let payload = format!("audit-head-v2\n{tenant_id}\n{counter}\n{head_hash}");
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts 32-byte key");
        mac.update(payload.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    pub fn verify_head_mac(
        &self,
        tenant_id: &str,
        head_hash: &str,
        counter: i64,
        actual_hex: &str,
    ) -> bool {
        let expected = self.compute_head_mac(tenant_id, head_hash, counter);
        if equals_hex_ct(&expected, actual_hex) {
            return true;
        }
        // Accept v1 stamp only at the migration-0048 counter=0 boundary.
        if counter != 0 {
            return false;
        }
        let legacy_payload = format!("{tenant_id}\n{head_hash}");
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts 32-byte key");
        mac.update(legacy_payload.as_bytes());
        let legacy_hex = hex::encode(mac.finalize().into_bytes());
        equals_hex_ct(&legacy_hex, actual_hex)
    }
}

fn equals_hex_ct(expected: &str, actual: &str) -> bool {
    let Ok(a) = hex::decode(expected) else {
        return false;
    };
    let Ok(b) = hex::decode(actual) else {
        return false;
    };
    a.len() == b.len() && bool::from(a.ct_eq(&b))
}

pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Normalizes whole-valued floats (e.g. `15000.0`) to JSON integers (`15000`) so
/// Rust `serde_json` matches JavaScript `JSON.stringify` byte-for-byte when
/// Fastify's `verifyAuditChain` re-parses and re-hashes stored JSON snapshots.
pub(crate) fn normalize_js_json(value: &Value) -> Value {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && f.abs() <= 9_007_199_254_740_991.0
            {
                return Value::Number(serde_json::Number::from(f as i64));
            }
            Value::Number(n.clone())
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_js_json).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), normalize_js_json(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn parse_js_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    let idx: u32 = key.parse().ok()?;
    if idx == u32::MAX { None } else { Some(idx) }
}

/// Formats a number as JS `String(n)`: plain digits from 1e-6 up to 1e21, else an exponent.
pub(crate) fn js_number(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(0.0) => "0".to_string(),
        Some(f) if (1e-6..1e21).contains(&f.abs()) => f.to_string(),
        Some(f) if f.abs() >= 1e21 => format!("{f:e}").replace('e', "e+"),
        Some(f) => format!("{f:e}"),
        None => n.to_string(),
    }
}

/// Serializes a `serde_json::Value` matching JS `JSON.stringify(JSON.parse(...))`:
/// array-index keys (`0..2^32-2`) emitted first in ascending numeric order,
/// followed by non-index keys, with integer-valued floats normalized (`100.0` -> `100`).
pub(crate) fn serialize_js_canonical_json(value: &Value, buf: &mut String) {
    match value {
        Value::Null => buf.push_str("null"),
        Value::Bool(b) => buf.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => buf.push_str(&js_number(n)),
        Value::String(s) => {
            buf.push_str(&serde_json::to_string(s).expect("string json"));
        }
        Value::Array(arr) => {
            buf.push('[');
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    buf.push(',');
                }
                serialize_js_canonical_json(v, buf);
            }
            buf.push(']');
        }
        Value::Object(map) => {
            let mut int_keys: Vec<(u32, &String, &Value)> = Vec::new();
            let mut str_keys: Vec<(&String, &Value)> = Vec::new();
            for (k, v) in map {
                if let Some(idx) = parse_js_array_index(k) {
                    int_keys.push((idx, k, v));
                } else {
                    str_keys.push((k, v));
                }
            }
            int_keys.sort_by_key(|(idx, _, _)| *idx);
            buf.push('{');
            let mut first = true;
            for (_, k, v) in int_keys {
                if !first {
                    buf.push(',');
                }
                first = false;
                buf.push_str(&serde_json::to_string(k).expect("key json"));
                buf.push(':');
                serialize_js_canonical_json(v, buf);
            }
            for (k, v) in str_keys {
                if !first {
                    buf.push(',');
                }
                first = false;
                buf.push_str(&serde_json::to_string(k).expect("key json"));
                buf.push(':');
                serialize_js_canonical_json(v, buf);
            }
            buf.push('}');
        }
    }
}

/// Exact match of `canonicalAuditPayload` in `services/audit-logs.ts`.
#[allow(clippy::too_many_arguments)]
pub fn canonical_audit_payload(
    id: &str,
    tenant_id: &str,
    actor_id: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    metadata: Option<&Value>,
    operation_id: Option<&str>,
    created_at: &str,
) -> String {
    let tuple = json!([
        id,
        tenant_id,
        actor_id,
        action,
        resource_type,
        resource_id,
        before.map(normalize_js_json).unwrap_or(Value::Null),
        after.map(normalize_js_json).unwrap_or(Value::Null),
        metadata.map(normalize_js_json).unwrap_or(Value::Null),
        operation_id,
        created_at,
    ]);
    let mut out = String::with_capacity(256);
    serialize_js_canonical_json(&tuple, &mut out);
    out
}

#[derive(Debug)]
struct ChainHeadRow {
    head_hash: String,
    anchor_counter: i64,
    version: i64,
}

/// The chain of one business, once its head proved trustworthy.
#[derive(Debug)]
pub(crate) struct OpenChain(Option<ChainHeadRow>);

impl OpenChain {
    pub(crate) fn point(&self) -> AnchorPoint {
        self.0.as_ref().map_or_else(
            || AnchorPoint {
                counter: 0,
                head_hash: AUDIT_CHAIN_GENESIS.to_string(),
            },
            |head| AnchorPoint {
                counter: head.anchor_counter,
                head_hash: head.head_hash.clone(),
            },
        )
    }
}

fn chain_error(code: &'static str) -> DbError {
    DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(code.into()))
}

/// Never lets a write build on a head that somebody replaced offline.
pub(crate) fn open_chain(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
) -> Result<OpenChain, DbError> {
    let head: Option<(ChainHeadRow, Option<String>)> = tx
        .query_row(
            "SELECT head_hash, head_mac, anchor_counter, version
             FROM audit_chain_heads
             WHERE tenant_id = ?1
             LIMIT 1",
            params![tenant_id],
            |r| {
                let head = ChainHeadRow {
                    head_hash: r.get(0)?,
                    anchor_counter: r.get(2)?,
                    version: r.get(3)?,
                };
                Ok((head, r.get(1)?))
            },
        )
        .optional()?;
    if let (Some((h, mac)), Some(key)) = (&head, anchor_key)
        && !mac
            .as_deref()
            .is_some_and(|m| key.verify_head_mac(tenant_id, &h.head_hash, h.anchor_counter, m))
    {
        return Err(chain_error("AUDIT_CHAIN_HEAD_UNTRUSTED"));
    }
    Ok(OpenChain(head.map(|(head, _)| head)))
}

/// Moves the head to `chain_hash`. The caller has already written its rows, so it holds the
/// write lock and the state outside the database has one writer.
pub(crate) fn advance_chain(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    chain: OpenChain,
    chain_hash: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    let current = chain.point();
    let next = AnchorPoint {
        counter: current.counter + 1,
        head_hash: chain_hash.to_string(),
    };
    if let Some(store) = anchor_key.and_then(|key| key.store.as_deref()) {
        store.reserve(tenant_id, &current, &next)?;
    }
    let next_mac = anchor_key.map(|k| k.compute_head_mac(tenant_id, chain_hash, next.counter));
    match chain.0 {
        Some(h) => {
            let changed = tx.execute(
                "UPDATE audit_chain_heads
                 SET head_hash = ?1,
                     head_mac = ?2,
                     anchor_counter = ?3,
                     version = ?4,
                     updated_at = ?5
                 WHERE tenant_id = ?6 AND version = ?7 AND head_hash = ?8",
                params![
                    chain_hash,
                    next_mac,
                    next.counter,
                    h.version + 1,
                    updated_at,
                    tenant_id,
                    h.version,
                    h.head_hash,
                ],
            )?;
            if changed != 1 {
                return Err(chain_error("AUDIT_CHAIN_HEAD_CONFLICT_RETRY_REQUIRED"));
            }
        }
        None => {
            tx.execute(
                "INSERT INTO audit_chain_heads (
                    tenant_id, head_hash, head_mac, anchor_counter, version, adopted_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
                params![tenant_id, chain_hash, next_mac, next.counter, updated_at],
            )?;
        }
    }
    Ok(())
}

/// Whether `key` signed the head of every business and opens the state outside the database.
/// `conn` is none while there is no database.
pub fn is_signed_by(conn: Option<&Connection>, key: &AuditAnchorKey) -> Result<bool, DbError> {
    if let Some(store) = &key.store
        && !store.opens()?
    {
        return Ok(false);
    }
    let Some(conn) = conn else {
        return Ok(true);
    };
    let columns = conn
        .prepare("SELECT name FROM pragma_table_info('audit_chain_heads')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<HashSet<String>, _>>()?;
    if columns.is_empty() {
        return Ok(true);
    }
    // Old schemas had no signature, and then no counter.
    let or = |name: &'static str, missing| {
        if columns.contains(name) {
            name
        } else {
            missing
        }
    };
    let sql = format!(
        "SELECT tenant_id, head_hash, {}, {} FROM audit_chain_heads",
        or("anchor_counter", "0"),
        or("head_mac", "NULL"),
    );
    let mut heads = conn.prepare(&sql)?;
    let mut heads = heads.query([])?;
    while let Some(head) = heads.next()? {
        let mac: Option<String> = head.get(3)?;
        let (tenant_id, head_hash): (String, String) = (head.get(0)?, head.get(1)?);
        if !mac.is_some_and(|mac| {
            head.get(2)
                .is_ok_and(|counter| key.verify_head_mac(&tenant_id, &head_hash, counter, &mac))
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Confirms outside the database what is committed, so an older copy is refused from now on.
pub fn confirm_heads(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_heads_trusted(&tx, anchor_key)
}

/// Refuses to start on a chain whose head was replaced or rewound while no app was running.
pub fn assert_heads_trusted(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), DbError> {
    signed_store(tx, anchor_key)?.map_or(Ok(()), |store| store.settle(tx))
}

/// The same refusal, but changes nothing outside the database.
pub fn check_heads(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), DbError> {
    signed_store(tx, anchor_key)?.map_or(Ok(()), |store| store.check(tx))
}

/// The store to compare the heads with, once their signatures proved right.
fn signed_store<'a>(
    tx: &Transaction<'_>,
    anchor_key: Option<&'a AuditAnchorKey>,
) -> Result<Option<&'a AuditAnchorStore>, DbError> {
    let Some(key) = anchor_key else {
        return Ok(None);
    };
    let has_anchor: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('audit_chain_heads')
         WHERE name = 'anchor_counter')",
        [],
        |r| r.get(0),
    )?;
    if !has_anchor {
        return Ok(None);
    }
    let tenants = tx
        .prepare("SELECT tenant_id FROM audit_chain_heads")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    for tenant_id in tenants {
        open_chain(tx, anchor_key, &tenant_id)
            .map_err(|_| DbError::AuditAnchor("the head of a business has another signature"))?;
    }
    Ok(key.store.as_deref())
}

/// Writes a single chained audit row and advances `audit_chain_heads` inside
/// the caller's `BEGIN IMMEDIATE` transaction.
pub fn write_audit_log_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &WriteAuditLogArgs<'_>,
) -> Result<String, DbError> {
    let id = args.id.map(ToString::to_string).unwrap_or_else(nanoid_21);
    let created_at = args
        .created_at
        .map(ToString::to_string)
        .unwrap_or_else(now_iso_utc);

    let chain = open_chain(tx, anchor_key, args.tenant_id)?;

    let before_norm = args.before.map(normalize_js_json);
    let after_norm = args.after.map(normalize_js_json);
    let metadata_norm = args.metadata.map(normalize_js_json);

    let prev_hash = chain.point().head_hash;
    let canonical = canonical_audit_payload(
        &id,
        args.tenant_id,
        args.actor_id,
        args.action,
        args.resource_type,
        args.resource_id,
        before_norm.as_ref(),
        after_norm.as_ref(),
        metadata_norm.as_ref(),
        args.operation_id,
        &created_at,
    );
    let content_hash = sha256_hex(&canonical);
    let chain_hash = sha256_hex(&format!("{prev_hash}\n{content_hash}"));

    let before_json = before_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));
    let after_json = after_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));
    let metadata_json = metadata_norm
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string()));

    let sql = if args.id.is_some() {
        "INSERT OR IGNORE INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, operation_id, content_hash, prev_hash, chain_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
    } else {
        "INSERT INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, operation_id, content_hash, prev_hash, chain_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"
    };

    let inserted = tx.execute(
        sql,
        params![
            id,
            args.tenant_id,
            args.actor_id,
            args.action,
            args.resource_type,
            args.resource_id,
            before_json,
            after_json,
            metadata_json,
            args.operation_id,
            content_hash,
            prev_hash,
            chain_hash,
            created_at,
        ],
    )?;

    if inserted == 0 {
        return Ok(id);
    }

    advance_chain(
        tx,
        anchor_key,
        args.tenant_id,
        chain,
        &chain_hash,
        &created_at,
    )?;
    Ok(id)
}

// ============================================================================
// Audit Chain Verification, Redaction, Listing, and Sensitive-Event Review Summary
// ============================================================================

/// Canonical `auditLogActionEnum` values mirrored from `packages/server/src/db/schema/base.ts`.
pub const AUDIT_LOG_ACTIONS: &[&str] = &[
    "installation.owner_created",
    "data_migration.finished",
    "employment_contract.changed",
    "payroll_profile.changed",
    "payroll_period.changed",
    "payroll_policy.annual_override.updated",
    "payroll_run.changed",
    "payroll_provider_job.changed",
    "time_off.changed",
    "availability.changed",
    "schedule_plan.changed",
    "shift_swap.changed",
    "attendance_reconciliation.changed",
    "external_order.connector",
    "external_order.update",
    "reservation.create",
    "reservation.update",
    "delivery.create",
    "delivery.transition",
    "transfer.create",
    "transfer.receive",
    "transfer.void",
    "inventory.transformation.recipe.create",
    "inventory.transformation.recipe.update",
    "inventory.transformation.execute",
    "inventory.transformation.void",
    "quotation.delete",
    "quotation.convert",
    "provider_payable.invoice.create",
    "provider_payable.opening.create",
    "provider_payable.payment.create",
    "provider_payable.credit.create",
    "sale.void",
    "sale.return",
    "cash_session.close",
    "cash_session.open",
    "cash_session.movement",
    "cash_session.handoff",
    "cash_session.handoff_receive",
    "cash_session.handoff_superseded",
    "cash_session.explain_difference",
    "cash_session.cashier_closing_note",
    "inventory.adjust_stock",
    "inventory.revalue",
    "inventory_lot.adjust_unit_cost",
    "inventory.count.create",
    "inventory.count.save",
    "inventory.count.submit",
    "inventory.count.approve",
    "inventory.count.reject",
    "purchase.receive",
    "purchase.return",
    "purchase.document_updated",
    "purchase.document_attached",
    "order.create",
    "order.submit",
    "order.void",
    "purchase.void",
    "user.create",
    "user.update",
    "user.pin.update",
    "auth.staff_switch",
    "auth.recovery_code.generated",
    "auth.recovery_code.confirmed",
    "auth.emergency_recovery_issued",
    "auth.emergency_recovery_acknowledged",
    "auth.recovered_with_code",
    "auth.owner_recovered_locally",
    "auth.owner_recovered_via_os_auth",
    "account_recovery.policy_update",
    "employee_shift.clock_in",
    "employee_shift.clock_out",
    "employee_shift.correct",
    "employee_shift_break.start",
    "employee_shift_break.end",
    "scheduled_shift.create",
    "scheduled_shift.update",
    "scheduled_shift.cancel",
    "manager_approval.request",
    "manager_approval.approve",
    "manager_approval.reject",
    "manager_approval.cancel",
    "manager_approval.consume",
    "loss_prevention.settings.updated",
    "loss_prevention.triggered",
    "loss_prevention.alert.acknowledged",
    "cash_drawer.open",
    "data_import.products",
    "data_import.customers",
    "data_import.providers",
    "data_import.customer_balances",
    "data_import.opening_cash",
    "data_import.fiscal_profile",
    "sale.price_override",
    "sale.park",
    "sale.resume",
    "sale.discard",
    "sale.carry_over",
    "sale.reprint",
    "sale.complete",
    "ai.anomaly.detected",
    "module.toggle",
    "module.preset_applied",
    "register_zone.toggle",
    "device.revoke",
    "device.pairing.claimed",
    "payment.retry",
    "payment.mark_settled",
    "payment.proposal_approved",
    "payment.proposal_rejected",
    "sale_payment.transfer_customer_reported",
    "sale_payment.transfer_manual_confirmed",
    "sale_payment.transfer_reconciliation_resolved",
    "sale_payment.transfer_rejected",
    "sale_payment.transfer_needs_reconciliation",
    "sale_payment.transfer_cancelled",
    "payment.provider_response",
    "payment.presentation_started",
    "payment.presentation_linked",
    "payment.presentation_closed_admin",
    "restaurant_table.create",
    "restaurant_table.update",
    "restaurant_table.archive",
    "sale.changeTable",
    "sale.splitDraft",
    "ai.invoice_ocr.extract",
    "ai.invoice_ocr.confirm",
    "ai.copilot.query",
    "ai.copilot.response_mode.updated",
    "ai.budget_hold.reconciled",
    "ai.anomaly.silenced",
    "ai.semantic_search.regenerate_embeddings",
    "kds.order.ready",
    "kds.order.recalled",
    "kds.order.preparing",
    "kds.order.resent",
    "kds.order.relocated",
    "kds.order.voided",
    "kds.station.saved",
    "restaurant_modifier.save",
    "restaurant_modifier.bom_updated",
    "restaurant_modifier_group.save",
    "restaurant_service.bill_requested",
    "restaurant_service.bill_request_cleared",
    "restaurant_check.round_added",
    "restaurant_check.precheck_printed",
    "restaurant_check.split_equal",
    "restaurant_check.split_shared_line",
    "restaurant.checks.regrouped",
    "kds.routing.saved",
    "kds.routing.removed",
    "customer.credit_limit.update",
    "customer.credit_term.update",
    "customer.name.update",
    "customer.price_tier.update",
    "customer.personal_data.export",
    "customer.personal_data.delete",
    "customer.personal_data.anonymize",
    "sale.credit_override",
    "fiscal.xml.downloaded",
    "fiscal.intent.rearmed",
    "telemetry.opt_in.updated",
    "pricing.tax_mode.updated",
    "data_retention.policy.updated",
    "data_retention.sweep.run",
    "inventory.lot.discount_suggested",
    "inventory.lot.discount_suggestion_dismissed",
    "inventory.lot.discount_promotion_activated",
    "promotion.create",
    "promotion.update",
    "promotion.status_changed",
    "pharmacy.authorization.create",
    "pharmacy.authorization.revoke",
    "pharmacy.product.profile.update",
    "pharmacy.evidence.record",
    "pharmacy.evidence.approve",
    "pharmacy.evidence.revoke",
    "pharmacy.evidence.dispense",
    "pharmacy.recall.create",
    "pharmacy.recall.close",
    "pharmacy.lot.transition",
    "pharmacy.lot.destroy",
    "pharmacy.lot.fractionate",
    "pharmacy.environmental_log.record",
    "pharmacy.invima.import",
    "pharmacy.fne_authorization.create",
    "pharmacy.fne_authorization.revoke",
    "pharmacy.fne.dispense",
    "pharmacy.customer_allergy.create",
    "pharmacy.customer_allergy.delete",
    "backup.restore_drill",
    "backup.encryption_key_reveal",
    "security.db_key_rotation",
    "day_close.sign_off",
    "webhook_subscription.create",
    "webhook_subscription.disable",
    "webhook_subscription.revoke",
    "webhook_delivery.retry",
    "operational_alert.acknowledged",
    "operational_alert.delivery.retry",
    "fiscal_numbering.create",
    "fiscal_numbering.activate",
    "fiscal_numbering.retire",
    "fiscal_numbering.delete",
    "fiscal_numbering.relieve",
    "transfer_destination.create",
    "transfer_destination.update",
    "transfer_destination.delete",
    "transfer_destination.reorder",
    "sequential.create",
    "sequential.adjust",
    "sequential.delete",
    "product.create",
    "product.update",
    "category.create",
    "category.update",
    "category.delete",
    "unit.create",
    "unit.update",
    "unit.delete",
    "vat_rate.create",
    "vat_rate.update",
    "vat_rate.delete",
    "customer.ledger.adjust",
    "fiscal.settings.update",
    "cash_close.settings.update",
    "password_policy.update",
    "product.delete",
    "product.variant_matrix.create",
    "inventory.serial.receive",
    "sync.conflict.resolve",
];

/// Canonical `auditLogResourceTypeEnum` values mirrored from `packages/server/src/db/schema/base.ts`.
pub const AUDIT_LOG_RESOURCE_TYPES: &[&str] = &[
    "employment_contract",
    "payroll_profile",
    "payroll_period",
    "payroll_run",
    "payroll_provider_job",
    "time_off",
    "availability",
    "schedule_plan",
    "shift_swap",
    "attendance_reconciliation",
    "external_order",
    "external_order_connector",
    "restaurant_reservation",
    "delivery_order",
    "transfer_order",
    "inventory_transformation_recipe",
    "inventory_transformation",
    "quotation",
    "provider_payable",
    "sale",
    "sale_return",
    "cash_session",
    "cash_movement",
    "cash_session_handoff",
    "product",
    "inventory_count_session",
    "purchase",
    "order",
    "user",
    "employee_shift",
    "employee_shift_break",
    "scheduled_shift",
    "manager_approval",
    "loss_prevention_rule",
    "loss_prevention_alert",
    "site",
    "cashier",
    "tenant_module",
    "tenant_register_zone",
    "device",
    "payment_outbox",
    "payment_reconciliation_proposal",
    "webhook_subscription",
    "webhook_outbox",
    "operational_alert",
    "operational_alert_delivery",
    "restaurant_table",
    "ai_feature",
    "kds_order",
    "restaurant_modifier",
    "restaurant_modifier_group",
    "restaurant_service",
    "restaurant_check",
    "kds_configuration",
    "customer",
    "fiscal_document",
    "fiscal_emission_intent",
    "tenant",
    "price_suggestion",
    "promotion",
    "pharmacy_authorization",
    "pharmacy_product_profile",
    "pharmacy_prescription_evidence",
    "pharmacy_recall",
    "pharmacy_lot_fractionation",
    "pharmacy_environmental_log",
    "pharmacy_invima_catalog",
    "pharmacy_fne_authorization",
    "pharmacy_fne_ledger",
    "pharmacy_customer_allergy",
    "inventory_lot",
    "backup_snapshot",
    "backup_key",
    "data_import",
    "day_close_signoff",
    "fiscal_numbering_range",
    "transfer_destination",
    "sequential",
    "category",
    "unit",
    "vat_rate",
];

pub const AUDIT_REVIEW_CATEGORIES: &[&str] = &["privacy", "access", "money", "inventory", "ai"];

pub fn audit_review_actions(category: &str) -> Option<&'static [&'static str]> {
    match category {
        "privacy" => Some(&[
            "customer.personal_data.export",
            "customer.personal_data.delete",
            "customer.personal_data.anonymize",
            "data_retention.policy.updated",
            "data_retention.sweep.run",
            "telemetry.opt_in.updated",
            "data_import.customers",
        ]),
        "access" => Some(&[
            "installation.owner_created",
            "user.create",
            "user.update",
            "user.pin.update",
            "auth.staff_switch",
            "auth.recovery_code.generated",
            "auth.recovery_code.confirmed",
            "auth.emergency_recovery_issued",
            "auth.emergency_recovery_acknowledged",
            "auth.recovered_with_code",
            "auth.owner_recovered_locally",
            "auth.owner_recovered_via_os_auth",
            "account_recovery.policy_update",
            "device.revoke",
            "device.pairing.claimed",
            "module.toggle",
            "register_zone.toggle",
            "backup.restore_drill",
            "backup.encryption_key_reveal",
            "security.db_key_rotation",
            "password_policy.update",
            "webhook_subscription.create",
            "webhook_subscription.disable",
            "webhook_subscription.revoke",
            "webhook_delivery.retry",
            "operational_alert.acknowledged",
            "operational_alert.delivery.retry",
        ]),
        "money" => Some(&[
            "employment_contract.changed",
            "pricing.tax_mode.updated",
            "sale.void",
            "sale.discard",
            "sale.return",
            "sale.price_override",
            "sale.credit_override",
            "sale.reprint",
            "cash_session.open",
            "cash_session.close",
            "cash_session.movement",
            "cash_session.handoff",
            "cash_session.handoff_receive",
            "cash_session.handoff_superseded",
            "cash_session.explain_difference",
            "cash_session.cashier_closing_note",
            "cash_drawer.open",
            "loss_prevention.settings.updated",
            "loss_prevention.triggered",
            "purchase.void",
            "provider_payable.invoice.create",
            "provider_payable.opening.create",
            "provider_payable.payment.create",
            "provider_payable.credit.create",
            "order.create",
            "order.void",
            "payment.retry",
            "payment.mark_settled",
            "customer.credit_limit.update",
            "customer.credit_term.update",
            "customer.price_tier.update",
            "data_import.customer_balances",
            "data_import.opening_cash",
            "data_import.fiscal_profile",
            "fiscal.xml.downloaded",
            "day_close.sign_off",
            "transfer_destination.create",
            "transfer_destination.update",
            "transfer_destination.delete",
            "transfer_destination.reorder",
            "product.update",
            "vat_rate.update",
            "vat_rate.delete",
            "sequential.adjust",
            "sequential.delete",
            "customer.ledger.adjust",
            "fiscal.settings.update",
            "cash_close.settings.update",
            "product.delete",
        ]),
        "inventory" => Some(&[
            "inventory.adjust_stock",
            "inventory.revalue",
            "inventory_lot.adjust_unit_cost",
            "inventory.count.create",
            "inventory.count.save",
            "inventory.count.submit",
            "inventory.count.approve",
            "inventory.count.reject",
            "inventory.serial.receive",
            "product.variant_matrix.create",
            "purchase.receive",
            "purchase.return",
            "transfer.create",
            "transfer.receive",
            "transfer.void",
            "inventory.lot.discount_suggested",
            "inventory.lot.discount_suggestion_dismissed",
            "data_import.products",
            "data_import.providers",
        ]),
        "ai" => Some(&[
            "ai.anomaly.detected",
            "ai.anomaly.silenced",
            "ai.invoice_ocr.extract",
            "ai.invoice_ocr.confirm",
            "ai.copilot.query",
            "ai.copilot.response_mode.updated",
            "ai.budget_hold.reconciled",
            "ai.semantic_search.regenerate_embeddings",
        ]),
        _ => None,
    }
}

fn sensitive_category_for_action(action: &str) -> Option<&'static str> {
    for &cat in AUDIT_REVIEW_CATEGORIES {
        if let Some(actions) = audit_review_actions(cat)
            && actions.contains(&action)
        {
            return Some(cat);
        }
    }
    None
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainVerification {
    pub valid: bool,
    pub checked_count: i64,
    pub unchained_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken_at_id: Option<String>,
    pub anchored: bool,
    pub freshness_anchored: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditSnapshotHead {
    head_hash: String,
    head_mac: Option<String>,
    anchor_counter: i64,
    version: i64,
    adopted_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditChainStats {
    total_count: i64,
    chained_count: i64,
    unchained_after_adoption: i64,
}

struct RawAuditChainRow {
    id: String,
    tenant_id: String,
    actor_id: String,
    action: String,
    resource_type: String,
    resource_id: String,
    before: Option<String>,
    after: Option<String>,
    metadata: Option<String>,
    operation_id: Option<String>,
    created_at: String,
    content_hash: String,
    prev_hash: String,
    chain_hash: String,
    redacted_at: Option<String>,
}

/// Parses JSON that JavaScript stored, reading half a surrogate pair as U+FFFD. Only to read or
/// match a value: a hash must cover the stored text.
pub(crate) fn parse_js_json(raw: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(raw).or_else(|_| serde_json::from_str(&replace_lone_surrogates(raw)))
}

fn replace_lone_surrogates(raw: &str) -> String {
    let unit = |at: usize| {
        let hex = raw.get(at..)?.strip_prefix("\\u")?.get(..4)?;
        u16::from_str_radix(hex, 16).ok()
    };
    let mut out = String::with_capacity(raw.len());
    let mut at = 0;
    while let Some(offset) = raw[at..].find('\\') {
        out.push_str(&raw[at..at + offset]);
        at += offset;
        let low_follows = matches!(unit(at + 6), Some(0xDC00..=0xDFFF));
        let len = match unit(at) {
            Some(0xD800..=0xDBFF) if low_follows => 12,
            Some(0xD800..=0xDFFF) => {
                out.push('\u{fffd}');
                at += 6;
                continue;
            }
            // The escaped character too, so an escaped backslash does not start an escape.
            _ => 1 + raw[at + 1..].chars().next().map_or(0, char::len_utf8),
        };
        out.push_str(&raw[at..at + len]);
        at += len;
    }
    out.push_str(&raw[at..]);
    out
}

fn minify_valid_json(raw: &str) -> Result<String, ()> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        // JavaScript can store half a surrogate pair, which a Rust string cannot hold. Its text
        // is already minified, so it hashes as stored.
        serde_json::from_str::<IgnoredAny>(raw).map_err(|_| ())?;
        return Ok(raw.to_string());
    };
    let mut out = String::with_capacity(raw.len());
    serialize_js_canonical_json(&parsed, &mut out);
    Ok(out)
}

/// Exact match of `canonicalRedactedAuditPayload` in `services/audit-logs.ts`.
#[allow(clippy::too_many_arguments)]
pub fn canonical_redacted_audit_payload(
    id: &str,
    tenant_id: &str,
    actor_id: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    operation_id: Option<&str>,
    created_at: &str,
    redacted_at: &str,
) -> String {
    let mut out = String::with_capacity(256);
    out.push('[');
    let push_str = |buf: &mut String, s: &str| {
        buf.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()));
    };
    push_str(&mut out, "redacted-v1");
    out.push(',');
    push_str(&mut out, id);
    out.push(',');
    push_str(&mut out, tenant_id);
    out.push(',');
    push_str(&mut out, actor_id);
    out.push(',');
    push_str(&mut out, action);
    out.push(',');
    push_str(&mut out, resource_type);
    out.push(',');
    push_str(&mut out, resource_id);
    out.push(',');
    match operation_id {
        Some(v) => push_str(&mut out, v),
        None => out.push_str("null"),
    }
    out.push(',');
    push_str(&mut out, created_at);
    out.push(',');
    push_str(&mut out, redacted_at);
    out.push(']');
    out
}

fn canonical_payload_preserving_order(row: &RawAuditChainRow) -> Result<String, ()> {
    if let Some(ref redacted_at) = row.redacted_at {
        return Ok(canonical_redacted_audit_payload(
            &row.id,
            &row.tenant_id,
            &row.actor_id,
            &row.action,
            &row.resource_type,
            &row.resource_id,
            row.operation_id.as_deref(),
            &row.created_at,
            redacted_at,
        ));
    }

    let mut out = String::with_capacity(256);
    out.push('[');
    let push_str = |buf: &mut String, s: &str| {
        buf.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()));
    };
    let push_opt_str = |buf: &mut String, s: Option<&str>| match s {
        Some(v) => buf.push_str(&serde_json::to_string(v).unwrap_or_else(|_| "\"\"".to_string())),
        None => buf.push_str("null"),
    };

    push_str(&mut out, &row.id);
    out.push(',');
    push_str(&mut out, &row.tenant_id);
    out.push(',');
    push_str(&mut out, &row.actor_id);
    out.push(',');
    push_str(&mut out, &row.action);
    out.push(',');
    push_str(&mut out, &row.resource_type);
    out.push(',');
    push_str(&mut out, &row.resource_id);
    out.push(',');
    match row.before.as_deref() {
        Some(raw) => out.push_str(&minify_valid_json(raw)?),
        None => out.push_str("null"),
    }
    out.push(',');
    match row.after.as_deref() {
        Some(raw) => out.push_str(&minify_valid_json(raw)?),
        None => out.push_str("null"),
    }
    out.push(',');
    match row.metadata.as_deref() {
        Some(raw) => out.push_str(&minify_valid_json(raw)?),
        None => out.push_str("null"),
    }
    out.push(',');
    push_opt_str(&mut out, row.operation_id.as_deref());
    out.push(',');
    push_str(&mut out, &row.created_at);
    out.push(']');
    Ok(out)
}

fn read_audit_snapshot_inner(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(Option<AuditSnapshotHead>, AuditChainStats), DbError> {
    let head = conn
        .query_row(
            "SELECT head_hash, head_mac, anchor_counter, version, adopted_at
             FROM audit_chain_heads
             WHERE tenant_id = ?1
             LIMIT 1",
            params![tenant_id],
            |r| {
                Ok(AuditSnapshotHead {
                    head_hash: r.get(0)?,
                    head_mac: r.get(1)?,
                    anchor_counter: r.get(2)?,
                    version: r.get(3)?,
                    adopted_at: r.get(4)?,
                })
            },
        )
        .optional()?;
    let adopted_at = head.as_ref().map(|h| h.adopted_at.as_str());
    let stats = conn.query_row(
        "SELECT
           COUNT(*),
           COUNT(chain_hash),
           COALESCE(SUM(CASE WHEN chain_hash IS NULL AND ?2 IS NOT NULL AND created_at >= ?2 THEN 1 ELSE 0 END), 0)
         FROM audit_logs
         WHERE tenant_id = ?1",
        params![tenant_id, adopted_at],
        |r| {
            Ok(AuditChainStats {
                total_count: r.get(0)?,
                chained_count: r.get(1)?,
                unchained_after_adoption: r.get(2)?,
            })
        },
    )?;
    Ok((head, stats))
}

fn read_audit_snapshot(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(Option<AuditSnapshotHead>, AuditChainStats), DbError> {
    // Acquire a single SQLite WAL read snapshot across both queries so concurrent
    // audit writes cannot produce a torn (head, stats) pair.
    conn.execute_batch("SAVEPOINT pv_audit_snapshot;")?;
    let res = read_audit_snapshot_inner(conn, tenant_id);
    let _ = conn.execute_batch("RELEASE SAVEPOINT pv_audit_snapshot;");
    res
}

fn read_bounded_audit_page(
    conn: &Connection,
    tenant_id: &str,
    cursor: &str,
    page_size: i64,
) -> Result<Vec<RawAuditChainRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE chain(
            depth, id, tenant_id, actor_id, action, resource_type, resource_id,
            before_p, after_p, metadata_p, operation_id, created_at,
            content_hash, prev_hash, chain_hash, redacted_at
         ) AS (
            SELECT
                0, id, tenant_id, actor_id, action, resource_type, resource_id,
                before, after, metadata, operation_id, created_at,
                content_hash, prev_hash, chain_hash, redacted_at
            FROM audit_logs INDEXED BY idx_audit_logs_chain_hash
            WHERE chain_hash = ?1 AND tenant_id = ?2
            UNION ALL
            SELECT
                chain.depth + 1, prior.id, prior.tenant_id, prior.actor_id,
                prior.action, prior.resource_type, prior.resource_id,
                prior.before, prior.after, prior.metadata, prior.operation_id,
                prior.created_at, prior.content_hash, prior.prev_hash,
                prior.chain_hash, prior.redacted_at
            FROM audit_logs AS prior INDEXED BY idx_audit_logs_chain_hash
            INNER JOIN chain ON prior.chain_hash = chain.prev_hash
            WHERE prior.tenant_id = ?2
              AND chain.prev_hash <> ?3
              AND chain.depth + 1 < ?4
         )
         SELECT
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before_p, after_p, metadata_p, operation_id, created_at,
            content_hash, prev_hash, chain_hash, redacted_at
         FROM chain
         ORDER BY depth ASC
         LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(
            params![cursor, tenant_id, AUDIT_CHAIN_GENESIS, page_size],
            |r| {
                Ok(RawAuditChainRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    actor_id: r.get(2)?,
                    action: r.get(3)?,
                    resource_type: r.get(4)?,
                    resource_id: r.get(5)?,
                    before: r.get(6)?,
                    after: r.get(7)?,
                    metadata: r.get(8)?,
                    operation_id: r.get(9)?,
                    created_at: r.get(10)?,
                    content_hash: r.get(11)?,
                    prev_hash: r.get(12)?,
                    chain_hash: r.get(13)?,
                    redacted_at: r.get(14)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn verify_audit_chain_attempt(
    conn: &Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
) -> Result<(AuditChainVerification, bool), DbError> {
    let initial = read_audit_snapshot(conn, tenant_id)?;
    let (ref head_opt, ref stats) = initial;
    let unchained_count = stats.total_count - stats.chained_count;

    if stats.chained_count == 0 && head_opt.is_none() {
        let stable = initial == read_audit_snapshot(conn, tenant_id)?;
        return Ok((
            AuditChainVerification {
                valid: true,
                checked_count: 0,
                unchained_count,
                broken_at_id: None,
                anchored: false,
                freshness_anchored: false,
                reason: None,
            },
            stable,
        ));
    }
    let Some(head) = head_opt else {
        let stable = initial == read_audit_snapshot(conn, tenant_id)?;
        return Ok((
            AuditChainVerification {
                valid: false,
                checked_count: 0,
                unchained_count,
                broken_at_id: None,
                anchored: false,
                freshness_anchored: false,
                reason: Some("head-missing"),
            },
            stable,
        ));
    };

    let mut anchored = false;
    if let Some(key) = anchor_key {
        let mac_ok = head.head_mac.as_deref().is_some_and(|mac| {
            key.verify_head_mac(tenant_id, &head.head_hash, head.anchor_counter, mac)
        });
        if !mac_ok {
            let stable = initial == read_audit_snapshot(conn, tenant_id)?;
            return Ok((
                AuditChainVerification {
                    valid: false,
                    checked_count: 0,
                    unchained_count,
                    broken_at_id: None,
                    anchored: false,
                    freshness_anchored: false,
                    reason: Some("anchor-mismatch"),
                },
                stable,
            ));
        }
        anchored = true;
    }
    let store = anchor_key.and_then(|key| key.store.as_deref());
    if let Some(store) = store {
        let point = AnchorPoint {
            counter: head.anchor_counter,
            head_hash: head.head_hash.clone(),
        };
        if !store.knows(tenant_id, &point) {
            let stable = initial == read_audit_snapshot(conn, tenant_id)?;
            return Ok((
                AuditChainVerification {
                    valid: false,
                    checked_count: 0,
                    unchained_count,
                    broken_at_id: None,
                    anchored,
                    freshness_anchored: false,
                    reason: Some("anchor-divergence"),
                },
                stable,
            ));
        }
    }
    let freshness_anchored = store.is_some();

    if stats.unchained_after_adoption > 0 {
        let stable = initial == read_audit_snapshot(conn, tenant_id)?;
        return Ok((
            AuditChainVerification {
                valid: false,
                checked_count: 0,
                unchained_count,
                broken_at_id: None,
                anchored,
                freshness_anchored,
                reason: Some("unchained-after-adoption"),
            },
            stable,
        ));
    }

    let mut cursor = head.head_hash.clone();
    let mut checked_count = 0_i64;
    let mut successor_id: Option<String> = None;

    while cursor != AUDIT_CHAIN_GENESIS && checked_count <= stats.chained_count {
        let rows = read_bounded_audit_page(conn, tenant_id, &cursor, 512)?;
        if rows.is_empty() {
            let stable = initial == read_audit_snapshot(conn, tenant_id)?;
            return Ok((
                AuditChainVerification {
                    valid: false,
                    checked_count,
                    unchained_count,
                    broken_at_id: successor_id,
                    anchored,
                    freshness_anchored,
                    reason: Some("missing-link"),
                },
                stable,
            ));
        }

        for row in rows {
            if row.chain_hash != cursor {
                let stable = initial == read_audit_snapshot(conn, tenant_id)?;
                return Ok((
                    AuditChainVerification {
                        valid: false,
                        checked_count,
                        unchained_count,
                        broken_at_id: successor_id,
                        anchored,
                        freshness_anchored,
                        reason: Some("missing-link"),
                    },
                    stable,
                ));
            }
            let redaction_invalid = row.redacted_at.is_some()
                && (row.before.is_some() || row.after.is_some() || row.metadata.is_some());
            if redaction_invalid {
                let stable = initial == read_audit_snapshot(conn, tenant_id)?;
                return Ok((
                    AuditChainVerification {
                        valid: false,
                        checked_count,
                        unchained_count,
                        broken_at_id: Some(row.id),
                        anchored,
                        freshness_anchored,
                        reason: Some("redaction-invalid"),
                    },
                    stable,
                ));
            }
            let Ok(canonical) = canonical_payload_preserving_order(&row) else {
                let stable = initial == read_audit_snapshot(conn, tenant_id)?;
                return Ok((
                    AuditChainVerification {
                        valid: false,
                        checked_count,
                        unchained_count,
                        broken_at_id: Some(row.id),
                        anchored,
                        freshness_anchored,
                        reason: Some("content-mismatch"),
                    },
                    stable,
                ));
            };
            if sha256_hex(&canonical) != row.content_hash {
                let stable = initial == read_audit_snapshot(conn, tenant_id)?;
                return Ok((
                    AuditChainVerification {
                        valid: false,
                        checked_count,
                        unchained_count,
                        broken_at_id: Some(row.id),
                        anchored,
                        freshness_anchored,
                        reason: Some("content-mismatch"),
                    },
                    stable,
                ));
            }
            if sha256_hex(&format!("{}\n{}", row.prev_hash, row.content_hash)) != row.chain_hash {
                let stable = initial == read_audit_snapshot(conn, tenant_id)?;
                return Ok((
                    AuditChainVerification {
                        valid: false,
                        checked_count,
                        unchained_count,
                        broken_at_id: Some(row.id),
                        anchored,
                        freshness_anchored,
                        reason: Some("link-mismatch"),
                    },
                    stable,
                ));
            }
            checked_count += 1;
            successor_id = Some(row.id);
            cursor = row.prev_hash;
        }
    }

    let stable = initial == read_audit_snapshot(conn, tenant_id)?;
    if cursor != AUDIT_CHAIN_GENESIS {
        return Ok((
            AuditChainVerification {
                valid: false,
                checked_count,
                unchained_count,
                broken_at_id: None,
                anchored,
                freshness_anchored,
                reason: Some("missing-link"),
            },
            stable,
        ));
    }
    if checked_count != stats.chained_count {
        return Ok((
            AuditChainVerification {
                valid: false,
                checked_count,
                unchained_count,
                broken_at_id: None,
                anchored,
                freshness_anchored,
                reason: Some("orphan-rows"),
            },
            stable,
        ));
    }
    Ok((
        AuditChainVerification {
            valid: true,
            checked_count,
            unchained_count,
            broken_at_id: None,
            anchored,
            freshness_anchored,
            reason: None,
        },
        stable,
    ))
}

/// Scrubs selected audit payloads (`before`, `after`, `metadata` -> `NULL`,
/// `redacted_at` stamped) and atomically re-hashes and re-anchors the tenant's
/// chain inside the caller's `BEGIN IMMEDIATE` transaction, matching
/// `redactAuditLogPayloads` in `packages/server/src/services/audit-logs.ts`.
pub fn redact_audit_log_payloads_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    ids: &[String],
    redacted_at: &str,
) -> Result<usize, DbError> {
    let target_ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
    if target_ids.is_empty() {
        return Ok(0);
    }

    let (head_opt, stats) = read_audit_snapshot_inner(tx, tenant_id)?;

    // Verify chain integrity before rewriting so an unauthorized tamper can
    // never be blessed by a legitimate redaction re-anchor.
    let mut walk: Vec<(String, String)> = Vec::new();
    let mut chained_targets_count = 0_usize;

    if stats.chained_count > 0 || head_opt.is_some() {
        let Some(ref head) = head_opt else {
            return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:head-missing"));
        };
        if let Some(key) = anchor_key {
            let mac_ok = head.head_mac.as_deref().is_some_and(|mac| {
                key.verify_head_mac(tenant_id, &head.head_hash, head.anchor_counter, mac)
            });
            if !mac_ok {
                return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:anchor-mismatch"));
            }
            if let Some(store) = key.store.as_deref() {
                let point = AnchorPoint {
                    counter: head.anchor_counter,
                    head_hash: head.head_hash.clone(),
                };
                if !store.knows(tenant_id, &point) {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:anchor-divergence"));
                }
            }
        }
        if stats.unchained_after_adoption > 0 {
            return Err(chain_error(
                "AUDIT_CHAIN_UNTRUSTED:unchained-after-adoption",
            ));
        }

        walk.reserve(stats.chained_count.max(0) as usize);
        let mut cursor = head.head_hash.clone();
        let mut checked_count = 0_i64;
        while cursor != AUDIT_CHAIN_GENESIS && checked_count <= stats.chained_count {
            let rows = read_bounded_audit_page(tx, tenant_id, &cursor, 512)?;
            if rows.is_empty() {
                return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:missing-link"));
            }
            for row in rows {
                if row.chain_hash != cursor {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:missing-link"));
                }
                if row.redacted_at.is_some()
                    && (row.before.is_some() || row.after.is_some() || row.metadata.is_some())
                {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:redaction-invalid"));
                }
                let Ok(canonical) = canonical_payload_preserving_order(&row) else {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:content-mismatch"));
                };
                if sha256_hex(&canonical) != row.content_hash {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:content-mismatch"));
                }
                if sha256_hex(&format!("{}\n{}", row.prev_hash, row.content_hash)) != row.chain_hash
                {
                    return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:link-mismatch"));
                }

                let next_content_hash = if target_ids.contains(row.id.as_str()) {
                    chained_targets_count += 1;
                    sha256_hex(&canonical_redacted_audit_payload(
                        &row.id,
                        &row.tenant_id,
                        &row.actor_id,
                        &row.action,
                        &row.resource_type,
                        &row.resource_id,
                        row.operation_id.as_deref(),
                        &row.created_at,
                        redacted_at,
                    ))
                } else {
                    row.content_hash
                };
                walk.push((row.id, next_content_hash));
                checked_count += 1;
                cursor = row.prev_hash;
            }
        }
        if cursor != AUDIT_CHAIN_GENESIS {
            return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:missing-link"));
        }
        if checked_count != stats.chained_count {
            return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:orphan-rows"));
        }
    }

    let unique_ids: Vec<&str> = target_ids.into_iter().collect();
    let ids_json = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".to_string());
    let target_count = tx.execute(
        "UPDATE audit_logs
         SET before = NULL, after = NULL, metadata = NULL, redacted_at = ?1
         WHERE tenant_id = ?2 AND id IN (SELECT value FROM json_each(?3))",
        params![redacted_at, tenant_id, ids_json],
    )?;
    if target_count == 0 || stats.chained_count == 0 || chained_targets_count == 0 {
        return Ok(target_count);
    }

    let Some(head) = head_opt else {
        return Err(chain_error("AUDIT_CHAIN_UNTRUSTED:head-missing"));
    };

    let mut update_stmt = tx.prepare_cached(
        "UPDATE audit_logs
         SET content_hash = ?1, prev_hash = ?2, chain_hash = ?3
         WHERE tenant_id = ?4 AND id = ?5",
    )?;
    let mut prev_hash = AUDIT_CHAIN_GENESIS.to_string();
    for (row_id, content_hash) in walk.into_iter().rev() {
        let chain_hash = sha256_hex(&format!("{prev_hash}\n{content_hash}"));
        let updated = update_stmt.execute(params![
            content_hash,
            prev_hash,
            chain_hash,
            tenant_id,
            row_id
        ])?;
        if updated != 1 {
            return Err(chain_error("AUDIT_CHAIN_HEAD_CONFLICT_RETRY_REQUIRED"));
        }
        prev_hash = chain_hash;
    }

    let chain = OpenChain(Some(ChainHeadRow {
        head_hash: head.head_hash,
        anchor_counter: head.anchor_counter,
        version: head.version,
    }));
    advance_chain(tx, anchor_key, tenant_id, chain, &prev_hash, redacted_at)?;
    Ok(target_count)
}

pub fn verify_audit_chain(
    conn: &Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
) -> Result<AuditChainVerification, DbError> {
    for _ in 0..=2 {
        let (result, stable) = verify_audit_chain_attempt(conn, anchor_key, tenant_id)?;
        if stable {
            return Ok(result);
        }
    }
    let (_, stats) = read_audit_snapshot(conn, tenant_id)?;
    Ok(AuditChainVerification {
        valid: false,
        checked_count: 0,
        unchained_count: stats.total_count - stats.chained_count,
        broken_at_id: None,
        anchored: false,
        freshness_anchored: false,
        reason: Some("snapshot-changed"),
    })
}

#[derive(Debug, Clone, Default)]
pub struct ListAuditLogsInput {
    pub limit: Option<i64>,
    pub action: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub actor_id: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub sensitive_category: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntryDto {
    pub id: String,
    pub actor_id: String,
    pub actor_name: Option<String>,
    pub actor_email: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub resource_name: Option<String>,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub metadata: Option<Value>,
    pub created_at: String,
}

fn resolve_audit_resource_names(
    conn: &Connection,
    tenant_id: &str,
    entries: &[AuditLogEntryDto],
) -> Result<HashMap<(String, String), String>, DbError> {
    let mut ids_by_type: HashMap<&str, HashSet<&str>> = HashMap::new();
    for entry in entries {
        ids_by_type
            .entry(entry.resource_type.as_str())
            .or_default()
            .insert(entry.resource_id.as_str());
    }

    let mut names = HashMap::new();
    for (resource_type, ids) in ids_by_type {
        let Some((table, label_col)) = (match resource_type {
            "product" => Some(("products", "name")),
            "category" => Some(("categories", "name")),
            "unit" => Some(("units", "name")),
            "vat_rate" => Some(("vat_rates", "name")),
            "user" => Some(("users", "name")),
            "site" => Some(("sites", "name")),
            "customer" => Some(("customers", "name")),
            "sale" => Some(("sales", "sale_number")),
            "purchase" => Some(("purchases", "purchase_number")),
            "order" => Some(("orders", "order_number")),
            "quotation" => Some(("quotations", "quotation_number")),
            _ => None,
        }) else {
            continue;
        };
        let id_vec: Vec<&str> = ids.into_iter().collect();
        let ids_json = serde_json::to_string(&id_vec).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare(&format!(
            "SELECT id, {label_col} FROM {table}
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))"
        ))?;
        let rows = stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (id, label) = row?;
            if let Some(l) = label
                && !l.is_empty()
            {
                names.insert((resource_type.to_string(), id), l);
            }
        }
    }
    Ok(names)
}

pub fn list_audit_logs(
    conn: &Connection,
    tenant_id: &str,
    input: &ListAuditLogsInput,
) -> Result<Vec<AuditLogEntryDto>, DbError> {
    let limit = input.limit.unwrap_or(100).clamp(1, 500);
    let mut conds = vec!["al.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref action) = input.action {
        conds.push("al.action = ?".to_string());
        vals.push(SqlValue::Text(action.clone()));
    }
    if let Some(ref rt) = input.resource_type {
        conds.push("al.resource_type = ?".to_string());
        vals.push(SqlValue::Text(rt.clone()));
    }
    if let Some(ref rid) = input.resource_id {
        conds.push("al.resource_id = ?".to_string());
        vals.push(SqlValue::Text(rid.clone()));
    }
    if let Some(ref actor) = input.actor_id {
        conds.push("al.actor_id = ?".to_string());
        vals.push(SqlValue::Text(actor.clone()));
    }
    if let Some(ref after) = input.created_after {
        conds.push("al.created_at >= ?".to_string());
        vals.push(SqlValue::Text(after.clone()));
    }
    if let Some(ref before) = input.created_before {
        conds.push("al.created_at <= ?".to_string());
        vals.push(SqlValue::Text(before.clone()));
    }
    if let Some(ref cat) = input.sensitive_category
        && let Some(actions) = audit_review_actions(cat)
    {
        let actions_json = serde_json::to_string(actions).unwrap_or_else(|_| "[]".to_string());
        conds.push("al.action IN (SELECT value FROM json_each(?))".to_string());
        vals.push(SqlValue::Text(actions_json));
    }

    let mut query_vals = vec![SqlValue::Text(tenant_id.to_string())];
    query_vals.extend(vals);
    query_vals.push(SqlValue::Integer(limit));

    let sql = format!(
        "SELECT al.id, al.actor_id, u.name, u.email, al.action, al.resource_type,
                al.resource_id, al.before, al.after, al.metadata, al.created_at
         FROM audit_logs al
         LEFT JOIN users u ON al.actor_id = u.id AND u.tenant_id = ?
         WHERE {}
         ORDER BY al.created_at DESC
         LIMIT ?",
        conds.join(" AND ")
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut entries: Vec<AuditLogEntryDto> = stmt
        .query_map(rusqlite::params_from_iter(query_vals), |r| {
            let before_raw: Option<String> = r.get(7)?;
            let after_raw: Option<String> = r.get(8)?;
            let meta_raw: Option<String> = r.get(9)?;
            Ok(AuditLogEntryDto {
                id: r.get(0)?,
                actor_id: r.get(1)?,
                actor_name: r.get(2)?,
                actor_email: r.get(3)?,
                action: r.get(4)?,
                resource_type: r.get(5)?,
                resource_id: r.get(6)?,
                resource_name: None,
                before: before_raw.and_then(|s| parse_js_json(&s).ok()),
                after: after_raw.and_then(|s| parse_js_json(&s).ok()),
                metadata: meta_raw.and_then(|s| parse_js_json(&s).ok()),
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let resource_names = resolve_audit_resource_names(conn, tenant_id, &entries)?;
    for entry in &mut entries {
        entry.resource_name = resource_names
            .get(&(entry.resource_type.clone(), entry.resource_id.clone()))
            .cloned();
    }
    Ok(entries)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SensitiveAuditCategorySummary {
    pub category: &'static str,
    pub count: i64,
    pub latest_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SensitiveAuditSummary {
    pub total: i64,
    pub categories: Vec<SensitiveAuditCategorySummary>,
}

pub fn get_sensitive_audit_summary(
    conn: &Connection,
    tenant_id: &str,
    created_after: Option<&str>,
    created_before: Option<&str>,
) -> Result<SensitiveAuditSummary, DbError> {
    let mut all_actions: Vec<&str> = Vec::new();
    for &cat in AUDIT_REVIEW_CATEGORIES {
        if let Some(actions) = audit_review_actions(cat) {
            all_actions.extend_from_slice(actions);
        }
    }
    let actions_json = serde_json::to_string(&all_actions).unwrap_or_else(|_| "[]".to_string());

    let mut conds = vec![
        "tenant_id = ?".to_string(),
        "action IN (SELECT value FROM json_each(?))".to_string(),
    ];
    let mut vals: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(actions_json),
    ];
    if let Some(after) = created_after {
        conds.push("created_at >= ?".to_string());
        vals.push(SqlValue::Text(after.to_string()));
    }
    if let Some(before) = created_before {
        conds.push("created_at <= ?".to_string());
        vals.push(SqlValue::Text(before.to_string()));
    }

    let sql = format!(
        "SELECT action, COUNT(*), MAX(created_at)
         FROM audit_logs
         WHERE {}
         GROUP BY action",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;

    let mut agg: HashMap<&'static str, (i64, Option<String>)> = HashMap::new();
    for row in rows {
        let (action, cnt, latest) = row?;
        let Some(cat) = sensitive_category_for_action(&action) else {
            continue;
        };
        let entry = agg.entry(cat).or_insert((0, None));
        entry.0 += cnt;
        if let Some(ts) = latest
            && entry.1.as_deref().is_none_or(|cur| ts.as_str() > cur)
        {
            entry.1 = Some(ts);
        }
    }

    let mut total = 0_i64;
    let categories = AUDIT_REVIEW_CATEGORIES
        .iter()
        .map(|&cat| {
            let (cnt, latest) = agg.remove(cat).unwrap_or((0, None));
            total += cnt;
            SensitiveAuditCategorySummary {
                category: cat,
                count: cnt,
                latest_at: latest,
            }
        })
        .collect();

    Ok(SensitiveAuditSummary { total, categories })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DatabaseConfig, DbPool};

    #[test]
    fn writes_chained_rows_and_verifies_v2_mac() {
        let pool = DbPool::open(&DatabaseConfig::new(":memory:")).unwrap();
        let key = AuditAnchorKey::from_source("0123456789abcdef".repeat(4).as_str());

        pool.with_immediate_tx(|tx| -> Result<(), DbError> {
            tx.execute_batch(
                "CREATE TABLE audit_logs (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource_type TEXT NOT NULL,
                    resource_id TEXT NOT NULL,
                    before TEXT,
                    after TEXT,
                    metadata TEXT,
                    operation_id TEXT,
                    content_hash TEXT,
                    prev_hash TEXT,
                    chain_hash TEXT,
                    redacted_at TEXT,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE audit_chain_heads (
                    tenant_id TEXT PRIMARY KEY,
                    head_hash TEXT NOT NULL,
                    head_mac TEXT,
                    anchor_counter INTEGER NOT NULL DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0,
                    adopted_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX idx_audit_logs_chain_hash ON audit_logs (chain_hash);",
            )?;
            let after1 = json!({"status": "open"});
            let id1 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "cash_session.open",
                    resource_type: "cash_session",
                    resource_id: "cs1",
                    before: None,
                    after: Some(&after1),
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-12-28T00:00:00.000Z"),
                },
            )?;
            let id2 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "cash_session.close",
                    resource_type: "cash_session",
                    resource_id: "cs1",
                    before: Some(&after1),
                    after: None,
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-12-28T01:00:00.000Z"),
                },
            )?;
            assert_ne!(id1, id2);
            let (head_hash, head_mac, counter, version): (String, String, i64, i64) = tx.query_row(
                "SELECT head_hash, head_mac, anchor_counter, version FROM audit_chain_heads WHERE tenant_id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(counter, 2);
            assert_eq!(version, 2);
            assert!(key.verify_head_mac("t1", &head_hash, counter, &head_mac));

            let verified = verify_audit_chain(tx, Some(&key), "t1")?;
            assert!(verified.valid);
            assert!(verified.anchored);
            assert_eq!(verified.checked_count, 2);

            let summary = get_sensitive_audit_summary(tx, "t1", None, None)?;
            assert_eq!(summary.total, 2);
            let money = summary
                .categories
                .iter()
                .find(|c| c.category == "money")
                .unwrap();
            assert_eq!(money.count, 2);

            // Tampering with stored content breaks content_hash detection.
            tx.execute(
                "UPDATE audit_logs SET after = '{\"status\":\"tampered\"}' WHERE id = ?1",
                params![id1],
            )?;
            let broken = verify_audit_chain(tx, Some(&key), "t1")?;
            assert!(!broken.valid);
            assert_eq!(broken.reason, Some("content-mismatch"));
            assert_eq!(broken.broken_at_id.as_deref(), Some(id1.as_str()));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn js_canonical_json_matches_js_key_order_and_escapes() {
        let mut out = String::new();
        let val = json!({"b": 1, "10": "ten", "2": 2.0, "a": "A/B"});
        serialize_js_canonical_json(&val, &mut out);
        assert_eq!(out, r#"{"2":2,"10":"ten","b":1,"a":"A/B"}"#);

        let minified = minify_valid_json(r#"{ "10": 1.0, "2": "\u0041\/B" }"#).unwrap();
        assert_eq!(minified, r#"{"2":"A/B","10":1}"#);
    }

    #[test]
    fn row_hash_matches_a_fastify_row_with_unsorted_metadata_keys() {
        let tenant = "Pptp2aQSeB3_cFlwba1M1";
        // Golden vector: hash written by Fastify's `writeAuditLog`.
        let row = RawAuditChainRow {
            id: format!("0125_unique_product_barcodes:finished:{tenant}:tq6_fKsDrxz2lcM52Eean"),
            tenant_id: tenant.to_string(),
            actor_id: "7WoK_uTuXnvducWnP_MlG".to_string(),
            action: "data_migration.finished".to_string(),
            resource_type: "tenant".to_string(),
            resource_id: tenant.to_string(),
            before: None,
            after: None,
            metadata: Some(
                r#"{"source":"migration","migration":"0125_unique_product_barcodes"}"#.to_string(),
            ),
            operation_id: None,
            created_at: "2026-12-28T20:46:54.697Z".to_string(),
            content_hash: String::new(),
            prev_hash: String::new(),
            chain_hash: String::new(),
            redacted_at: None,
        };
        assert_eq!(
            sha256_hex(&canonical_payload_preserving_order(&row).unwrap()),
            "bee281c8076a1ad897cd937faa23e5b69578c3c9a3961ed7c2b2e818814f34c6"
        );
    }

    #[test]
    fn row_hash_matches_a_node_row_with_awkward_numbers_and_a_lone_surrogate() {
        // Golden vector: text and hash written by Node's `JSON.stringify`.
        let metadata = r#"{"notes":"caf\ud83d","delta":0.09090909090909091,"tiny":1e-7,"huge":1e+21,"neg":0,"whole":1,"big":1152921504606847000,"dec":1.5e-10,"long":0.30000000000000004}"#;
        let row = RawAuditChainRow {
            id: "a1".to_string(),
            tenant_id: "t".to_string(),
            actor_id: "m".to_string(),
            action: "inventory.adjust_stock".to_string(),
            resource_type: "product".to_string(),
            resource_id: "p".to_string(),
            before: None,
            after: None,
            metadata: Some(metadata.to_string()),
            operation_id: None,
            created_at: "2026-10-01T00:00:00.000Z".to_string(),
            content_hash: String::new(),
            prev_hash: String::new(),
            chain_hash: String::new(),
            redacted_at: None,
        };
        assert_eq!(
            canonical_payload_preserving_order(&row).map(|json| sha256_hex(&json)),
            Ok("56badfe65b4c8fbc165191e1f45a05b68ed9e4e1eb69a059a927cce93f4c59cc".to_string())
        );

        let readable = metadata.replace(r"\ud83d", "é");
        assert_eq!(minify_valid_json(&readable), Ok(readable.clone()));
        assert_eq!(minify_valid_json(r#"{"notes":"caf\ud83d""#), Err(()));
    }

    #[test]
    fn parse_js_json_replaces_only_lone_surrogates() {
        for (raw, text) in [
            (r#""a\ud83d""#, "a\u{fffd}"),
            (r#""\ude00\uD83D!""#, "\u{fffd}\u{fffd}!"),
            (r#""\ud83d\ud83d\ude00""#, "\u{fffd}😀"),
            (r#""\\ud83d \u00e1 é \ud83d""#, "\\ud83d á é \u{fffd}"),
        ] {
            assert_eq!(parse_js_json(raw).unwrap(), json!(text), "{raw}");
        }
        for broken in [r#""\ud83d"#, r#""\ud8"#, r#""\"#, r#""\uzzzz""#] {
            assert!(parse_js_json(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn canonical_enum_lists_match_the_typescript_schema() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packages/server/src/db/schema/base.ts");
        let source = std::fs::read_to_string(path).unwrap();
        for (name, ours) in [
            ("auditLogActionEnum", AUDIT_LOG_ACTIONS),
            ("auditLogResourceTypeEnum", AUDIT_LOG_RESOURCE_TYPES),
        ] {
            let (_, body) = source
                .split_once(&format!("export const {name} = ["))
                .unwrap();
            let (body, _) = body.split_once("] as const").unwrap();
            let mut theirs: Vec<&str> = body
                .lines()
                .filter_map(|line| line.trim().strip_prefix('\'')?.split('\'').next())
                .collect();
            let mut ours = ours.to_vec();
            theirs.sort_unstable();
            ours.sort_unstable();
            assert_eq!(ours, theirs, "{name}");
        }
    }

    #[test]
    fn redact_audit_log_payloads_rechains_and_reanchors_with_hmac_v2() {
        let pool = DbPool::open(&DatabaseConfig::new(":memory:")).unwrap();
        let key = AuditAnchorKey::from_source("fedcba9876543210".repeat(4).as_str());

        pool.with_immediate_tx(|tx| -> Result<(), DbError> {
            tx.execute_batch(
                "CREATE TABLE audit_logs (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource_type TEXT NOT NULL,
                    resource_id TEXT NOT NULL,
                    before TEXT,
                    after TEXT,
                    metadata TEXT,
                    operation_id TEXT,
                    content_hash TEXT,
                    prev_hash TEXT,
                    chain_hash TEXT,
                    redacted_at TEXT,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE audit_chain_heads (
                    tenant_id TEXT PRIMARY KEY,
                    head_hash TEXT NOT NULL,
                    head_mac TEXT,
                    anchor_counter INTEGER NOT NULL DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0,
                    adopted_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX idx_audit_logs_chain_hash ON audit_logs (chain_hash);",
            )?;
            let meta1 = json!({"customerName": "Ana"});
            let id1 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "customer.credit_limit.update",
                    resource_type: "customer",
                    resource_id: "c1",
                    before: Some(&json!({"creditLimit": 0})),
                    after: Some(&json!({"creditLimit": 500})),
                    metadata: Some(&meta1),
                    operation_id: None,
                    id: None,
                    created_at: Some("2025-01-01T00:00:00.000Z"),
                },
            )?;
            let id2 = write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "sale.void",
                    resource_type: "sale",
                    resource_id: "s1",
                    before: Some(&json!({"status": "completed"})),
                    after: Some(&json!({"status": "voided"})),
                    metadata: None,
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-01-01T00:00:00.000Z"),
                },
            )?;

            let redacted = redact_audit_log_payloads_in_tx(
                tx,
                Some(&key),
                "t1",
                std::slice::from_ref(&id1),
                "2026-06-01T00:00:00.000Z",
            )?;
            assert_eq!(redacted, 1);

            let (before, after, meta, redacted_at): (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = tx.query_row(
                "SELECT before, after, metadata, redacted_at FROM audit_logs WHERE id = ?1",
                params![id1],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert!(before.is_none());
            assert!(after.is_none());
            assert!(meta.is_none());
            assert_eq!(redacted_at.as_deref(), Some("2026-06-01T00:00:00.000Z"));

            // Non-target row keeps its payload while re-chaining cleanly.
            let after2: Option<String> = tx.query_row(
                "SELECT after FROM audit_logs WHERE id = ?1",
                params![id2],
                |r| r.get(0),
            )?;
            assert!(after2.is_some());

            // Subsequent append in the same transaction advances from the re-anchored head.
            write_audit_log_in_tx(
                tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t1",
                    actor_id: "u1",
                    action: "customer.personal_data.anonymize",
                    resource_type: "customer",
                    resource_id: "c1",
                    before: None,
                    after: None,
                    metadata: Some(&json!({"disposition": "anonymized"})),
                    operation_id: None,
                    id: None,
                    created_at: Some("2026-06-01T00:00:01.000Z"),
                },
            )?;

            let verified = verify_audit_chain(tx, Some(&key), "t1")?;
            assert!(verified.valid, "expected valid chain, got {verified:?}");
            assert!(verified.anchored);
            assert_eq!(verified.checked_count, 3);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn redact_audit_log_payloads_fails_closed_on_tampered_chain_and_tracks_anchor_store() {
        let dir = std::env::temp_dir().join(format!("pv-audit-test-{}", nanoid_21()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("audit.db");
        let cfg = DatabaseConfig::new(db_path.to_str().unwrap());
        let pool = DbPool::open(&cfg).unwrap();
        let anchor_hex = "0123456789abcdef".repeat(4);

        pool.with_immediate_tx(|tx| -> Result<(), DbError> {
            tx.execute_batch(
                "CREATE TABLE audit_logs (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    actor_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource_type TEXT NOT NULL,
                    resource_id TEXT NOT NULL,
                    before TEXT,
                    after TEXT,
                    metadata TEXT,
                    operation_id TEXT,
                    content_hash TEXT,
                    prev_hash TEXT,
                    chain_hash TEXT,
                    redacted_at TEXT,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE audit_chain_heads (
                    tenant_id TEXT PRIMARY KEY,
                    head_hash TEXT NOT NULL,
                    head_mac TEXT,
                    anchor_counter INTEGER NOT NULL DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0,
                    adopted_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX idx_audit_logs_chain_hash ON audit_logs (chain_hash);",
            )?;
            Ok(())
        })
        .unwrap();

        let store = AuditAnchorStore::new(&dir, &anchor_hex, &cfg).unwrap();
        let key = AuditAnchorKey::from_source(&anchor_hex).with_store(store);

        let (id1, id2) = pool
            .with_immediate_tx(|tx| -> Result<(String, String), DbError> {
                let id1 = write_audit_log_in_tx(
                    tx,
                    Some(&key),
                    &WriteAuditLogArgs {
                        tenant_id: "t1",
                        actor_id: "u1",
                        action: "customer.credit_limit.update",
                        resource_type: "customer",
                        resource_id: "c1",
                        before: Some(&json!({"creditLimit": 0})),
                        after: Some(&json!({"creditLimit": 100})),
                        metadata: None,
                        operation_id: None,
                        id: None,
                        created_at: Some("2025-01-01T00:00:00.000Z"),
                    },
                )?;
                let id2 = write_audit_log_in_tx(
                    tx,
                    Some(&key),
                    &WriteAuditLogArgs {
                        tenant_id: "t1",
                        actor_id: "u1",
                        action: "sale.void",
                        resource_type: "sale",
                        resource_id: "s1",
                        before: Some(&json!({"status": "completed"})),
                        after: Some(&json!({"status": "voided"})),
                        metadata: None,
                        operation_id: None,
                        id: None,
                        created_at: Some("2025-01-02T00:00:00.000Z"),
                    },
                )?;
                let redacted = redact_audit_log_payloads_in_tx(
                    tx,
                    Some(&key),
                    "t1",
                    std::slice::from_ref(&id1),
                    "2026-06-01T00:00:00.000Z",
                )?;
                assert_eq!(redacted, 1);
                let verified = verify_audit_chain(tx, Some(&key), "t1")?;
                assert!(verified.valid && verified.anchored);
                Ok((id1, id2))
            })
            .unwrap();

        // Tamper with a chained row's payload and confirm redaction fails closed without clearing rows.
        pool.with_conn(|conn| -> Result<(), DbError> {
            conn.execute(
                "UPDATE audit_logs SET after = '{\"status\":\"tampered\"}' WHERE id = ?1",
                params![id2],
            )?;
            Ok(())
        })
        .unwrap();

        let err = pool
            .with_immediate_tx(|tx| {
                redact_audit_log_payloads_in_tx(
                    tx,
                    Some(&key),
                    "t1",
                    std::slice::from_ref(&id2),
                    "2026-06-02T00:00:00.000Z",
                )
            })
            .unwrap_err();
        assert!(
            err.to_string().contains("AUDIT_CHAIN_UNTRUSTED"),
            "expected AUDIT_CHAIN_UNTRUSTED, got {err}"
        );
        let (after_still_present, redacted_at): (Option<String>, Option<String>) = pool
            .with_conn(|conn| -> Result<_, DbError> {
                Ok(conn.query_row(
                    "SELECT after, redacted_at FROM audit_logs WHERE id = ?1",
                    params![id2],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(
            after_still_present.as_deref(),
            Some("{\"status\":\"tampered\"}")
        );
        assert!(redacted_at.is_none());
        let _ = id1;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
