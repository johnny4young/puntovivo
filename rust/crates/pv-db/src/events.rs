//! Public webhook events repository, destination policy, and secret sealing
//! mirroring `packages/server/src/trpc/routers/events.ts`,
//! `packages/server/src/services/events/{manifest,secret-box,destination-policy}.ts`,
//! and `backfillOperationalAlertsForSubscription` in `services/operations/alerts.ts`.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::Url;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, write_audit_log_in_tx};
use crate::modules::is_module_active_for_tenant;
use crate::{DbError, nanoid_21, now_iso_utc};

pub const PUBLIC_EVENTS_VERSION: i64 = 1;

pub const BUSINESS_EVENT_TYPES: &[&str] = &[
    "sale.completed",
    "sale.refunded",
    "inventory.adjusted",
    "cash_session.closed",
    "fiscal_document.accepted",
];

pub const OPERATIONAL_ALERT_EVENT_TYPES: &[&str] = &[
    "operational_alert.opened",
    "operational_alert.escalated",
    "operational_alert.acknowledged",
    "operational_alert.resolved",
];

pub const PUBLIC_EVENT_TYPES: &[&str] = &[
    "sale.completed",
    "sale.refunded",
    "inventory.adjusted",
    "cash_session.closed",
    "fiscal_document.accepted",
    "operational_alert.opened",
    "operational_alert.escalated",
    "operational_alert.acknowledged",
    "operational_alert.resolved",
];

pub fn is_public_event_type(value: &str) -> bool {
    PUBLIC_EVENT_TYPES.contains(&value)
}

pub fn is_operational_alert_event_type(value: &str) -> bool {
    OPERATIONAL_ALERT_EVENT_TYPES.contains(&value)
}

#[derive(Debug, Error)]
pub enum EventsError {
    #[error("Webhook secret custody requires a configured database encryption key")]
    KeyUnavailable,
    #[error("{0}")]
    InvalidDestination(String),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for EventsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

pub fn normalize_hostname(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    let no_dot = trimmed.strip_suffix('.').unwrap_or(&trimmed);
    if no_dot.starts_with('[') && no_dot.ends_with(']') && no_dot.len() >= 2 {
        no_dot[1..no_dot.len() - 1].to_string()
    } else {
        no_dot.to_string()
    }
}

pub fn parse_webhook_destination(value: &str) -> Result<Url, EventsError> {
    let trimmed = value.trim();
    let url = Url::parse(trimmed)
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_DESTINATION_INVALID".to_string()))?;
    let has_hash = url.fragment().is_some_and(|f| !f.is_empty());
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || has_hash
    {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_DESTINATION_HTTPS_REQUIRED".to_string(),
        ));
    }
    let Some(host_str) = url.host_str() else {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_DESTINATION_INVALID".to_string(),
        ));
    };
    let hostname = normalize_hostname(host_str);
    if hostname == "localhost" || hostname.ends_with(".localhost") || hostname.ends_with(".local") {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_DESTINATION_PRIVATE".to_string(),
        ));
    }
    Ok(url)
}

pub fn is_private_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224
}

pub fn is_private_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_private_ipv4(mapped);
    }
    let seg = ip.segments();
    // Covers ::, ::1, ::/16, fc00::/7, fe00::/8 (incl. fe80::/10), ff00::/8,
    // 64:ff9b::/32, 100::/16, 2001:0000::/23 (IETF special), 2002::/16, 2001:db8::/32.
    seg[0] == 0
        || (seg[0] & 0xfe00) == 0xfc00
        || (seg[0] & 0xff00) == 0xfe00
        || (seg[0] & 0xff00) == 0xff00
        || (seg[0] == 0x0064 && seg[1] == 0xff9b)
        || seg[0] == 0x0100
        || (seg[0] == 0x2001 && seg[1] <= 0x01ff)
        || seg[0] == 0x2002
        || (seg[0] == 0x2001 && seg[1] == 0x0db8)
}

pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_ipv4(v4),
        IpAddr::V6(v6) => is_private_ipv6(v6),
    }
}

fn derive_webhook_master_key(source: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"puntovivo:webhook-secret:v1");
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn create_webhook_signing_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn seal_webhook_secret(encryption_key: &str, secret: &str) -> Result<String, EventsError> {
    let key = derive_webhook_master_key(encryption_key);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| EventsError::KeyUnavailable)?;
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let mut ciphertext = cipher
        .encrypt(Nonce::from_slice(&iv), secret.as_bytes())
        .map_err(|_| EventsError::KeyUnavailable)?;
    // aes-gcm appends the 16-byte authentication tag at the end of ciphertext.
    let tag_start = ciphertext.len().saturating_sub(16);
    let tag = ciphertext.split_off(tag_start);
    Ok(format!(
        "v1.{}.{}.{}",
        URL_SAFE_NO_PAD.encode(iv),
        URL_SAFE_NO_PAD.encode(tag),
        URL_SAFE_NO_PAD.encode(ciphertext),
    ))
}

pub fn open_webhook_secret(encryption_key: &str, sealed: &str) -> Result<String, EventsError> {
    let parts: Vec<&str> = sealed.split('.').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_SECRET_INVALID".to_string(),
        ));
    }
    let iv = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_SECRET_INVALID".to_string()))?;
    let tag = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_SECRET_INVALID".to_string()))?;
    let mut encrypted = URL_SAFE_NO_PAD
        .decode(parts[3])
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_SECRET_INVALID".to_string()))?;
    if iv.len() != 12 || tag.len() != 16 {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_SECRET_INVALID".to_string(),
        ));
    }
    encrypted.extend_from_slice(&tag);
    let key = derive_webhook_master_key(encryption_key);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| EventsError::KeyUnavailable)?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), encrypted.as_slice())
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_SECRET_INVALID".to_string()))?;
    String::from_utf8(plain)
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_SECRET_INVALID".to_string()))
}

pub fn build_public_event_contract() -> Value {
    let alert_fields = json!([
        { "name": "alertId", "required": true },
        { "name": "area", "required": true },
        { "name": "severity", "required": true },
        { "name": "status", "required": true },
        { "name": "count", "required": true },
        { "name": "recoveryPath", "required": true },
        { "name": "occurredAt", "required": true }
    ]);
    json!({
        "version": PUBLIC_EVENTS_VERSION,
        "eventTypes": PUBLIC_EVENT_TYPES,
        "fields": {
            "sale.completed": [
                { "name": "saleId", "required": true },
                { "name": "saleNumber", "required": true },
                { "name": "siteId", "required": true },
                { "name": "cashSessionId", "required": true },
                { "name": "customerId", "required": true },
                { "name": "subtotal", "required": true },
                { "name": "taxAmount", "required": true },
                { "name": "discountAmount", "required": true },
                { "name": "total", "required": true },
                { "name": "currencyCode", "required": true },
                { "name": "paymentMethod", "required": true },
                { "name": "completedAt", "required": true }
            ],
            "sale.refunded": [
                { "name": "saleReturnId", "required": true },
                { "name": "originalSaleId", "required": true },
                { "name": "siteId", "required": true },
                { "name": "cashSessionId", "required": true },
                { "name": "refundedAmount", "required": true },
                { "name": "currencyCode", "required": true },
                { "name": "reasonCode", "required": true },
                { "name": "refundedAt", "required": true }
            ],
            "inventory.adjusted": [
                { "name": "productId", "required": true },
                { "name": "siteId", "required": true },
                { "name": "locationId", "required": true },
                { "name": "quantityBefore", "required": true },
                { "name": "quantityAfter", "required": true },
                { "name": "delta", "required": true },
                { "name": "reasonCode", "required": true },
                { "name": "adjustedByUserId", "required": true },
                { "name": "adjustedAt", "required": true }
            ],
            "cash_session.closed": [
                { "name": "cashSessionId", "required": true },
                { "name": "siteId", "required": true },
                { "name": "cashierId", "required": true },
                { "name": "openedAt", "required": true },
                { "name": "closedAt", "required": true },
                { "name": "expectedCashBalance", "required": true },
                { "name": "countedCashBalance", "required": true },
                { "name": "overShortAmount", "required": true },
                { "name": "currencyCode", "required": true }
            ],
            "fiscal_document.accepted": [
                { "name": "fiscalDocumentId", "required": true },
                { "name": "cufe", "required": true },
                { "name": "documentNumber", "required": true },
                { "name": "source", "required": true },
                { "name": "sourceId", "required": true },
                { "name": "countryCode", "required": true },
                { "name": "providerId", "required": true },
                { "name": "acceptedAt", "required": true }
            ],
            "operational_alert.opened": alert_fields,
            "operational_alert.escalated": alert_fields,
            "operational_alert.acknowledged": alert_fields,
            "operational_alert.resolved": alert_fields
        },
        "delivery": {
            "signatureHeader": "x-puntovivo-signature",
            "timestampHeader": "x-puntovivo-timestamp",
            "idempotencyHeader": "idempotency-key",
            "algorithm": "hmac-sha256",
            "retryDelaysSeconds": [30, 120, 600, 3600, 21600],
            "maxAttempts": 6
        },
        "pagination": {
            "defaultLimit": 50,
            "maxLimit": 200,
            "maxOffset": 10000
        }
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookSubscriptionSummary {
    pub id: String,
    pub name: String,
    pub destination_url: String,
    pub event_types: Vec<String>,
    pub enabled: bool,
    pub revoked_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWebhookSubscription {
    pub id: String,
    pub signing_secret: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookSubscriptionStateResult {
    pub id: String,
    pub enabled: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokedWebhookSubscription {
    pub id: String,
    pub revoked_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryRow {
    pub id: String,
    pub outbox_id: String,
    pub subscription_id: String,
    pub subscription_name: String,
    pub destination_url: String,
    pub event_type: String,
    pub status: String,
    pub attempts: i64,
    pub response_status: Option<i64>,
    pub last_error_code: Option<String>,
    pub last_attempt_at: Option<String>,
    pub delivered_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryWebhookDeliveryResult {
    pub id: String,
    pub status: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookOutboxPeekRow {
    pub id: String,
    pub status: String,
    pub event_type: String,
    pub event_version: i64,
    pub operation_event_id: Option<String>,
    pub payload_version: i64,
    pub attempts: i64,
    pub next_retry_at: Option<String>,
    pub last_error: Option<Value>,
    pub priority: f64,
    pub idempotency_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn parse_event_types_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

pub fn list_webhook_subscriptions(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<WebhookSubscriptionSummary>, EventsError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, destination_url, event_types, enabled, revoked_at, created_at, updated_at
         FROM webhook_subscriptions
         WHERE tenant_id = ?1
         ORDER BY created_at DESC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id], |r| {
            let raw_types: String = r.get(3)?;
            Ok(WebhookSubscriptionSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                destination_url: r.get(2)?,
                event_types: parse_event_types_json(&raw_types),
                enabled: r.get::<_, i64>(4)? != 0,
                revoked_at: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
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

fn backfill_operational_alerts_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    subscription_id: &str,
    event_types: &[String],
    now_iso: &str,
) -> Result<(), EventsError> {
    struct ActiveAlert {
        id: String,
        area: String,
        severity: String,
        status: String,
        sequence: i64,
        count: i64,
        first_observed_at: String,
        last_observed_at: String,
        acknowledged_at: Option<String>,
    }

    let mut stmt = tx.prepare(
        "SELECT id, area, severity, status, sequence, count, first_observed_at, last_observed_at, acknowledged_at
         FROM operational_alerts
         WHERE tenant_id = ?1 AND resolved_at IS NULL",
    )?;
    let active_alerts = stmt
        .query_map(params![tenant_id], |r| {
            Ok(ActiveAlert {
                id: r.get(0)?,
                area: r.get(1)?,
                severity: r.get(2)?,
                status: r.get(3)?,
                sequence: r.get(4)?,
                count: r.get(5)?,
                first_observed_at: r.get(6)?,
                last_observed_at: r.get(7)?,
                acknowledged_at: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for alert in active_alerts {
        let transition = if alert.status == "acknowledged" {
            "acknowledged"
        } else {
            "opened"
        };
        let event_type = if transition == "acknowledged" {
            "operational_alert.acknowledged"
        } else {
            "operational_alert.opened"
        };
        if !event_types.iter().any(|t| t == event_type) {
            continue;
        }
        let occurred_at_raw = if transition == "acknowledged" {
            alert
                .acknowledged_at
                .as_deref()
                .unwrap_or(&alert.last_observed_at)
        } else {
            &alert.first_observed_at
        };
        let occurred_at = if occurred_at_raw.is_empty() {
            now_iso
        } else {
            occurred_at_raw
        };
        let payload = json!({
            "alertId": alert.id,
            "area": alert.area,
            "severity": alert.severity,
            "status": if transition == "acknowledged" { "acknowledged" } else { "open" },
            "count": alert.count,
            "recoveryPath": recovery_path_for_area(&alert.area),
            "occurredAt": occurred_at,
        });
        let priority: i64 = if alert.severity == "danger" { 200 } else { 100 };
        tx.execute(
            "INSERT OR IGNORE INTO operational_alert_deliveries (
                id, tenant_id, alert_id, subscription_id, transition, alert_sequence,
                status, payload, payload_version, attempts, next_retry_at, last_error,
                response_status, priority, claim_token, locked_at, delivered_at,
                created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                'queued', ?7, 1, 0, NULL, NULL,
                NULL, ?8, NULL, NULL, NULL,
                ?9, ?9
             )",
            params![
                nanoid_21(),
                tenant_id,
                alert.id,
                subscription_id,
                transition,
                alert.sequence,
                payload.to_string(),
                priority,
                occurred_at,
            ],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn create_webhook_subscription(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    encryption_key: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
    name: &str,
    destination_url: &str,
    event_types: &[String],
) -> Result<CreatedWebhookSubscription, EventsError> {
    let Some(enc_key) = encryption_key else {
        return Err(EventsError::KeyUnavailable);
    };
    let mut seen = HashSet::new();
    let mut unique_types = Vec::with_capacity(event_types.len());
    for t in event_types {
        if seen.insert(t.clone()) {
            unique_types.push(t.clone());
        }
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    let signing_secret = create_webhook_signing_secret();
    let sealed_secret = seal_webhook_secret(enc_key, &signing_secret)?;
    let event_types_json = serde_json::to_string(&unique_types).unwrap_or_else(|_| "[]".into());

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;

    let insert_res = tx.execute(
        "INSERT INTO webhook_subscriptions (
            id, tenant_id, name, destination_url, event_types, sealed_secret,
            enabled, revoked_at, created_by_user_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, NULL, ?7, ?8, ?8)",
        params![
            id,
            tenant_id,
            name,
            destination_url,
            event_types_json,
            sealed_secret,
            actor_id,
            now,
        ],
    );
    if let Err(err) = insert_res {
        if is_active_destination_conflict(&err) {
            return Err(EventsError::Conflict(
                "An active webhook subscription already uses this destination",
            ));
        }
        return Err(EventsError::from(err));
    }

    let after_val = json!({
        "name": name,
        "destinationUrl": destination_url,
        "eventTypes": event_types,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "webhook_subscription.create",
            resource_type: "webhook_subscription",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    if event_types
        .iter()
        .any(|t| is_operational_alert_event_type(t))
    {
        backfill_operational_alerts_in_tx(&tx, tenant_id, &id, event_types, &now)?;
    }

    tx.commit().map_err(DbError::from)?;
    Ok(CreatedWebhookSubscription {
        id,
        signing_secret,
        created_at: now,
    })
}

fn is_active_destination_conflict(err: &rusqlite::Error) -> bool {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    lower.contains("unique constraint failed")
        && lower.contains("webhook_subscriptions")
        && lower.contains("tenant_id")
        && lower.contains("destination_url")
}

pub fn disable_webhook_subscription(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
    id: &str,
) -> Result<WebhookSubscriptionStateResult, EventsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let row: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT enabled, revoked_at FROM webhook_subscriptions
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((prev_enabled, revoked_at)) = row else {
        return Err(EventsError::NotFound("Webhook subscription not found"));
    };
    if revoked_at.is_some() {
        return Err(EventsError::Conflict("Webhook subscription is revoked"));
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE webhook_subscriptions
         SET enabled = 0, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![now, id, tenant_id],
    )?;
    let before_val = json!({ "enabled": prev_enabled != 0 });
    let after_val = json!({ "enabled": false });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "webhook_subscription.disable",
            resource_type: "webhook_subscription",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit().map_err(DbError::from)?;
    Ok(WebhookSubscriptionStateResult {
        id: id.to_string(),
        enabled: false,
        updated_at: now,
    })
}

pub fn revoke_webhook_subscription(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
    id: &str,
) -> Result<RevokedWebhookSubscription, EventsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let row: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT enabled, revoked_at FROM webhook_subscriptions
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((prev_enabled, revoked_at)) = row else {
        return Err(EventsError::NotFound("Webhook subscription not found"));
    };
    if let Some(existing_revoked) = revoked_at {
        return Ok(RevokedWebhookSubscription {
            id: id.to_string(),
            revoked_at: existing_revoked,
        });
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE webhook_subscriptions
         SET enabled = 0, sealed_secret = NULL, revoked_at = ?1, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![now, id, tenant_id],
    )?;
    let before_val = json!({ "enabled": prev_enabled != 0, "revokedAt": Value::Null });
    let after_val = json!({ "enabled": false, "revokedAt": now });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "webhook_subscription.revoke",
            resource_type: "webhook_subscription",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit().map_err(DbError::from)?;
    Ok(RevokedWebhookSubscription {
        id: id.to_string(),
        revoked_at: now,
    })
}

pub fn list_webhook_deliveries(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<WebhookDeliveryRow>, EventsError> {
    let mut stmt = conn.prepare(
        "SELECT
            d.id,
            d.outbox_id,
            d.subscription_id,
            s.name,
            s.destination_url,
            o.event_type,
            d.status,
            d.attempts,
            d.response_status,
            d.last_error_code,
            d.last_attempt_at,
            d.delivered_at,
            d.updated_at
         FROM webhook_deliveries d
         INNER JOIN webhook_subscriptions s
            ON s.id = d.subscription_id AND s.tenant_id = d.tenant_id
         INNER JOIN webhook_outbox o
            ON o.id = d.outbox_id AND o.tenant_id = d.tenant_id
         WHERE d.tenant_id = ?1
         ORDER BY d.updated_at DESC
         LIMIT ?2 OFFSET ?3",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit, offset], |r| {
            Ok(WebhookDeliveryRow {
                id: r.get(0)?,
                outbox_id: r.get(1)?,
                subscription_id: r.get(2)?,
                subscription_name: r.get(3)?,
                destination_url: r.get(4)?,
                event_type: r.get(5)?,
                status: r.get(6)?,
                attempts: r.get(7)?,
                response_status: r.get(8)?,
                last_error_code: r.get(9)?,
                last_attempt_at: r.get(10)?,
                delivered_at: r.get(11)?,
                updated_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn retry_webhook_delivery(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
    outbox_id: &str,
) -> Result<RetryWebhookDeliveryResult, EventsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT id, status FROM webhook_outbox
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![outbox_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, status)) = row else {
        return Err(EventsError::NotFound("Webhook event not found"));
    };
    if status != "dead_letter" {
        return Err(EventsError::Conflict(
            "Only a dead-letter webhook event can be retried manually",
        ));
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE webhook_outbox
         SET status = 'queued',
             attempts = 0,
             next_retry_at = NULL,
             last_error = NULL,
             claim_token = NULL,
             locked_at = NULL,
             updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![now, id, tenant_id],
    )?;
    tx.execute(
        "UPDATE webhook_deliveries
         SET status = 'pending',
             response_status = NULL,
             last_error_code = NULL,
             updated_at = ?1
         WHERE outbox_id = ?2 AND tenant_id = ?3 AND status != 'delivered'",
        params![now, id, tenant_id],
    )?;
    let before_val = json!({ "status": status });
    let after_val = json!({ "status": "queued" });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "webhook_delivery.retry",
            resource_type: "webhook_outbox",
            resource_id: &id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit().map_err(DbError::from)?;
    Ok(RetryWebhookDeliveryResult {
        id,
        status: "queued",
    })
}

pub fn peek_webhook_outbox(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<WebhookOutboxPeekRow>, EventsError> {
    let mut stmt = conn.prepare(
        "SELECT
            id, status, event_type, event_version, operation_event_id,
            payload_version, attempts, next_retry_at, last_error, priority,
            idempotency_key, created_at, updated_at
         FROM webhook_outbox
         WHERE tenant_id = ?1
         ORDER BY priority DESC, created_at ASC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            let last_error_raw: Option<String> = r.get(8)?;
            let last_error = last_error_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            Ok(WebhookOutboxPeekRow {
                id: r.get(0)?,
                status: r.get(1)?,
                event_type: r.get(2)?,
                event_version: r.get(3)?,
                operation_event_id: r.get(4)?,
                payload_version: r.get(5)?,
                attempts: r.get(6)?,
                next_retry_at: r.get(7)?,
                last_error,
                priority: r.get(9)?,
                idempotency_key: r.get(10)?,
                created_at: r.get(11)?,
                updated_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct PublishPublicEventArgs<'a> {
    pub tenant_id: &'a str,
    pub event_type: &'a str,
    pub operation_event_id: Option<&'a str>,
    pub payload: &'a Value,
    pub idempotency_key: Option<&'a str>,
    pub now_iso: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueWebhookResult {
    pub id: String,
    pub deduped: bool,
}

fn is_webhook_outbox_unique_conflict(err: &rusqlite::Error) -> bool {
    if let rusqlite::Error::SqliteFailure(inner, msg) = err {
        if inner.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE {
            return msg
                .as_deref()
                .is_none_or(|m| m.to_ascii_lowercase().contains("webhook_outbox"));
        }
        if inner.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT {
            return msg.as_deref().is_some_and(|m| {
                let lower = m.to_ascii_lowercase();
                lower.contains("unique constraint failed") && lower.contains("webhook_outbox")
            });
        }
    }
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("unique constraint failed") && lower.contains("webhook_outbox")
}

/// Enqueues a public event row into `webhook_outbox` inside the caller's transaction,
/// matching `services/events/enqueue-webhook.ts`. Duplicate `(tenant_id, event_type,
/// idempotency_key)` tuples return the existing row id with `deduped = true`.
pub fn enqueue_webhook_in_tx(
    tx: &Transaction<'_>,
    args: &PublishPublicEventArgs<'_>,
) -> Result<EnqueueWebhookResult, DbError> {
    let normalized_key = args.idempotency_key.filter(|k| !k.is_empty());
    let id = nanoid_21();
    let now = args
        .now_iso
        .map(ToOwned::to_owned)
        .unwrap_or_else(now_iso_utc);
    let payload_json = serde_json::to_string(&normalize_js_json(args.payload))
        .map_err(|e| DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(e))))?;

    let insert_res = tx.execute(
        "INSERT INTO webhook_outbox (
            id, tenant_id, event_type, event_version, operation_event_id,
            payload, payload_version, status, attempts, next_retry_at,
            last_error, priority, claim_token, locked_at, idempotency_key,
            created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, 1, 'queued', 0, NULL,
            NULL, 0, NULL, NULL, ?7,
            ?8, ?8
         )",
        params![
            id,
            args.tenant_id,
            args.event_type,
            PUBLIC_EVENTS_VERSION,
            args.operation_event_id,
            payload_json,
            normalized_key,
            now,
        ],
    );

    match insert_res {
        Ok(_) => Ok(EnqueueWebhookResult { id, deduped: false }),
        Err(err) => {
            if let Some(key) = normalized_key
                && is_webhook_outbox_unique_conflict(&err)
                && let Some(existing) = tx
                    .query_row(
                        "SELECT id FROM webhook_outbox
                         WHERE tenant_id = ?1 AND event_type = ?2 AND idempotency_key = ?3
                         LIMIT 1",
                        params![args.tenant_id, args.event_type, key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
            {
                return Ok(EnqueueWebhookResult {
                    id: existing,
                    deduped: true,
                });
            }
            Err(DbError::from(err))
        }
    }
}

/// Enqueues a public event into `webhook_outbox` inside the caller's transaction
/// iff the tenant has the `events-api` module enabled.
pub fn publish_public_event_in_tx(
    tx: &Transaction<'_>,
    args: &PublishPublicEventArgs<'_>,
) -> Result<Option<EnqueueWebhookResult>, DbError> {
    if !is_public_event_type(args.event_type) {
        return Ok(None);
    }
    if !is_module_active_for_tenant(tx, args.tenant_id, "events-api")? {
        return Ok(None);
    }
    enqueue_webhook_in_tx(tx, args).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_events_db(events_api_enabled: bool) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tenants (
                id TEXT PRIMARY KEY NOT NULL,
                settings TEXT
            );
            CREATE TABLE operation_events (
                id TEXT PRIMARY KEY NOT NULL
            );
            CREATE TABLE webhook_outbox (
                id TEXT PRIMARY KEY NOT NULL,
                tenant_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                event_version INTEGER DEFAULT 1 NOT NULL,
                operation_event_id TEXT,
                payload TEXT NOT NULL,
                payload_version INTEGER DEFAULT 1 NOT NULL,
                status TEXT DEFAULT 'queued' NOT NULL,
                attempts INTEGER DEFAULT 0 NOT NULL,
                next_retry_at TEXT,
                last_error TEXT,
                priority REAL DEFAULT 0 NOT NULL,
                claim_token TEXT,
                locked_at TEXT,
                idempotency_key TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE UNIQUE INDEX idx_webhook_outbox_idempotent
                ON webhook_outbox (tenant_id, event_type, idempotency_key)
                WHERE idempotency_key IS NOT NULL;",
        )
        .unwrap();
        let settings = if events_api_enabled {
            r#"{"modules":{"events-api":true}}"#
        } else {
            r#"{"modules":{"events-api":false}}"#
        };
        conn.execute(
            "INSERT INTO tenants (id, settings) VALUES ('t1', ?1)",
            params![settings],
        )
        .unwrap();
        conn.execute("INSERT INTO operation_events (id) VALUES ('op-ev-1')", [])
            .unwrap();
        conn
    }

    #[test]
    fn publish_skips_when_events_api_disabled() {
        let mut conn = setup_events_db(false);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let res = publish_public_event_in_tx(
            &tx,
            &PublishPublicEventArgs {
                tenant_id: "t1",
                event_type: "inventory.adjusted",
                operation_event_id: Some("op-ev-1"),
                payload: &json!({ "productId": "p1" }),
                idempotency_key: Some("op-1"),
                now_iso: Some("2026-01-01T00:00:00.000Z"),
            },
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(res, None);
        assert!(peek_webhook_outbox(&conn, "t1", 10).unwrap().is_empty());
    }

    #[test]
    fn publish_enqueues_and_deduplicates_by_idempotency_key() {
        let mut conn = setup_events_db(true);
        let payload = json!({
            "productId": "p1",
            "siteId": "s1",
            "locationId": Value::Null,
            "quantityBefore": 10.0,
            "quantityAfter": 15.0,
            "delta": 5.0,
            "reasonCode": "count",
            "adjustedByUserId": "u1",
            "adjustedAt": "2026-01-01T00:00:00.000Z",
        });

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let first = publish_public_event_in_tx(
            &tx,
            &PublishPublicEventArgs {
                tenant_id: "t1",
                event_type: "inventory.adjusted",
                operation_event_id: Some("op-ev-1"),
                payload: &payload,
                idempotency_key: Some("op-1"),
                now_iso: Some("2026-01-01T00:00:00.000Z"),
            },
        )
        .unwrap()
        .expect("enqueued");
        assert!(!first.deduped);

        let second = publish_public_event_in_tx(
            &tx,
            &PublishPublicEventArgs {
                tenant_id: "t1",
                event_type: "inventory.adjusted",
                operation_event_id: Some("op-ev-1"),
                payload: &payload,
                idempotency_key: Some("op-1"),
                now_iso: Some("2026-01-01T00:00:00.000Z"),
            },
        )
        .unwrap()
        .expect("deduped");
        assert!(second.deduped);
        assert_eq!(second.id, first.id);
        tx.commit().unwrap();

        let rows = peek_webhook_outbox(&conn, "t1", 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event_type, "inventory.adjusted");
        assert_eq!(rows[0].status, "queued");
        assert_eq!(rows[0].operation_event_id.as_deref(), Some("op-ev-1"));
        assert_eq!(rows[0].idempotency_key.as_deref(), Some("op-1"));

        let stored_payload: String = conn
            .query_row(
                "SELECT payload FROM webhook_outbox WHERE id = ?1",
                params![first.id],
                |r| r.get(0),
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&stored_payload).unwrap();
        assert_eq!(parsed["quantityBefore"], json!(10));
        assert_eq!(parsed["quantityAfter"], json!(15));
        assert_eq!(parsed["delta"], json!(5));
        assert!(parsed["locationId"].is_null());
    }

    #[test]
    fn enqueue_webhook_does_not_misclassify_non_unique_constraint_as_deduped() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tenants (id TEXT PRIMARY KEY, settings TEXT NOT NULL);
             CREATE TABLE webhook_outbox (
                 id TEXT PRIMARY KEY,
                 tenant_id TEXT NOT NULL,
                 event_type TEXT NOT NULL,
                 event_version INTEGER NOT NULL DEFAULT 1,
                 operation_event_id TEXT,
                 payload TEXT NOT NULL,
                 payload_version INTEGER NOT NULL DEFAULT 1,
                 status TEXT NOT NULL DEFAULT 'queued',
                 attempts INTEGER NOT NULL DEFAULT 0,
                 next_retry_at TEXT,
                 last_error TEXT,
                 priority INTEGER NOT NULL DEFAULT 0,
                 claim_token TEXT,
                 locked_at TEXT,
                 idempotency_key TEXT,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE UNIQUE INDEX idx_webhook_outbox_tenant_event_idem
                 ON webhook_outbox (tenant_id, event_type, idempotency_key)
                 WHERE idempotency_key IS NOT NULL;
             INSERT INTO tenants (id, settings)
                 VALUES ('t1', '{\"modules\":{\"events-api\":true}}');",
        )
        .unwrap();

        let payload = json!({ "productId": "p1" });
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let first = enqueue_webhook_in_tx(
            &tx,
            &PublishPublicEventArgs {
                tenant_id: "t1",
                event_type: "inventory.adjusted",
                operation_event_id: Some("op-ev-1"),
                payload: &payload,
                idempotency_key: Some("op-1"),
                now_iso: Some("2026-01-01T00:00:00.000Z"),
            },
        )
        .unwrap();
        assert!(!first.deduped);
        tx.commit().unwrap();

        // Simulate a non-UNIQUE constraint violation whose error message mentions `webhook_outbox`.
        conn.execute_batch(
            "CREATE TRIGGER reject_webhook_outbox_insert
             BEFORE INSERT ON webhook_outbox
             BEGIN
                 SELECT RAISE(ABORT, 'CHECK constraint failed: webhook_outbox');
             END;",
        )
        .unwrap();

        let tx2 = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let res = enqueue_webhook_in_tx(
            &tx2,
            &PublishPublicEventArgs {
                tenant_id: "t1",
                event_type: "inventory.adjusted",
                operation_event_id: Some("op-ev-2"),
                payload: &payload,
                idempotency_key: Some("op-1"),
                now_iso: Some("2026-01-01T00:00:01.000Z"),
            },
        );
        assert!(
            res.is_err(),
            "non-UNIQUE constraint violation must not be misclassified as deduped: {res:?}"
        );
    }
}
