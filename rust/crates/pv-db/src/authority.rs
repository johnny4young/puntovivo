//! Authority Node device pairing and health projection (`authority.*`).

use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::health::{count_active_devices, current_schema_version};
use crate::{DbError, nanoid_21, now_iso_utc};

const PAIRING_CODE_TTL_MINUTES: i64 = 10;
const MAX_PAIRING_CODE_TTL_MINUTES: i64 = 60;
const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PAIRING_CODE_LENGTH: usize = 8;
const DEVICE_STALE_AFTER_MS: i64 = 15 * 60 * 1000;
const EXPIRED_EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityRuntimeSummary {
    pub authority_mode: String,
    pub hub_url: Option<String>,
    pub site_id: Option<String>,
    pub device_id: Option<String>,
    pub bind_host: String,
    pub bind_port: u16,
    pub allowed_lan_origins: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityHubSummary {
    pub db_schema_version: i64,
    pub active_device_count: i64,
    pub tenant_active_device_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityCountsSummary {
    pub total: i64,
    pub online: i64,
    pub stale: i64,
    pub revoked: i64,
    pub hub_clients: i64,
    pub authority_nodes: i64,
    pub web_clients: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityDeviceSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub authority_role: String,
    pub paired_site_id: Option<String>,
    pub paired_site_name: Option<String>,
    pub last_seen_at: Option<String>,
    pub app_version: Option<String>,
    pub db_schema_version: Option<i64>,
    pub health_status: &'static str,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityPairingCodeSummary {
    pub id: String,
    pub site_id: String,
    pub site_name: Option<String>,
    pub device_name: Option<String>,
    pub status: String,
    pub expires_at: String,
    pub claimed_by_device_id: Option<String>,
    pub claimed_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityTopology {
    pub runtime: AuthorityRuntimeSummary,
    pub hub: AuthorityHubSummary,
    pub summary: AuthorityCountsSummary,
    pub devices: Vec<AuthorityDeviceSummary>,
    pub pairing_codes: Vec<AuthorityPairingCodeSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeCreated {
    pub id: String,
    pub code: String,
    pub site_id: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeClaimed {
    pub device_id: String,
    pub site_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeDeviceResult {
    pub success: bool,
    pub device_id: String,
}

#[derive(Debug)]
pub enum AuthorityError {
    SiteNotFound { site_id: String },
    AllocationExhausted { tenant_id: String, site_id: String },
    PairingCodeInvalid,
    PairingCodeUsed { status: String },
    PairingCodeExpired,
    DeviceNotRegistered { device_id: String },
    DeviceNotHubClient { device_id: String, kind: String },
    DeviceNotRevokable { device_id: String, role: String },
    Db(DbError),
}

impl From<DbError> for AuthorityError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for AuthorityError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub fn infer_authority_role(kind: &str) -> &'static str {
    if kind == "hub_client" {
        "hub_client"
    } else if kind == "web" {
        "web_client"
    } else {
        "authority_node"
    }
}

fn normalize_pairing_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_ascii_uppercase()
}

pub fn hash_pairing_code(tenant_id: &str, code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{tenant_id}:{}", normalize_pairing_code(code)).as_bytes());
    hex::encode(hasher.finalize())
}

fn generate_pairing_code() -> String {
    let mut bytes = [0u8; PAIRING_CODE_LENGTH];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut raw = String::with_capacity(PAIRING_CODE_LENGTH + 1);
    for (idx, b) in bytes.iter().enumerate() {
        if idx == 4 {
            raw.push('-');
        }
        let ch = PAIRING_ALPHABET[(*b as usize) % PAIRING_ALPHABET.len()] as char;
        raw.push(ch);
    }
    raw
}

fn clamp_ttl(minutes: Option<i64>) -> i64 {
    minutes
        .unwrap_or(PAIRING_CODE_TTL_MINUTES)
        .clamp(1, MAX_PAIRING_CODE_TTL_MINUTES)
}

fn parse_iso_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn derive_health_status(is_active: bool, last_seen_at: Option<&str>, now_ms: i64) -> &'static str {
    if !is_active {
        return "revoked";
    }
    let Some(last_seen) = last_seen_at else {
        return "stale";
    };
    let Some(last_seen_ms) = parse_iso_ms(last_seen) else {
        return "stale";
    };
    if now_ms - last_seen_ms > DEVICE_STALE_AFTER_MS {
        "stale"
    } else {
        "online"
    }
}

pub fn assert_active_authority_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(String, String), AuthorityError> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT id, name, is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match row {
        Some((id, name, active)) if active != 0 => Ok((id, name)),
        _ => Err(AuthorityError::SiteNotFound {
            site_id: site_id.to_string(),
        }),
    }
}

pub fn get_authority_topology(
    conn: &Connection,
    tenant_id: &str,
    runtime: AuthorityRuntimeSummary,
) -> Result<AuthorityTopology, DbError> {
    let now_ms = Utc::now().timestamp_millis();

    let mut dev_stmt = conn.prepare(
        "SELECT d.id, d.name, d.kind, d.authority_role, d.paired_site_id, s.name,
                d.last_seen_at, d.app_version, d.db_schema_version, d.is_active, d.created_at
         FROM devices d
         LEFT JOIN sites s ON s.id = d.paired_site_id AND s.tenant_id = ?1
         WHERE d.tenant_id = ?1
         ORDER BY d.is_active DESC, d.last_seen_at DESC, d.created_at DESC",
    )?;
    let devices: Vec<AuthorityDeviceSummary> = dev_stmt
        .query_map(params![tenant_id], |r| {
            let kind: String = r.get(2)?;
            let authority_role: Option<String> = r.get(3)?;
            let last_seen_at: Option<String> = r.get(6)?;
            let is_active = r.get::<_, i64>(9)? != 0;
            let resolved_role =
                authority_role.unwrap_or_else(|| infer_authority_role(&kind).to_string());
            let health_status = derive_health_status(is_active, last_seen_at.as_deref(), now_ms);
            Ok(AuthorityDeviceSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                kind,
                authority_role: resolved_role,
                paired_site_id: r.get(4)?,
                paired_site_name: r.get(5)?,
                last_seen_at,
                app_version: r.get(7)?,
                db_schema_version: r.get(8)?,
                health_status,
                is_active,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut pair_stmt = conn.prepare(
        "SELECT p.id, p.site_id, s.name, p.device_name, p.status, p.expires_at,
                p.claimed_by_device_id, p.claimed_at, p.created_at
         FROM device_pairing_codes p
         LEFT JOIN sites s ON s.id = p.site_id AND s.tenant_id = ?1
         WHERE p.tenant_id = ?1
         ORDER BY p.created_at DESC
         LIMIT 20",
    )?;
    let pairing_codes: Vec<AuthorityPairingCodeSummary> = pair_stmt
        .query_map(params![tenant_id], |r| {
            let status_raw: String = r.get(4)?;
            let expires_at: String = r.get(5)?;
            let status = if status_raw == "pending"
                && parse_iso_ms(&expires_at).is_some_and(|exp| exp <= now_ms)
            {
                "expired".to_string()
            } else {
                status_raw
            };
            Ok(AuthorityPairingCodeSummary {
                id: r.get(0)?,
                site_id: r.get(1)?,
                site_name: r.get(2)?,
                device_name: r.get(3)?,
                status,
                expires_at,
                claimed_by_device_id: r.get(6)?,
                claimed_at: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut summary = AuthorityCountsSummary {
        total: 0,
        online: 0,
        stale: 0,
        revoked: 0,
        hub_clients: 0,
        authority_nodes: 0,
        web_clients: 0,
    };
    let mut tenant_active_device_count = 0i64;
    for d in &devices {
        summary.total += 1;
        if d.is_active {
            tenant_active_device_count += 1;
        }
        match d.health_status {
            "online" => summary.online += 1,
            "stale" => summary.stale += 1,
            "revoked" => summary.revoked += 1,
            _ => {}
        }
        match d.authority_role.as_str() {
            "hub_client" => summary.hub_clients += 1,
            "authority_node" => summary.authority_nodes += 1,
            "web_client" => summary.web_clients += 1,
            _ => {}
        }
    }

    let hub = AuthorityHubSummary {
        db_schema_version: current_schema_version(conn).unwrap_or(0),
        active_device_count: count_active_devices(conn),
        tenant_active_device_count,
    };

    Ok(AuthorityTopology {
        runtime,
        hub,
        summary,
        devices,
        pairing_codes,
    })
}

pub fn create_pairing_code_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    created_by_user_id: &str,
    device_name: Option<&str>,
    expires_in_minutes: Option<i64>,
) -> Result<PairingCodeCreated, AuthorityError> {
    assert_active_authority_site(tx, tenant_id, site_id)?;
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    tx.execute(
        "UPDATE device_pairing_codes
         SET status = 'expired', updated_at = ?1
         WHERE tenant_id = ?2 AND status = 'pending' AND expires_at <= ?1",
        params![now_iso, tenant_id],
    )?;

    let ttl = clamp_ttl(expires_in_minutes);
    let expires_at =
        (now + Duration::minutes(ttl)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    for _ in 0..3 {
        let code = generate_pairing_code();
        let code_hash = hash_pairing_code(tenant_id, &code);
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM device_pairing_codes WHERE code_hash = ?1 LIMIT 1",
                params![code_hash],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            continue;
        }
        let id = nanoid_21();
        tx.execute(
            "INSERT INTO device_pairing_codes (
                id, tenant_id, site_id, code_hash, device_name, status,
                created_by_user_id, claimed_by_device_id, expires_at, claimed_at,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL, ?7, NULL, ?8, ?8)",
            params![
                id,
                tenant_id,
                site_id,
                code_hash,
                device_name,
                created_by_user_id,
                expires_at,
                now_iso,
            ],
        )?;
        return Ok(PairingCodeCreated {
            id,
            code,
            site_id: site_id.to_string(),
            expires_at,
        });
    }

    Err(AuthorityError::AllocationExhausted {
        tenant_id: tenant_id.to_string(),
        site_id: site_id.to_string(),
    })
}

#[derive(Debug, Clone)]
pub struct ClaimablePairingCode {
    pub id: String,
    pub site_id: String,
    pub status: String,
}

pub enum ReadClaimablePairingCodeOutcome {
    Claimable(ClaimablePairingCode),
    Expired,
}

pub fn read_claimable_pairing_code(
    conn: &Connection,
    tenant_id: &str,
    code: &str,
) -> Result<ReadClaimablePairingCodeOutcome, AuthorityError> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let code_hash = hash_pairing_code(tenant_id, code);

    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT id, site_id, status, expires_at
             FROM device_pairing_codes
             WHERE tenant_id = ?1 AND code_hash = ?2
             LIMIT 1",
            params![tenant_id, code_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((code_id, site_id, status, expires_at)) = row else {
        return Err(AuthorityError::PairingCodeInvalid);
    };
    if status != "pending" {
        return Err(AuthorityError::PairingCodeUsed { status });
    }
    if parse_iso_ms(&expires_at).is_some_and(|exp| exp <= now_ms) {
        conn.execute(
            "UPDATE device_pairing_codes
             SET status = 'expired', updated_at = ?1
             WHERE tenant_id = ?2 AND id = ?3 AND status = 'pending'",
            params![now_iso, tenant_id, code_id],
        )?;
        return Ok(ReadClaimablePairingCodeOutcome::Expired);
    }

    assert_active_authority_site(conn, tenant_id, &site_id)?;
    Ok(ReadClaimablePairingCodeOutcome::Claimable(
        ClaimablePairingCode {
            id: code_id,
            site_id,
            status,
        },
    ))
}

pub fn claim_pairing_code_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    pairing_code: &ClaimablePairingCode,
    code: &str,
    device_id: &str,
    actor_user_id: &str,
) -> Result<(), AuthorityError> {
    let device: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, kind, is_active FROM devices
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((_, kind, is_active)) = device else {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    };
    if is_active == 0 {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    }
    if kind != "hub_client" {
        return Err(AuthorityError::DeviceNotHubClient {
            device_id: device_id.to_string(),
            kind,
        });
    }

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let current: Option<(String, String)> = tx
        .query_row(
            "SELECT status, expires_at FROM device_pairing_codes
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, pairing_code.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((current_status, current_expires_at)) = current else {
        return Err(AuthorityError::PairingCodeInvalid);
    };
    if current_status != "pending" {
        return Err(AuthorityError::PairingCodeUsed {
            status: current_status,
        });
    }
    if parse_iso_ms(&current_expires_at).is_some_and(|exp| exp <= now_ms) {
        return Err(AuthorityError::PairingCodeExpired);
    }

    let claimed = tx.execute(
        "UPDATE device_pairing_codes
         SET status = 'claimed', claimed_by_device_id = ?1, claimed_at = ?2, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4 AND status = 'pending'",
        params![device_id, now_iso, tenant_id, pairing_code.id],
    )?;
    if claimed != 1 {
        return Err(AuthorityError::PairingCodeUsed {
            status: current_status,
        });
    }

    tx.execute(
        "UPDATE devices
         SET authority_role = 'hub_client', paired_site_id = ?1, last_seen_at = ?2, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4",
        params![pairing_code.site_id, now_iso, tenant_id, device_id],
    )?;

    let masked: String = code
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let metadata = json!({
        "pairingCodeMasked": masked,
        "siteId": pairing_code.site_id,
        "kind": kind,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: actor_user_id,
            action: "device.pairing.claimed",
            resource_type: "device",
            resource_id: device_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(())
}

#[derive(Debug, Clone)]
pub enum ConsumePairingCodeOutcome {
    Claimed(PairingCodeClaimed),
    Expired,
}

pub fn consume_pairing_code_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    code: &str,
    device_id: &str,
    actor_user_id: &str,
) -> Result<ConsumePairingCodeOutcome, AuthorityError> {
    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let code_hash = hash_pairing_code(tenant_id, code);

    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT id, site_id, status, expires_at
             FROM device_pairing_codes
             WHERE tenant_id = ?1 AND code_hash = ?2
             LIMIT 1",
            params![tenant_id, code_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((code_id, site_id, status, expires_at)) = row else {
        return Err(AuthorityError::PairingCodeInvalid);
    };
    if status != "pending" {
        return Err(AuthorityError::PairingCodeUsed { status });
    }
    if parse_iso_ms(&expires_at).is_some_and(|exp| exp <= now_ms) {
        tx.execute(
            "UPDATE device_pairing_codes
             SET status = 'expired', updated_at = ?1
             WHERE tenant_id = ?2 AND id = ?3",
            params![now_iso, tenant_id, code_id],
        )?;
        // Return Ok(Expired) so the caller commits the status transition before reporting CONFLICT.
        return Ok(ConsumePairingCodeOutcome::Expired);
    }

    assert_active_authority_site(tx, tenant_id, &site_id)?;

    let device: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, kind, is_active FROM devices
             WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((_, kind, is_active)) = device else {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    };
    if is_active == 0 {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    }
    if kind != "hub_client" {
        return Err(AuthorityError::DeviceNotHubClient {
            device_id: device_id.to_string(),
            kind,
        });
    }

    let claimed = tx.execute(
        "UPDATE device_pairing_codes
         SET status = 'claimed', claimed_by_device_id = ?1, claimed_at = ?2, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4 AND status = 'pending'",
        params![device_id, now_iso, tenant_id, code_id],
    )?;
    if claimed != 1 {
        return Err(AuthorityError::PairingCodeUsed { status });
    }

    tx.execute(
        "UPDATE devices
         SET authority_role = 'hub_client', paired_site_id = ?1, last_seen_at = ?2, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4",
        params![site_id, now_iso, tenant_id, device_id],
    )?;

    let masked: String = code
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let metadata = json!({
        "pairingCodeMasked": masked,
        "siteId": site_id,
        "kind": kind,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: actor_user_id,
            action: "device.pairing.claimed",
            resource_type: "device",
            resource_id: device_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(ConsumePairingCodeOutcome::Claimed(PairingCodeClaimed {
        device_id: device_id.to_string(),
        site_id,
    }))
}

pub fn revoke_authority_device_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    device_id: &str,
    actor_user_id: &str,
    keep_family_id: Option<&str>,
) -> Result<RevokeDeviceResult, AuthorityError> {
    struct DevRow {
        name: String,
        kind: String,
        authority_role: Option<String>,
        paired_site_id: Option<String>,
        is_active: bool,
        registered_by_user_id: String,
        active_user_id: Option<String>,
    }

    let existing = tx
        .query_row(
            "SELECT name, kind, authority_role, paired_site_id, is_active,
                    registered_by_user_id, active_user_id
             FROM devices
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, device_id],
            |r| {
                Ok(DevRow {
                    name: r.get(0)?,
                    kind: r.get(1)?,
                    authority_role: r.get(2)?,
                    paired_site_id: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                    registered_by_user_id: r.get(5)?,
                    active_user_id: r.get(6)?,
                })
            },
        )
        .optional()?;

    let Some(existing) = existing else {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    };
    if !existing.is_active {
        return Err(AuthorityError::DeviceNotRegistered {
            device_id: device_id.to_string(),
        });
    }

    let role = existing
        .authority_role
        .unwrap_or_else(|| infer_authority_role(&existing.kind).to_string());
    if role != "hub_client" {
        return Err(AuthorityError::DeviceNotRevokable {
            device_id: device_id.to_string(),
            role,
        });
    }

    let now_iso = now_iso_utc();
    tx.execute(
        "UPDATE devices SET is_active = 0, updated_at = ?1 WHERE tenant_id = ?2 AND id = ?3",
        params![now_iso, tenant_id, device_id],
    )?;

    // Revoke bound device sessions & expire their refresh families.
    let mut bound_stmt = tx.prepare(
        "SELECT status, refresh_family_id FROM device_sessions
         WHERE tenant_id = ?1 AND device_id = ?2",
    )?;
    let bound_rows: Vec<(String, String)> = bound_stmt
        .query_map(params![tenant_id, device_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(bound_stmt);

    let total_bound_sessions = bound_rows.len();
    let revoked_count = bound_rows.iter().filter(|(st, _)| st == "active").count();
    if revoked_count > 0 {
        tx.execute(
            "UPDATE device_sessions
             SET status = 'revoked', revoked_at = ?1, revoked_by_user_id = ?2, updated_at = ?1
             WHERE tenant_id = ?3 AND device_id = ?4 AND status = 'active'",
            params![now_iso, actor_user_id, tenant_id, device_id],
        )?;
    }
    for (_, fid) in &bound_rows {
        tx.execute(
            "UPDATE auth_refresh_families
             SET expires_at = ?1
             WHERE tenant_id = ?2 AND id = ?3",
            params![EXPIRED_EPOCH_ISO, tenant_id, fid],
        )?;
    }

    // Expire unbound live refresh families for registered_by_user_id and active_user_id.
    let mut user_ids: Vec<String> = Vec::new();
    if !existing.registered_by_user_id.is_empty() {
        user_ids.push(existing.registered_by_user_id.clone());
    }
    if let Some(ref active_uid) = existing.active_user_id
        && !active_uid.is_empty()
        && !user_ids.contains(active_uid)
    {
        user_ids.push(active_uid.clone());
    }

    let mut expired_unbound_families: usize = 0;
    for uid in &user_ids {
        let changed = if let Some(keep_fid) = keep_family_id {
            tx.execute(
                "UPDATE auth_refresh_families
                 SET expires_at = ?1
                 WHERE tenant_id = ?2 AND user_id = ?3 AND expires_at > ?4 AND id != ?5
                   AND NOT EXISTS (
                     SELECT 1 FROM device_sessions ds WHERE ds.refresh_family_id = auth_refresh_families.id
                   )",
                params![EXPIRED_EPOCH_ISO, tenant_id, uid, now_iso, keep_fid],
            )?
        } else {
            tx.execute(
                "UPDATE auth_refresh_families
                 SET expires_at = ?1
                 WHERE tenant_id = ?2 AND user_id = ?3 AND expires_at > ?4
                   AND NOT EXISTS (
                     SELECT 1 FROM device_sessions ds WHERE ds.refresh_family_id = auth_refresh_families.id
                   )",
                params![EXPIRED_EPOCH_ISO, tenant_id, uid, now_iso],
            )?
        };
        expired_unbound_families += changed;
    }

    let session_version_bumped = total_bound_sessions == 0;
    if session_version_bumped {
        tx.execute(
            "UPDATE users
             SET session_version = session_version + 1, updated_at = ?1
             WHERE tenant_id = ?2 AND id = ?3",
            params![now_iso, tenant_id, existing.registered_by_user_id],
        )?;
    }

    let before = json!({
        "name": existing.name,
        "kind": existing.kind,
        "authorityRole": role,
        "pairedSiteId": existing.paired_site_id,
        "isActive": existing.is_active,
    });
    let after = json!({ "isActive": false });
    let metadata = json!({
        "reason": "authority_hub_client_revoke",
        "registeredByUserId": existing.registered_by_user_id,
        "sessionVersionBumped": session_version_bumped,
        "revokedDeviceSessions": revoked_count,
        "expiredUnboundFamilies": expired_unbound_families,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: actor_user_id,
            action: "device.revoke",
            resource_type: "device",
            resource_id: device_id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(RevokeDeviceResult {
        success: true,
        device_id: device_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_code_hash_normalizes_hyphens_spaces_and_case() {
        let a = hash_pairing_code("t1", "abcd-2345");
        let b = hash_pairing_code("t1", " AB CD 2345 ");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn generated_pairing_code_matches_format_and_alphabet() {
        let code = generate_pairing_code();
        assert_eq!(code.len(), 9);
        assert_eq!(code.as_bytes()[4], b'-');
        for (i, b) in code.bytes().enumerate() {
            if i != 4 {
                assert!(PAIRING_ALPHABET.contains(&b));
            }
        }
    }

    #[test]
    fn pairing_code_expiry_guards_claimed_rows_and_rechecks_on_claim() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE device_pairing_codes (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                site_id TEXT NOT NULL,
                code_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                claimed_by_device_id TEXT,
                claimed_at TEXT,
                updated_at TEXT NOT NULL
             );
             CREATE TABLE devices (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                is_active INTEGER NOT NULL,
                authority_role TEXT,
                paired_site_id TEXT,
                last_seen_at TEXT,
                updated_at TEXT
             );
             INSERT INTO devices (id, tenant_id, kind, is_active) VALUES ('d1', 't1', 'hub_client', 1);
             INSERT INTO device_pairing_codes (id, tenant_id, site_id, code_hash, status, expires_at, updated_at)
             VALUES ('c1', 't1', 's1', 'unused', 'pending', '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z');",
        )
        .unwrap();

        let tx = conn.transaction().unwrap();
        let err = claim_pairing_code_in_tx(
            &tx,
            None,
            "t1",
            &ClaimablePairingCode {
                id: "c1".to_string(),
                site_id: "s1".to_string(),
                status: "pending".to_string(),
            },
            "ABCD-2345",
            "d1",
            "u1",
        )
        .unwrap_err();
        assert!(
            matches!(err, AuthorityError::PairingCodeExpired),
            "expected PairingCodeExpired, got {err:?}"
        );
        tx.rollback().unwrap();

        let hash = hash_pairing_code("t1", "ABCD-2345");
        conn.execute(
            "UPDATE device_pairing_codes SET code_hash = ?1, status = 'claimed' WHERE id = 'c1'",
            [hash],
        )
        .unwrap();
        let res = read_claimable_pairing_code(&conn, "t1", "ABCD-2345");
        assert!(matches!(res, Err(AuthorityError::PairingCodeUsed { .. })));
        let status: String = conn
            .query_row(
                "SELECT status FROM device_pairing_codes WHERE id = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "claimed");
    }
}
