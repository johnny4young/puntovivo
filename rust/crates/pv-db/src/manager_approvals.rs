//! Manager approval workflow repository mirroring
//! `packages/server/src/trpc/routers/managerApprovals.ts`,
//! `packages/server/src/services/manager-approvals.ts`, and
//! `packages/server/src/services/manager-approval-context.ts`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, serialize_js_canonical_json, write_audit_log_in_tx,
};
use crate::companies::get_pricing_settings;
use crate::inventory_write::round_quantity;
use crate::loss_prevention::{
    CheckoutItemInput, checkout_discount_percent, resolve_loss_prevention_settings,
};
use crate::money::round_money;
use crate::sales_create::{resolve_tenant_currency_code, split_line_tax};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_with_priority_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

pub const MANAGER_APPROVAL_REQUEST_TTL_MS: i64 = 10 * 60_000;
pub const MANAGER_APPROVAL_GRANT_TTL_MS: i64 = 2 * 60_000;

const CUSTOMER_HABIT_WINDOW_DAYS: i64 = 90;
const CUSTOMER_HABIT_SALE_LIMIT: i64 = 200;
const DAY_MS: f64 = 86_400_000.0;

pub const MANAGER_APPROVAL_ACTIONS: &[&str] = &[
    "credit_override",
    "sale_void",
    "sale_discount",
    "sale_price_override",
    "cash_drawer_open",
    "sale_refund",
    "credit_sale",
    "sale_after_hours",
    "sale_discard",
];

pub const CHECKOUT_APPROVAL_ACTIONS: &[&str] = &[
    "sale_discount",
    "sale_price_override",
    "credit_sale",
    "credit_override",
    "sale_after_hours",
];

const DUAL_APPROVAL_ACTIONS: &[&str] = &[
    "sale_discount",
    "sale_after_hours",
    "sale_refund",
    "sale_void",
    "sale_discard",
];

pub fn required_approval_role(action: &str) -> &'static str {
    if matches!(action, "credit_override" | "sale_void") {
        "admin"
    } else {
        "manager"
    }
}

pub fn can_role_approve_action(role: &str, action: &str) -> bool {
    if role == "admin" {
        return true;
    }
    role == "manager" && required_approval_role(action) == "manager"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerApprovalSummary {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerApprovalEvidence {
    pub approver_id: String,
    pub approver_role: String,
    pub approved_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutApprovalItem {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutApprovalPayment {
    pub method: String,
    pub amount: f64,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub loyalty_points: Option<i64>,
}

fn deserialize_required_nullable<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckoutApprovalContext {
    pub mode: String,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub sale_id: Option<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub customer_id: Option<String>,
    pub items: Vec<CheckoutApprovalItem>,
    pub payment_method: String,
    pub payments: Vec<CheckoutApprovalPayment>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub amount_received: Option<f64>,
    pub discount_amount: f64,
    pub total: f64,
    pub credit_amount: f64,
    pub tip_amount: f64,
    pub service_charge_amount: f64,
    pub currency_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscountDecisionContext {
    pub percent: f64,
    pub role_limit_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginDecisionContext {
    pub with_discount_percent: Option<f64>,
    pub without_discount_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerDecisionContext {
    pub id: String,
    pub window_days: i64,
    pub purchases: i64,
    pub days_per_visit: Option<f64>,
    pub usual_discount_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TicketDecisionContext {
    pub total_before: Option<f64>,
    pub total: f64,
    pub item_count: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerApprovalDecisionContext {
    pub version: i64,
    pub discount: Option<DiscountDecisionContext>,
    pub margin: Option<MarginDecisionContext>,
    pub customer: Option<CustomerDecisionContext>,
    pub ticket: TicketDecisionContext,
}

#[derive(Debug, Clone)]
pub struct ApprovalRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub requester_id: String,
    pub action: String,
    pub status: String,
    pub reason: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub summary: ManagerApprovalSummary,
    pub decision_context: Option<Value>,
    pub required_approvals: i64,
    pub approval_evidence: Vec<ManagerApprovalEvidence>,
    pub requested_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub decision_reason: Option<String>,
    pub grant_expires_at: Option<String>,
    pub claim_token: Option<String>,
    pub claim_expires_at: Option<String>,
    pub consumed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicApprovalRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub requester_id: String,
    pub action: String,
    pub status: String,
    pub reason: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub summary: ManagerApprovalSummary,
    pub decision_context: Option<Value>,
    pub required_approvals: i64,
    pub approval_evidence: Vec<ManagerApprovalEvidence>,
    pub requested_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub decision_reason: Option<String>,
    pub grant_expires_at: Option<String>,
    pub consumed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentedApprovalRequest {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub requester_id: String,
    pub action: String,
    pub status: String,
    pub reason: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub summary: ManagerApprovalSummary,
    pub required_approvals: i64,
    pub approval_evidence: Vec<ManagerApprovalEvidence>,
    pub requested_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub decision_reason: Option<String>,
    pub grant_expires_at: Option<String>,
    pub consumed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub required_approver_role: &'static str,
    pub approvals_collected: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnApprovalItem {
    #[serde(flatten)]
    pub request: PresentedApprovalRequest,
    pub site_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableApprover {
    pub id: String,
    pub name: String,
    pub role: String,
    pub has_pin: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueApprover {
    pub id: String,
    pub has_pin: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalQueueItem {
    #[serde(flatten)]
    pub request: PresentedApprovalRequest,
    pub decision_context: Option<Value>,
    pub requester_name: String,
    pub site_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalQueueResponse {
    pub approver: QueueApprover,
    pub items: Vec<ApprovalQueueItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecidedApprovalResponse {
    #[serde(flatten)]
    pub request: PresentedApprovalRequest,
    pub approver_name: String,
}

#[derive(Debug)]
pub enum ManagerApprovalError {
    BadRequest {
        error_code: &'static str,
        message: &'static str,
    },
    Forbidden {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: &'static str,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Unauthorized {
        error_code: &'static str,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for ManagerApprovalError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl From<rusqlite::Error> for ManagerApprovalError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(DbError::from(err))
    }
}

fn round_to(value: f64, precision: u32) -> f64 {
    let factor = 10f64.powi(precision as i32);
    let rounded = ((value + f64::EPSILON) * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn round_percent(value: f64) -> f64 {
    round_quantity(value, 1)
}

/// Formats a finite `f64` as JSON the way JavaScript `JSON.stringify` does:
/// integral values serialize without `.0` (`100` instead of `100.0`).
fn js_json_number(value: f64) -> Value {
    let normalized = if value == 0.0 { 0.0 } else { value };
    if normalized.fract() == 0.0 && normalized.abs() <= (i64::MAX as f64) {
        Value::Number(Number::from(normalized as i64))
    } else {
        Number::from_f64(normalized).map_or(Value::Null, Value::Number)
    }
}

/// Primary collation weight matching ICU `en-US` `String.prototype.localeCompare`
/// for printable ASCII characters (punctuation including `'_' < '-'` before digits
/// before case-folded letters).
fn ascii_uca_primary_rank(c: char) -> Option<u8> {
    const ORDER: &str = " _-,;:!?'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";
    let lower = c.to_ascii_lowercase();
    ORDER
        .bytes()
        .position(|b| b as char == lower)
        .map(|i| i as u8)
}

/// Mirrors JS `en-US` `String.prototype.localeCompare` for ASCII identifiers:
/// UCA primary order (case-insensitive), lowercase before uppercase on ties.
fn js_locale_compare(a: &str, b: &str) -> Ordering {
    for (ca, cb) in a.chars().zip(b.chars()) {
        let ord = match (ascii_uca_primary_rank(ca), ascii_uca_primary_rank(cb)) {
            (Some(ra), Some(rb)) => ra.cmp(&rb),
            _ => ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase()),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            // Lowercase sorts before uppercase in ICU default collation.
            return match (ca.is_ascii_lowercase(), cb.is_ascii_lowercase()) {
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => ca.cmp(&cb),
            };
        }
    }
    Ordering::Equal
}

/// Mirrors `serializeCheckoutApprovalContext` in `@puntovivo/shared/checkout-approval`.
pub fn serialize_checkout_approval_context(context: &CheckoutApprovalContext) -> String {
    let mut items: Vec<(&str, &str, f64, f64, f64)> = context
        .items
        .iter()
        .map(|item| {
            (
                item.product_id.as_str(),
                item.unit_id.as_str(),
                round_to(item.quantity, 6),
                round_to(item.unit_price, 2),
                round_to(item.discount, 6),
            )
        })
        .collect();
    items.sort_by(|l, r| {
        js_locale_compare(l.0, r.0)
            .then_with(|| js_locale_compare(l.1, r.1))
            .then_with(|| l.2.total_cmp(&r.2))
            .then_with(|| l.3.total_cmp(&r.3))
            .then_with(|| l.4.total_cmp(&r.4))
    });

    let items_json: Vec<Value> = items
        .into_iter()
        .map(|(product_id, unit_id, quantity, unit_price, discount)| {
            let mut m = Map::new();
            m.insert("productId".into(), Value::String(product_id.to_string()));
            m.insert("unitId".into(), Value::String(unit_id.to_string()));
            m.insert("quantity".into(), js_json_number(quantity));
            m.insert("unitPrice".into(), js_json_number(unit_price));
            m.insert("discount".into(), js_json_number(discount));
            Value::Object(m)
        })
        .collect();

    let payments_json: Vec<Value> = context
        .payments
        .iter()
        .map(|p| {
            let reference = p
                .reference
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::Null);
            let loyalty = p
                .loyalty_points
                .map(|v| Value::Number(Number::from(v)))
                .unwrap_or(Value::Null);
            let mut m = Map::new();
            m.insert("method".into(), Value::String(p.method.clone()));
            m.insert("amount".into(), js_json_number(round_to(p.amount, 2)));
            m.insert("reference".into(), reference);
            m.insert("loyaltyPoints".into(), loyalty);
            Value::Object(m)
        })
        .collect();

    let mut root = Map::new();
    root.insert("version".into(), Value::Number(Number::from(1)));
    root.insert("mode".into(), Value::String(context.mode.clone()));
    root.insert(
        "saleId".into(),
        context
            .sale_id
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    root.insert(
        "customerId".into(),
        context
            .customer_id
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    root.insert("items".into(), Value::Array(items_json));
    root.insert(
        "paymentMethod".into(),
        Value::String(context.payment_method.clone()),
    );
    root.insert("payments".into(), Value::Array(payments_json));
    root.insert(
        "amountReceived".into(),
        context
            .amount_received
            .map_or(Value::Null, |v| js_json_number(round_to(v, 2))),
    );
    root.insert(
        "discountAmount".into(),
        js_json_number(round_to(context.discount_amount, 2)),
    );
    root.insert("total".into(), js_json_number(round_to(context.total, 2)));
    root.insert(
        "creditAmount".into(),
        js_json_number(round_to(context.credit_amount, 2)),
    );
    root.insert(
        "tipAmount".into(),
        js_json_number(round_to(context.tip_amount, 2)),
    );
    root.insert(
        "serviceChargeAmount".into(),
        js_json_number(round_to(context.service_charge_amount, 2)),
    );
    root.insert(
        "currencyCode".into(),
        Value::String(context.currency_code.trim().to_ascii_uppercase()),
    );

    let mut serialized = String::new();
    serialize_js_canonical_json(&Value::Object(root), &mut serialized);
    serialized
}

pub fn checkout_approval_resource_id(context: &CheckoutApprovalContext) -> String {
    let serialized = serialize_checkout_approval_context(context);
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    format!("checkout:sha256:{}", hex::encode(hasher.finalize()))
}

pub fn effective_manager_approval_status(row: &ApprovalRow, now_iso: &str) -> String {
    if row.status == "pending" && row.expires_at.as_str() <= now_iso {
        return "expired".to_string();
    }
    if row.status == "approved" && row.grant_expires_at.as_deref().is_none_or(|g| g <= now_iso) {
        return "expired".to_string();
    }
    if row.status == "executing" && row.grant_expires_at.as_deref().is_none_or(|g| g <= now_iso) {
        return "expired".to_string();
    }
    if row.status == "executing" && row.claim_expires_at.as_deref().is_none_or(|c| c <= now_iso) {
        return "approved".to_string();
    }
    row.status.clone()
}

pub fn manager_approval_count(row: &ApprovalRow) -> usize {
    let distinct: HashSet<&str> = row
        .approval_evidence
        .iter()
        .map(|e| e.approver_id.as_str())
        .filter(|id| !id.is_empty())
        .collect();
    if !distinct.is_empty() {
        return distinct.len();
    }
    let legacy_approved = matches!(
        row.status.as_str(),
        "approved" | "executing" | "consumed" | "expired"
    );
    if row.decided_by.is_some() && legacy_approved {
        1
    } else {
        0
    }
}

pub fn to_public_row(row: &ApprovalRow) -> PublicApprovalRow {
    PublicApprovalRow {
        id: row.id.clone(),
        tenant_id: row.tenant_id.clone(),
        site_id: row.site_id.clone(),
        requester_id: row.requester_id.clone(),
        action: row.action.clone(),
        status: row.status.clone(),
        reason: row.reason.clone(),
        resource_type: row.resource_type.clone(),
        resource_id: row.resource_id.clone(),
        summary: row.summary.clone(),
        decision_context: row.decision_context.clone(),
        required_approvals: row.required_approvals,
        approval_evidence: row.approval_evidence.clone(),
        requested_at: row.requested_at.clone(),
        expires_at: row.expires_at.clone(),
        decided_at: row.decided_at.clone(),
        decided_by: row.decided_by.clone(),
        decision_reason: row.decision_reason.clone(),
        grant_expires_at: row.grant_expires_at.clone(),
        consumed_at: row.consumed_at.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
    }
}

pub fn present_request(row: &ApprovalRow, now_iso: &str) -> PresentedApprovalRequest {
    PresentedApprovalRequest {
        id: row.id.clone(),
        tenant_id: row.tenant_id.clone(),
        site_id: row.site_id.clone(),
        requester_id: row.requester_id.clone(),
        action: row.action.clone(),
        status: effective_manager_approval_status(row, now_iso),
        reason: row.reason.clone(),
        resource_type: row.resource_type.clone(),
        resource_id: row.resource_id.clone(),
        summary: row.summary.clone(),
        required_approvals: row.required_approvals,
        approval_evidence: row.approval_evidence.clone(),
        requested_at: row.requested_at.clone(),
        expires_at: row.expires_at.clone(),
        decided_at: row.decided_at.clone(),
        decided_by: row.decided_by.clone(),
        decision_reason: row.decision_reason.clone(),
        grant_expires_at: row.grant_expires_at.clone(),
        consumed_at: row.consumed_at.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
        required_approver_role: required_approval_role(&row.action),
        approvals_collected: manager_approval_count(row),
    }
}

fn parse_approval_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRow> {
    let summary_raw: String = r.get(9)?;
    let summary: ManagerApprovalSummary =
        serde_json::from_str(&summary_raw).unwrap_or(ManagerApprovalSummary {
            label: String::new(),
            amount: None,
            currency_code: None,
        });
    let dc_raw: Option<String> = r.get(10)?;
    let decision_context = dc_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let ev_raw: String = r.get(12)?;
    let approval_evidence: Vec<ManagerApprovalEvidence> =
        serde_json::from_str(&ev_raw).unwrap_or_default();

    Ok(ApprovalRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        requester_id: r.get(3)?,
        action: r.get(4)?,
        status: r.get(5)?,
        reason: r.get(6)?,
        resource_type: r.get(7)?,
        resource_id: r.get(8)?,
        summary,
        decision_context,
        required_approvals: r.get(11)?,
        approval_evidence,
        requested_at: r.get(13)?,
        expires_at: r.get(14)?,
        decided_at: r.get(15)?,
        decided_by: r.get(16)?,
        decision_reason: r.get(17)?,
        grant_expires_at: r.get(18)?,
        claim_token: r.get(19)?,
        claim_expires_at: r.get(20)?,
        consumed_at: r.get(21)?,
        created_at: r.get(22)?,
        updated_at: r.get(23)?,
    })
}

pub(crate) fn find_approval_by_id(
    conn: &Connection,
    tenant_id: &str,
    request_id: &str,
) -> Result<Option<ApprovalRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, site_id, requester_id, action, status, reason,
                    resource_type, resource_id, summary, decision_context,
                    required_approvals, approval_evidence, requested_at, expires_at,
                    decided_at, decided_by, decision_reason, grant_expires_at,
                    claim_token, claim_expires_at, consumed_at, created_at, updated_at
             FROM manager_approval_requests
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![request_id, tenant_id],
            parse_approval_row,
        )
        .optional()?)
}

/// Mirrors `managerApprovals.availableApprovers`.
pub fn list_available_approvers(
    conn: &Connection,
    tenant_id: &str,
    requester_id: &str,
    action: &str,
    request_id: Option<&str>,
) -> Result<Vec<AvailableApprover>, ManagerApprovalError> {
    let mut previous_approver_ids = HashSet::new();
    if let Some(req_id) = request_id {
        let req_row: Option<(String, String)> = conn
            .query_row(
                "SELECT action, approval_evidence
                 FROM manager_approval_requests
                 WHERE id = ?1 AND tenant_id = ?2 AND requester_id = ?3
                 LIMIT 1",
                params![req_id, tenant_id, requester_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((row_action, ev_raw)) = req_row else {
            return Err(ManagerApprovalError::NotFound {
                error_code: "MANAGER_APPROVAL_NOT_FOUND",
                message: "Manager approval request not found",
            });
        };
        if row_action != action {
            return Err(ManagerApprovalError::NotFound {
                error_code: "MANAGER_APPROVAL_NOT_FOUND",
                message: "Manager approval request not found",
            });
        }
        let evidence: Vec<ManagerApprovalEvidence> =
            serde_json::from_str(&ev_raw).unwrap_or_default();
        for item in evidence {
            previous_approver_ids.insert(item.approver_id);
        }
    }

    let admin_only = required_approval_role(action) == "admin";
    let sql = if admin_only {
        "SELECT id, name, role, (staff_pin_hash IS NOT NULL)
         FROM users
         WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2 AND role = 'admin'
         ORDER BY name ASC"
    } else {
        "SELECT id, name, role, (staff_pin_hash IS NOT NULL)
         FROM users
         WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2 AND role IN ('admin', 'manager')
         ORDER BY name ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(params![tenant_id, requester_id], |r| {
            Ok(AvailableApprover {
                id: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
                has_pin: r.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows
        .into_iter()
        .filter(|a| !previous_approver_ids.contains(&a.id))
        .collect())
}

/// Mirrors `managerApprovals.mine`.
pub fn list_own_manager_approvals(
    conn: &Connection,
    tenant_id: &str,
    requester_id: &str,
    limit: i64,
) -> Result<Vec<OwnApprovalItem>, DbError> {
    let now = now_iso_utc();
    let mut stmt = conn.prepare(
        "SELECT r.id, r.tenant_id, r.site_id, r.requester_id, r.action, r.status, r.reason,
                r.resource_type, r.resource_id, r.summary, r.decision_context,
                r.required_approvals, r.approval_evidence, r.requested_at, r.expires_at,
                r.decided_at, r.decided_by, r.decision_reason, r.grant_expires_at,
                r.claim_token, r.claim_expires_at, r.consumed_at, r.created_at, r.updated_at,
                s.name
         FROM manager_approval_requests r
         INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
         WHERE r.tenant_id = ?1 AND r.requester_id = ?2
         ORDER BY r.requested_at DESC
         LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, requester_id, limit], |r| {
            let row = parse_approval_row(r)?;
            let site_name: String = r.get(24)?;
            Ok((row, site_name))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows
        .into_iter()
        .map(|(row, site_name)| OwnApprovalItem {
            request: present_request(&row, &now),
            site_name,
        })
        .collect())
}

fn hydrate_customer_name(
    decision_context: Option<Value>,
    customer_names: &HashMap<String, String>,
) -> Option<Value> {
    let mut dc = decision_context?;
    let Some(obj) = dc.as_object_mut() else {
        return Some(dc);
    };
    let next_customer = match obj.get("customer") {
        Some(Value::Object(cust)) => {
            if let Some(id) = cust.get("id").and_then(Value::as_str)
                && let Some(name) = customer_names.get(id)
            {
                let mut cloned = cust.clone();
                cloned.insert("name".to_string(), Value::String(name.clone()));
                Value::Object(cloned)
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    };
    obj.insert("customer".to_string(), next_customer);
    Some(dc)
}

/// Mirrors `managerApprovals.queue`.
pub fn list_manager_approval_queue(
    conn: &Connection,
    tenant_id: &str,
    approver_id: &str,
    approver_role: &str,
    site_id: Option<&str>,
    limit: i64,
) -> Result<ApprovalQueueResponse, DbError> {
    let now = now_iso_utc();
    let has_pin: bool = conn
        .query_row(
            "SELECT (staff_pin_hash IS NOT NULL) FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![approver_id, tenant_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .optional()?
        .unwrap_or(false);

    let is_manager = approver_role == "manager";
    let rows: Vec<(ApprovalRow, String, String)> = match (site_id, is_manager) {
        (Some(sid), true) => {
            let mut stmt = conn.prepare(
                "SELECT r.id, r.tenant_id, r.site_id, r.requester_id, r.action, r.status, r.reason,
                        r.resource_type, r.resource_id, r.summary, r.decision_context,
                        r.required_approvals, r.approval_evidence, r.requested_at, r.expires_at,
                        r.decided_at, r.decided_by, r.decision_reason, r.grant_expires_at,
                        r.claim_token, r.claim_expires_at, r.consumed_at, r.created_at, r.updated_at,
                        u.name, s.name
                 FROM manager_approval_requests r
                 INNER JOIN users u ON r.requester_id = u.id AND u.tenant_id = ?1
                 INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
                 WHERE r.tenant_id = ?1
                   AND r.status = 'pending'
                   AND r.expires_at > ?2
                   AND r.requester_id != ?3
                   AND r.site_id = ?4
                   AND r.action NOT IN ('credit_override', 'sale_void')
                   AND NOT EXISTS (
                       SELECT 1 FROM json_each(r.approval_evidence) AS evidence
                       WHERE json_extract(evidence.value, '$.approverId') = ?3
                   )
                 ORDER BY r.requested_at ASC
                 LIMIT ?5",
            )?;
            stmt.query_map(params![tenant_id, now, approver_id, sid, limit], |r| {
                Ok((parse_approval_row(r)?, r.get(24)?, r.get(25)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
        (Some(sid), false) => {
            let mut stmt = conn.prepare(
                "SELECT r.id, r.tenant_id, r.site_id, r.requester_id, r.action, r.status, r.reason,
                        r.resource_type, r.resource_id, r.summary, r.decision_context,
                        r.required_approvals, r.approval_evidence, r.requested_at, r.expires_at,
                        r.decided_at, r.decided_by, r.decision_reason, r.grant_expires_at,
                        r.claim_token, r.claim_expires_at, r.consumed_at, r.created_at, r.updated_at,
                        u.name, s.name
                 FROM manager_approval_requests r
                 INNER JOIN users u ON r.requester_id = u.id AND u.tenant_id = ?1
                 INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
                 WHERE r.tenant_id = ?1
                   AND r.status = 'pending'
                   AND r.expires_at > ?2
                   AND r.requester_id != ?3
                   AND r.site_id = ?4
                   AND NOT EXISTS (
                       SELECT 1 FROM json_each(r.approval_evidence) AS evidence
                       WHERE json_extract(evidence.value, '$.approverId') = ?3
                   )
                 ORDER BY r.requested_at ASC
                 LIMIT ?5",
            )?;
            stmt.query_map(params![tenant_id, now, approver_id, sid, limit], |r| {
                Ok((parse_approval_row(r)?, r.get(24)?, r.get(25)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
        (None, true) => {
            let mut stmt = conn.prepare(
                "SELECT r.id, r.tenant_id, r.site_id, r.requester_id, r.action, r.status, r.reason,
                        r.resource_type, r.resource_id, r.summary, r.decision_context,
                        r.required_approvals, r.approval_evidence, r.requested_at, r.expires_at,
                        r.decided_at, r.decided_by, r.decision_reason, r.grant_expires_at,
                        r.claim_token, r.claim_expires_at, r.consumed_at, r.created_at, r.updated_at,
                        u.name, s.name
                 FROM manager_approval_requests r
                 INNER JOIN users u ON r.requester_id = u.id AND u.tenant_id = ?1
                 INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
                 WHERE r.tenant_id = ?1
                   AND r.status = 'pending'
                   AND r.expires_at > ?2
                   AND r.requester_id != ?3
                   AND r.action NOT IN ('credit_override', 'sale_void')
                   AND NOT EXISTS (
                       SELECT 1 FROM json_each(r.approval_evidence) AS evidence
                       WHERE json_extract(evidence.value, '$.approverId') = ?3
                   )
                 ORDER BY r.requested_at ASC
                 LIMIT ?4",
            )?;
            stmt.query_map(params![tenant_id, now, approver_id, limit], |r| {
                Ok((parse_approval_row(r)?, r.get(24)?, r.get(25)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
        (None, false) => {
            let mut stmt = conn.prepare(
                "SELECT r.id, r.tenant_id, r.site_id, r.requester_id, r.action, r.status, r.reason,
                        r.resource_type, r.resource_id, r.summary, r.decision_context,
                        r.required_approvals, r.approval_evidence, r.requested_at, r.expires_at,
                        r.decided_at, r.decided_by, r.decision_reason, r.grant_expires_at,
                        r.claim_token, r.claim_expires_at, r.consumed_at, r.created_at, r.updated_at,
                        u.name, s.name
                 FROM manager_approval_requests r
                 INNER JOIN users u ON r.requester_id = u.id AND u.tenant_id = ?1
                 INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
                 WHERE r.tenant_id = ?1
                   AND r.status = 'pending'
                   AND r.expires_at > ?2
                   AND r.requester_id != ?3
                   AND NOT EXISTS (
                       SELECT 1 FROM json_each(r.approval_evidence) AS evidence
                       WHERE json_extract(evidence.value, '$.approverId') = ?3
                   )
                 ORDER BY r.requested_at ASC
                 LIMIT ?4",
            )?;
            stmt.query_map(params![tenant_id, now, approver_id, limit], |r| {
                Ok((parse_approval_row(r)?, r.get(24)?, r.get(25)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
    };

    let mut customer_names = HashMap::new();
    let mut seen_customers = HashSet::new();
    for (row, _, _) in &rows {
        if let Some(cid) = row
            .decision_context
            .as_ref()
            .and_then(|dc| dc.get("customer"))
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str)
            && seen_customers.insert(cid.to_string())
            && let Some(name) = conn
                .query_row(
                    "SELECT name FROM customers WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                    params![tenant_id, cid],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
        {
            customer_names.insert(cid.to_string(), name);
        }
    }

    let items = rows
        .into_iter()
        .map(|(row, requester_name, site_name)| {
            let presented = present_request(&row, &now);
            let decision_context = hydrate_customer_name(row.decision_context, &customer_names);
            ApprovalQueueItem {
                request: presented,
                decision_context,
                requester_name,
                site_name,
            }
        })
        .collect();

    Ok(ApprovalQueueResponse {
        approver: QueueApprover {
            id: approver_id.to_string(),
            has_pin,
        },
        items,
    })
}

fn required_loss_prevention_approval_count(
    conn: &Connection,
    tenant_id: &str,
    role: &str,
    action: &str,
    amount: Option<f64>,
) -> Result<i64, DbError> {
    if !matches!(role, "cashier" | "manager") || !DUAL_APPROVAL_ACTIONS.contains(&action) {
        return Ok(1);
    }
    let Some(amount) = amount.filter(|v| v.is_finite()) else {
        return Ok(1);
    };
    let settings = resolve_loss_prevention_settings(conn, tenant_id)?;
    let policy = if role == "cashier" {
        &settings.roles.cashier.dual_approval
    } else {
        &settings.roles.manager.dual_approval
    };
    if policy.enabled && round_money(amount) > policy.threshold_amount {
        Ok(2)
    } else {
        Ok(1)
    }
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some((values[mid - 1] + values[mid]) / 2.0)
    }
}

fn margin_percent(revenue: f64, cost: f64) -> Option<f64> {
    if revenue > 0.0 {
        Some(round_percent(((revenue - cost) / revenue) * 100.0))
    } else {
        None
    }
}

fn build_checkout_decision_context(
    conn: &Connection,
    tenant_id: &str,
    requester_role: &str,
    checkout: &CheckoutApprovalContext,
    now_ms: i64,
) -> Result<ManagerApprovalDecisionContext, DbError> {
    let checkout_items: Vec<CheckoutItemInput> = checkout
        .items
        .iter()
        .map(|i| CheckoutItemInput {
            product_id: i.product_id.clone(),
            unit_id: i.unit_id.clone(),
            quantity: i.quantity,
            unit_price: i.unit_price,
            discount: i.discount,
        })
        .collect();

    // 1. Discount context
    let discount = if checkout.discount_amount <= 0.0 {
        None
    } else {
        let role_limit_percent = if matches!(requester_role, "cashier" | "manager") {
            let lp = resolve_loss_prevention_settings(conn, tenant_id)?;
            Some(if requester_role == "cashier" {
                lp.roles.cashier.max_discount_percent
            } else {
                lp.roles.manager.max_discount_percent
            })
        } else {
            None
        };
        let raw_pct = checkout_discount_percent(&checkout_items, checkout.discount_amount);
        let percent = (round_to(raw_pct, 6) * 10.0).ceil() / 10.0;
        Some(DiscountDecisionContext {
            percent,
            role_limit_percent,
        })
    };

    // 2. Pricing settings + product lookups (for margin + ticket)
    let pricing = get_pricing_settings(conn, tenant_id)?;
    let mut product_info: HashMap<String, (f64, f64, bool)> = HashMap::new();
    let mut component_tax_sum: HashMap<String, f64> = HashMap::new();
    let mut equivalence_map: HashMap<(String, String), f64> = HashMap::new();

    let unique_products: HashSet<&str> = checkout
        .items
        .iter()
        .map(|i| i.product_id.as_str())
        .collect();
    for pid in unique_products {
        if let Some(row) = conn
            .query_row(
                "SELECT cost, tax_rate, COALESCE(sell_by_fraction, 0)
                 FROM products
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![tenant_id, pid],
                |r| {
                    Ok((
                        r.get::<_, f64>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?
        {
            product_info.insert(pid.to_string(), row);
        }

        let mut tc_stmt = conn.prepare(
            "SELECT tax_rate FROM product_tax_components WHERE tenant_id = ?1 AND product_id = ?2",
        )?;
        let rates: Vec<f64> = tc_stmt
            .query_map(params![tenant_id, pid], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if !rates.is_empty() {
            component_tax_sum.insert(pid.to_string(), rates.iter().sum());
        }

        let mut eq_stmt = conn.prepare(
            "SELECT uxp.unit_id, uxp.equivalence
             FROM unit_x_product uxp
             INNER JOIN units u ON u.id = uxp.unit_id
             WHERE u.tenant_id = ?1 AND uxp.product_id = ?2",
        )?;
        let eq_rows = eq_stmt.query_map(params![tenant_id, pid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
        })?;
        for row in eq_rows {
            let (uid, eqv) = row?;
            equivalence_map.insert((pid.to_string(), uid), eqv);
        }
    }

    // Margin context
    let margin = (|| {
        let mut cost = 0.0;
        let mut base_without = 0.0;
        let mut base_with = 0.0;
        let mut total_with = 0.0;
        let mut line_discounts = 0.0;

        for item in &checkout.items {
            let &(prod_cost, prod_tax_rate, _) = product_info.get(&item.product_id)?;
            let &eqv = equivalence_map.get(&(item.product_id.clone(), item.unit_id.clone()))?;
            if prod_cost <= 0.0 {
                return None;
            }
            let tax_rate = component_tax_sum
                .get(&item.product_id)
                .copied()
                .unwrap_or(prod_tax_rate);
            let (undisc_base, _, _, _) = split_line_tax(
                item.unit_price,
                item.quantity,
                0.0,
                tax_rate,
                pricing.price_includes_tax,
            );
            let (disc_base, _, disc_total, disc_amount) = split_line_tax(
                item.unit_price,
                item.quantity,
                item.discount,
                tax_rate,
                pricing.price_includes_tax,
            );
            cost = round_money(cost + round_money(prod_cost * item.quantity * eqv));
            base_without = round_money(base_without + undisc_base);
            base_with = round_money(base_with + disc_base);
            total_with = round_money(total_with + disc_total);
            line_discounts = round_money(line_discounts + disc_amount);
        }

        let header_discount = round_money((checkout.discount_amount - line_discounts).max(0.0));
        let header_base = if header_discount > 0.0 && total_with > 0.0 {
            round_money((header_discount * base_with) / total_with)
        } else {
            0.0
        };
        let without_discount_percent = margin_percent(base_without, cost)?;
        Some(MarginDecisionContext {
            with_discount_percent: margin_percent(round_money(base_with - header_base), cost),
            without_discount_percent,
        })
    })();

    // 3. Customer habit context
    let customer = if let Some(ref cid) = checkout.customer_id {
        let exists = conn
            .query_row(
                "SELECT id FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some();
        if !exists {
            None
        } else {
            let since = epoch_ms_to_iso_utc(now_ms - CUSTOMER_HABIT_WINDOW_DAYS * 86_400_000);
            let mut s_stmt = conn.prepare(
                "SELECT id, COALESCE(checkout_completed_at, created_at) AS completed_at, discount_amount
                 FROM sales
                 WHERE tenant_id = ?1
                   AND customer_id = ?2
                   AND status = 'completed'
                   AND (return_state IS NULL OR return_state != 'refunded')
                   AND COALESCE(checkout_completed_at, created_at) >= ?3
                 ORDER BY completed_at DESC
                 LIMIT ?4",
            )?;
            let sale_rows: Vec<(String, String, f64)> = s_stmt
                .query_map(
                    params![tenant_id, cid, since, CUSTOMER_HABIT_SALE_LIMIT],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut discount_percents = Vec::new();
            let mut visit_days = HashSet::new();
            for (sid, completed_at, header_discount) in &sale_rows {
                if completed_at.len() >= 10 {
                    visit_days.insert(completed_at[..10].to_string());
                }
                let mut si_stmt = conn.prepare(
                    "SELECT quantity, unit_price, discount FROM sale_items WHERE sale_id = ?1",
                )?;
                let lines: Vec<CheckoutItemInput> = si_stmt
                    .query_map(params![sid], |r| {
                        Ok(CheckoutItemInput {
                            product_id: String::new(),
                            unit_id: String::new(),
                            quantity: r.get(0)?,
                            unit_price: r.get(1)?,
                            discount: r.get(2)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                if !lines.is_empty() {
                    let total_disc = lines.iter().fold(round_to(*header_discount, 2), |acc, l| {
                        let gross = round_to(l.unit_price * l.quantity, 2);
                        let line_disc = round_to(gross * (l.discount / 100.0), 2);
                        round_to(acc + line_disc, 2)
                    });
                    discount_percents.push(checkout_discount_percent(&lines, total_disc));
                }
            }
            let usual = median(discount_percents);
            let days_per_visit = if visit_days.len() > 1 {
                sale_rows.last().and_then(|(_, oldest_at, _)| {
                    let oldest_ms = DateTime::parse_from_rfc3339(oldest_at)
                        .ok()?
                        .timestamp_millis();
                    Some(round_percent(
                        ((now_ms - oldest_ms) as f64) / DAY_MS / (visit_days.len() as f64),
                    ))
                })
            } else {
                None
            };
            Some(CustomerDecisionContext {
                id: cid.clone(),
                window_days: CUSTOMER_HABIT_WINDOW_DAYS,
                purchases: sale_rows.len() as i64,
                days_per_visit,
                usual_discount_percent: usual.map(|v| round_percent(v.max(0.0))),
            })
        }
    } else {
        None
    };

    // 4. Ticket context
    let exact = pricing.price_includes_tax && checkout.service_charge_amount == 0.0;
    let item_count = checkout.items.iter().fold(0.0, |acc, item| {
        let is_fractional = product_info
            .get(&item.product_id)
            .is_some_and(|(_, _, frac)| *frac);
        acc + if is_fractional { 1.0 } else { item.quantity }
    });
    let ticket = TicketDecisionContext {
        total_before: exact.then(|| round_money(checkout.total + checkout.discount_amount)),
        total: checkout.total,
        item_count,
    };

    Ok(ManagerApprovalDecisionContext {
        version: 1,
        discount,
        margin,
        customer,
        ticket,
    })
}

fn resolve_draft_site_evidence(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    cash_session_id: Option<&str>,
    table_id: Option<&str>,
) -> Result<Option<String>, ManagerApprovalError> {
    let mut distinct = Vec::<String>::new();

    if let Some(cs_id) = cash_session_id {
        let cs_site: Option<String> = conn
            .query_row(
                "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cs_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(site_id) = cs_site else {
            return Err(ManagerApprovalError::Conflict {
                error_code: "SALE_DRAFT_SITE_UNKNOWN",
                message: "The draft cash-session site can no longer be verified",
                details: Some(json!({ "saleId": sale_id, "cashSessionId": cs_id })),
            });
        };
        if !site_id.is_empty() && !distinct.contains(&site_id) {
            distinct.push(site_id);
        }
    }

    let rest_row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT rc.status, rs.status, rs.site_id, rs.table_id
             FROM restaurant_checks rc
             INNER JOIN restaurant_services rs ON rs.id = rc.service_id AND rs.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.sale_id = ?2
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((check_status, service_status, rs_site_id, rs_table_id)) = rest_row {
        if check_status != "open" || service_status != "open" {
            return Err(ManagerApprovalError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "A draft sale is attached to a closed restaurant check or service",
                details: Some(json!({ "saleId": sale_id })),
            });
        }
        if table_id != Some(rs_table_id.as_str()) {
            return Err(ManagerApprovalError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "The draft table does not match its normalized restaurant service",
                details: Some(json!({
                    "saleId": sale_id,
                    "saleTableId": table_id,
                    "serviceTableId": rs_table_id,
                })),
            });
        }
        if !rs_site_id.is_empty() && !distinct.contains(&rs_site_id) {
            distinct.push(rs_site_id);
        }
    }

    if let Some(tid) = table_id {
        let table_site: Option<String> = conn
            .query_row(
                "SELECT site_id FROM restaurant_tables WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![tid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(site_id) = table_site else {
            return Err(ManagerApprovalError::Conflict {
                error_code: "SALE_DRAFT_SITE_UNKNOWN",
                message: "The draft table site can no longer be verified",
                details: Some(json!({ "saleId": sale_id, "tableId": tid })),
            });
        };
        if !site_id.is_empty() && !distinct.contains(&site_id) {
            distinct.push(site_id);
        }
    }

    if distinct.len() > 1 {
        return Err(ManagerApprovalError::Conflict {
            error_code: "SALE_DRAFT_SITE_MISMATCH",
            message: "Draft site evidence is inconsistent",
            details: Some(json!({ "saleId": sale_id, "siteIds": distinct })),
        });
    }
    Ok(distinct.into_iter().next())
}

pub struct RequestApprovalArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub requester_id: &'a str,
    pub requester_role: &'a str,
    pub device_id: &'a str,
    pub idempotency_key: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub action: &'a str,
    pub reason: &'a str,
    pub resource_type: &'a str,
    pub resource_id: Option<&'a str>,
    pub checkout_context: Option<CheckoutApprovalContext>,
    pub summary: ManagerApprovalSummary,
}

/// Only Fastify can deliver the approval push, so it handles the request when a phone would get one.
pub fn has_approval_push_subscriber(
    conn: &Connection,
    tenant_id: &str,
    requester_id: &str,
) -> Result<bool, DbError> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM push_subscriptions WHERE tenant_id = ?1 AND user_id <> ?2)",
        params![tenant_id, requester_id],
        |r| r.get(0),
    )?)
}

/// Mirrors `managerApprovals.request`.
/// Returns `(presented, created_new)` so the caller knows whether to emit SSE invalidation.
pub fn request_manager_approval_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    args: RequestApprovalArgs<'_>,
) -> Result<(PresentedApprovalRequest, bool), ManagerApprovalError> {
    let site_row: Option<(String, String, bool)> = conn
        .query_row(
            "SELECT id, name, COALESCE(is_active, 1) FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.site_id, args.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?;
    let Some((site_id, site_name, site_active)) = site_row else {
        return Err(ManagerApprovalError::NotFound {
            error_code: "NOT_FOUND",
            message: "Site not found",
        });
    };
    if !site_active {
        return Err(ManagerApprovalError::BadRequest {
            error_code: "MANAGER_APPROVAL_SITE_REQUIRED",
            message: "Manager approval requires an active site",
        });
    }

    let now_ms = now_epoch_ms();
    let now = epoch_ms_to_iso_utc(now_ms);
    let expires_at = epoch_ms_to_iso_utc(now_ms + MANAGER_APPROVAL_REQUEST_TTL_MS);

    let checkout_context = match args.checkout_context {
        Some(mut ctx) => {
            if !CHECKOUT_APPROVAL_ACTIONS.contains(&args.action) {
                return Err(ManagerApprovalError::BadRequest {
                    error_code: "MANAGER_APPROVAL_MISMATCH",
                    message: "This action is not valid for checkout approval",
                });
            }
            let auth_currency = if ctx.mode == "fresh" {
                resolve_tenant_currency_code(conn, args.tenant_id)?
            } else {
                let Some(ref sale_id) = ctx.sale_id else {
                    return Err(ManagerApprovalError::BadRequest {
                        error_code: "MANAGER_APPROVAL_MISMATCH",
                        message: "A resumed checkout approval requires a draft sale ID",
                    });
                };
                let draft_currency: Option<String> = conn
                    .query_row(
                        "SELECT currency_code FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                        params![sale_id, args.tenant_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(currency) = draft_currency else {
                    return Err(ManagerApprovalError::BadRequest {
                        error_code: "MANAGER_APPROVAL_MISMATCH",
                        message: "The checkout draft does not exist for this tenant",
                    });
                };
                currency
            };
            ctx.currency_code = auth_currency;
            Some(ctx)
        }
        None => None,
    };

    let mut resource_type = args.resource_type.to_string();
    let mut resource_id = match checkout_context {
        Some(ref ctx) => Some(checkout_approval_resource_id(ctx)),
        None => args.resource_id.map(ToString::to_string),
    };
    let mut summary = match checkout_context {
        Some(ref ctx) => {
            let amount = if args.action == "sale_discount" {
                ctx.discount_amount
            } else if matches!(args.action, "sale_after_hours" | "sale_price_override") {
                ctx.total
            } else {
                ctx.credit_amount
            };
            ManagerApprovalSummary {
                label: "checkout".to_string(),
                amount: Some(amount),
                currency_code: Some(ctx.currency_code.clone()),
            }
        }
        None => args.summary,
    };

    if matches!(args.action, "sale_void" | "sale_refund") {
        let target: Option<(String, String, f64, String, String, Option<String>)> =
            match resource_id.as_deref() {
                Some(rid) => conn
                    .query_row(
                        "SELECT id, sale_number, total, currency_code, status, return_state
                         FROM sales
                         WHERE id = ?1 AND tenant_id = ?2
                         LIMIT 1",
                        params![rid, args.tenant_id],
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
                    .optional()?,
                None => None,
            };
        let Some((sid, sale_number, total, currency_code, status, return_state)) = target else {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The target sale is not eligible for this approval",
            });
        };
        if status != "completed"
            || return_state.as_deref() == Some("refunded")
            || (args.action == "sale_void" && return_state.as_deref() == Some("partially_refunded"))
        {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The target sale is not eligible for this approval",
            });
        }
        resource_type = "sale".to_string();
        resource_id = Some(sid);
        summary = ManagerApprovalSummary {
            label: sale_number,
            amount: Some(total),
            currency_code: Some(currency_code),
        };
    } else if args.action == "sale_discard" {
        struct DraftRow {
            id: String,
            sale_number: String,
            total: f64,
            currency_code: String,
            status: String,
            suspended_at: Option<String>,
            suspended_by: Option<String>,
            resumed_by: Option<String>,
            resumed_device_id: Option<String>,
            created_by: String,
            cash_session_id: Option<String>,
            table_id: Option<String>,
        }
        let draft = match resource_id.as_deref() {
            Some(rid) => conn
                .query_row(
                    "SELECT id, sale_number, total, currency_code, status,
                            suspended_at, suspended_by, resumed_by, resumed_device_id,
                            created_by, cash_session_id, table_id
                     FROM sales
                     WHERE id = ?1 AND tenant_id = ?2
                     LIMIT 1",
                    params![rid, args.tenant_id],
                    |r| {
                        Ok(DraftRow {
                            id: r.get(0)?,
                            sale_number: r.get(1)?,
                            total: r.get(2)?,
                            currency_code: r.get(3)?,
                            status: r.get(4)?,
                            suspended_at: r.get(5)?,
                            suspended_by: r.get(6)?,
                            resumed_by: r.get(7)?,
                            resumed_device_id: r.get(8)?,
                            created_by: r.get(9)?,
                            cash_session_id: r.get(10)?,
                            table_id: r.get(11)?,
                        })
                    },
                )
                .optional()?,
            None => None,
        };
        let Some(draft) = draft else {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The target draft is not eligible for this approval",
            });
        };
        if draft.status != "draft" {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The target draft is not eligible for this approval",
            });
        }
        // assertCanDiscardDraft
        let can_discard = matches!(args.requester_role, "manager" | "admin")
            || (draft.suspended_at.is_none()
                && draft.resumed_by.as_deref() == Some(args.requester_id)
                && !args.device_id.is_empty()
                && draft.resumed_device_id.as_deref() == Some(args.device_id))
            || (draft.suspended_at.is_some()
                && (draft.suspended_by.as_deref() == Some(args.requester_id)
                    || (draft.suspended_by.is_none() && draft.created_by == args.requester_id)));
        if !can_discard {
            return Err(ManagerApprovalError::Forbidden {
                error_code: "SALE_SUSPEND_OWNERSHIP_REQUIRED",
                message: "Only the cashier who owns this draft can discard it",
                details: Some(json!({ "operation": "discard" })),
            });
        }
        let draft_site_id = resolve_draft_site_evidence(
            conn,
            args.tenant_id,
            &draft.id,
            draft.cash_session_id.as_deref(),
            draft.table_id.as_deref(),
        )?;
        if draft_site_id.as_deref().is_some_and(|ds| ds != site_id) {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The target draft is not eligible for this approval",
            });
        }
        resource_type = "sale".to_string();
        resource_id = Some(draft.id);
        summary = ManagerApprovalSummary {
            label: draft.sale_number,
            amount: Some(draft.total),
            currency_code: Some(draft.currency_code),
        };
    } else if args.action == "cash_drawer_open" {
        if resource_id.as_deref() != Some(site_id.as_str()) {
            return Err(ManagerApprovalError::BadRequest {
                error_code: "MANAGER_APPROVAL_MISMATCH",
                message: "The drawer approval must target the active site",
            });
        }
        resource_type = "site".to_string();
        resource_id = Some(site_id.clone());
        summary = ManagerApprovalSummary {
            label: site_name,
            amount: None,
            currency_code: None,
        };
    }

    // Check existing live pending request.
    let existing = match resource_id.as_deref() {
        Some(rid) => conn
            .query_row(
                "SELECT id, tenant_id, site_id, requester_id, action, status, reason,
                        resource_type, resource_id, summary, decision_context,
                        required_approvals, approval_evidence, requested_at, expires_at,
                        decided_at, decided_by, decision_reason, grant_expires_at,
                        claim_token, claim_expires_at, consumed_at, created_at, updated_at
                 FROM manager_approval_requests
                 WHERE tenant_id = ?1 AND site_id = ?2 AND requester_id = ?3
                   AND action = ?4 AND resource_type = ?5 AND resource_id = ?6
                   AND status = 'pending' AND expires_at > ?7
                 ORDER BY requested_at DESC
                 LIMIT 1",
                params![
                    args.tenant_id,
                    site_id,
                    args.requester_id,
                    args.action,
                    resource_type,
                    rid,
                    now
                ],
                parse_approval_row,
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT id, tenant_id, site_id, requester_id, action, status, reason,
                        resource_type, resource_id, summary, decision_context,
                        required_approvals, approval_evidence, requested_at, expires_at,
                        decided_at, decided_by, decision_reason, grant_expires_at,
                        claim_token, claim_expires_at, consumed_at, created_at, updated_at
                 FROM manager_approval_requests
                 WHERE tenant_id = ?1 AND site_id = ?2 AND requester_id = ?3
                   AND action = ?4 AND resource_type = ?5 AND resource_id IS NULL
                   AND status = 'pending' AND expires_at > ?6
                 ORDER BY requested_at DESC
                 LIMIT 1",
                params![
                    args.tenant_id,
                    site_id,
                    args.requester_id,
                    args.action,
                    resource_type,
                    now
                ],
                parse_approval_row,
            )
            .optional()?,
    };

    let is_outdated = args.action == "sale_discard"
        && existing.as_ref().is_some_and(|ex| {
            round_money(ex.summary.amount.unwrap_or(0.0))
                != round_money(summary.amount.unwrap_or(0.0))
        });
    if let Some(ref ex) = existing
        && !is_outdated
    {
        return Ok((present_request(ex, &now), false));
    }

    let id = nanoid_21();
    let decision_context_val = match checkout_context {
        Some(ref ctx) => {
            let dc = build_checkout_decision_context(
                conn,
                args.tenant_id,
                args.requester_role,
                ctx,
                now_ms,
            )?;
            Some(serde_json::to_value(dc).expect("decision context serializes"))
        }
        None => None,
    };
    let required_approvals = required_loss_prevention_approval_count(
        conn,
        args.tenant_id,
        args.requester_role,
        args.action,
        summary.amount,
    )?;

    let summary_json = serde_json::to_string(&summary).expect("summary serializes");
    let dc_json = decision_context_val
        .as_ref()
        .map(|v| serde_json::to_string(v).expect("decision context json"));
    let summary_val = serde_json::to_value(&summary).expect("summary value");

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut superseded_rows = Vec::new();
    if is_outdated {
        let rows: Vec<ApprovalRow> = match resource_id.as_deref() {
            Some(rid) => {
                let mut stmt = tx.prepare(
                    "UPDATE manager_approval_requests
                     SET status = 'cancelled', updated_at = ?8
                     WHERE tenant_id = ?1 AND site_id = ?2 AND requester_id = ?3
                       AND action = ?4 AND resource_type = ?5 AND resource_id = ?6
                       AND status = 'pending' AND expires_at > ?7
                     RETURNING id, tenant_id, site_id, requester_id, action, status, reason,
                               resource_type, resource_id, summary, decision_context,
                               required_approvals, approval_evidence, requested_at, expires_at,
                               decided_at, decided_by, decision_reason, grant_expires_at,
                               claim_token, claim_expires_at, consumed_at, created_at, updated_at",
                )?;
                stmt.query_map(
                    params![
                        args.tenant_id,
                        site_id,
                        args.requester_id,
                        args.action,
                        resource_type,
                        rid,
                        now,
                        now
                    ],
                    parse_approval_row,
                )?
                .collect::<Result<Vec<_>, _>>()?
            }
            None => Vec::new(),
        };
        for old in &rows {
            write_audit_log_in_tx(
                &tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id: args.tenant_id,
                    actor_id: args.requester_id,
                    action: "manager_approval.cancel",
                    resource_type: "manager_approval",
                    resource_id: &old.id,
                    before: Some(&json!({ "status": "pending", "action": old.action })),
                    after: Some(&json!({ "status": "cancelled" })),
                    metadata: Some(&json!({ "supersededBy": id })),
                    operation_id: None,
                    id: None,
                    created_at: None,
                },
            )?;
        }
        superseded_rows = rows;
    }

    tx.execute(
        "INSERT INTO manager_approval_requests (
            id, tenant_id, site_id, requester_id, action, status, reason,
            resource_type, resource_id, summary, decision_context,
            required_approvals, approval_evidence, requested_at, expires_at,
            created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, 'pending', ?6,
            ?7, ?8, ?9, ?10,
            ?11, '[]', ?12, ?13,
            ?12, ?12
         )",
        params![
            id,
            args.tenant_id,
            site_id,
            args.requester_id,
            args.action,
            args.reason,
            resource_type,
            resource_id,
            summary_json,
            dc_json,
            required_approvals,
            now,
            expires_at,
        ],
    )?;

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.requester_id,
            action: "manager_approval.request",
            resource_type: "manager_approval",
            resource_id: &id,
            before: None,
            after: Some(&json!({
                "action": args.action,
                "status": "pending",
                "requesterId": args.requester_id,
                "siteId": site_id,
                "expiresAt": expires_at,
                "requiredApprovals": required_approvals,
            })),
            metadata: Some(&json!({
                "reason": args.reason,
                "resourceType": resource_type,
                "resourceId": resource_id,
                "summary": summary_val,
                "requiredApproverRole": required_approval_role(args.action),
                "requiredApprovals": required_approvals,
            })),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    for old in &superseded_rows {
        let data = serde_json::to_value(to_public_row(old)).expect("public row serializes");
        enqueue_sync_with_priority_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "manager_approval_requests",
                entity_id: &old.id,
                operation: "update",
                data: &data,
                device_id: Some(args.device_id),
                idempotency_key: args.idempotency_key,
                operation_id: args.operation_id,
            },
            Some(10.0),
        )?;
    }

    let inserted =
        find_approval_by_id(&tx, args.tenant_id, &id)?.ok_or(ManagerApprovalError::NotFound {
            error_code: "MANAGER_APPROVAL_NOT_FOUND",
            message: "Manager approval request not found",
        })?;
    let inserted_sync_data =
        serde_json::to_value(to_public_row(&inserted)).expect("public row serializes");
    enqueue_sync_with_priority_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "manager_approval_requests",
            entity_id: &id,
            operation: "create",
            data: &inserted_sync_data,
            device_id: Some(args.device_id),
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
        Some(10.0),
    )?;

    tx.commit()?;
    Ok((present_request(&inserted, &now), true))
}

pub struct ApprovalApproverRecord {
    pub id: String,
    pub name: String,
    pub role: String,
    pub staff_pin_hash: Option<String>,
}

/// Phase 1 of `decideWithPin`: inspect request, expire if stale, and load candidate approver
/// before suspending for Argon2id PIN verification.
pub fn prepare_decide_with_pin(
    conn: &Connection,
    tenant_id: &str,
    request_id: &str,
    approver_id: &str,
) -> Result<(ApprovalRow, Option<ApprovalApproverRecord>), ManagerApprovalError> {
    let Some(request) = find_approval_by_id(conn, tenant_id, request_id)? else {
        return Err(ManagerApprovalError::NotFound {
            error_code: "MANAGER_APPROVAL_NOT_FOUND",
            message: "Manager approval request not found",
        });
    };
    let checked_at = now_iso_utc();
    if request.status != "pending" {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    }
    if request.expires_at <= checked_at {
        conn.execute(
            "UPDATE manager_approval_requests
             SET status = 'expired', updated_at = ?3
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'pending' AND expires_at <= ?3",
            params![request.id, tenant_id, checked_at],
        )?;
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_EXPIRED",
            message: "Manager approval request has expired",
            details: None,
        });
    }

    let approver = conn
        .query_row(
            "SELECT id, name, role, staff_pin_hash
             FROM users
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
            params![approver_id, tenant_id],
            |r| {
                Ok(ApprovalApproverRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    role: r.get(2)?,
                    staff_pin_hash: r.get(3)?,
                })
            },
        )
        .optional()?;

    Ok((request, approver))
}

pub struct CommitDecideArgs<'a> {
    pub tenant_id: &'a str,
    pub request_id: &'a str,
    pub session_actor_id: &'a str,
    pub approver_id: &'a str,
    pub approver_name: &'a str,
    pub approver_role: &'a str,
    pub decision: &'a str,
    pub reason: Option<&'a str>,
    pub device_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub operation_id: Option<&'a str>,
}

/// Phase 2 of `decideWithPin`: re-read inside `BEGIN IMMEDIATE`, update status/evidence,
/// write audit log and enqueue sync.
pub fn commit_decide_with_pin_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    args: CommitDecideArgs<'_>,
) -> Result<DecidedApprovalResponse, ManagerApprovalError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let decided_now_ms = now_epoch_ms();
    let decided_at = epoch_ms_to_iso_utc(decided_now_ms);

    let Some(current) = find_approval_by_id(&tx, args.tenant_id, args.request_id)? else {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    };
    if current.status != "pending" {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    }
    if current.expires_at <= decided_at {
        tx.execute(
            "UPDATE manager_approval_requests
             SET status = 'expired', updated_at = ?3
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'pending'",
            params![current.id, args.tenant_id, decided_at],
        )?;
        tx.commit()?;
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_EXPIRED",
            message: "Manager approval request has expired",
            details: None,
        });
    }
    if current
        .approval_evidence
        .iter()
        .any(|e| e.approver_id == args.approver_id)
    {
        return Err(ManagerApprovalError::Unauthorized {
            error_code: "MANAGER_APPROVAL_PIN_INVALID",
            message: "Approver or PIN is invalid",
        });
    }

    let mut approval_evidence = current.approval_evidence.clone();
    if args.decision == "approved" {
        approval_evidence.push(ManagerApprovalEvidence {
            approver_id: args.approver_id.to_string(),
            approver_role: args.approver_role.to_string(),
            approved_at: decided_at.clone(),
        });
    }
    let approvals_collected = approval_evidence.len() as i64;
    let approval_complete =
        args.decision == "approved" && approvals_collected >= current.required_approvals;
    let next_status = if args.decision == "rejected" {
        "rejected"
    } else if approval_complete {
        "approved"
    } else {
        "pending"
    };
    let grant_expires_at = if approval_complete {
        Some(epoch_ms_to_iso_utc(
            decided_now_ms + MANAGER_APPROVAL_GRANT_TTL_MS,
        ))
    } else {
        None
    };
    let decided_at_col = if next_status == "pending" {
        None
    } else {
        Some(decided_at.as_str())
    };
    let decided_by_col = if next_status == "pending" {
        None
    } else {
        Some(args.approver_id)
    };
    let decision_reason_col = if args.decision == "rejected" {
        args.reason
    } else {
        None
    };
    let evidence_json = serde_json::to_string(&approval_evidence).expect("evidence serializes");

    let changed = tx.execute(
        "UPDATE manager_approval_requests
         SET status = ?1,
             approval_evidence = ?2,
             decided_at = ?3,
             decided_by = ?4,
             decision_reason = ?5,
             grant_expires_at = ?6,
             updated_at = ?7
         WHERE id = ?8 AND tenant_id = ?9 AND status = 'pending' AND expires_at > ?7",
        params![
            next_status,
            evidence_json,
            decided_at_col,
            decided_by_col,
            decision_reason_col,
            grant_expires_at,
            decided_at,
            args.request_id,
            args.tenant_id,
        ],
    )?;
    if changed != 1 {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    }

    let approval_sequence = if args.decision == "approved" {
        approvals_collected
    } else {
        current.approval_evidence.len() as i64
    };
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.approver_id,
            action: if args.decision == "approved" {
                "manager_approval.approve"
            } else {
                "manager_approval.reject"
            },
            resource_type: "manager_approval",
            resource_id: args.request_id,
            before: Some(&json!({
                "status": "pending",
                "requesterId": current.requester_id,
                "action": current.action,
                "approvalsCollected": current.approval_evidence.len(),
            })),
            after: Some(&json!({
                "status": next_status,
                "decidedBy": args.approver_id,
                "decidedAt": decided_at,
                "grantExpiresAt": grant_expires_at,
                "approvalsCollected": approvals_collected,
                "requiredApprovals": current.required_approvals,
            })),
            metadata: Some(&json!({
                "decisionReason": args.reason,
                "sessionActorId": args.session_actor_id,
                "authMethod": "staff_pin",
                "pinFreshnessPolicy": "per_decision",
                "approvalSequence": approval_sequence,
                "requiredApprovals": current.required_approvals,
            })),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let updated = find_approval_by_id(&tx, args.tenant_id, args.request_id)?.ok_or(
        ManagerApprovalError::NotFound {
            error_code: "MANAGER_APPROVAL_NOT_FOUND",
            message: "Manager approval request not found",
        },
    )?;
    let sync_data = serde_json::to_value(to_public_row(&updated)).expect("public row serializes");
    enqueue_sync_with_priority_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "manager_approval_requests",
            entity_id: &updated.id,
            operation: "update",
            data: &sync_data,
            device_id: args.device_id,
            idempotency_key: args.idempotency_key,
            operation_id: args.operation_id,
        },
        Some(10.0),
    )?;

    tx.commit()?;

    let presented = present_request(&updated, &now_iso_utc());
    Ok(DecidedApprovalResponse {
        request: presented,
        approver_name: args.approver_name.to_string(),
    })
}

/// Mirrors `managerApprovals.cancel`.
#[allow(clippy::too_many_arguments)]
pub fn cancel_manager_approval_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    requester_id: &str,
    request_id: &str,
    device_id: Option<&str>,
    idempotency_key: Option<&str>,
    operation_id: Option<&str>,
) -> Result<PresentedApprovalRequest, ManagerApprovalError> {
    let existing = conn
        .query_row(
            "SELECT id, tenant_id, site_id, requester_id, action, status, reason,
                    resource_type, resource_id, summary, decision_context,
                    required_approvals, approval_evidence, requested_at, expires_at,
                    decided_at, decided_by, decision_reason, grant_expires_at,
                    claim_token, claim_expires_at, consumed_at, created_at, updated_at
             FROM manager_approval_requests
             WHERE id = ?1 AND tenant_id = ?2 AND requester_id = ?3
             LIMIT 1",
            params![request_id, tenant_id, requester_id],
            parse_approval_row,
        )
        .optional()?;
    let Some(request) = existing else {
        return Err(ManagerApprovalError::NotFound {
            error_code: "MANAGER_APPROVAL_NOT_FOUND",
            message: "Manager approval request not found",
        });
    };

    let now = now_iso_utc();
    if request.status == "pending" && request.expires_at <= now {
        conn.execute(
            "UPDATE manager_approval_requests
             SET status = 'expired', updated_at = ?3
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'pending'",
            params![request.id, tenant_id, now],
        )?;
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_EXPIRED",
            message: "Manager approval request has expired",
            details: None,
        });
    }
    if request.status != "pending" {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE manager_approval_requests
         SET status = 'cancelled', updated_at = ?4
         WHERE id = ?1 AND tenant_id = ?2 AND requester_id = ?3 AND status = 'pending'",
        params![request.id, tenant_id, requester_id, now],
    )?;
    if changed != 1 {
        return Err(ManagerApprovalError::Conflict {
            error_code: "MANAGER_APPROVAL_NOT_PENDING",
            message: "Manager approval request is no longer pending",
            details: None,
        });
    }

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: requester_id,
            action: "manager_approval.cancel",
            resource_type: "manager_approval",
            resource_id: &request.id,
            before: Some(&json!({ "status": "pending", "action": request.action })),
            after: Some(&json!({ "status": "cancelled" })),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let updated = find_approval_by_id(&tx, tenant_id, &request.id)?.ok_or(
        ManagerApprovalError::NotFound {
            error_code: "MANAGER_APPROVAL_NOT_FOUND",
            message: "Manager approval request not found",
        },
    )?;
    let sync_data = serde_json::to_value(to_public_row(&updated)).expect("public row serializes");
    enqueue_sync_with_priority_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "manager_approval_requests",
            entity_id: &updated.id,
            operation: "update",
            data: &sync_data,
            device_id,
            idempotency_key,
            operation_id,
        },
        Some(10.0),
    )?;

    tx.commit()?;
    Ok(present_request(&updated, &now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_context_serialization_formats_integers_like_js() {
        let ctx = CheckoutApprovalContext {
            mode: "fresh".into(),
            sale_id: None,
            customer_id: None,
            items: vec![CheckoutApprovalItem {
                product_id: "p1".into(),
                unit_id: "u1".into(),
                quantity: 2.0,
                unit_price: 5000.0,
                discount: 15.5,
            }],
            payment_method: "cash".into(),
            payments: vec![CheckoutApprovalPayment {
                method: "cash".into(),
                amount: 8450.0,
                reference: Some("  ".into()),
                loyalty_points: None,
            }],
            amount_received: Some(10000.0),
            discount_amount: 1550.0,
            total: 8450.0,
            credit_amount: 0.0,
            tip_amount: 0.0,
            service_charge_amount: 0.0,
            currency_code: "cop".into(),
        };
        let s = serialize_checkout_approval_context(&ctx);
        assert_eq!(
            s,
            r#"{"version":1,"mode":"fresh","saleId":null,"customerId":null,"items":[{"productId":"p1","unitId":"u1","quantity":2,"unitPrice":5000,"discount":15.5}],"paymentMethod":"cash","payments":[{"method":"cash","amount":8450,"reference":null,"loyaltyPoints":null}],"amountReceived":10000,"discountAmount":1550,"total":8450,"creditAmount":0,"tipAmount":0,"serviceChargeAmount":0,"currencyCode":"COP"}"#
        );
    }

    #[test]
    fn checkout_context_matches_js_collation_and_small_decimals() {
        let ctx = CheckoutApprovalContext {
            mode: "fresh".into(),
            sale_id: None,
            customer_id: None,
            items: vec![
                CheckoutApprovalItem {
                    product_id: "prod1".into(),
                    unit_id: "u1".into(),
                    quantity: 0.000005,
                    unit_price: 100.0,
                    discount: 0.000001,
                },
                CheckoutApprovalItem {
                    product_id: "prod-1".into(),
                    unit_id: "u1".into(),
                    quantity: 1.0,
                    unit_price: 100.0,
                    discount: 0.0,
                },
                CheckoutApprovalItem {
                    product_id: "prod_1".into(),
                    unit_id: "u1".into(),
                    quantity: 1.0,
                    unit_price: 100.0,
                    discount: 0.0,
                },
            ],
            payment_method: "cash".into(),
            payments: vec![],
            amount_received: None,
            discount_amount: 0.0,
            total: 200.0,
            credit_amount: 0.0,
            tip_amount: 0.0,
            service_charge_amount: 0.0,
            currency_code: "COP".into(),
        };
        let s = serialize_checkout_approval_context(&ctx);
        // ICU en-US orders '_' before '-' before digits, and JS JSON.stringify
        // keeps 1e-6..1e-5 in fixed-point notation instead of scientific notation.
        let pos_under = s.find("prod_1").expect("prod_1");
        let pos_dash = s.find("prod-1").expect("prod-1");
        let pos_digit = s.find("prod1").expect("prod1");
        assert!(pos_under < pos_dash && pos_dash < pos_digit, "{s}");
        assert!(s.contains(r#""quantity":0.000005"#), "{s}");
        assert!(s.contains(r#""discount":0.000001"#), "{s}");
    }

    #[test]
    fn checkout_context_requires_explicit_nullable_fields() {
        let missing_sale_id = json!({
            "mode": "fresh",
            "customerId": null,
            "items": [],
            "paymentMethod": "cash",
            "payments": [],
            "amountReceived": null,
            "discountAmount": 0,
            "total": 0,
            "creditAmount": 0,
            "tipAmount": 0,
            "serviceChargeAmount": 0,
            "currencyCode": "COP"
        });
        assert!(serde_json::from_value::<CheckoutApprovalContext>(missing_sale_id).is_err());
    }

    #[test]
    fn negative_margin_rounds_half_toward_positive_infinity_like_js() {
        // -12.35% rounds to -12.3 under JS Math.round(x * 10) / 10.
        assert_eq!(margin_percent(1000.0, 1123.5), Some(-12.3));
    }
}
