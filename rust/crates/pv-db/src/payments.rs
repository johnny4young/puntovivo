//! Payment rails contract, outbox operations, static QR presentations,
//! and register wallet charges mirroring
//! `packages/server/src/trpc/routers/payments.ts` and
//! `packages/server/src/services/payments/{manifest,mock-adapter,presentation,wallet-confirmation}.ts`.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::money::round_money;
use crate::sales_create::resolve_tenant_currency_code;
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

pub const PAYMENT_RAILS_VERSION: i64 = 1;
pub const PROVIDER_RAIL_IDS: &[&str] = &[
    "wompi",
    "bold",
    "epayco",
    "mercado_pago",
    "nequi",
    "daviplata",
];
const POLL_REFRESH_MS: i64 = 60_000;

#[derive(Debug)]
pub enum PaymentError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for PaymentError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl From<rusqlite::Error> for PaymentError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(err))
    }
}

pub(crate) fn same_cents(left: f64, right: f64) -> bool {
    if !left.is_finite() || !right.is_finite() {
        return false;
    }
    (round_money(left) * 100.0).round() as i64 == (round_money(right) * 100.0).round() as i64
}

/// Mirrors `buildPaymentRailsContract()` in `services/payments/manifest.ts`.
pub fn build_payment_rails_contract() -> Value {
    json!({
        "version": PAYMENT_RAILS_VERSION,
        "railIds": ["wompi", "bold", "epayco", "mercado_pago", "nequi", "daviplata"],
        "rails": {
            "wompi": {
                "railId": "wompi",
                "label": "Wompi",
                "countryFocus": ["CO"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["card", "bank_transfer", "wallet", "cash_reference", "qr"],
                    "currencies": ["COP"],
                    "supportsRefund": true,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            },
            "mercado_pago": {
                "railId": "mercado_pago",
                "label": "Mercado Pago",
                "countryFocus": ["AR", "BR", "CL", "CO", "MX", "PE", "UY"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["card", "wallet", "terminal_card", "qr"],
                    "currencies": ["ARS", "BRL", "CLP", "COP", "MXN", "PEN", "UYU"],
                    "supportsRefund": true,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            },
            "epayco": {
                "railId": "epayco",
                "label": "ePayco",
                "countryFocus": ["CO"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["card", "bank_transfer", "wallet", "cash_reference"],
                    "currencies": ["COP", "USD"],
                    "supportsRefund": true,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            },
            "bold": {
                "railId": "bold",
                "label": "Bold",
                "countryFocus": ["CO"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["terminal_card"],
                    "currencies": ["COP"],
                    "supportsRefund": true,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            },
            "nequi": {
                "railId": "nequi",
                "label": "Nequi",
                "countryFocus": ["CO"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["wallet", "qr"],
                    "currencies": ["COP"],
                    "supportsRefund": false,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            },
            "daviplata": {
                "railId": "daviplata",
                "label": "Daviplata",
                "countryFocus": ["CO"],
                "liveIntegration": false,
                "capabilities": {
                    "methods": ["wallet"],
                    "currencies": ["COP"],
                    "supportsRefund": false,
                    "supportsStatusPolling": true,
                    "requiresExternalCredentials": true
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Outbox peek, method breakdown, retry, markSettled
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentOutboxPeekRow {
    pub id: String,
    pub rail_id: String,
    pub kind: String,
    pub status: String,
    pub sale_payment_id: Option<String>,
    pub amount: f64,
    pub currency_code: String,
    pub reference: String,
    pub provider_transaction_id: Option<String>,
    pub payload_version: i64,
    pub attempts: i64,
    pub next_retry_at: Option<String>,
    pub last_error: Option<Value>,
    pub priority: f64,
    pub idempotency_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub fn peek_payment_outbox(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<PaymentOutboxPeekRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, rail_id, kind, status, sale_payment_id, amount, currency_code,
                reference, provider_transaction_id, payload_version, attempts,
                next_retry_at, last_error, priority, idempotency_key, created_at, updated_at
         FROM payment_outbox
         WHERE tenant_id = ?1
         ORDER BY priority DESC, created_at ASC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            let raw_err: Option<String> = r.get(12)?;
            let last_error = raw_err
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            Ok(PaymentOutboxPeekRow {
                id: r.get(0)?,
                rail_id: r.get(1)?,
                kind: r.get(2)?,
                status: r.get(3)?,
                sale_payment_id: r.get(4)?,
                amount: r.get(5)?,
                currency_code: r.get(6)?,
                reference: r.get(7)?,
                provider_transaction_id: r.get(8)?,
                payload_version: r.get(9)?,
                attempts: r.get(10)?,
                next_retry_at: r.get(11)?,
                last_error,
                priority: r.get(13)?,
                idempotency_key: r.get(14)?,
                created_at: r.get(15)?,
                updated_at: r.get(16)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodBreakdownEntry {
    pub rail_id: String,
    pub status: String,
    pub count: i64,
    pub total_amount: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodBreakdownDto {
    pub window_days: i64,
    pub entries: Vec<MethodBreakdownEntry>,
}

pub fn get_payment_method_breakdown(
    conn: &Connection,
    tenant_id: &str,
    window_days: i64,
) -> Result<MethodBreakdownDto, DbError> {
    let since = epoch_ms_to_iso_utc(now_epoch_ms() - window_days * 24 * 60 * 60 * 1_000);
    let mut stmt = conn.prepare(
        "SELECT rail_id, status, COUNT(*), ROUND(COALESCE(SUM(amount), 0), 2)
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind != 'presentation' AND created_at >= ?2
         GROUP BY rail_id, status
         ORDER BY rail_id ASC, status ASC",
    )?;
    let entries = stmt
        .query_map(params![tenant_id, since], |r| {
            Ok(MethodBreakdownEntry {
                rail_id: r.get(0)?,
                status: r.get(1)?,
                count: r.get(2)?,
                total_amount: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(MethodBreakdownDto {
        window_days,
        entries,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryOutboxResult {
    pub outbox_id: String,
    pub status: &'static str,
    pub attempts: i64,
}

pub fn retry_payment_outbox_tx(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    outbox_id: &str,
    anchor: Option<&AuditAnchorKey>,
) -> Result<RetryOutboxResult, PaymentError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    type ExistingRow = (String, String, String, i64, String, String);
    let existing: Option<ExistingRow> = tx
        .query_row(
            "SELECT id, kind, status, attempts, rail_id, payload
             FROM payment_outbox
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![outbox_id, tenant_id],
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
    let Some((_, kind, status, attempts, rail_id, payload_raw)) = existing else {
        return Err(PaymentError::NotFound {
            error_code: Some("PAYMENT_OUTBOX_NOT_FOUND"),
            message: format!("Payment outbox row {outbox_id} not found for this tenant"),
            details: Some(json!({ "tenantId": tenant_id, "outboxId": outbox_id })),
        });
    };
    let payload: Value = serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({}));
    let is_register = payload.get("source").and_then(Value::as_str) == Some("register");
    let retriable = matches!(
        status.as_str(),
        "declined" | "timeout" | "retrying" | "dead_letter"
    );
    if kind == "presentation" || !retriable || is_register {
        return Err(PaymentError::BadRequest {
            error_code: Some("PAYMENT_OUTBOX_NOT_RETRIABLE"),
            message: format!(
                "Payment outbox row {outbox_id} is in status '{status}' — only declined/timeout/retrying/dead_letter rows that are not register charges can be retried from the operator panel"
            ),
            details: Some(json!({ "outboxId": outbox_id, "currentStatus": status })),
        });
    }

    let before = json!({ "status": status, "attempts": attempts });
    let after = json!({ "status": "queued", "attempts": 0 });
    let meta = json!({ "railId": rail_id });
    let now_iso = now_iso_utc();

    let changed = tx.execute(
        "UPDATE payment_outbox
         SET status = 'queued', attempts = 0, next_retry_at = NULL,
             claim_token = NULL, locked_at = NULL, last_error = NULL, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3
           AND status IN ('declined', 'timeout', 'retrying', 'dead_letter')",
        params![now_iso, outbox_id, tenant_id],
    )?;
    if changed != 1 {
        return Err(PaymentError::BadRequest {
            error_code: Some("PAYMENT_OUTBOX_NOT_RETRIABLE"),
            message: format!("Payment outbox row {outbox_id} changed status concurrently"),
            details: Some(json!({ "outboxId": outbox_id, "currentStatus": status })),
        });
    }
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.retry",
            resource_type: "payment_outbox",
            resource_id: outbox_id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;
    Ok(RetryOutboxResult {
        outbox_id: outbox_id.to_string(),
        status: "queued",
        attempts: 0,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkSettledResult {
    pub outbox_id: String,
    pub status: &'static str,
    pub provider_transaction_id: Option<String>,
}

pub fn mark_payment_outbox_settled_tx(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    outbox_id: &str,
    provider_transaction_id: Option<&str>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<MarkSettledResult, PaymentError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    type ExistingRow = (String, String, i64, String, Option<String>);
    let existing: Option<ExistingRow> = tx
        .query_row(
            "SELECT id, status, attempts, rail_id, provider_transaction_id
             FROM payment_outbox
             WHERE id = ?1 AND tenant_id = ?2 AND kind != 'presentation'
             LIMIT 1",
            params![outbox_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((_, status, _, rail_id, current_txn)) = existing else {
        return Err(PaymentError::NotFound {
            error_code: Some("PAYMENT_OUTBOX_NOT_FOUND"),
            message: format!("Payment outbox row {outbox_id} not found for this tenant"),
            details: Some(json!({ "tenantId": tenant_id, "outboxId": outbox_id })),
        });
    };

    if status == "settled" {
        if let Some(new_txn) = provider_transaction_id
            && current_txn.as_deref() != Some(new_txn)
        {
            let before = json!({ "status": status, "providerTransactionId": current_txn });
            let after = json!({ "status": "settled", "providerTransactionId": new_txn });
            let meta = json!({ "railId": rail_id, "alreadySettled": true });
            let now_iso = now_iso_utc();
            tx.execute(
                "UPDATE payment_outbox
                 SET provider_transaction_id = ?1, claim_token = NULL, locked_at = NULL, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![new_txn, now_iso, outbox_id, tenant_id],
            )?;
            write_audit_log_in_tx(
                &tx,
                anchor,
                &WriteAuditLogArgs {
                    tenant_id,
                    actor_id,
                    action: "payment.mark_settled",
                    resource_type: "payment_outbox",
                    resource_id: outbox_id,
                    before: Some(&before),
                    after: Some(&after),
                    metadata: Some(&meta),
                    operation_id: None,
                    id: None,
                    created_at: None,
                },
            )?;
            tx.commit()?;
            return Ok(MarkSettledResult {
                outbox_id: outbox_id.to_string(),
                status: "settled",
                provider_transaction_id: Some(new_txn.to_string()),
            });
        }
        return Ok(MarkSettledResult {
            outbox_id: outbox_id.to_string(),
            status: "settled",
            provider_transaction_id: current_txn,
        });
    }

    let next_txn = provider_transaction_id
        .map(ToString::to_string)
        .or_else(|| current_txn.clone());
    let before = json!({ "status": status, "providerTransactionId": current_txn });
    let after = json!({ "status": "settled", "providerTransactionId": next_txn });
    let meta = json!({ "railId": rail_id });
    let now_iso = now_iso_utc();

    tx.execute(
        "UPDATE payment_outbox
         SET status = 'settled', provider_transaction_id = ?1,
             claim_token = NULL, locked_at = NULL, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![next_txn, now_iso, outbox_id, tenant_id],
    )?;
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.mark_settled",
            resource_type: "payment_outbox",
            resource_id: outbox_id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;
    Ok(MarkSettledResult {
        outbox_id: outbox_id.to_string(),
        status: "settled",
        provider_transaction_id: next_txn,
    })
}

// ---------------------------------------------------------------------------
// Static QR presentations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentationDestination {
    pub id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentationDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub amount: f64,
    pub currency_code: String,
    pub destination: PresentationDestination,
    pub status: String,
    pub started_by: Option<String>,
    pub created_at: String,
}

fn read_destination(value: Option<&Value>) -> PresentationDestination {
    if let Some(obj) = value.and_then(Value::as_object)
        && let (Some(id), Some(label), Some(kind)) = (
            obj.get("id").and_then(Value::as_str),
            obj.get("label").and_then(Value::as_str),
            obj.get("kind").and_then(Value::as_str),
        )
    {
        return PresentationDestination {
            id: id.to_string(),
            label: label.to_string(),
            kind: kind.to_string(),
        };
    }
    PresentationDestination {
        id: String::new(),
        label: String::new(),
        kind: String::new(),
    }
}

fn row_to_presentation(
    id: String,
    tenant_id: String,
    amount: f64,
    currency_code: String,
    status: String,
    payload: &Value,
    created_at: String,
) -> PresentationDto {
    PresentationDto {
        id,
        tenant_id,
        site_id: payload
            .get("siteId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        amount,
        currency_code,
        destination: read_destination(payload.get("destination")),
        status,
        started_by: payload
            .get("startedBy")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        created_at,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn start_presentation_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    destination_id: &str,
    raw_amount: f64,
    raw_idempotency_key: &str,
    anchor: Option<&AuditAnchorKey>,
) -> Result<PresentationDto, PaymentError> {
    let idempotency_key = raw_idempotency_key.trim();
    if idempotency_key.is_empty() {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "A presentation needs an idempotency key".to_string(),
            details: None,
        });
    }
    let site_id = site_id.trim();
    if site_id.is_empty() {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "A presentation needs a site".to_string(),
            details: None,
        });
    }
    let amount = round_money(raw_amount);
    if !amount.is_finite() || amount <= 0.0 {
        return Err(PaymentError::BadRequest {
            error_code: None,
            message: "A presentation needs an amount".to_string(),
            details: None,
        });
    }

    // Resolve destination from site_transfer_destinations (matches requireDestination).
    let dest_row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, label, kind
             FROM site_transfer_destinations
             WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
             LIMIT 1",
            params![tenant_id, site_id, destination_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((d_id, d_label, d_kind)) = dest_row else {
        return Err(PaymentError::NotFound {
            error_code: Some("TRANSFER_DESTINATION_NOT_FOUND"),
            message: "Transfer destination not found".to_string(),
            details: None,
        });
    };
    let destination = PresentationDestination {
        id: d_id,
        label: d_label,
        kind: d_kind,
    };
    let scope = format!("presentation:{tenant_id}:{idempotency_key}");

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let site_exists: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if site_exists.is_none() {
        return Err(PaymentError::NotFound {
            error_code: None,
            message: "Site not found for this tenant".to_string(),
            details: None,
        });
    }

    type ExistingRow = (String, String, f64, String, String, String, String);
    let existing: Option<ExistingRow> = tx
        .query_row(
            "SELECT id, tenant_id, amount, currency_code, status, payload, created_at
             FROM payment_outbox
             WHERE tenant_id = ?1 AND kind = 'presentation' AND idempotency_key = ?2
             LIMIT 1",
            params![tenant_id, scope],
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
        )
        .optional()?;
    if let Some((e_id, e_tid, e_amt, e_cur, e_st, e_payload_raw, e_created)) = existing {
        let payload: Value = serde_json::from_str(&e_payload_raw).unwrap_or_else(|_| json!({}));
        let stored = row_to_presentation(e_id, e_tid, e_amt, e_cur, e_st, &payload, e_created);
        if stored.site_id != site_id
            || !same_cents(stored.amount, amount)
            || stored.destination.id != destination.id
        {
            return Err(PaymentError::Conflict {
                error_code: None,
                message: "This idempotency key already belongs to a different QR presentation"
                    .to_string(),
                details: None,
            });
        }
        return Ok(stored);
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    let currency_code = resolve_tenant_currency_code(&tx, tenant_id)?;
    let payload = json!({
        "source": "register",
        "siteId": site_id,
        "startedBy": user_id,
        "destination": destination,
    });
    let payload_str = serde_json::to_string(&payload).expect("payload json");

    tx.execute(
        "INSERT INTO payment_outbox (
            id, tenant_id, rail_id, kind, status, amount, currency_code,
            reference, payload, payload_version, attempts, priority,
            idempotency_key, created_at, updated_at
         ) VALUES (?1, ?2, 'static_qr', 'presentation', 'presented', ?3, ?4, ?5, ?6, 1, 0, 0, ?7, ?8, ?8)",
        params![
            id,
            tenant_id,
            amount,
            currency_code,
            idempotency_key,
            payload_str,
            scope,
            now
        ],
    )?;

    let after = json!({
        "amount": amount,
        "currencyCode": currency_code,
        "siteId": site_id,
        "destination": destination,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: user_id,
            action: "payment.presentation_started",
            resource_type: "payment_outbox",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(PresentationDto {
        id,
        tenant_id: tenant_id.to_string(),
        site_id: site_id.to_string(),
        amount,
        currency_code,
        destination,
        status: "presented".to_string(),
        started_by: Some(user_id.to_string()),
        created_at: now,
    })
}

pub fn get_presentation(
    conn: &Connection,
    tenant_id: &str,
    presentation_id: &str,
) -> Result<PresentationDto, PaymentError> {
    type Row = (String, String, f64, String, String, String, String);
    let found: Option<Row> = conn
        .query_row(
            "SELECT id, tenant_id, amount, currency_code, status, payload, created_at
             FROM payment_outbox
             WHERE id = ?1 AND tenant_id = ?2 AND kind = 'presentation'
             LIMIT 1",
            params![presentation_id, tenant_id],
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
        )
        .optional()?;
    let Some((id, tid, amt, cur, st, payload_raw, created_at)) = found else {
        return Err(PaymentError::NotFound {
            error_code: Some("PAYMENT_PRESENTATION_NOT_FOUND"),
            message: "Presentation not found".to_string(),
            details: None,
        });
    };
    let payload: Value = serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({}));
    Ok(row_to_presentation(
        id, tid, amt, cur, st, &payload, created_at,
    ))
}

pub fn list_open_presentations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<PresentationDto>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, amount, currency_code, status, payload, created_at
         FROM payment_outbox
         WHERE tenant_id = ?1 AND kind = 'presentation' AND status = 'presented'
           AND json_extract(payload, '$.siteId') = ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let payload_raw: String = r.get(5)?;
            let payload: Value = serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({}));
            Ok(row_to_presentation(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                &payload,
                r.get(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows.into_iter().filter(|p| p.site_id == site_id).collect())
}

pub fn close_presentation_admin_tx(
    conn: &mut Connection,
    tenant_id: &str,
    presentation_id: &str,
    actor_id: &str,
    note: &str,
    anchor: Option<&AuditAnchorKey>,
) -> Result<PresentationDto, PaymentError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let presentation = get_presentation(&tx, tenant_id, presentation_id)?;
    if presentation.status == "linked" {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_LINKED"),
            message: "A linked presentation cannot be closed administratively".to_string(),
            details: None,
        });
    }
    if presentation.status == "closed_admin" {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_UNAVAILABLE"),
            message: "This presentation was already closed administratively".to_string(),
            details: None,
        });
    }

    let changes = tx.execute(
        "UPDATE payment_outbox
         SET status = 'closed_admin', updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3 AND kind = 'presentation'
           AND status IN ('presented', 'timeout')",
        params![now, presentation_id, tenant_id],
    )?;
    if changes != 1 {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_UNAVAILABLE"),
            message: "This presentation was already linked or closed".to_string(),
            details: None,
        });
    }

    let before = json!({ "status": presentation.status });
    let after = json!({ "status": "closed_admin", "note": note });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.presentation_closed_admin",
            resource_type: "payment_outbox",
            resource_id: presentation_id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(PresentationDto {
        status: "closed_admin".to_string(),
        ..presentation
    })
}

#[allow(clippy::too_many_arguments)]
pub fn link_presentation_to_sale_tx(
    conn: &mut Connection,
    tenant_id: &str,
    presentation_id: &str,
    site_id: &str,
    amount: f64,
    sale_id: &str,
    sale_payment_id: Option<&str>,
    actor_id: &str,
    anchor: Option<&AuditAnchorKey>,
) -> Result<PresentationDto, PaymentError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type PresRow = (String, String, f64, String, String, String, String);
    let found: Option<PresRow> = tx
        .query_row(
            "SELECT id, tenant_id, amount, currency_code, status, payload, created_at
             FROM payment_outbox
             WHERE id = ?1 AND tenant_id = ?2 AND kind = 'presentation'
             LIMIT 1",
            params![presentation_id, tenant_id],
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
        )
        .optional()?;
    let Some((p_id, p_tid, p_amt, p_cur, p_st, p_payload_raw, p_created)) = found else {
        return Err(PaymentError::NotFound {
            error_code: Some("PAYMENT_PRESENTATION_NOT_FOUND"),
            message: "Presentation not found".to_string(),
            details: None,
        });
    };
    let payload: Value = serde_json::from_str(&p_payload_raw).unwrap_or_else(|_| json!({}));
    let presentation = row_to_presentation(p_id, p_tid, p_amt, p_cur, p_st, &payload, p_created);

    if presentation.status == "linked" {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_UNAVAILABLE"),
            message: "This presentation is already linked to a sale".to_string(),
            details: None,
        });
    }
    if presentation.status == "closed_admin" {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_UNAVAILABLE"),
            message: "This presentation was closed administratively".to_string(),
            details: None,
        });
    }
    if presentation.site_id != site_id {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_OTHER_SITE"),
            message: "The presentation belongs to another site".to_string(),
            details: None,
        });
    }
    if !same_cents(presentation.amount, amount) {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_AMOUNT_MISMATCH"),
            message: "The sale amount does not match the amount the customer was shown".to_string(),
            details: None,
        });
    }

    let sale: Option<(Option<String>, String)> = tx
        .query_row(
            "SELECT cash_session_id, status FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cash_session_id, sale_status)) = sale else {
        return Err(PaymentError::NotFound {
            error_code: Some("SALE_NOT_FOUND"),
            message: "Sale not found for this tenant".to_string(),
            details: None,
        });
    };
    if sale_status == "voided" || sale_status == "cancelled" {
        return Err(PaymentError::Conflict {
            error_code: Some("SALE_UPDATE_VOIDED_FORBIDDEN"),
            message: "Cannot link a presentation to a voided or cancelled sale".to_string(),
            details: None,
        });
    }
    if let Some(cs_id) = cash_session_id {
        let sale_site: Option<String> = tx
            .query_row(
                "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cs_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ss) = sale_site
            && ss != site_id
        {
            return Err(PaymentError::Conflict {
                error_code: Some("PAYMENT_PRESENTATION_OTHER_SITE"),
                message: "The sale belongs to another site".to_string(),
                details: None,
            });
        }
    }

    if let Some(sp_id) = sale_payment_id {
        let tender: Option<(String, f64)> = tx
            .query_row(
                "SELECT method, amount FROM sale_payments
                 WHERE id = ?1 AND tenant_id = ?2 AND sale_id = ?3
                 LIMIT 1",
                params![sp_id, tenant_id, sale_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((method, tender_amt)) = tender else {
            return Err(PaymentError::BadRequest {
                error_code: Some("PAYMENT_PRESENTATION_TENDER_INVALID"),
                message: "The tender is not a transfer of this sale".to_string(),
                details: None,
            });
        };
        if method != "transfer" {
            return Err(PaymentError::BadRequest {
                error_code: Some("PAYMENT_PRESENTATION_TENDER_INVALID"),
                message: "The tender is not a transfer of this sale".to_string(),
                details: None,
            });
        }
        if !same_cents(presentation.amount, tender_amt) {
            return Err(PaymentError::Conflict {
                error_code: Some("PAYMENT_PRESENTATION_AMOUNT_MISMATCH"),
                message: "The tender amount does not match the amount the customer was shown"
                    .to_string(),
                details: None,
            });
        }
        let already_linked: Option<String> = tx
            .query_row(
                "SELECT id FROM payment_outbox
                 WHERE tenant_id = ?1 AND kind = 'presentation'
                   AND sale_payment_id = ?2 AND id != ?3
                 LIMIT 1",
                params![tenant_id, sp_id, presentation_id],
                |r| r.get(0),
            )
            .optional()?;
        if already_linked.is_some() {
            return Err(PaymentError::Conflict {
                error_code: None,
                message: "This tender already has a linked QR presentation".to_string(),
                details: None,
            });
        }
    }

    let mut next_payload = match payload {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    next_payload.insert("saleId".to_string(), Value::String(sale_id.to_string()));
    let next_payload_str =
        serde_json::to_string(&Value::Object(next_payload)).expect("payload json");

    let changes = tx.execute(
        "UPDATE payment_outbox
         SET status = 'linked', sale_payment_id = ?1, payload = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND kind = 'presentation'
           AND status IN ('presented', 'timeout')",
        params![
            sale_payment_id,
            next_payload_str,
            now,
            presentation_id,
            tenant_id
        ],
    )?;
    if changes != 1 {
        return Err(PaymentError::Conflict {
            error_code: Some("PAYMENT_PRESENTATION_UNAVAILABLE"),
            message: "This presentation was already linked or closed".to_string(),
            details: None,
        });
    }

    if let Some(sp_id) = sale_payment_id {
        let dest = &presentation.destination;
        let (snap_json, dest_id_opt) = if !dest.id.is_empty() {
            (
                Some(serde_json::to_string(dest).expect("dest json")),
                Some(dest.id.as_str()),
            )
        } else {
            (None, None)
        };
        let tender_changes = tx.execute(
            "UPDATE sale_payments
             SET destination_snapshot = ?1, transfer_destination_id = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND sale_id = ?5",
            params![snap_json, dest_id_opt, sp_id, tenant_id, sale_id],
        )?;
        if tender_changes != 1 {
            return Err(PaymentError::Conflict {
                error_code: None,
                message: "Tender could not be linked".to_string(),
                details: None,
            });
        }
    }

    let before = json!({ "status": presentation.status });
    let after = json!({
        "status": "linked",
        "saleId": sale_id,
        "salePaymentId": sale_payment_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payment.presentation_linked",
            resource_type: "payment_outbox",
            resource_id: presentation_id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(PresentationDto {
        status: "linked".to_string(),
        ..presentation
    })
}

// ---------------------------------------------------------------------------
// Wallet charges (`wallet-confirmation.ts` + deterministic adapter)
// ---------------------------------------------------------------------------

fn to_wallet_status(status: &str) -> &'static str {
    match status {
        "approved" | "settled" => "approved",
        "submitting" | "pending" | "unknown" => "pending",
        _ => "declined",
    }
}

fn deterministic_poll_status(rail_id: &str, provider_txn_id: &str) -> &'static str {
    if rail_id == "static_qr" {
        return "pending";
    }
    let normalized = provider_txn_id.to_ascii_lowercase();
    if normalized.contains("decline") {
        "declined"
    } else if normalized.contains("pending") {
        "pending"
    } else if normalized.contains("timeout") {
        "declined"
    } else {
        "approved"
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartWalletChargeManualDto {
    pub mode: &'static str,
    pub provider_unavailable: bool,
}

/// All payment rails currently ship with `liveIntegration: false`, so
/// `findLiveWalletRail` returns `null` and the register uses manual mode.
pub fn start_wallet_charge() -> StartWalletChargeManualDto {
    StartWalletChargeManualDto {
        mode: "manual",
        provider_unavailable: false,
    }
}

struct RegisterChargeRow {
    id: String,
    rail_id: String,
    status: String,
    provider_transaction_id: Option<String>,
}

fn load_register_charge(
    conn: &Connection,
    tenant_id: &str,
    charge_id: &str,
) -> Result<RegisterChargeRow, PaymentError> {
    conn.query_row(
        "SELECT id, rail_id, status, provider_transaction_id
         FROM payment_outbox
         WHERE id = ?1 AND tenant_id = ?2 AND kind = 'charge'
           AND json_extract(payload, '$.source') = 'register'
         LIMIT 1",
        params![charge_id, tenant_id],
        |r| {
            Ok(RegisterChargeRow {
                id: r.get(0)?,
                rail_id: r.get(1)?,
                status: r.get(2)?,
                provider_transaction_id: r.get(3)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| PaymentError::NotFound {
        error_code: Some("PAYMENT_OUTBOX_NOT_FOUND"),
        message: format!("Wallet charge {charge_id} not found for this tenant"),
        details: Some(json!({ "chargeId": charge_id })),
    })
}

fn settle_register_charge(
    conn: &Connection,
    tenant_id: &str,
    charge_id: &str,
    next_status: &str,
    last_error: Option<&Value>,
) -> Result<bool, DbError> {
    let now = now_iso_utc();
    let err_str = last_error.map(|v| serde_json::to_string(v).expect("err json"));
    let changes = conn.execute(
        "UPDATE payment_outbox
         SET status = ?1, last_error = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND status = 'submitting'",
        params![next_status, err_str, now, charge_id, tenant_id],
    )?;
    Ok(changes == 1)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletChargeStatusDto {
    pub charge_id: String,
    pub status: &'static str,
    pub reference: String,
}

pub fn get_wallet_charge_status(
    conn: &Connection,
    tenant_id: &str,
    charge_id: &str,
) -> Result<WalletChargeStatusDto, PaymentError> {
    let row = load_register_charge(conn, tenant_id, charge_id)?;
    let reference = row.provider_transaction_id.clone().unwrap_or_default();
    if row.status != "submitting" || row.provider_transaction_id.is_none() {
        return Ok(WalletChargeStatusDto {
            charge_id: row.id,
            status: to_wallet_status(&row.status),
            reference,
        });
    }
    let prov_txn = row.provider_transaction_id.as_deref().unwrap_or("");
    let verdict = deterministic_poll_status(&row.rail_id, prov_txn);
    if verdict == "pending" {
        let now_ms = now_epoch_ms();
        let now_iso = epoch_ms_to_iso_utc(now_ms);
        let cutoff = epoch_ms_to_iso_utc(now_ms - POLL_REFRESH_MS);
        conn.execute(
            "UPDATE payment_outbox
             SET updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3 AND status = 'submitting' AND updated_at <= ?4",
            params![now_iso, row.id, tenant_id, cutoff],
        )?;
        return Ok(WalletChargeStatusDto {
            charge_id: row.id,
            status: "pending",
            reference,
        });
    }
    let declined_err =
        json!({ "kind": "PROVIDER_DECLINED", "message": "Provider declined the charge" });
    let err_opt = if verdict == "declined" {
        Some(&declined_err)
    } else {
        None
    };
    if settle_register_charge(conn, tenant_id, &row.id, verdict, err_opt)? {
        return Ok(WalletChargeStatusDto {
            charge_id: row.id,
            status: verdict,
            reference,
        });
    }
    let current = load_register_charge(conn, tenant_id, charge_id)?;
    Ok(WalletChargeStatusDto {
        charge_id: row.id,
        status: to_wallet_status(&current.status),
        reference,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWalletChargeDto {
    pub charge_id: String,
    pub status: &'static str,
}

pub fn cancel_wallet_charge(
    conn: &Connection,
    tenant_id: &str,
    charge_id: &str,
) -> Result<CancelWalletChargeDto, PaymentError> {
    let row = load_register_charge(conn, tenant_id, charge_id)?;
    if row.status == "submitting" {
        let verdict = match row.provider_transaction_id.as_deref() {
            Some(txn) => deterministic_poll_status(&row.rail_id, txn),
            None => "pending",
        };
        let settled = if verdict == "approved" {
            settle_register_charge(conn, tenant_id, &row.id, "approved", None)?
        } else {
            let err = if verdict == "declined" {
                json!({ "kind": "PROVIDER_DECLINED", "message": "Provider declined the charge" })
            } else {
                json!({ "kind": "CANCELLED", "message": "The register left this charge" })
            };
            settle_register_charge(conn, tenant_id, &row.id, "declined", Some(&err))?
        };
        if settled {
            return Ok(CancelWalletChargeDto {
                charge_id: row.id,
                status: if verdict == "approved" {
                    "approved"
                } else {
                    "declined"
                },
            });
        }
    }
    let current = load_register_charge(conn, tenant_id, charge_id)?;
    Ok(CancelWalletChargeDto {
        charge_id: row.id,
        status: to_wallet_status(&current.status),
    })
}
