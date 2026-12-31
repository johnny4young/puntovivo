//! Operations Center diagnostic preview & sanitized export repository.
//! Mirrors `packages/server/src/trpc/routers/reports/diagnostics/{helpers,preview,export}.ts`
//! and `packages/server/src/services/diagnostics/sanitize.ts`.

use std::collections::BTreeSet;

use chrono::{Datelike, Timelike, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use crate::DbError;
use crate::authority::{AuthorityRuntimeSummary, AuthorityTopology, get_authority_topology};
use crate::now_iso_utc;

pub const DIAGNOSTIC_ROW_LIMIT: usize = 10_000;
pub const DIAGNOSTIC_EVENT_AVG_SIZE_BYTES: usize = 200;
pub const DIAGNOSTIC_SCHEMA_VERSION: i64 = 1;
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwordhash",
    "passwords",
    "pin",
    "staffpinhash",
    "token",
    "accesstoken",
    "refreshtoken",
    "jwt",
    "authorization",
    "authheader",
    "sessiontoken",
    "cookie",
    "cookies",
    "apikey",
    "apisecret",
    "clientsecret",
    "clientid",
    "secret",
    "secrets",
    "privatekey",
    "publickey",
    "signingkey",
    "signingsecret",
    "sealedsecret",
    "pan",
    "cvv",
    "cvc",
    "cardnumber",
    "cardnumbers",
    "primaryaccountnumber",
    "certificatepath",
    "certpath",
    "certificate",
    "pfx",
    "p12",
    "softwarepin",
    "oauthtoken",
    "paymenttoken",
    "capturetoken",
    "authorizationcode",
    "merchantid",
    "customerid",
    "pkey",
];

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|&c| c != '_' && c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn is_sensitive_key(key: &str) -> bool {
    let norm = normalize_key(key);
    SENSITIVE_KEYS.contains(&norm.as_str())
}

pub fn sanitize_json_value(value: Value, redacted_keys: &mut BTreeSet<String>) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| sanitize_json_value(item, redacted_keys))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_key(&k) {
                    redacted_keys.insert(k.clone());
                    out.insert(k, Value::String(REDACTED_PLACEHOLDER.to_string()));
                } else {
                    out.insert(k, sanitize_json_value(v, redacted_keys));
                }
            }
            Value::Object(out)
        }
        primitive => primitive,
    }
}

fn parse_optional_json(raw: Option<String>) -> Value {
    match raw {
        Some(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
        None => Value::Null,
    }
}

pub fn build_diagnostic_zip_filename(tenant_slug: &str) -> String {
    let trimmed = tenant_slug.trim().to_lowercase();
    let base = if trimmed.is_empty() {
        "tenant"
    } else {
        trimmed.as_str()
    };
    let mut sanitized = String::new();
    let mut prev_dash = false;
    for ch in base
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
    {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            sanitized.push(ch);
            prev_dash = false;
        } else if !prev_dash && !sanitized.is_empty() {
            sanitized.push('-');
            prev_dash = true;
        }
    }
    let clean_slug = sanitized.trim_matches('-');
    let slug = if clean_slug.is_empty() {
        "tenant"
    } else {
        clean_slug
    };
    let now = Utc::now();
    format!(
        "puntovivo-diagnostic-{slug}-{:04}{:02}{:02}-{:02}{:02}{:02}.zip",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticCounts {
    pub operation_events: usize,
    pub operation_effects: usize,
    pub sync_outbox: usize,
    pub fiscal_outbox: usize,
    pub hardware_outbox: usize,
    pub payment_outbox: usize,
    pub webhook_outbox: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticRange {
    pub from_date: String,
    pub to_date: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticRuntimeManifest {
    pub authority_mode: String,
    pub bind_host: String,
    pub bind_port: u16,
    pub hub_url: Option<String>,
    pub site_id: Option<String>,
    pub device_id: Option<String>,
    pub allowed_lan_origins: Vec<String>,
}

impl From<&AuthorityRuntimeSummary> for DiagnosticRuntimeManifest {
    fn from(r: &AuthorityRuntimeSummary) -> Self {
        Self {
            authority_mode: r.authority_mode.clone(),
            bind_host: r.bind_host.clone(),
            bind_port: r.bind_port,
            hub_url: r.hub_url.clone(),
            site_id: r.site_id.clone(),
            device_id: r.device_id.clone(),
            allowed_lan_origins: r.allowed_lan_origins.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsPreviewOutput {
    pub range: DiagnosticRange,
    pub counts: DiagnosticCounts,
    pub estimated_size_bytes: usize,
    pub row_limit: usize,
    pub will_hit_limit: bool,
    pub schema_version: i64,
    pub runtime: DiagnosticRuntimeManifest,
    pub authority_topology: AuthorityTopology,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticRedactedKeysByTable {
    pub operation_events: Vec<String>,
    pub operation_effects: Vec<String>,
    pub sync_outbox: Vec<String>,
    pub fiscal_outbox: Vec<String>,
    pub hardware_outbox: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExportManifest {
    pub schema_version: i64,
    pub generated_at: String,
    pub tenant_id: String,
    pub range: DiagnosticRange,
    pub row_limit: usize,
    pub counts: DiagnosticCounts,
    pub warnings: Vec<String>,
    pub included_outboxes: Vec<String>,
    pub sanitized: bool,
    pub redacted_keys_by_table: DiagnosticRedactedKeysByTable,
    pub runtime: DiagnosticRuntimeManifest,
    pub authority_topology: AuthorityTopology,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticsExportTables {
    pub operation_events: Vec<Value>,
    pub operation_effects: Vec<Value>,
    pub sync_outbox: Vec<Value>,
    pub fiscal_outbox: Vec<Value>,
    pub hardware_outbox: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExportOutput {
    pub suggested_filename: String,
    pub manifest: DiagnosticsExportManifest,
    pub tables: DiagnosticsExportTables,
}

fn count_diagnostic_tables(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
) -> Result<DiagnosticCounts, DbError> {
    let operation_events: i64 = conn.query_row(
        "SELECT count(*) FROM operation_events WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let operation_effects: i64 = conn.query_row(
        "SELECT count(*)
         FROM operation_effects oe
         INNER JOIN operation_events ev ON oe.operation_event_id = ev.id
         WHERE ev.tenant_id = ?1 AND oe.created_at >= ?2 AND oe.created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let sync_outbox: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let fiscal_outbox: i64 = conn.query_row(
        "SELECT count(*) FROM fiscal_outbox WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let hardware_outbox: i64 = conn.query_row(
        "SELECT count(*) FROM hardware_outbox WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    Ok(DiagnosticCounts {
        operation_events: operation_events.max(0) as usize,
        operation_effects: operation_effects.max(0) as usize,
        sync_outbox: sync_outbox.max(0) as usize,
        fiscal_outbox: fiscal_outbox.max(0) as usize,
        hardware_outbox: hardware_outbox.max(0) as usize,
        payment_outbox: 0,
        webhook_outbox: 0,
    })
}

pub fn preview_diagnostics(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
    runtime: AuthorityRuntimeSummary,
) -> Result<DiagnosticsPreviewOutput, DbError> {
    let counts = count_diagnostic_tables(conn, tenant_id, from_date, to_date)?;

    let sync_size: i64 = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN status IN ('synced', 'local_only') THEN 0 ELSE LENGTH(payload) END), 0)
         FROM sync_outbox
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let fiscal_size: i64 = conn.query_row(
        "SELECT COALESCE(SUM(LENGTH(payload)), 0)
         FROM fiscal_outbox
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;
    let hardware_size: i64 = conn.query_row(
        "SELECT COALESCE(SUM(LENGTH(payload)), 0)
         FROM hardware_outbox
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3",
        params![tenant_id, from_date, to_date],
        |r| r.get(0),
    )?;

    let will_hit_limit = counts.operation_events > DIAGNOSTIC_ROW_LIMIT
        || counts.operation_effects > DIAGNOSTIC_ROW_LIMIT
        || counts.sync_outbox > DIAGNOSTIC_ROW_LIMIT
        || counts.fiscal_outbox > DIAGNOSTIC_ROW_LIMIT
        || counts.hardware_outbox > DIAGNOSTIC_ROW_LIMIT;

    let estimated_size_bytes = sync_size.max(0) as usize
        + fiscal_size.max(0) as usize
        + hardware_size.max(0) as usize
        + (counts.operation_events + counts.operation_effects) * DIAGNOSTIC_EVENT_AVG_SIZE_BYTES;

    let runtime_manifest = DiagnosticRuntimeManifest::from(&runtime);
    let authority_topology = get_authority_topology(conn, tenant_id, runtime)?;

    Ok(DiagnosticsPreviewOutput {
        range: DiagnosticRange {
            from_date: from_date.to_string(),
            to_date: to_date.to_string(),
        },
        counts,
        estimated_size_bytes,
        row_limit: DIAGNOSTIC_ROW_LIMIT,
        will_hit_limit,
        schema_version: DIAGNOSTIC_SCHEMA_VERSION,
        runtime: runtime_manifest,
        authority_topology,
    })
}

pub fn export_diagnostics(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
    include_outboxes: Option<&[String]>,
    runtime: AuthorityRuntimeSummary,
) -> Result<DiagnosticsExportOutput, DbError> {
    let include_all = include_outboxes.is_none();
    let include_sync =
        include_all || include_outboxes.is_some_and(|list| list.iter().any(|item| item == "sync"));
    let include_fiscal = include_all
        || include_outboxes.is_some_and(|list| list.iter().any(|item| item == "fiscal"));
    let include_hardware = include_all
        || include_outboxes.is_some_and(|list| list.iter().any(|item| item == "hardware"));
    let limit = DIAGNOSTIC_ROW_LIMIT as i64;

    let mut events_redacted = BTreeSet::new();
    let mut events_stmt = conn.prepare(
        "SELECT id, tenant_id, operation_id, operation_kind, device_id, user_id,
                status, request_hash, summary, started_at, completed_at, created_at
         FROM operation_events
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3
         LIMIT ?4",
    )?;
    let operation_events: Vec<Value> = events_stmt
        .query_map(params![tenant_id, from_date, to_date, limit], |r| {
            let summary_raw: Option<String> = r.get(8)?;
            let summary =
                sanitize_json_value(parse_optional_json(summary_raw), &mut events_redacted);
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "operationId": r.get::<_, String>(2)?,
                "operationKind": r.get::<_, String>(3)?,
                "deviceId": r.get::<_, String>(4)?,
                "userId": r.get::<_, String>(5)?,
                "status": r.get::<_, String>(6)?,
                "requestHash": r.get::<_, String>(7)?,
                "summary": summary,
                "startedAt": r.get::<_, String>(9)?,
                "completedAt": r.get::<_, Option<String>>(10)?,
                "createdAt": r.get::<_, String>(11)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut effects_redacted = BTreeSet::new();
    let mut effects_stmt = conn.prepare(
        "SELECT oe.id, oe.operation_event_id, oe.kind, oe.resource_type, oe.resource_id,
                oe.effect_data, oe.created_at
         FROM operation_effects oe
         INNER JOIN operation_events ev ON oe.operation_event_id = ev.id
         WHERE ev.tenant_id = ?1 AND oe.created_at >= ?2 AND oe.created_at <= ?3
         LIMIT ?4",
    )?;
    let operation_effects: Vec<Value> = effects_stmt
        .query_map(params![tenant_id, from_date, to_date, limit], |r| {
            let effect_raw: Option<String> = r.get(5)?;
            let effect_data =
                sanitize_json_value(parse_optional_json(effect_raw), &mut effects_redacted);
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "operationEventId": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "resourceType": r.get::<_, String>(3)?,
                "resourceId": r.get::<_, String>(4)?,
                "effectData": effect_data,
                "createdAt": r.get::<_, String>(6)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut sync_redacted = BTreeSet::new();
    let sync_outbox: Vec<Value> = if include_sync {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, status, entity_type, entity_id, operation, conflict_policy,
                    CASE WHEN status IN ('synced', 'local_only') THEN NULL ELSE payload END AS payload,
                    payload_version, idempotency_key, device_id, depends_on_operation_id,
                    operation_event_id, attempts, next_retry_at, last_error, priority,
                    claim_token, locked_at, created_at, updated_at
             FROM sync_outbox
             WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3
             ORDER BY CASE WHEN status IN ('synced', 'local_only') THEN 1 ELSE 0 END ASC, created_at ASC
             LIMIT ?4",
        )?;
        stmt.query_map(params![tenant_id, from_date, to_date, limit], |r| {
            let payload_raw: Option<String> = r.get(7)?;
            let last_error_raw: Option<String> = r.get(15)?;
            let payload = sanitize_json_value(parse_optional_json(payload_raw), &mut sync_redacted);
            let last_error =
                sanitize_json_value(parse_optional_json(last_error_raw), &mut sync_redacted);
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "entityType": r.get::<_, String>(3)?,
                "entityId": r.get::<_, String>(4)?,
                "operation": r.get::<_, String>(5)?,
                "conflictPolicy": r.get::<_, String>(6)?,
                "payload": payload,
                "payloadVersion": r.get::<_, i64>(8)?,
                "idempotencyKey": r.get::<_, Option<String>>(9)?,
                "deviceId": r.get::<_, Option<String>>(10)?,
                "dependsOnOperationId": r.get::<_, Option<String>>(11)?,
                "operationEventId": r.get::<_, Option<String>>(12)?,
                "attempts": r.get::<_, i64>(13)?,
                "nextRetryAt": r.get::<_, Option<String>>(14)?,
                "lastError": last_error,
                "priority": r.get::<_, f64>(16)?,
                "claimToken": r.get::<_, Option<String>>(17)?,
                "lockedAt": r.get::<_, Option<String>>(18)?,
                "createdAt": r.get::<_, String>(19)?,
                "updatedAt": r.get::<_, String>(20)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };

    let mut fiscal_redacted = BTreeSet::new();
    let fiscal_outbox: Vec<Value> = if include_fiscal {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, status, kind, fiscal_document_id, provider_id, cufe,
                    payload, payload_version, attempts, next_retry_at, last_error, priority,
                    claim_token, locked_at, created_at, updated_at
             FROM fiscal_outbox
             WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3
             LIMIT ?4",
        )?;
        stmt.query_map(params![tenant_id, from_date, to_date, limit], |r| {
            let payload_raw: Option<String> = r.get(7)?;
            let last_error_raw: Option<String> = r.get(11)?;
            let payload =
                sanitize_json_value(parse_optional_json(payload_raw), &mut fiscal_redacted);
            let last_error =
                sanitize_json_value(parse_optional_json(last_error_raw), &mut fiscal_redacted);
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "fiscalDocumentId": r.get::<_, Option<String>>(4)?,
                "providerId": r.get::<_, Option<String>>(5)?,
                "cufe": r.get::<_, Option<String>>(6)?,
                "payload": payload,
                "payloadVersion": r.get::<_, i64>(8)?,
                "attempts": r.get::<_, i64>(9)?,
                "nextRetryAt": r.get::<_, Option<String>>(10)?,
                "lastError": last_error,
                "priority": r.get::<_, f64>(12)?,
                "claimToken": r.get::<_, Option<String>>(13)?,
                "lockedAt": r.get::<_, Option<String>>(14)?,
                "createdAt": r.get::<_, String>(15)?,
                "updatedAt": r.get::<_, String>(16)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };

    let mut hardware_redacted = BTreeSet::new();
    let hardware_outbox: Vec<Value> = if include_hardware {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, status, kind, peripheral_id, payload, payload_version,
                    attempts, next_retry_at, last_error, priority, claim_token, locked_at,
                    idempotency_key, created_at, updated_at
             FROM hardware_outbox
             WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at <= ?3
             LIMIT ?4",
        )?;
        stmt.query_map(params![tenant_id, from_date, to_date, limit], |r| {
            let payload_raw: Option<String> = r.get(5)?;
            let last_error_raw: Option<String> = r.get(9)?;
            let payload =
                sanitize_json_value(parse_optional_json(payload_raw), &mut hardware_redacted);
            let last_error =
                sanitize_json_value(parse_optional_json(last_error_raw), &mut hardware_redacted);
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "tenantId": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "peripheralId": r.get::<_, Option<String>>(4)?,
                "payload": payload,
                "payloadVersion": r.get::<_, i64>(6)?,
                "attempts": r.get::<_, i64>(7)?,
                "nextRetryAt": r.get::<_, Option<String>>(8)?,
                "lastError": last_error,
                "priority": r.get::<_, f64>(10)?,
                "claimToken": r.get::<_, Option<String>>(11)?,
                "lockedAt": r.get::<_, Option<String>>(12)?,
                "idempotencyKey": r.get::<_, Option<String>>(13)?,
                "createdAt": r.get::<_, String>(14)?,
                "updatedAt": r.get::<_, String>(15)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };

    let counts = count_diagnostic_tables(conn, tenant_id, from_date, to_date)?;
    let mut warnings = Vec::new();
    if counts.operation_events > DIAGNOSTIC_ROW_LIMIT {
        warnings.push("rowLimitHit:operation_events".to_string());
    }
    if counts.operation_effects > DIAGNOSTIC_ROW_LIMIT {
        warnings.push("rowLimitHit:operation_effects".to_string());
    }
    if include_sync && counts.sync_outbox > DIAGNOSTIC_ROW_LIMIT {
        warnings.push("rowLimitHit:sync_outbox".to_string());
    }
    if include_fiscal && counts.fiscal_outbox > DIAGNOSTIC_ROW_LIMIT {
        warnings.push("rowLimitHit:fiscal_outbox".to_string());
    }
    if include_hardware && counts.hardware_outbox > DIAGNOSTIC_ROW_LIMIT {
        warnings.push("rowLimitHit:hardware_outbox".to_string());
    }

    let tenant_slug: Option<String> = conn
        .query_row(
            "SELECT slug FROM tenants WHERE id = ?1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let slug_str = tenant_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tenant_id);
    let suggested_filename = build_diagnostic_zip_filename(slug_str);

    let included_outboxes = if include_all {
        vec![
            "sync".to_string(),
            "fiscal".to_string(),
            "hardware".to_string(),
        ]
    } else {
        include_outboxes.unwrap_or(&[]).to_vec()
    };

    let runtime_manifest = DiagnosticRuntimeManifest::from(&runtime);
    let authority_topology = get_authority_topology(conn, tenant_id, runtime)?;

    Ok(DiagnosticsExportOutput {
        suggested_filename,
        manifest: DiagnosticsExportManifest {
            schema_version: DIAGNOSTIC_SCHEMA_VERSION,
            generated_at: now_iso_utc(),
            tenant_id: tenant_id.to_string(),
            range: DiagnosticRange {
                from_date: from_date.to_string(),
                to_date: to_date.to_string(),
            },
            row_limit: DIAGNOSTIC_ROW_LIMIT,
            counts,
            warnings,
            included_outboxes,
            sanitized: true,
            redacted_keys_by_table: DiagnosticRedactedKeysByTable {
                operation_events: events_redacted.into_iter().collect(),
                operation_effects: effects_redacted.into_iter().collect(),
                sync_outbox: sync_redacted.into_iter().collect(),
                fiscal_outbox: fiscal_redacted.into_iter().collect(),
                hardware_outbox: hardware_redacted.into_iter().collect(),
            },
            runtime: runtime_manifest,
            authority_topology,
        },
        tables: DiagnosticsExportTables {
            operation_events,
            operation_effects,
            sync_outbox,
            fiscal_outbox,
            hardware_outbox,
        },
    })
}
