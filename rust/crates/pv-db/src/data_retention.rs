//! Tenant-configurable data retention policy, preview, and on-demand sweep
//! mirroring `packages/server/src/services/data-retention.ts` and
//! `packages/server/src/trpc/routers/dataRetention.ts`.

use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{Connection, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, redact_audit_log_payloads_in_tx, write_audit_log_in_tx,
};
use crate::companies::read_tenant_settings_json;
use crate::{DbError, now_iso_utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionPolicy {
    pub operational_audit_days: i64,
    pub privacy_audit_days: i64,
    pub ai_audit_days: i64,
    pub synced_outbox_days: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct RetentionDayBounds {
    pub min: i64,
    pub max: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionLimits {
    pub operational_audit_days: RetentionDayBounds,
    pub privacy_audit_days: RetentionDayBounds,
    pub ai_audit_days: RetentionDayBounds,
    pub synced_outbox_days: RetentionDayBounds,
}

pub const DEFAULT_DATA_RETENTION_POLICY: DataRetentionPolicy = DataRetentionPolicy {
    operational_audit_days: 1825,
    privacy_audit_days: 1825,
    ai_audit_days: 180,
    synced_outbox_days: 30,
};

pub const DATA_RETENTION_LIMITS: DataRetentionLimits = DataRetentionLimits {
    operational_audit_days: RetentionDayBounds {
        min: 365,
        max: 3650,
    },
    privacy_audit_days: RetentionDayBounds {
        min: 365,
        max: 3650,
    },
    ai_audit_days: RetentionDayBounds { min: 30, max: 730 },
    synced_outbox_days: RetentionDayBounds { min: 7, max: 365 },
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionConfigResponse {
    pub policy: DataRetentionPolicy,
    pub defaults: DataRetentionPolicy,
    pub limits: DataRetentionLimits,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionBucketDto {
    pub cutoff: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionPreviewDto {
    pub policy: DataRetentionPolicy,
    pub evaluated_at: String,
    pub operational_audit_logs: RetentionBucketDto,
    pub privacy_audit_logs: RetentionBucketDto,
    pub ai_audit_logs: RetentionBucketDto,
    pub synced_outbox_rows: RetentionBucketDto,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionDeletedCountsDto {
    pub operational_audit_logs: i64,
    pub privacy_audit_logs: i64,
    pub ai_audit_logs: i64,
    pub synced_outbox_rows: i64,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataRetentionSweepResultDto {
    pub policy: DataRetentionPolicy,
    pub evaluated_at: String,
    pub deleted: DataRetentionDeletedCountsDto,
}

fn normalize_days(raw: Option<&Value>, bounds: RetentionDayBounds, default: i64) -> i64 {
    match raw.and_then(Value::as_i64) {
        Some(v) if v >= bounds.min && v <= bounds.max => v,
        _ => default,
    }
}

pub fn normalize_data_retention_policy(raw: Option<&Value>) -> DataRetentionPolicy {
    let obj = raw.and_then(Value::as_object);
    let operational_audit_days = normalize_days(
        obj.and_then(|o| o.get("operationalAuditDays")),
        DATA_RETENTION_LIMITS.operational_audit_days,
        DEFAULT_DATA_RETENTION_POLICY.operational_audit_days,
    );
    let raw_privacy = normalize_days(
        obj.and_then(|o| o.get("privacyAuditDays")),
        DATA_RETENTION_LIMITS.privacy_audit_days,
        DEFAULT_DATA_RETENTION_POLICY.privacy_audit_days,
    );
    DataRetentionPolicy {
        operational_audit_days,
        privacy_audit_days: operational_audit_days.max(raw_privacy),
        ai_audit_days: normalize_days(
            obj.and_then(|o| o.get("aiAuditDays")),
            DATA_RETENTION_LIMITS.ai_audit_days,
            DEFAULT_DATA_RETENTION_POLICY.ai_audit_days,
        ),
        synced_outbox_days: normalize_days(
            obj.and_then(|o| o.get("syncedOutboxDays")),
            DATA_RETENTION_LIMITS.synced_outbox_days,
            DEFAULT_DATA_RETENTION_POLICY.synced_outbox_days,
        ),
    }
}

pub fn resolve_data_retention_policy(
    conn: &Connection,
    tenant_id: &str,
) -> Result<DataRetentionPolicy, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    Ok(normalize_data_retention_policy(
        settings.get("dataRetention"),
    ))
}

pub fn get_data_retention_config(
    conn: &Connection,
    tenant_id: &str,
) -> Result<DataRetentionConfigResponse, DbError> {
    Ok(DataRetentionConfigResponse {
        policy: resolve_data_retention_policy(conn, tenant_id)?,
        defaults: DEFAULT_DATA_RETENTION_POLICY,
        limits: DATA_RETENTION_LIMITS,
    })
}

pub fn preview_data_retention(
    conn: &Connection,
    tenant_id: &str,
) -> Result<DataRetentionPreviewDto, DbError> {
    let policy = resolve_data_retention_policy(conn, tenant_id)?;
    let now = Utc::now();
    let evaluated_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let cutoff =
        |days: i64| (now - Duration::days(days)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let op_cutoff = cutoff(policy.operational_audit_days);
    let priv_cutoff = cutoff(policy.privacy_audit_days);
    let ai_cutoff = cutoff(policy.ai_audit_days);
    let sync_cutoff = cutoff(policy.synced_outbox_days);

    let op_count: i64 = conn.query_row(
        "SELECT count(*) FROM audit_logs
         WHERE tenant_id = ?1
           AND created_at < ?2
           AND action NOT IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
           AND (chain_hash IS NULL OR redacted_at IS NULL)",
        params![tenant_id, op_cutoff],
        |r| r.get(0),
    )?;
    let priv_count: i64 = conn.query_row(
        "SELECT count(*) FROM audit_logs
         WHERE tenant_id = ?1
           AND created_at < ?2
           AND action IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
           AND (chain_hash IS NULL OR redacted_at IS NULL)",
        params![tenant_id, priv_cutoff],
        |r| r.get(0),
    )?;
    let ai_count: i64 = conn.query_row(
        "SELECT count(*) FROM ai_audit_log WHERE tenant_id = ?1 AND created_at < ?2",
        params![tenant_id, ai_cutoff],
        |r| r.get(0),
    )?;
    let sync_count: i64 = conn.query_row(
        "SELECT count(*) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('synced', 'local_only') AND updated_at < ?2",
        params![tenant_id, sync_cutoff],
        |r| r.get(0),
    )?;

    Ok(DataRetentionPreviewDto {
        policy,
        evaluated_at,
        operational_audit_logs: RetentionBucketDto {
            cutoff: op_cutoff,
            count: op_count,
        },
        privacy_audit_logs: RetentionBucketDto {
            cutoff: priv_cutoff,
            count: priv_count,
        },
        ai_audit_logs: RetentionBucketDto {
            cutoff: ai_cutoff,
            count: ai_count,
        },
        synced_outbox_rows: RetentionBucketDto {
            cutoff: sync_cutoff,
            count: sync_count,
        },
        total: op_count + priv_count + ai_count + sync_count,
    })
}

pub fn update_data_retention_policy_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    next_policy: DataRetentionPolicy,
) -> Result<(DataRetentionPolicy, String), DbError> {
    let mut settings = read_tenant_settings_json(tx, tenant_id)?;
    let before = normalize_data_retention_policy(settings.get("dataRetention"));
    let policy_val = serde_json::to_value(next_policy).unwrap_or_else(|_| json!({}));
    let policy = normalize_data_retention_policy(Some(&policy_val));

    if !settings.is_object() {
        settings = json!({});
    }
    if let Some(obj) = settings.as_object_mut() {
        obj.insert(
            "dataRetention".to_string(),
            serde_json::to_value(policy).unwrap_or_else(|_| json!({})),
        );
    }

    let now = now_iso_utc();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![settings.to_string(), now, tenant_id],
    )?;

    let before_val = serde_json::to_value(before).unwrap_or_else(|_| json!({}));
    let after_val = serde_json::to_value(policy).unwrap_or_else(|_| json!({}));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "data_retention.policy.updated",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok((policy, now))
}

pub fn run_data_retention_sweep_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<DataRetentionSweepResultDto, DbError> {
    let preview = preview_data_retention(tx, tenant_id)?;

    let op_deleted = tx.execute(
        "DELETE FROM audit_logs
         WHERE tenant_id = ?1
           AND created_at < ?2
           AND action NOT IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
           AND chain_hash IS NULL",
        params![tenant_id, preview.operational_audit_logs.cutoff],
    )? as i64;
    let op_chained_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1
               AND created_at < ?2
               AND action NOT IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
               AND chain_hash IS NOT NULL AND redacted_at IS NULL",
        )?
        .query_map(
            params![tenant_id, preview.operational_audit_logs.cutoff],
            |r| r.get(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let priv_deleted = tx.execute(
        "DELETE FROM audit_logs
         WHERE tenant_id = ?1
           AND created_at < ?2
           AND action IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
           AND chain_hash IS NULL",
        params![tenant_id, preview.privacy_audit_logs.cutoff],
    )? as i64;
    let priv_chained_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1
               AND created_at < ?2
               AND action IN ('customer.personal_data.export', 'customer.personal_data.delete', 'customer.personal_data.anonymize')
               AND chain_hash IS NOT NULL AND redacted_at IS NULL",
        )?
        .query_map(params![tenant_id, preview.privacy_audit_logs.cutoff], |r| {
            r.get(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let op_chained_count = op_chained_ids.len() as i64;
    let priv_chained_count = priv_chained_ids.len() as i64;
    if !op_chained_ids.is_empty() || !priv_chained_ids.is_empty() {
        let mut redact_ids = Vec::with_capacity(op_chained_ids.len() + priv_chained_ids.len());
        redact_ids.extend(op_chained_ids);
        redact_ids.extend(priv_chained_ids);
        redact_audit_log_payloads_in_tx(
            tx,
            anchor_key,
            tenant_id,
            &redact_ids,
            &preview.evaluated_at,
        )?;
    }

    let operational_audit_logs = op_deleted + op_chained_count;
    let privacy_audit_logs = priv_deleted + priv_chained_count;
    let ai_deleted = tx.execute(
        "DELETE FROM ai_audit_log WHERE tenant_id = ?1 AND created_at < ?2",
        params![tenant_id, preview.ai_audit_logs.cutoff],
    )? as i64;
    let sync_deleted = tx.execute(
        "DELETE FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('synced', 'local_only') AND updated_at < ?2",
        params![tenant_id, preview.synced_outbox_rows.cutoff],
    )? as i64;

    let deleted = DataRetentionDeletedCountsDto {
        operational_audit_logs,
        privacy_audit_logs,
        ai_audit_logs: ai_deleted,
        synced_outbox_rows: sync_deleted,
        total: operational_audit_logs + privacy_audit_logs + ai_deleted + sync_deleted,
    };
    let result = DataRetentionSweepResultDto {
        policy: preview.policy,
        evaluated_at: preview.evaluated_at.clone(),
        deleted,
    };

    let meta = json!({
        "evaluatedAt": result.evaluated_at,
        "deleted": result.deleted,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "data_retention.sweep.run",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: None,
            after: None,
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(result)
}
