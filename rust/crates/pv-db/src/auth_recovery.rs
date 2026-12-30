//! Identity-change draft parking, staff switching, password change, device
//! registration, and account recovery code persistence matching:
//! - `packages/server/src/trpc/routers/auth/mutations.ts`
//! - `packages/server/src/trpc/routers/auth/recovery.ts`
//! - `packages/server/src/security/accountRecovery.ts`
//! - `packages/server/src/services/devices/devicesService.ts`
//! - `packages/server/src/application/sales/parkDraftsForIdentityChange.ts`

use std::collections::HashSet;

use rand::Rng;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::auth::{RefreshFamilyGrant, UserRow, bind_device_session, create_refresh_family};
use crate::authority::{
    AuthorityError, ClaimablePairingCode, claim_pairing_code_in_tx, infer_authority_role,
};
use crate::companies::read_tenant_settings_json;
use crate::idempotency::{TxIdempotencyGuard, complete_command_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

/// Crockford base32 without I, L, O or U so handwritten codes survive retyping.
pub const RECOVERY_CODE_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const RECOVERY_CODE_GROUPS: usize = 4;
pub const RECOVERY_CODE_GROUP_LENGTH: usize = 5;
pub const RECOVERY_CODE_BATCH_SIZE: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityChangeReason {
    Logout,
    PasswordChange,
    StaffSwitch,
    DeviceRebind,
}

impl IdentityChangeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Logout => "logout",
            Self::PasswordChange => "password_change",
            Self::StaffSwitch => "staff_switch",
            Self::DeviceRebind => "device_rebind",
        }
    }
}

/// Parks every unsuspended draft explicitly claimed by `actor_id` inside the
/// caller's IMMEDIATE transaction. Mirrors `parkDraftsForIdentityChange`.
pub fn park_drafts_for_identity_change_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    reason: IdentityChangeReason,
    device_id: Option<&str>,
    now_iso: &str,
) -> Result<Vec<String>, DbError> {
    struct ActiveDraft {
        id: String,
        status: String,
        suspended_by: Option<String>,
        suspended_label: Option<String>,
        resumed_by: Option<String>,
        resumed_device_id: Option<String>,
        table_id: Option<String>,
        sync_version: i64,
    }

    let device_scoped = matches!(
        reason,
        IdentityChangeReason::StaffSwitch | IdentityChangeReason::DeviceRebind
    );

    let drafts: Vec<ActiveDraft> = if device_scoped {
        let Some(dev_id) = device_id else {
            return Ok(Vec::new());
        };
        let mut stmt = tx.prepare(
            "SELECT id, status, suspended_by, suspended_label, resumed_by, resumed_device_id,
                    table_id, COALESCE(sync_version, 0)
             FROM sales
             WHERE tenant_id = ?1
               AND status = 'draft'
               AND suspended_at IS NULL
               AND resumed_by = ?2
               AND resumed_device_id = ?3",
        )?;
        stmt.query_map(params![tenant_id, actor_id, dev_id], |r| {
            Ok(ActiveDraft {
                id: r.get(0)?,
                status: r.get(1)?,
                suspended_by: r.get(2)?,
                suspended_label: r.get(3)?,
                resumed_by: r.get(4)?,
                resumed_device_id: r.get(5)?,
                table_id: r.get(6)?,
                sync_version: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        let mut stmt = tx.prepare(
            "SELECT id, status, suspended_by, suspended_label, resumed_by, resumed_device_id,
                    table_id, COALESCE(sync_version, 0)
             FROM sales
             WHERE tenant_id = ?1
               AND status = 'draft'
               AND suspended_at IS NULL
               AND resumed_by = ?2",
        )?;
        stmt.query_map(params![tenant_id, actor_id], |r| {
            Ok(ActiveDraft {
                id: r.get(0)?,
                status: r.get(1)?,
                suspended_by: r.get(2)?,
                suspended_label: r.get(3)?,
                resumed_by: r.get(4)?,
                resumed_device_id: r.get(5)?,
                table_id: r.get(6)?,
                sync_version: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut parked_ids = Vec::with_capacity(drafts.len());
    for existing in drafts {
        let check_label: Option<String> = tx
            .query_row(
                "SELECT label FROM restaurant_checks
                 WHERE tenant_id = ?1 AND sale_id = ?2 LIMIT 1",
                params![tenant_id, existing.id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let table_name: Option<String> = if let Some(ref tid) = existing.table_id {
            tx.query_row(
                "SELECT name FROM restaurant_tables
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![tid, tenant_id],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        let label = check_label
            .or(table_name)
            .or_else(|| existing.suspended_label.clone());
        let next_sync_version = existing.sync_version + 1;

        let changed = if device_scoped {
            let dev_id = device_id.unwrap_or_default();
            tx.execute(
                "UPDATE sales
                 SET suspended_at = ?1,
                     suspended_by = ?2,
                     resumed_by = NULL,
                     resumed_device_id = NULL,
                     suspended_label = ?3,
                     sync_status = 'pending',
                     sync_version = ?4,
                     updated_at = ?1
                 WHERE id = ?5
                   AND tenant_id = ?6
                   AND status = 'draft'
                   AND suspended_at IS NULL
                   AND resumed_by = ?2
                   AND resumed_device_id = ?7",
                params![
                    now_iso,
                    actor_id,
                    label,
                    next_sync_version,
                    existing.id,
                    tenant_id,
                    dev_id,
                ],
            )?
        } else {
            tx.execute(
                "UPDATE sales
                 SET suspended_at = ?1,
                     suspended_by = ?2,
                     resumed_by = NULL,
                     resumed_device_id = NULL,
                     suspended_label = ?3,
                     sync_status = 'pending',
                     sync_version = ?4,
                     updated_at = ?1
                 WHERE id = ?5
                   AND tenant_id = ?6
                   AND status = 'draft'
                   AND suspended_at IS NULL
                   AND resumed_by = ?2",
                params![
                    now_iso,
                    actor_id,
                    label,
                    next_sync_version,
                    existing.id,
                    tenant_id,
                ],
            )?
        };
        if changed != 1 {
            continue;
        }

        let before = json!({
            "status": existing.status,
            "suspendedAt": Value::Null,
            "suspendedBy": existing.suspended_by,
            "resumedBy": existing.resumed_by,
            "resumedDeviceId": existing.resumed_device_id,
            "suspendedLabel": existing.suspended_label,
        });
        let after = json!({
            "status": "draft",
            "suspendedAt": now_iso,
            "suspendedBy": actor_id,
            "resumedBy": Value::Null,
            "resumedDeviceId": Value::Null,
            "suspendedLabel": label,
        });
        let metadata = json!({ "identityChange": reason.as_str() });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "sale.park",
                resource_type: "sale",
                resource_id: &existing.id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&metadata),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;

        let sync_data = json!({
            "id": existing.id,
            "status": "draft",
            "suspendedAt": now_iso,
            "suspendedBy": actor_id,
            "resumedBy": Value::Null,
            "resumedDeviceId": Value::Null,
            "suspendedLabel": label,
            "tableId": existing.table_id,
            "syncVersion": next_sync_version,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "sales",
                entity_id: &existing.id,
                operation: "update",
                data: &sync_data,
                device_id: None,
                operation_id: None,
                idempotency_key: None,
            },
        )?;

        parked_ids.push(existing.id);
    }

    Ok(parked_ids)
}

pub fn record_password_changed_at_in_tx(
    tx: &Transaction<'_>,
    user_id: &str,
    tenant_id: &str,
    changed_at: &str,
    must_change: bool,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO user_password_metadata (user_id, tenant_id, password_changed_at, must_change_password)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(user_id) DO UPDATE SET
            password_changed_at = excluded.password_changed_at,
            must_change_password = excluded.must_change_password",
        params![user_id, tenant_id, changed_at, i64::from(must_change)],
    )?;
    Ok(())
}

/// Full atomic logout: parks actor-global drafts, clears device bindings, bumps
/// `session_version`, and deletes refresh families.
pub fn logout_user_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    user_id: &str,
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_iso = now_iso_utc();
    park_drafts_for_identity_change_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        user_id,
        IdentityChangeReason::Logout,
        None,
        &now_iso,
    )?;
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

// ============================================================================
// STAFF SWITCH (`auth.switchStaff`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct SwitchStaffTarget {
    pub id: String,
    pub staff_pin_hash: Option<String>,
}

pub fn find_switch_staff_target(
    conn: &Connection,
    tenant_id: &str,
    target_user_id: &str,
) -> Result<Option<SwitchStaffTarget>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, staff_pin_hash
             FROM users
             WHERE id = ?1 AND tenant_id = ?2 AND role = 'cashier' AND is_active = 1
             LIMIT 1",
            params![target_user_id, tenant_id],
            |r| {
                Ok(SwitchStaffTarget {
                    id: r.get(0)?,
                    staff_pin_hash: r.get(1)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug)]
pub enum SwitchStaffError {
    IdentityChanged(&'static str),
    Db(DbError),
}

impl From<DbError> for SwitchStaffError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for SwitchStaffError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub struct SwitchStaffResult {
    pub family: RefreshFamilyGrant,
    pub target: UserRow,
}

#[allow(clippy::too_many_arguments)]
pub fn switch_staff_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    actor_session_version: i64,
    target_id: &str,
    expected_pin_hash: &str,
    device_id: &str,
    session_expires_at_ms: i64,
) -> Result<SwitchStaffResult, SwitchStaffError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_ms = now_epoch_ms();
    let now_iso = epoch_ms_to_iso_utc(now_ms);
    let session_expires_at_iso = epoch_ms_to_iso_utc(session_expires_at_ms);

    let current_actor: Option<(i64, i64)> = tx
        .query_row(
            "SELECT session_version, COALESCE(is_active, 1)
             FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![actor_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let current_target: Option<(UserRow, Option<String>)> = tx
        .query_row(
            "SELECT id, email, name, password_hash, role, tenant_id,
                    COALESCE(is_active, 1), session_version, created_at, updated_at, staff_pin_hash
             FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![target_id, tenant_id],
            |r| {
                Ok((
                    UserRow {
                        id: r.get(0)?,
                        email: r.get(1)?,
                        name: r.get(2)?,
                        password_hash: r.get(3)?,
                        role: r.get(4)?,
                        tenant_id: r.get(5)?,
                        is_active: r.get::<_, i64>(6)? != 0,
                        session_version: r.get(7)?,
                        created_at: r.get(8)?,
                        updated_at: r.get(9)?,
                    },
                    r.get(10)?,
                ))
            },
        )
        .optional()?;

    let Some((actor_sv, actor_active)) = current_actor else {
        return Err(SwitchStaffError::IdentityChanged(
            "A user session or staff authorization changed during handoff",
        ));
    };
    let Some((target, target_pin_hash)) = current_target else {
        return Err(SwitchStaffError::IdentityChanged(
            "A user session or staff authorization changed during handoff",
        ));
    };
    if actor_active == 0
        || actor_sv != actor_session_version
        || !target.is_active
        || target.role != "cashier"
        || target_pin_hash.as_deref() != Some(expected_pin_hash)
    {
        return Err(SwitchStaffError::IdentityChanged(
            "A user session or staff authorization changed during handoff",
        ));
    }

    let device_row: Option<(Option<String>, i64, i64)> = tx
        .query_row(
            "SELECT active_user_id, identity_version, is_active
             FROM devices WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![device_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((dev_active_user, dev_identity_version, dev_active)) = device_row else {
        return Err(SwitchStaffError::IdentityChanged(
            "The active user for this device changed before staff handoff completed",
        ));
    };
    if dev_active == 0
        || dev_active_user
            .as_deref()
            .is_some_and(|uid| uid != actor_id)
    {
        return Err(SwitchStaffError::IdentityChanged(
            "The active user for this device changed before staff handoff completed",
        ));
    }

    park_drafts_for_identity_change_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        IdentityChangeReason::StaffSwitch,
        Some(device_id),
        &now_iso,
    )?;

    let rebound = tx.execute(
        "UPDATE devices
         SET active_user_id = ?1,
             identity_version = ?2,
             updated_at = ?3
         WHERE id = ?4
           AND tenant_id = ?5
           AND is_active = 1
           AND identity_version = ?6",
        params![
            target.id,
            dev_identity_version + 1,
            now_iso,
            device_id,
            tenant_id,
            dev_identity_version,
        ],
    )?;
    if rebound != 1 {
        return Err(SwitchStaffError::IdentityChanged(
            "The active user for this device changed during staff handoff",
        ));
    }

    let family = create_refresh_family(&tx, &target.tenant_id, &target.id, now_ms)?;
    bind_device_session(
        &tx,
        &target.tenant_id,
        device_id,
        &target.id,
        &family.family_id,
    )?;

    let before = json!({ "userId": actor_id, "role": actor_role });
    let after = json!({ "userId": target.id, "role": target.role });
    let metadata = json!({
        "authMethod": "staff_pin",
        "sessionExpiresAt": session_expires_at_iso,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "auth.staff_switch",
            resource_type: "cashier",
            resource_id: &target.id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(SwitchStaffResult { family, target })
}

// ============================================================================
// CHANGE PASSWORD (`auth.changePassword`)
// ============================================================================

#[derive(Debug)]
pub enum ChangePasswordError {
    IdentityChanged(&'static str),
    Db(DbError),
}

impl From<DbError> for ChangePasswordError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for ChangePasswordError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn change_password_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    expected_password_hash: &str,
    expected_session_version: i64,
    new_password_hash: &str,
    guard: &TxIdempotencyGuard<'_>,
    command_result: &Value,
) -> Result<(), ChangePasswordError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<(String, i64, i64)> = tx
        .query_row(
            "SELECT password_hash, session_version, COALESCE(is_active, 1)
             FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![actor_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((cur_hash, cur_sv, cur_active)) = current else {
        return Err(ChangePasswordError::IdentityChanged(
            "The authenticated user changed while updating the password",
        ));
    };
    if cur_active == 0 || cur_hash != expected_password_hash || cur_sv != expected_session_version {
        return Err(ChangePasswordError::IdentityChanged(
            "The authenticated user changed while updating the password",
        ));
    }

    // Complete command while old session_version and device identity_version are still current.
    let lookup = crate::idempotency::IdempotencyLookup {
        tenant_id,
        device_id: guard.device_id,
        idempotency_key: guard.idempotency_key,
        operation_kind: guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &guard.identity,
        guard.reservation_id,
        guard.request_hash,
        command_result,
    )?;

    let now_iso = now_iso_utc();
    park_drafts_for_identity_change_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        IdentityChangeReason::PasswordChange,
        None,
        &now_iso,
    )?;

    tx.execute(
        "UPDATE devices
         SET active_user_id = NULL,
             identity_version = identity_version + 1,
             updated_at = ?1
         WHERE tenant_id = ?2 AND active_user_id = ?3 AND is_active = 1",
        params![now_iso, tenant_id, actor_id],
    )?;

    let updated = tx.execute(
        "UPDATE users
         SET password_hash = ?1,
             session_version = session_version + 1,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND session_version = ?5",
        params![new_password_hash, now_iso, actor_id, tenant_id, cur_sv],
    )?;
    if updated != 1 {
        return Err(ChangePasswordError::IdentityChanged(
            "The authenticated user changed during password update",
        ));
    }

    record_password_changed_at_in_tx(&tx, actor_id, tenant_id, &now_iso, false)?;
    tx.execute(
        "DELETE FROM auth_refresh_families WHERE user_id = ?1",
        params![actor_id],
    )?;

    tx.commit()?;
    Ok(())
}

// ============================================================================
// DEVICE REGISTRATION (`auth.registerDevice`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct RegisterDeviceParams<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    pub device_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub refuse_new_site_binding: bool,
    pub app_version: Option<&'a str>,
    pub db_schema_version: Option<i64>,
    pub metadata_json: Option<String>,
    pub pairing_claim: Option<(&'a ClaimablePairingCode, &'a str)>,
    pub family_id: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredDevice {
    pub device_id: String,
    pub registered_at: String,
}

#[derive(Debug)]
pub enum RegisterDeviceError {
    PairedSiteMismatch(&'static str),
    SiteAuthorizationRequired,
    IdentityChanged,
    Authority(AuthorityError),
    Db(DbError),
}

impl From<DbError> for RegisterDeviceError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for RegisterDeviceError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

impl From<AuthorityError> for RegisterDeviceError {
    fn from(e: AuthorityError) -> Self {
        Self::Authority(e)
    }
}

fn has_multiple_active_sites(tx: &Transaction<'_>, tenant_id: &str) -> Result<bool, DbError> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM (SELECT id FROM sites WHERE tenant_id = ?1 AND is_active = 1 LIMIT 2)",
        params![tenant_id],
        |r| r.get(0),
    )?;
    Ok(count > 1)
}

pub fn register_device_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    input: &RegisterDeviceParams<'_>,
) -> Result<RegisteredDevice, RegisterDeviceError> {
    let now_iso = now_iso_utc();
    let authority_role = infer_authority_role(input.kind);
    let refuses_site = |site_id: Option<&str>| input.refuse_new_site_binding && site_id.is_some();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut paired_site_id: Option<String> = input.paired_site_id.map(ToString::to_string);
    let mut hub_client = input.kind == "hub_client";
    let mut outcome: Option<RegisteredDevice> = None;

    if let Some(req_device_id) = input.device_id {
        struct ExistingDev {
            id: String,
            is_active: bool,
            active_user_id: Option<String>,
            identity_version: i64,
            paired_site_id: Option<String>,
            confined: bool,
        }
        let existing: Option<ExistingDev> = tx
            .query_row(
                "SELECT id, is_active, active_user_id, identity_version, paired_site_id,
                        CASE WHEN COALESCE(authority_role, kind) = 'hub_client' THEN 1 ELSE 0 END
                 FROM devices
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![input.tenant_id, req_device_id],
                |r| {
                    Ok(ExistingDev {
                        id: r.get(0)?,
                        is_active: r.get::<_, i64>(1)? != 0,
                        active_user_id: r.get(2)?,
                        identity_version: r.get(3)?,
                        paired_site_id: r.get(4)?,
                        confined: r.get::<_, i64>(5)? != 0,
                    })
                },
            )
            .optional()?;

        if let Some(ex) = existing {
            if ex.is_active {
                let confined = ex.paired_site_id.is_some() && ex.confined;
                let changes_site = input.paired_site_id.is_some()
                    && input.paired_site_id != ex.paired_site_id.as_deref();
                if confined && (changes_site || input.kind != "hub_client") {
                    return Err(RegisterDeviceError::PairedSiteMismatch(
                        "A paired hub client cannot change its site or its kind during registration",
                    ));
                }

                let resulting_site = input.paired_site_id.or(ex.paired_site_id.as_deref());
                let refuses_no_site = input.refuse_new_site_binding
                    && has_multiple_active_sites(&tx, input.tenant_id)?;
                let refused = refuses_site(resulting_site)
                    || (resulting_site.is_none() && !ex.confined && refuses_no_site);
                if !confined && input.kind == "hub_client" && refused {
                    // Free the terminal and commit so the admin asked for by the refusal can claim it.
                    if ex.active_user_id.as_deref() == Some(input.user_id) {
                        tx.execute(
                            "UPDATE devices SET active_user_id = NULL, updated_at = ?1
                             WHERE tenant_id = ?2 AND id = ?3",
                            params![now_iso, input.tenant_id, ex.id],
                        )?;
                    }
                    tx.commit()?;
                    return Err(RegisterDeviceError::SiteAuthorizationRequired);
                }

                let identity_changed = ex.active_user_id.as_deref() != Some(input.user_id);
                if identity_changed && ex.active_user_id.is_some() {
                    return Err(RegisterDeviceError::IdentityChanged);
                }

                let next_identity_version = if identity_changed {
                    ex.identity_version + 1
                } else {
                    ex.identity_version
                };
                let next_paired_site = input
                    .paired_site_id
                    .or(ex.paired_site_id.as_deref())
                    .map(ToString::to_string);

                tx.execute(
                    "UPDATE devices
                     SET kind = ?1,
                         name = ?2,
                         authority_role = ?3,
                         paired_site_id = ?4,
                         app_version = ?5,
                         db_schema_version = ?6,
                         metadata = ?7,
                         active_user_id = ?8,
                         identity_version = ?9,
                         last_seen_at = ?10,
                         updated_at = ?10
                     WHERE tenant_id = ?11 AND id = ?12",
                    params![
                        input.kind,
                        input.name,
                        authority_role,
                        next_paired_site,
                        input.app_version,
                        input.db_schema_version,
                        input.metadata_json,
                        input.user_id,
                        next_identity_version,
                        now_iso,
                        input.tenant_id,
                        ex.id,
                    ],
                )?;

                if let Some((pairing_code, raw_code)) = input.pairing_claim {
                    claim_pairing_code_in_tx(
                        &tx,
                        anchor_key,
                        input.tenant_id,
                        pairing_code,
                        raw_code,
                        &ex.id,
                        input.user_id,
                    )?;
                }

                outcome = Some(RegisteredDevice {
                    device_id: ex.id,
                    registered_at: now_iso.clone(),
                });
            } else if ex.confined && ex.paired_site_id.is_some() {
                if paired_site_id.is_none() {
                    paired_site_id = ex.paired_site_id;
                }
                hub_client = true;
            }
        }
    }

    let registered = if let Some(existing_outcome) = outcome {
        existing_outcome
    } else {
        let refuses_no_site =
            input.refuse_new_site_binding && has_multiple_active_sites(&tx, input.tenant_id)?;
        if hub_client && (refuses_site(paired_site_id.as_deref()) || refuses_no_site) {
            tx.commit()?;
            return Err(RegisterDeviceError::SiteAuthorizationRequired);
        }

        let new_id = nanoid_21();
        tx.execute(
            "INSERT INTO devices (
                id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                identity_version, last_seen_at, authority_role, paired_site_id,
                app_version, db_schema_version, is_active, metadata, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 1, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?6, ?6)",
            params![
                new_id,
                input.tenant_id,
                input.kind,
                input.name,
                input.user_id,
                now_iso,
                authority_role,
                paired_site_id,
                input.app_version,
                input.db_schema_version,
                input.metadata_json,
            ],
        )?;

        if let Some((pairing_code, raw_code)) = input.pairing_claim {
            claim_pairing_code_in_tx(
                &tx,
                anchor_key,
                input.tenant_id,
                pairing_code,
                raw_code,
                &new_id,
                input.user_id,
            )?;
        }

        RegisteredDevice {
            device_id: new_id,
            registered_at: now_iso,
        }
    };

    tx.commit()?;

    if let Some(fid) = input.family_id {
        bind_device_session(
            conn,
            input.tenant_id,
            &registered.device_id,
            input.user_id,
            fid,
        )?;
    }

    Ok(registered)
}

// ============================================================================
// ACCOUNT RECOVERY CODES (`auth.{recoveryCodeStatus, ...}`)
// ============================================================================

/// Canonical form that is hashed and verified: separators dropped, look-alikes folded.
pub fn normalize_recovery_code(input: &str) -> String {
    input
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect()
}

/// 100 random bits shown once as XXXXX-XXXXX-XXXXX-XXXXX.
pub fn generate_recovery_code() -> String {
    let mut rng = rand::rngs::OsRng;
    let mut out = String::with_capacity(RECOVERY_CODE_GROUPS * (RECOVERY_CODE_GROUP_LENGTH + 1));
    for g in 0..RECOVERY_CODE_GROUPS {
        if g > 0 {
            out.push('-');
        }
        for _ in 0..RECOVERY_CODE_GROUP_LENGTH {
            let idx = rng.gen_range(0..RECOVERY_CODE_ALPHABET.len());
            out.push(RECOVERY_CODE_ALPHABET[idx] as char);
        }
    }
    out
}

pub fn generate_recovery_code_batch(count: usize) -> Vec<String> {
    let mut seen = HashSet::with_capacity(count);
    let mut codes = Vec::with_capacity(count);
    while codes.len() < count {
        let code = generate_recovery_code();
        if seen.insert(code.clone()) {
            codes.push(code);
        }
    }
    codes
}

pub fn read_allow_os_auth_from_settings(settings: &Value) -> bool {
    settings
        .as_object()
        .and_then(|m| m.get("accountRecovery"))
        .and_then(Value::as_object)
        .and_then(|m| m.get("allowOsAuth"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmergencyRecoveryNoticeJson {
    pub at: String,
    pub email: String,
    #[serde(rename = "self")]
    pub is_self: bool,
    pub method: &'static str,
    pub recovered_user_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryCodeStatus {
    pub configured: bool,
    pub confirmed: bool,
    pub remaining_count: usize,
    pub batch_size: usize,
    pub created_at: Option<String>,
    pub confirmed_at: Option<String>,
    pub active_admin_count: i64,
    pub active_user_count: i64,
    pub emergency_recovery_notices: Vec<EmergencyRecoveryNoticeJson>,
    pub allow_os_auth: bool,
}

fn pending_emergency_recovery_notices(
    conn: &Connection,
    tenant_id: &str,
    viewer_id: &str,
) -> Result<Vec<EmergencyRecoveryNoticeJson>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT m.emergency_recovery_notice_at, u.id, u.email
         FROM user_password_metadata m
         INNER JOIN users u ON u.id = m.user_id
         WHERE m.tenant_id = ?1
           AND u.tenant_id = ?1
           AND m.emergency_recovery_notice_at IS NOT NULL
         ORDER BY m.emergency_recovery_notice_at DESC",
    )?;
    let rows: Vec<(Option<String>, String, String)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut notices = Vec::new();
    for (at_opt, user_id, email) in rows {
        let Some(at) = at_opt else {
            continue;
        };
        let acknowledged: Option<String> = conn
            .query_row(
                "SELECT id FROM audit_logs
                 WHERE tenant_id = ?1
                   AND action = 'auth.emergency_recovery_acknowledged'
                   AND actor_id = ?2
                   AND resource_id = ?3
                   AND json_extract(metadata, '$.noticeAt') = ?4
                 LIMIT 1",
                params![tenant_id, viewer_id, user_id, at],
                |r| r.get(0),
            )
            .optional()?;
        if acknowledged.is_some() {
            continue;
        }
        let via_os_auth: Option<String> = conn
            .query_row(
                "SELECT id FROM audit_logs
                 WHERE tenant_id = ?1
                   AND action = 'auth.owner_recovered_via_os_auth'
                   AND resource_id = ?2
                   AND created_at >= ?3
                 LIMIT 1",
                params![tenant_id, user_id, at],
                |r| r.get(0),
            )
            .optional()?;
        notices.push(EmergencyRecoveryNoticeJson {
            at,
            email,
            is_self: user_id == viewer_id,
            method: if via_os_auth.is_some() {
                "os_auth"
            } else {
                "emergency_code"
            },
            recovered_user_id: user_id,
        });
    }
    Ok(notices)
}

pub fn get_recovery_code_status(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<RecoveryCodeStatus, DbError> {
    let mut stmt = conn.prepare(
        "SELECT created_at, confirmed_at
         FROM account_recovery_codes
         WHERE user_id = ?1 AND tenant_id = ?2 AND kind = 'standard'
         ORDER BY created_at DESC",
    )?;
    let rows: Vec<(String, Option<String>)> = stmt
        .query_map(params![user_id, tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let (active_user_count, active_admin_count): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN role = 'admin' THEN 1 ELSE 0 END), 0)
         FROM users
         WHERE tenant_id = ?1 AND is_active = 1",
        params![tenant_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    let emergency_recovery_notices = pending_emergency_recovery_notices(conn, tenant_id, user_id)?;
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let allow_os_auth = read_allow_os_auth_from_settings(&settings);

    let remaining_count = rows.len();
    let confirmed_at = rows.iter().find_map(|(_, c)| c.clone());
    let created_at = rows.first().map(|(c, _)| c.clone());

    Ok(RecoveryCodeStatus {
        configured: remaining_count > 0,
        confirmed: confirmed_at.is_some(),
        remaining_count,
        batch_size: RECOVERY_CODE_BATCH_SIZE,
        created_at,
        confirmed_at,
        active_admin_count,
        active_user_count,
        emergency_recovery_notices,
        allow_os_auth,
    })
}

pub fn update_account_recovery_policy_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    allow_os_auth: bool,
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut settings_map: Map<String, Value> = match read_tenant_settings_json(&tx, tenant_id)? {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let before_allow = read_allow_os_auth_from_settings(&Value::Object(settings_map.clone()));
    settings_map.insert(
        "accountRecovery".to_string(),
        json!({ "allowOsAuth": allow_os_auth }),
    );
    let now_iso = now_iso_utc();
    let serialized = Value::Object(settings_map).to_string();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![serialized, now_iso, tenant_id],
    )?;

    let before = json!({ "allowOsAuth": before_allow });
    let after = json!({ "allowOsAuth": allow_os_auth });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "account_recovery.policy_update",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;
    Ok(())
}

pub struct AckNoticeInput {
    pub recovered_user_id: String,
    pub at: String,
}

pub fn acknowledge_emergency_recovery_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    notices: &[AckNoticeInput],
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let seen: HashSet<(&str, &str)> = notices
        .iter()
        .map(|n| (n.recovered_user_id.as_str(), n.at.as_str()))
        .collect();
    let pending = pending_emergency_recovery_notices(&tx, tenant_id, actor_id)?;
    for notice in pending {
        if !seen.contains(&(notice.recovered_user_id.as_str(), notice.at.as_str())) {
            continue;
        }
        let metadata = json!({ "noticeAt": notice.at });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "auth.emergency_recovery_acknowledged",
                resource_type: "user",
                resource_id: &notice.recovered_user_id,
                before: None,
                after: None,
                metadata: Some(&metadata),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub struct HashedRecoveryCodeEntry {
    pub id: String,
    pub code_hash: String,
}

pub fn replace_recovery_code_batch_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    user_id: &str,
    entries: &[HashedRecoveryCodeEntry],
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_iso = now_iso_utc();
    tx.execute(
        "DELETE FROM account_recovery_codes WHERE user_id = ?1 AND tenant_id = ?2",
        params![user_id, tenant_id],
    )?;
    for entry in entries {
        tx.execute(
            "INSERT INTO account_recovery_codes (
                id, user_id, tenant_id, code_hash, kind, created_at, confirmed_at, expires_at
             ) VALUES (?1, ?2, ?3, ?4, 'standard', ?5, NULL, NULL)",
            params![entry.id, user_id, tenant_id, entry.code_hash, now_iso],
        )?;
    }
    let metadata = json!({ "batchSize": entries.len() });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: user_id,
            action: "auth.recovery_code.generated",
            resource_type: "user",
            resource_id: user_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmRecoveryCodesResult {
    pub confirmed: bool,
    pub remaining_count: i64,
}

pub fn confirm_recovery_codes_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<ConfirmRecoveryCodesResult, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_iso = now_iso_utc();
    let updated = tx.execute(
        "UPDATE account_recovery_codes
         SET confirmed_at = ?1
         WHERE user_id = ?2 AND tenant_id = ?3 AND kind = 'standard' AND confirmed_at IS NULL",
        params![now_iso, actor_id, tenant_id],
    )?;
    if updated > 0 {
        let metadata = json!({ "confirmedCount": updated });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "auth.recovery_code.confirmed",
                resource_type: "user",
                resource_id: actor_id,
                before: None,
                after: None,
                metadata: Some(&metadata),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    }

    let (remaining_count, confirmed_count): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN confirmed_at IS NOT NULL THEN 1 ELSE 0 END), 0)
         FROM account_recovery_codes
         WHERE user_id = ?1 AND tenant_id = ?2 AND kind = 'standard'",
        params![actor_id, tenant_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    tx.commit()?;
    Ok(ConfirmRecoveryCodesResult {
        confirmed: remaining_count > 0 && confirmed_count > 0,
        remaining_count,
    })
}

#[derive(Debug, Clone)]
pub struct RecoveryCandidateRow {
    pub id: String,
    pub code_hash: String,
    pub kind: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecoveryTarget {
    pub id: String,
    pub tenant_id: String,
    pub role: String,
    pub is_active: bool,
    pub tenant_active: bool,
}

pub fn is_recovery_code_live(kind: &str, expires_at: Option<&str>, now_iso: &str) -> bool {
    match expires_at {
        None => kind != "emergency",
        Some(exp) => exp > now_iso,
    }
}

pub fn find_recovery_target_and_candidates(
    conn: &Connection,
    email: &str,
    now_iso: &str,
) -> Result<(Option<RecoveryTarget>, Vec<RecoveryCandidateRow>), DbError> {
    let target: Option<RecoveryTarget> = conn
        .query_row(
            "SELECT u.id, u.tenant_id, u.role, COALESCE(u.is_active, 1), COALESCE(t.is_active, 1)
             FROM users u
             INNER JOIN tenants t ON t.id = u.tenant_id
             WHERE u.email = ?1
             LIMIT 1",
            params![email],
            |r| {
                Ok(RecoveryTarget {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    role: r.get(2)?,
                    is_active: r.get::<_, i64>(3)? != 0,
                    tenant_active: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?;

    let Some(t) = target else {
        return Ok((None, Vec::new()));
    };

    let mut stmt = conn.prepare(
        "SELECT id, code_hash, kind, expires_at
         FROM account_recovery_codes
         WHERE user_id = ?1 AND tenant_id = ?2",
    )?;
    let rows: Vec<RecoveryCandidateRow> = stmt
        .query_map(params![t.id, t.tenant_id], |r| {
            Ok(RecoveryCandidateRow {
                id: r.get(0)?,
                code_hash: r.get(1)?,
                kind: r.get(2)?,
                expires_at: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|row| is_recovery_code_live(&row.kind, row.expires_at.as_deref(), now_iso))
        .collect();

    Ok((Some(t), rows))
}

#[derive(Debug)]
pub enum RecoverWithCodeError {
    Invalid,
    Db(DbError),
}

impl From<DbError> for RecoverWithCodeError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for RecoverWithCodeError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn apply_recovered_password_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    user_id: &str,
    password_hash: &str,
    consumed_code_id: &str,
    expected_code_hash: &str,
    consumed_code_kind: &str,
) -> Result<i64, RecoverWithCodeError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_iso = now_iso_utc();

    let current: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT code_hash, kind, expires_at
             FROM account_recovery_codes
             WHERE id = ?1 AND user_id = ?2 AND tenant_id = ?3
             LIMIT 1",
            params![consumed_code_id, user_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((cur_hash, cur_kind, cur_exp)) = current else {
        return Err(RecoverWithCodeError::Invalid);
    };
    if cur_hash != expected_code_hash
        || !is_recovery_code_live(&cur_kind, cur_exp.as_deref(), &now_iso)
    {
        return Err(RecoverWithCodeError::Invalid);
    }

    let updated = tx.execute(
        "UPDATE users
         SET password_hash = ?1,
             session_version = session_version + 1,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND is_active = 1",
        params![password_hash, now_iso, user_id, tenant_id],
    )?;
    if updated != 1 {
        return Err(RecoverWithCodeError::Invalid);
    }

    record_password_changed_at_in_tx(&tx, user_id, tenant_id, &now_iso, false)?;
    park_drafts_for_identity_change_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        user_id,
        IdentityChangeReason::PasswordChange,
        None,
        &now_iso,
    )?;

    tx.execute(
        "UPDATE devices
         SET active_user_id = NULL,
             identity_version = identity_version + 1,
             updated_at = ?1
         WHERE tenant_id = ?2 AND active_user_id = ?3 AND is_active = 1",
        params![now_iso, tenant_id, user_id],
    )?;
    tx.execute(
        "DELETE FROM auth_refresh_families WHERE user_id = ?1",
        params![user_id],
    )?;

    tx.execute(
        "DELETE FROM account_recovery_codes
         WHERE id = ?1 AND user_id = ?2 AND tenant_id = ?3",
        params![consumed_code_id, user_id, tenant_id],
    )?;
    if consumed_code_kind != "emergency" {
        tx.execute(
            "UPDATE account_recovery_codes
             SET confirmed_at = ?1
             WHERE user_id = ?2 AND tenant_id = ?3 AND kind = 'standard' AND confirmed_at IS NULL",
            params![now_iso, user_id, tenant_id],
        )?;
    } else {
        tx.execute(
            "INSERT INTO user_password_metadata (
                user_id, tenant_id, password_changed_at, must_change_password, emergency_recovery_notice_at
             ) VALUES (?1, ?2, ?3, 0, ?3)
             ON CONFLICT(user_id) DO UPDATE SET
                emergency_recovery_notice_at = excluded.emergency_recovery_notice_at",
            params![user_id, tenant_id, now_iso],
        )?;
    }

    let remaining_after: i64 = tx.query_row(
        "SELECT COUNT(*) FROM account_recovery_codes
         WHERE user_id = ?1 AND tenant_id = ?2 AND kind = 'standard'",
        params![user_id, tenant_id],
        |r| r.get(0),
    )?;

    let metadata = json!({
        "remainingCount": remaining_after,
        "codeKind": consumed_code_kind,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: user_id,
            action: "auth.recovered_with_code",
            resource_type: "user",
            resource_id: user_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(remaining_after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_generates_recovery_codes() {
        assert_eq!(normalize_recovery_code("ab-cd-o1-il-2345"), "ABCD01112345");
        let batch = generate_recovery_code_batch(RECOVERY_CODE_BATCH_SIZE);
        assert_eq!(batch.len(), 5);
        for code in &batch {
            assert_eq!(code.len(), 23);
            let norm = normalize_recovery_code(code);
            assert_eq!(norm.len(), 20);
            assert!(norm.bytes().all(|b| RECOVERY_CODE_ALPHABET.contains(&b)));
        }
    }
}
