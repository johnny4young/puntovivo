//! Authentication, session family, rate-limit, site-confinement, and tenant
//! settings projection queries.

use chrono::{DateTime, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::password_policy::{is_valid_password_expiration_days, normalize_password_policy};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_iso_utc};

pub const REFRESH_FAMILY_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
pub const REFRESH_ROTATION_GRACE_MS: i64 = 20 * 1_000;

pub const LOGIN_RATE_LIMIT_IP_MAX: i64 = 10;
pub const LOGIN_RATE_LIMIT_IP_WINDOW_MS: i64 = 60_000;
pub const LOGIN_RATE_LIMIT_USERNAME_MAX: i64 = 5;
pub const LOGIN_RATE_LIMIT_USERNAME_WINDOW_MS: i64 = 15 * 60_000;
pub const STAFF_PIN_RATE_LIMIT_ACTOR_MAX: i64 = 10;
pub const STAFF_PIN_RATE_LIMIT_TARGET_MAX: i64 = 5;
pub const STAFF_PIN_RATE_LIMIT_WINDOW_MS: i64 = 15 * 60_000;

const MS_PER_DAY: i64 = 86_400_000;

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: String,
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub role: String,
    pub tenant_id: String,
    pub is_active: bool,
    pub session_version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct TenantRow {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub is_active: bool,
    pub settings: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchableCashier {
    pub id: String,
    pub name: String,
    pub role: String,
    pub has_pin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteSelectionError {
    DevicePairedSiteMismatch,
    SiteHeaderRequired,
    SiteInvalid,
}

#[derive(Debug, Clone, Default)]
pub struct DeviceSiteConfinement {
    pub bound_device_id: Option<String>,
    pub paired_site_id: Option<String>,
    pub device_header_mismatch: bool,
}

#[derive(Debug, Clone)]
pub struct SiteResolution {
    pub site_id: Option<String>,
    pub bound_device_id: Option<String>,
    pub paired_site_id: Option<String>,
    pub device_header_mismatch: bool,
    pub site_selection_error: Option<SiteSelectionError>,
}

#[derive(Debug, Clone)]
pub struct RefreshFamilyGrant {
    pub family_id: String,
    pub jti: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshRotationResult {
    Rotated { family_id: String, jti: String },
    Reissued { family_id: String, jti: String },
    Reused,
    Missing,
}

#[derive(Debug, Clone)]
pub struct RateLimitExceeded {
    pub kind: &'static str,
    pub key: String,
    pub max: i64,
    pub seconds_until_reset: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PasswordChangeState {
    pub expired: bool,
    pub expires_at: Option<String>,
    pub must_change: bool,
}

pub fn find_user_by_email(conn: &Connection, email: &str) -> Result<Option<UserRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, email, name, password_hash, role, tenant_id,
                    COALESCE(is_active, 1), session_version, created_at, updated_at
             FROM users
             WHERE email = ?1
             LIMIT 1",
            params![email],
            map_user_row,
        )
        .optional()?)
}

pub fn find_user_by_id(conn: &Connection, user_id: &str) -> Result<Option<UserRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, email, name, password_hash, role, tenant_id,
                    COALESCE(is_active, 1), session_version, created_at, updated_at
             FROM users
             WHERE id = ?1
             LIMIT 1",
            params![user_id],
            map_user_row,
        )
        .optional()?)
}

fn map_user_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserRow> {
    Ok(UserRow {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        password_hash: row.get(3)?,
        role: row.get(4)?,
        tenant_id: row.get(5)?,
        is_active: row.get::<_, i64>(6)? != 0,
        session_version: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

pub fn find_user_created_at(
    conn: &Connection,
    user_id: &str,
    tenant_id: &str,
) -> Result<Option<String>, DbError> {
    let mut stmt = conn
        .prepare_cached("SELECT created_at FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1")?;
    Ok(stmt
        .query_row(params![user_id, tenant_id], |r| r.get(0))
        .optional()?)
}

pub fn find_tenant_by_id(conn: &Connection, tenant_id: &str) -> Result<Option<TenantRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, name, slug, COALESCE(is_active, 1), settings, created_at, updated_at
             FROM tenants
             WHERE id = ?1
             LIMIT 1",
            params![tenant_id],
            |row| {
                Ok(TenantRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    slug: row.get(2)?,
                    is_active: row.get::<_, i64>(3)? != 0,
                    settings: row.get(4)?,
                    created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            },
        )
        .optional()?)
}

pub fn update_user_password_hash(
    conn: &Connection,
    user_id: &str,
    new_hash: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE id = ?3",
        params![new_hash, updated_at, user_id],
    )?;
    Ok(())
}

/// Verifies that the JWT claims match the live user + active tenant + session_version,
/// returning `users.created_at` so callers can evaluate password expiry without a second lookup.
pub fn verify_live_user_claims_with_created_at(
    conn: &Connection,
    user_id: &str,
    tenant_id: &str,
    email: &str,
    role: &str,
    session_version: i64,
) -> Result<Option<String>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT u.email, u.role, u.tenant_id, COALESCE(u.is_active, 1), u.session_version,
                COALESCE(t.is_active, 1), u.created_at
         FROM users u
         INNER JOIN tenants t ON u.tenant_id = t.id
         WHERE u.id = ?1
         LIMIT 1",
    )?;
    let row: Option<(String, String, String, i64, i64, i64, String)> = stmt
        .query_row(params![user_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;
    let Some((db_email, db_role, db_tenant_id, user_active, db_sv, tenant_active, created_at)) =
        row
    else {
        return Ok(None);
    };
    if user_active != 0
        && tenant_active != 0
        && db_tenant_id == tenant_id
        && db_email == email
        && db_role == role
        && db_sv == session_version
    {
        Ok(Some(created_at))
    } else {
        Ok(None)
    }
}

/// Verifies that the JWT claims match the live user + active tenant + session_version.
pub fn verify_live_user_claims(
    conn: &Connection,
    user_id: &str,
    tenant_id: &str,
    email: &str,
    role: &str,
    session_version: i64,
) -> Result<bool, DbError> {
    Ok(verify_live_user_claims_with_created_at(
        conn,
        user_id,
        tenant_id,
        email,
        role,
        session_version,
    )?
    .is_some())
}

/// Mirrors `isAccessFamilyActive` in `services/devices/deviceSessions.ts`.
pub fn is_access_family_active(
    conn: &Connection,
    family_id: &str,
    tenant_id: &str,
    user_id: &str,
    now_iso: &str,
) -> Result<bool, DbError> {
    struct AccessFamilyRow {
        tenant_id: String,
        user_id: String,
        expires_at: String,
        binding_status: Option<String>,
        device_active: Option<i64>,
    }
    let mut stmt = conn.prepare_cached(
        "SELECT f.tenant_id, f.user_id, f.expires_at, ds.status, d.is_active
         FROM auth_refresh_families f
         LEFT JOIN device_sessions ds ON ds.refresh_family_id = f.id
         LEFT JOIN devices d ON d.id = ds.device_id
         WHERE f.id = ?1
         LIMIT 1",
    )?;
    let row = stmt
        .query_row(params![family_id], |r| {
            Ok(AccessFamilyRow {
                tenant_id: r.get(0)?,
                user_id: r.get(1)?,
                expires_at: r.get(2)?,
                binding_status: r.get(3)?,
                device_active: r.get(4)?,
            })
        })
        .optional()?;
    let Some(row) = row else {
        return Ok(false);
    };
    if row.tenant_id != tenant_id || row.user_id != user_id || row.expires_at.as_str() <= now_iso {
        return Ok(false);
    }
    match row.binding_status {
        None => Ok(true),
        Some(status) => Ok(status == "active" && row.device_active == Some(1)),
    }
}

pub fn is_refresh_family_revoked_by_device(
    conn: &Connection,
    family_id: &str,
) -> Result<bool, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT ds.status, COALESCE(d.is_active, 0)
         FROM device_sessions ds
         INNER JOIN devices d ON ds.device_id = d.id
         WHERE ds.refresh_family_id = ?1
         LIMIT 1",
    )?;
    let row: Option<(String, i64)> = stmt
        .query_row(params![family_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(match row {
        None => false,
        Some((status, device_active)) => status != "active" || device_active == 0,
    })
}

pub fn is_live_refresh_family(
    conn: &Connection,
    family_id: &str,
    tenant_id: &str,
    user_id: &str,
    now_iso: &str,
) -> Result<bool, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM auth_refresh_families
         WHERE id = ?1 AND tenant_id = ?2 AND user_id = ?3 AND expires_at > ?4
         LIMIT 1",
    )?;
    let row: Option<String> = stmt
        .query_row(params![family_id, tenant_id, user_id, now_iso], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(row.is_some())
}

pub fn find_active_device(
    conn: &Connection,
    tenant_id: &str,
    device_id: &str,
) -> Result<Option<String>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id FROM devices
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
            params![device_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn bind_device_session(
    conn: &Connection,
    tenant_id: &str,
    device_id: &str,
    user_id: &str,
    refresh_family_id: &str,
) -> Result<bool, DbError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM auth_refresh_families
             WHERE id = ?1 AND tenant_id = ?2 AND user_id = ?3
             LIMIT 1",
            params![refresh_family_id, tenant_id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Ok(false);
    }
    let now_iso = now_iso_utc();
    conn.execute(
        "INSERT INTO device_sessions (
            id, tenant_id, device_id, user_id, refresh_family_id, status,
            revoked_at, revoked_by_user_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', NULL, NULL, ?6, ?6)
         ON CONFLICT(refresh_family_id) DO UPDATE SET
            device_id = excluded.device_id,
            user_id = excluded.user_id,
            status = 'active',
            revoked_at = NULL,
            revoked_by_user_id = NULL,
            updated_at = excluded.updated_at",
        params![
            nanoid_21(),
            tenant_id,
            device_id,
            user_id,
            refresh_family_id,
            now_iso
        ],
    )?;
    Ok(true)
}

pub fn resolve_device_site_confinement(
    conn: &Connection,
    tenant_id: &str,
    family_id: Option<&str>,
    device_id: Option<&str>,
) -> Result<DeviceSiteConfinement, DbError> {
    let mut bound_device_id: Option<String> = None;

    if let Some(fid) = family_id {
        let mut stmt = conn.prepare_cached(
            "SELECT d.id,
                    CASE WHEN COALESCE(d.authority_role, d.kind) = 'hub_client'
                         THEN d.paired_site_id END
             FROM device_sessions ds
             INNER JOIN devices d ON ds.device_id = d.id
             WHERE ds.refresh_family_id = ?1
               AND ds.tenant_id = ?2
               AND ds.status = 'active'
               AND d.tenant_id = ?2
               AND d.is_active = 1
             LIMIT 1",
        )?;
        let bound: Option<(String, Option<String>)> = stmt
            .query_row(params![fid, tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((dev_id, paired_site)) = bound {
            bound_device_id = Some(dev_id.clone());
            if let Some(paired) = paired_site {
                let mismatch = device_id.is_some_and(|header_dev| header_dev != dev_id);
                return Ok(DeviceSiteConfinement {
                    bound_device_id,
                    paired_site_id: Some(paired),
                    device_header_mismatch: mismatch,
                });
            }
        }
    }

    let paired_site_id = if let Some(dev_id) = device_id {
        let mut stmt = conn.prepare_cached(
            "SELECT CASE WHEN COALESCE(authority_role, kind) = 'hub_client'
                         THEN paired_site_id END
             FROM devices
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
        )?;
        stmt.query_row(params![dev_id, tenant_id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()?
        .flatten()
    } else {
        None
    };

    Ok(DeviceSiteConfinement {
        bound_device_id,
        paired_site_id,
        device_header_mismatch: false,
    })
}

/// Mirrors `createContext` site selection rules in `packages/server/src/trpc/context.ts`.
pub fn resolve_site_selection(
    conn: &Connection,
    tenant_id: &str,
    requested_site_id: Option<&str>,
    family_id: Option<&str>,
    device_id: Option<&str>,
) -> Result<SiteResolution, DbError> {
    let confinement = resolve_device_site_confinement(conn, tenant_id, family_id, device_id)?;

    if confinement.device_header_mismatch {
        return Ok(SiteResolution {
            site_id: None,
            bound_device_id: confinement.bound_device_id,
            paired_site_id: confinement.paired_site_id,
            device_header_mismatch: true,
            site_selection_error: Some(SiteSelectionError::DevicePairedSiteMismatch),
        });
    }

    if let Some(ref paired) = confinement.paired_site_id {
        if let Some(req_site) = requested_site_id
            && req_site != paired
        {
            return Ok(SiteResolution {
                site_id: None,
                bound_device_id: confinement.bound_device_id,
                paired_site_id: confinement.paired_site_id,
                device_header_mismatch: false,
                site_selection_error: Some(SiteSelectionError::DevicePairedSiteMismatch),
            });
        }
        let valid = crate::is_active_tenant_site(conn, tenant_id, paired)?;
        return Ok(SiteResolution {
            site_id: if valid { Some(paired.clone()) } else { None },
            bound_device_id: confinement.bound_device_id,
            paired_site_id: confinement.paired_site_id,
            device_header_mismatch: false,
            site_selection_error: if valid {
                None
            } else {
                Some(SiteSelectionError::SiteInvalid)
            },
        });
    }

    if let Some(req_site) = requested_site_id {
        let valid = crate::is_active_tenant_site(conn, tenant_id, req_site)?;
        return Ok(SiteResolution {
            site_id: if valid {
                Some(req_site.to_string())
            } else {
                None
            },
            bound_device_id: confinement.bound_device_id,
            paired_site_id: None,
            device_header_mismatch: false,
            site_selection_error: if valid {
                None
            } else {
                Some(SiteSelectionError::SiteInvalid)
            },
        });
    }

    let mut stmt = conn.prepare_cached(
        "SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1 ORDER BY name ASC LIMIT 2",
    )?;
    let active_sites: Vec<String> = stmt
        .query_map(params![tenant_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let (site_id, err) = match active_sites.len() {
        1 => (Some(active_sites[0].clone()), None),
        n if n > 1 => (None, Some(SiteSelectionError::SiteHeaderRequired)),
        _ => (None, None),
    };

    Ok(SiteResolution {
        site_id,
        bound_device_id: confinement.bound_device_id,
        paired_site_id: None,
        device_header_mismatch: false,
        site_selection_error: err,
    })
}

pub fn create_refresh_family(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    now_ms: i64,
) -> Result<RefreshFamilyGrant, DbError> {
    let grant = RefreshFamilyGrant {
        family_id: nanoid_21(),
        jti: nanoid_21(),
    };
    let issued_at = epoch_ms_to_iso_utc(now_ms);
    let expires_at = epoch_ms_to_iso_utc(now_ms + REFRESH_FAMILY_TTL_MS);
    conn.execute(
        "INSERT INTO auth_refresh_families (
            id, tenant_id, user_id, current_jti, previous_jti, issued_at, last_rotated_at, expires_at
         ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5, ?6)",
        params![
            grant.family_id,
            tenant_id,
            user_id,
            grant.jti,
            issued_at,
            expires_at
        ],
    )?;
    Ok(grant)
}

pub fn prune_expired_refresh_families(conn: &Connection, now_ms: i64) -> Result<usize, DbError> {
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    let deleted = conn.execute(
        "DELETE FROM auth_refresh_families
         WHERE expires_at < ?1
           AND NOT EXISTS (
               SELECT 1 FROM device_sessions
               WHERE device_sessions.refresh_family_id = auth_refresh_families.id
                 AND device_sessions.status = 'revoked'
           )",
        params![now_iso],
    )?;
    Ok(deleted)
}

/// Atomic refresh-token family rotation with 20 s concurrent grace window and
/// replay detection (revokes family + bumps `users.session_version`).
pub fn rotate_refresh_family(
    conn: &mut Connection,
    family_id: &str,
    presented_jti: &str,
    user_id: &str,
    now_ms: i64,
) -> Result<RefreshRotationResult, DbError> {
    let next_jti = nanoid_21();
    let at_iso = epoch_ms_to_iso_utc(now_ms);
    let next_expires = epoch_ms_to_iso_utc(now_ms + REFRESH_FAMILY_TTL_MS);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let updated = tx.execute(
        "UPDATE auth_refresh_families
         SET current_jti = ?1,
             previous_jti = ?2,
             last_rotated_at = ?3,
             expires_at = ?4
         WHERE id = ?5
           AND user_id = ?6
           AND current_jti = ?2
           AND expires_at > ?3",
        params![
            next_jti,
            presented_jti,
            at_iso,
            next_expires,
            family_id,
            user_id
        ],
    )?;

    if updated == 1 {
        tx.commit()?;
        return Ok(RefreshRotationResult::Rotated {
            family_id: family_id.to_string(),
            jti: next_jti,
        });
    }

    let family: Option<(String, String, Option<String>, String, String)> = tx
        .query_row(
            "SELECT user_id, current_jti, previous_jti, last_rotated_at, expires_at
             FROM auth_refresh_families
             WHERE id = ?1
             LIMIT 1",
            params![family_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    let Some((db_user, current_jti, previous_jti, last_rotated_at, expires_at)) = family else {
        tx.commit()?;
        return Ok(RefreshRotationResult::Missing);
    };

    if db_user != user_id || expires_at.as_str() <= at_iso.as_str() {
        tx.commit()?;
        return Ok(RefreshRotationResult::Missing);
    }

    if previous_jti.as_deref() == Some(presented_jti)
        && let Some(last_rotated_ms) = parse_stored_timestamp_ms(&last_rotated_at)
        && now_ms - last_rotated_ms <= REFRESH_ROTATION_GRACE_MS
    {
        tx.commit()?;
        return Ok(RefreshRotationResult::Reissued {
            family_id: family_id.to_string(),
            jti: current_jti,
        });
    }

    // Stale jti outside grace window => replay detected; revoke and invalidate all sessions.
    tx.execute(
        "DELETE FROM auth_refresh_families WHERE id = ?1",
        params![family_id],
    )?;
    tx.execute(
        "UPDATE users SET session_version = session_version + 1 WHERE id = ?1",
        params![user_id],
    )?;
    tx.commit()?;
    Ok(RefreshRotationResult::Reused)
}

pub fn has_active_resumed_drafts(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
) -> Result<bool, DbError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sales
             WHERE tenant_id = ?1
               AND status = 'draft'
               AND suspended_at IS NULL
               AND resumed_by = ?2
             LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Logs out a user without active resumed drafts in a single `BEGIN IMMEDIATE` transaction.
pub fn logout_user_without_drafts(
    conn: &mut Connection,
    tenant_id: &str,
    user_id: &str,
    now_iso: &str,
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE devices
         SET active_user_id = NULL,
             identity_version = identity_version + 1,
             updated_at = ?1
         WHERE tenant_id = ?2 AND active_user_id = ?3 AND is_active = 1",
        params![now_iso, tenant_id, user_id],
    )?;
    tx.execute(
        "UPDATE users
         SET session_version = session_version + 1
         WHERE id = ?1 AND tenant_id = ?2",
        params![user_id, tenant_id],
    )?;
    tx.execute(
        "DELETE FROM auth_refresh_families WHERE user_id = ?1",
        params![user_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn list_switchable_cashiers(
    conn: &Connection,
    tenant_id: &str,
    actor_user_id: &str,
) -> Result<Vec<SwitchableCashier>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, role, staff_pin_hash
         FROM users
         WHERE tenant_id = ?1
           AND role = 'cashier'
           AND is_active = 1
           AND id <> ?2
         ORDER BY name ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, actor_user_id], |r| {
            let pin_hash: Option<String> = r.get(3)?;
            Ok(SwitchableCashier {
                id: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
                has_pin: pin_hash.is_some(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn login_attempts_table_exists(conn: &Connection) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'login_attempts' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

type FallbackLoginBucketMap = std::collections::HashMap<String, (i64, i64, i64)>;

fn fallback_login_buckets() -> &'static std::sync::Mutex<FallbackLoginBucketMap> {
    static BUCKETS: std::sync::OnceLock<std::sync::Mutex<FallbackLoginBucketMap>> =
        std::sync::OnceLock::new();
    BUCKETS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn read_bucket(
    conn: &Connection,
    kind: &str,
    key: &str,
    now_ms: i64,
) -> Result<Option<(i64, i64, i64)>, DbError> {
    if !login_attempts_table_exists(conn)? {
        let map_key = format!("{kind}:{key}");
        let mut map = fallback_login_buckets()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, &mut (_, _, exp)| exp > now_ms);
        return Ok(map.get(&map_key).copied());
    }
    let row: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT count, first_at, expires_at
             FROM login_attempts
             WHERE kind = ?1 AND key = ?2
             LIMIT 1",
            params![kind, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((count, first_at, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at <= now_ms {
        conn.execute(
            "DELETE FROM login_attempts WHERE kind = ?1 AND key = ?2 AND expires_at <= ?3",
            params![kind, key, now_ms],
        )?;
        return Ok(None);
    }
    Ok(Some((count, first_at, expires_at)))
}

pub fn check_login_ip(
    conn: &Connection,
    ip: &str,
    now_ms: i64,
) -> Result<Option<RateLimitExceeded>, DbError> {
    if let Some((count, _, expires_at)) = read_bucket(conn, "ip", ip, now_ms)?
        && count >= LOGIN_RATE_LIMIT_IP_MAX
    {
        let secs = ((expires_at - now_ms + 999) / 1000).max(1);
        return Ok(Some(RateLimitExceeded {
            kind: "ip",
            key: ip.to_string(),
            max: LOGIN_RATE_LIMIT_IP_MAX,
            seconds_until_reset: secs,
        }));
    }
    Ok(None)
}

pub fn check_login_username(
    conn: &Connection,
    email: &str,
    now_ms: i64,
) -> Result<Option<RateLimitExceeded>, DbError> {
    let key = normalize_email(email);
    if let Some((count, _, expires_at)) = read_bucket(conn, "username", &key, now_ms)?
        && count >= LOGIN_RATE_LIMIT_USERNAME_MAX
    {
        let secs = ((expires_at - now_ms + 999) / 1000).max(1);
        return Ok(Some(RateLimitExceeded {
            kind: "username",
            key,
            max: LOGIN_RATE_LIMIT_USERNAME_MAX,
            seconds_until_reset: secs,
        }));
    }
    Ok(None)
}

fn increment_login_bucket(
    conn: &Connection,
    kind: &str,
    key: &str,
    window_ms: i64,
    now_ms: i64,
) -> Result<(), DbError> {
    let synthetic_id = format!("{kind}:{key}");
    let expires_at = now_ms + window_ms;
    if !login_attempts_table_exists(conn)? {
        let mut map = fallback_login_buckets()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, &mut (_, _, exp)| exp > now_ms);
        if map.len() >= 4096 && !map.contains_key(&synthetic_id) {
            map.clear();
        }
        map.entry(synthetic_id)
            .and_modify(|entry| {
                if entry.2 <= now_ms {
                    *entry = (1, now_ms, expires_at);
                } else {
                    entry.0 += 1;
                }
            })
            .or_insert((1, now_ms, expires_at));
        return Ok(());
    }
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    conn.execute(
        "INSERT INTO login_attempts (id, kind, key, count, first_at, expires_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?6)
         ON CONFLICT(kind, key) DO UPDATE SET
            count = CASE WHEN login_attempts.expires_at <= ?4 THEN 1 ELSE login_attempts.count + 1 END,
            first_at = CASE WHEN login_attempts.expires_at <= ?4 THEN ?4 ELSE login_attempts.first_at END,
            expires_at = CASE WHEN login_attempts.expires_at <= ?4 THEN ?5 ELSE login_attempts.expires_at END,
            updated_at = ?6",
        params![synthetic_id, kind, key, now_ms, expires_at, now_iso],
    )?;
    Ok(())
}

pub fn register_login_failure(
    conn: &Connection,
    ip: &str,
    email: &str,
    now_ms: i64,
) -> Result<(), DbError> {
    increment_login_bucket(conn, "ip", ip, LOGIN_RATE_LIMIT_IP_WINDOW_MS, now_ms)?;
    increment_login_bucket(
        conn,
        "username",
        &normalize_email(email),
        LOGIN_RATE_LIMIT_USERNAME_WINDOW_MS,
        now_ms,
    )?;
    Ok(())
}

pub fn register_login_success(conn: &Connection, email: &str) -> Result<(), DbError> {
    let key = normalize_email(email);
    if !login_attempts_table_exists(conn)? {
        let mut map = fallback_login_buckets()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(&format!("username:{key}"));
        return Ok(());
    }
    conn.execute(
        "DELETE FROM login_attempts WHERE kind = 'username' AND key = ?1",
        params![key],
    )?;
    Ok(())
}

fn staff_pin_bucket_key(tenant_id: &str, user_id: &str) -> String {
    format!("{tenant_id}:{user_id}")
}

/// Checks actor-aggregate and target-specific PIN rate limits, matching `checkStaffPin`.
pub fn check_staff_pin(
    conn: &Connection,
    tenant_id: &str,
    actor_user_id: &str,
    target_user_id: &str,
    now_ms: i64,
) -> Result<Option<RateLimitExceeded>, DbError> {
    let actor_key = staff_pin_bucket_key(tenant_id, actor_user_id);
    if let Some((count, _, expires_at)) = read_bucket(conn, "staff_pin_actor", &actor_key, now_ms)?
        && count >= STAFF_PIN_RATE_LIMIT_ACTOR_MAX
    {
        let secs = ((expires_at - now_ms + 999) / 1000).max(1);
        return Ok(Some(RateLimitExceeded {
            kind: "staff_pin_actor",
            key: actor_key,
            max: STAFF_PIN_RATE_LIMIT_ACTOR_MAX,
            seconds_until_reset: secs,
        }));
    }
    let target_key = staff_pin_bucket_key(tenant_id, target_user_id);
    if let Some((count, _, expires_at)) =
        read_bucket(conn, "staff_pin_target", &target_key, now_ms)?
        && count >= STAFF_PIN_RATE_LIMIT_TARGET_MAX
    {
        let secs = ((expires_at - now_ms + 999) / 1000).max(1);
        return Ok(Some(RateLimitExceeded {
            kind: "staff_pin_target",
            key: target_key,
            max: STAFF_PIN_RATE_LIMIT_TARGET_MAX,
            seconds_until_reset: secs,
        }));
    }
    Ok(None)
}

pub fn register_staff_pin_failure(
    conn: &Connection,
    tenant_id: &str,
    actor_user_id: &str,
    target_user_id: &str,
    now_ms: i64,
) -> Result<(), DbError> {
    let actor_key = staff_pin_bucket_key(tenant_id, actor_user_id);
    let target_key = staff_pin_bucket_key(tenant_id, target_user_id);
    increment_login_bucket(
        conn,
        "staff_pin_actor",
        &actor_key,
        STAFF_PIN_RATE_LIMIT_WINDOW_MS,
        now_ms,
    )?;
    increment_login_bucket(
        conn,
        "staff_pin_target",
        &target_key,
        STAFF_PIN_RATE_LIMIT_WINDOW_MS,
        now_ms,
    )?;
    Ok(())
}

pub fn register_staff_pin_success(
    conn: &Connection,
    tenant_id: &str,
    target_user_id: &str,
) -> Result<(), DbError> {
    let target_key = staff_pin_bucket_key(tenant_id, target_user_id);
    if !login_attempts_table_exists(conn)? {
        let mut map = fallback_login_buckets()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.remove(&format!("staff_pin_target:{target_key}"));
        return Ok(());
    }
    conn.execute(
        "DELETE FROM login_attempts WHERE kind = 'staff_pin_target' AND key = ?1",
        params![target_key],
    )?;
    Ok(())
}

/// Resolves the owning `site_id` of a record for paired-terminal confinement,
/// mirroring `RECORD_SITE_GUARDS` in `trpc/middleware/pairedRecordSite.ts`.
pub fn resolve_record_site_for_paired_guard(
    conn: &Connection,
    tenant_id: &str,
    table_kind: &str,
    record_id: &str,
) -> Result<Option<String>, DbError> {
    let id = record_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let sql = match table_kind {
        "sales" => {
            "SELECT COALESCE(cs.site_id, rs.site_id)
             FROM sales s
             LEFT JOIN cash_sessions cs
               ON cs.id = s.cash_session_id AND cs.tenant_id = s.tenant_id
             LEFT JOIN restaurant_checks rc
               ON rc.sale_id = s.id AND rc.tenant_id = s.tenant_id
             LEFT JOIN restaurant_services rs
               ON rs.id = rc.service_id AND rs.tenant_id = s.tenant_id
             WHERE s.id = ?1 AND s.tenant_id = ?2
             LIMIT 1"
        }
        "cash_sessions" => {
            "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "kds_orders" => "SELECT site_id FROM kds_orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "purchases" => "SELECT site_id FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "orders" => "SELECT site_id FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "inventory_movements" => {
            "SELECT site_id FROM inventory_movements WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "inventory_count_sessions" => {
            "SELECT site_id FROM inventory_count_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "price_suggestions" => {
            "SELECT site_id FROM price_suggestions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "promotions" => "SELECT site_id FROM promotions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "sequentials" => "SELECT site_id FROM sequentials WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "restaurant_tables" => {
            "SELECT site_id FROM restaurant_tables WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "quotations" => "SELECT site_id FROM quotations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        "manager_approval_requests" => {
            "SELECT site_id FROM manager_approval_requests WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "register_incidents" => {
            "SELECT site_id FROM register_incidents WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "cash_session_handoffs" => {
            "SELECT site_id FROM cash_session_handoffs WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "fiscal_numbering_resolutions" => {
            "SELECT site_id FROM fiscal_numbering_resolutions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "inventory_lots" => {
            "SELECT site_id FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "inventory_transformations" => {
            "SELECT site_id FROM inventory_transformations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "inventory_transformation_recipes" => {
            "SELECT site_id FROM inventory_transformation_recipes WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "scheduled_shifts" => {
            "SELECT site_id FROM scheduled_shifts WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "employee_shifts" => {
            "SELECT site_id FROM employee_shifts WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "employee_schedule_plans" => {
            "SELECT site_id FROM employee_schedule_plans WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "site_peripherals" => {
            "SELECT site_id FROM site_peripherals WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "pharmacy_professional_authorizations" => {
            "SELECT site_id FROM pharmacy_professional_authorizations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "pharmacy_fne_authorizations" => {
            "SELECT site_id FROM pharmacy_fne_authorizations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"
        }
        "hardware_outbox" => {
            "SELECT sp.site_id
             FROM hardware_outbox ho
             INNER JOIN site_peripherals sp
                ON sp.id = ho.peripheral_id AND sp.tenant_id = ?2
             WHERE ho.id = ?1 AND ho.tenant_id = ?2
             LIMIT 1"
        }
        "payment_outbox" => {
            "SELECT CASE WHEN json_type(payload, '$.siteId') = 'text'
                         THEN json_extract(payload, '$.siteId') END
             FROM payment_outbox
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1"
        }
        _ => return Ok(None),
    };
    let site_id: Option<Option<String>> = conn
        .query_row(sql, params![id, tenant_id], |r| r.get(0))
        .optional()?;
    Ok(site_id.flatten())
}

fn parse_stored_timestamp_ms(value: &str) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return Some(naive.and_utc().timestamp_millis());
    }
    None
}

/// Mirrors `resolvePasswordChangeStateSync` in `services/password-policy.ts`.
pub fn resolve_password_change_state(
    conn: &Connection,
    user_id: &str,
    tenant_id: &str,
    auth_method: Option<&str>,
    user_created_at: Option<&str>,
    now_ms: i64,
) -> Result<PasswordChangeState, DbError> {
    if auth_method == Some("staff_pin") {
        return Ok(PasswordChangeState::default());
    }
    let mut policy_stmt = conn.prepare_cached(
        "SELECT
            CASE WHEN json_type(settings, '$.passwordPolicy.expirationDays') = 'integer'
                 THEN json_extract(settings, '$.passwordPolicy.expirationDays') END,
            json_extract(settings, '$.passwordPolicy.requireChangeAfterAdminSet'),
            CASE WHEN json_type(settings, '$.passwordExpirationStartedAt') = 'text'
                 THEN json_extract(settings, '$.passwordExpirationStartedAt') END
         FROM tenants
         WHERE id = ?1
         LIMIT 1",
    )?;
    let enforcement: Option<(Option<i64>, Option<i64>, Option<String>)> = policy_stmt
        .query_row(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((raw_exp_days, raw_require_change, started_at)) = enforcement else {
        return Ok(PasswordChangeState::default());
    };
    let expiration_days = raw_exp_days.filter(|&d| is_valid_password_expiration_days(d));
    let require_change_after_admin_set = raw_require_change == Some(1);
    if expiration_days.is_none() && !require_change_after_admin_set {
        return Ok(PasswordChangeState::default());
    }

    let mut meta_stmt = conn.prepare_cached(
        "SELECT password_changed_at, COALESCE(must_change_password, 0)
         FROM user_password_metadata
         WHERE user_id = ?1 AND tenant_id = ?2
         LIMIT 1",
    )?;
    let metadata: Option<(Option<String>, i64)> = meta_stmt
        .query_row(params![user_id, tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;

    let (pwd_changed_at, must_change_flag) = match metadata {
        Some((changed, must_change)) => (changed, must_change != 0),
        None => (None, false),
    };

    let (expired, expires_at) = if let Some(days) = expiration_days {
        let base_str = pwd_changed_at.as_deref().or(user_created_at);
        if let Some(changed_ms) = base_str.and_then(parse_stored_timestamp_ms) {
            let started_ms = started_at.as_deref().and_then(parse_stored_timestamp_ms);
            let base_ms = started_ms.map_or(changed_ms, |s| changed_ms.max(s));
            let exp_ms = base_ms + days * MS_PER_DAY;
            (now_ms >= exp_ms, Some(epoch_ms_to_iso_utc(exp_ms)))
        } else {
            (false, None)
        }
    } else {
        (false, None)
    };

    Ok(PasswordChangeState {
        expired,
        expires_at,
        must_change: require_change_after_admin_set && must_change_flag,
    })
}

/// Allowlist projection mirroring `services/tenant-settings-projection.ts`.
/// Ensures payment credentials and private settings never leak over `auth.me`.
pub fn project_tenant_settings_for_client(raw_settings: Option<&str>) -> Value {
    let Some(raw) = raw_settings else {
        return Value::Object(Map::new());
    };
    let Ok(Value::Object(source)) = serde_json::from_str::<Value>(raw) else {
        return Value::Object(Map::new());
    };

    let mut projected = Map::new();
    for key in ["taxRate", "businessType", "logo", "theme"] {
        if let Some(v) = source.get(key) {
            projected.insert(key.to_string(), v.clone());
        }
    }

    if let Some(Value::Object(rest)) = source.get("restaurant")
        && let Some(rate) = rest.get("serviceChargeRate")
    {
        let mut obj = Map::new();
        obj.insert("serviceChargeRate".to_string(), rate.clone());
        projected.insert("restaurant".to_string(), Value::Object(obj));
    }

    if let Some(Value::Object(cc)) = source.get("cashClose")
        && let Some(Value::Bool(blind)) = cc.get("blindClose")
    {
        let mut obj = Map::new();
        obj.insert("blindClose".to_string(), Value::Bool(*blind));
        if let Some(step) = cc.get("cashRoundingStep") {
            let valid_step = match step {
                Value::Null => true,
                Value::Number(n) => matches!(n.as_i64(), Some(50 | 100 | 500 | 1000)),
                _ => false,
            };
            if valid_step {
                obj.insert("cashRoundingStep".to_string(), step.clone());
            }
        }
        if let Some(Value::Bool(allow)) = cc.get("allowManagersProfitInDayClose") {
            obj.insert(
                "allowManagersProfitInDayClose".to_string(),
                Value::Bool(*allow),
            );
        }
        projected.insert("cashClose".to_string(), Value::Object(obj));
    }

    if let Some(Value::Object(disc)) = source.get("discount")
        && let Some(Value::Array(tiers)) = disc.get("expiryTiers")
        && tiers.iter().all(|t| {
            t.as_object().is_some_and(|m| {
                m.get("maxDays")
                    .and_then(Value::as_f64)
                    .is_some_and(f64::is_finite)
                    && m.get("pct")
                        .and_then(Value::as_f64)
                        .is_some_and(f64::is_finite)
            })
        })
    {
        let mut obj = Map::new();
        obj.insert("expiryTiers".to_string(), Value::Array(tiers.clone()));
        projected.insert("discount".to_string(), Value::Object(obj));
    }

    const SWITCHABLE_ZONES: &[&str] = &[
        "quick-keys",
        "weight-value",
        "credit",
        "promos-parked",
        "pharmacy-lot",
        "units-cut",
        "quote-delivery",
        "tables",
        "tip-split",
    ];
    if let Some(Value::Object(zones)) = source.get("registerZones") {
        let mut clean = Map::new();
        for &zone in SWITCHABLE_ZONES {
            if let Some(Value::Bool(b)) = zones.get(zone) {
                clean.insert(zone.to_string(), Value::Bool(*b));
            }
        }
        if !clean.is_empty() {
            projected.insert("registerZones".to_string(), Value::Object(clean));
        }
    }

    if let Some(raw @ Value::Object(_)) = source.get("passwordPolicy") {
        projected.insert(
            "passwordPolicy".to_string(),
            serde_json::json!(normalize_password_policy(Some(raw))),
        );
    }

    Value::Object(projected)
}

/// Returns true when the tenant has at least one active site other than `paired_site_id`.
pub fn has_other_active_site(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM sites
             WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2
             LIMIT 1",
            params![tenant_id, paired_site_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_settings_projection_strips_payment_secrets() {
        let raw = r#"{
            "taxRate": 19,
            "businessType": "retail",
            "payments": { "wompi": { "credentials": { "privateKey": "prv_live_secret" } } },
            "cashClose": { "blindClose": true, "cashRoundingStep": 100, "extra": "drop" },
            "registerZones": { "quick-keys": false, "command-bar": false, "unknown": true }
        }"#;
        let out = project_tenant_settings_for_client(Some(raw));
        let obj = out.as_object().unwrap();
        assert!(!obj.contains_key("payments"));
        assert_eq!(obj.get("taxRate").and_then(Value::as_i64), Some(19));
        let zones = obj.get("registerZones").unwrap().as_object().unwrap();
        assert_eq!(
            zones.get("quick-keys").and_then(Value::as_bool),
            Some(false)
        );
        assert!(!zones.contains_key("command-bar"));
        assert!(!zones.contains_key("unknown"));
    }
}
