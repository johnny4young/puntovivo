//! User administration repository mirroring `packages/server/src/trpc/routers/users.ts`,
//! `security/accountRecovery.ts`, and `services/password-policy.ts`.

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::read_tenant_settings_json;
use crate::reference::PaginatedList;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const PASSWORD_MIN_LENGTH_FLOOR: usize = 4;
pub const PASSWORD_MIN_LENGTH_CEILING: usize = 64;
pub const PASSWORD_MAX_LENGTH: usize = 128;
pub const PASSWORD_EXPIRATION_MIN_DAYS: i64 = 1;
pub const PASSWORD_EXPIRATION_MAX_DAYS: i64 = 3650;

#[derive(Debug)]
pub enum UserAdminError {
    NotFound(&'static str),
    Conflict(&'static str),
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for UserAdminError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for UserAdminError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordPolicy {
    pub min_length: usize,
    pub require_uppercase: bool,
    pub require_lowercase: bool,
    pub require_number: bool,
    pub require_special_char: bool,
    pub expiration_days: Option<i64>,
    pub require_change_after_admin_set: bool,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            min_length: 4,
            require_uppercase: false,
            require_lowercase: false,
            require_number: false,
            require_special_char: false,
            expiration_days: None,
            require_change_after_admin_set: false,
        }
    }
}

pub fn normalize_password_policy(raw: Option<&Value>) -> PasswordPolicy {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return PasswordPolicy::default();
    };
    let def = PasswordPolicy::default();
    let min_length = obj
        .get("minLength")
        .and_then(Value::as_i64)
        .filter(|&v| {
            v >= PASSWORD_MIN_LENGTH_FLOOR as i64 && v <= PASSWORD_MIN_LENGTH_CEILING as i64
        })
        .map(|v| v as usize)
        .unwrap_or(def.min_length);
    let expiration_days = match obj.get("expirationDays") {
        Some(Value::Null) => None,
        Some(v) => v
            .as_i64()
            .filter(|&d| (PASSWORD_EXPIRATION_MIN_DAYS..=PASSWORD_EXPIRATION_MAX_DAYS).contains(&d))
            .or(def.expiration_days),
        None => def.expiration_days,
    };
    PasswordPolicy {
        min_length,
        require_uppercase: obj
            .get("requireUppercase")
            .and_then(Value::as_bool)
            .unwrap_or(def.require_uppercase),
        require_lowercase: obj
            .get("requireLowercase")
            .and_then(Value::as_bool)
            .unwrap_or(def.require_lowercase),
        require_number: obj
            .get("requireNumber")
            .and_then(Value::as_bool)
            .unwrap_or(def.require_number),
        require_special_char: obj
            .get("requireSpecialChar")
            .and_then(Value::as_bool)
            .unwrap_or(def.require_special_char),
        expiration_days,
        require_change_after_admin_set: obj
            .get("requireChangeAfterAdminSet")
            .and_then(Value::as_bool)
            .unwrap_or(def.require_change_after_admin_set),
    }
}

pub fn resolve_password_policy(
    conn: &Connection,
    tenant_id: &str,
) -> Result<PasswordPolicy, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    Ok(normalize_password_policy(settings.get("passwordPolicy")))
}

pub fn assert_password_meets_policy(
    password: &str,
    policy: &PasswordPolicy,
) -> Result<(), UserAdminError> {
    let mut violations: Vec<&'static str> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let char_len = password.encode_utf16().count();

    if char_len < policy.min_length {
        violations.push("minLength");
        errors.push(format!(
            "Password must be at least {} characters",
            policy.min_length
        ));
    }
    if char_len > PASSWORD_MAX_LENGTH {
        violations.push("maxLength");
        errors.push(format!(
            "Password must be at most {PASSWORD_MAX_LENGTH} characters"
        ));
    }
    if policy.require_uppercase && !password.bytes().any(|b| b.is_ascii_uppercase()) {
        violations.push("uppercase");
        errors.push("Password must contain at least one uppercase letter".to_string());
    }
    if policy.require_lowercase && !password.bytes().any(|b| b.is_ascii_lowercase()) {
        violations.push("lowercase");
        errors.push("Password must contain at least one lowercase letter".to_string());
    }
    if policy.require_number && !password.bytes().any(|b| b.is_ascii_digit()) {
        violations.push("number");
        errors.push("Password must contain at least one number".to_string());
    }
    if policy.require_special_char && !password.chars().any(|c| !c.is_ascii_alphanumeric()) {
        violations.push("specialCharacter");
        errors.push("Password must contain at least one special character".to_string());
    }

    if violations.is_empty() {
        return Ok(());
    }

    let message = format!(
        "Password does not meet security requirements: {}",
        errors.join(", ")
    );
    Err(UserAdminError::BadRequest {
        error_code: Some("AUTH_PASSWORD_POLICY"),
        message,
        details: Some(json!({
            "errors": errors,
            "violations": violations,
            "policy": policy,
        })),
    })
}

#[derive(Debug, Clone)]
pub struct ListUsersInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserListItem {
    pub id: String,
    pub tenant_id: String,
    pub email: String,
    pub name: String,
    pub role: String,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    pub has_pin: bool,
}

#[derive(Debug, Clone)]
pub struct CreateUserInput {
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub role: String,
    pub is_active: bool,
    pub must_change_password: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateUserInput {
    pub id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub role: Option<String>,
    pub is_active: Option<bool>,
}

fn map_user_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<UserListItem> {
    let active_raw: Option<i64> = r.get(5)?;
    let has_pin_raw: i64 = r.get(8)?;
    Ok(UserListItem {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        email: r.get(2)?,
        name: r.get(3)?,
        role: r.get(4)?,
        is_active: active_raw.map(|v| v != 0),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        has_pin: has_pin_raw != 0,
    })
}

fn select_user_item(conn: &Connection, id: &str) -> Result<Option<UserListItem>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, email, name, role, is_active, created_at, updated_at,
                    (staff_pin_hash IS NOT NULL)
             FROM users WHERE id = ?1 LIMIT 1",
            params![id],
            map_user_item,
        )
        .optional()?)
}

pub fn list_users(
    conn: &Connection,
    tenant_id: &str,
    input: &ListUsersInput,
) -> Result<PaginatedList<UserListItem>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(name LIKE ? OR email LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM users WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, email, name, role, is_active, created_at, updated_at,
                (staff_pin_hash IS NOT NULL)
         FROM users WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_user_item)?
        .collect::<Result<Vec<_>, _>>()?;
    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

fn assert_recovery_guardrail(
    tx: &Transaction<'_>,
    tenant_id: &str,
    first_staff: bool,
) -> Result<(), UserAdminError> {
    let mut stmt =
        tx.prepare("SELECT id, role FROM users WHERE tenant_id = ?1 AND is_active = 1")?;
    let active: Vec<(String, String)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let active_admins: Vec<&String> = active
        .iter()
        .filter(|(_, role)| role == "admin")
        .map(|(id, _)| id)
        .collect();
    let has_confirmed_code = if active_admins.len() == 1 {
        let found: Option<String> = tx
            .query_row(
                "SELECT id FROM account_recovery_codes
                 WHERE user_id = ?1 AND tenant_id = ?2 AND kind = 'standard' AND confirmed_at IS NOT NULL
                 LIMIT 1",
                params![active_admins[0], tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        found.is_some()
    } else {
        false
    };

    let blocked = if first_staff {
        active.len() == 1 && active_admins.len() == 1 && !has_confirmed_code
    } else {
        active.len() > 1 && active_admins.len() == 1 && !has_confirmed_code
    };
    if blocked {
        return Err(UserAdminError::PreconditionFailed {
            error_code: "AUTH_RECOVERY_CODES_REQUIRED",
            message: "Confirm your recovery codes before adding additional staff accounts",
        });
    }
    Ok(())
}

fn record_password_changed_at(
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

pub fn user_email_exists(conn: &Connection, email: &str) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM users WHERE email = ?1 LIMIT 1",
            params![email],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

#[allow(clippy::too_many_arguments)]
pub fn create_user_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency_key: Option<&str>,
    input: &CreateUserInput,
) -> Result<UserListItem, UserAdminError> {
    if user_email_exists(tx, &input.email)? {
        return Err(UserAdminError::Conflict(
            "A user with this email already exists",
        ));
    }
    if input.is_active && input.role != "admin" {
        assert_recovery_guardrail(tx, tenant_id, true)?;
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO users (
            id, tenant_id, email, name, password_hash, role, is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            id,
            tenant_id,
            input.email,
            input.name,
            input.password_hash,
            input.role,
            i64::from(input.is_active),
            now,
        ],
    )?;

    record_password_changed_at(tx, &id, tenant_id, &now, input.must_change_password)?;

    let after = json!({
        "email": input.email,
        "name": input.name,
        "role": input.role,
        "isActive": input.is_active,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "user.create",
            resource_type: "user",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id,
            id: None,
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "users",
            entity_id: &id,
            operation: "create",
            data: &json!({
                "id": id,
                "email": input.email,
                "name": input.name,
                "role": input.role,
                "isActive": input.is_active,
            }),
            device_id,
            idempotency_key,
            operation_id,
        },
    )?;

    select_user_item(tx, &id)?.ok_or(UserAdminError::NotFound("User not found"))
}

#[allow(clippy::too_many_arguments)]
pub fn update_user_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency_key: Option<&str>,
    input: &UpdateUserInput,
) -> Result<UserListItem, UserAdminError> {
    struct ExistingUser {
        id: String,
        email: String,
        role: String,
        is_active: bool,
    }
    let existing = tx
        .query_row(
            "SELECT id, email, role, COALESCE(is_active, 1)
             FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![input.id, tenant_id],
            |r| {
                Ok(ExistingUser {
                    id: r.get(0)?,
                    email: r.get(1)?,
                    role: r.get(2)?,
                    is_active: r.get::<_, i64>(3)? != 0,
                })
            },
        )
        .optional()?
        .ok_or(UserAdminError::NotFound("User not found"))?;

    if let Some(ref email) = input.email
        && email != &existing.email
        && user_email_exists(tx, email)?
    {
        return Err(UserAdminError::Conflict(
            "A user with this email already exists",
        ));
    }

    if existing.id == actor_id && input.is_active == Some(false) {
        return Err(UserAdminError::BadRequest {
            error_code: None,
            message: "You cannot deactivate your own account".to_string(),
            details: None,
        });
    }

    let now = now_iso_utc();
    let mut set_clauses = vec!["updated_at = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(now.clone())];
    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), Value::String(input.id.clone()));
    sync_map.insert("updatedAt".to_string(), Value::String(now));

    if let Some(ref email) = input.email {
        set_clauses.push("email = ?".to_string());
        vals.push(SqlValue::Text(email.clone()));
        sync_map.insert("email".to_string(), Value::String(email.clone()));
    }
    if let Some(ref name) = input.name {
        set_clauses.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_map.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(ref role) = input.role {
        set_clauses.push("role = ?".to_string());
        vals.push(SqlValue::Text(role.clone()));
        sync_map.insert("role".to_string(), Value::String(role.clone()));
    }
    if let Some(is_active) = input.is_active {
        set_clauses.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(is_active)));
        sync_map.insert("isActive".to_string(), Value::Bool(is_active));
    }

    vals.push(SqlValue::Text(input.id.clone()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    tx.execute(
        &format!(
            "UPDATE users SET {} WHERE id = ? AND tenant_id = ?",
            set_clauses.join(", ")
        ),
        rusqlite::params_from_iter(vals),
    )?;

    let next_role = input.role.as_deref().unwrap_or(&existing.role);
    let next_active = input.is_active.unwrap_or(existing.is_active);
    let activates_non_admin =
        !existing.is_active && input.is_active == Some(true) && next_role != "admin";
    let demotes_active_admin =
        existing.role == "admin" && input.role.is_some() && next_role != "admin" && next_active;
    let deactivates_active_admin =
        existing.role == "admin" && existing.is_active && input.is_active == Some(false);
    if activates_non_admin || demotes_active_admin || deactivates_active_admin {
        assert_recovery_guardrail(tx, tenant_id, false)?;
    }

    let role_changed = input.role.as_deref().is_some_and(|r| r != existing.role);
    let active_changed = input.is_active.is_some_and(|a| a != existing.is_active);
    if role_changed || active_changed {
        let mut before = Map::new();
        let mut after = Map::new();
        let mut meta = Map::new();
        meta.insert("email".to_string(), Value::String(existing.email.clone()));
        if role_changed {
            before.insert("role".to_string(), Value::String(existing.role.clone()));
            after.insert(
                "role".to_string(),
                Value::String(input.role.clone().unwrap_or_default()),
            );
            meta.insert("roleChanged".to_string(), Value::Bool(true));
        }
        if active_changed {
            before.insert("isActive".to_string(), Value::Bool(existing.is_active));
            after.insert(
                "isActive".to_string(),
                Value::Bool(input.is_active.unwrap_or(existing.is_active)),
            );
            meta.insert("activeChanged".to_string(), Value::Bool(true));
        }
        let before_val = Value::Object(before);
        let after_val = Value::Object(after);
        let meta_val = Value::Object(meta);
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "user.update",
                resource_type: "user",
                resource_id: &input.id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&meta_val),
                operation_id,
                id: None,
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "users",
            entity_id: &input.id,
            operation: "update",
            data: &Value::Object(sync_map),
            device_id,
            idempotency_key,
            operation_id,
        },
    )?;

    select_user_item(tx, &input.id)?.ok_or(UserAdminError::NotFound("User not found"))
}

pub fn user_exists_in_tenant(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![user_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

pub fn reset_user_password_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    target_user_id: &str,
    password_hash: &str,
    require_change_after_admin_set: bool,
) -> Result<(), UserAdminError> {
    if !user_exists_in_tenant(tx, tenant_id, target_user_id)? {
        return Err(UserAdminError::NotFound("User not found"));
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE users
         SET password_hash = ?1, session_version = session_version + 1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![password_hash, now, target_user_id, tenant_id],
    )?;

    record_password_changed_at(
        tx,
        target_user_id,
        tenant_id,
        &now,
        require_change_after_admin_set && target_user_id != actor_id,
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "users",
            entity_id: target_user_id,
            operation: "update",
            data: &json!({
                "id": target_user_id,
                "passwordReset": true,
                "updatedAt": now,
            }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(())
}

pub struct UserPinTarget {
    pub role: String,
    pub was_configured: bool,
}

pub fn find_user_pin_target(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<UserPinTarget>, DbError> {
    Ok(conn
        .query_row(
            "SELECT role, (staff_pin_hash IS NOT NULL)
             FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![user_id, tenant_id],
            |r| {
                Ok(UserPinTarget {
                    role: r.get(0)?,
                    was_configured: r.get::<_, i64>(1)? != 0,
                })
            },
        )
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
pub fn set_user_staff_pin_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    operation_id: Option<&str>,
    idempotency_key: Option<&str>,
    target_user_id: &str,
    staff_pin_hash: Option<&str>,
) -> Result<bool, UserAdminError> {
    let target = find_user_pin_target(tx, tenant_id, target_user_id)?
        .ok_or(UserAdminError::NotFound("User not found"))?;
    let will_be_configured = staff_pin_hash.is_some();
    if !target.was_configured && !will_be_configured {
        return Ok(false);
    }

    let now = now_iso_utc();
    tx.execute(
        "UPDATE users SET staff_pin_hash = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![staff_pin_hash, now, target_user_id, tenant_id],
    )?;

    let before = json!({ "configured": target.was_configured });
    let after = json!({ "configured": will_be_configured });
    let meta = json!({ "targetRole": target.role });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "user.pin.update",
            resource_type: "user",
            resource_id: target_user_id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&meta),
            operation_id,
            id: None,
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "users",
            entity_id: target_user_id,
            operation: "update",
            data: &json!({
                "id": target_user_id,
                "staffPinUpdated": true,
                "updatedAt": now,
            }),
            device_id,
            idempotency_key,
            operation_id,
        },
    )?;

    Ok(will_be_configured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_password_policy_rules() {
        let strict = PasswordPolicy {
            min_length: 12,
            require_uppercase: true,
            require_lowercase: true,
            require_number: true,
            require_special_char: true,
            expiration_days: Some(90),
            require_change_after_admin_set: true,
        };
        assert!(assert_password_meets_policy("Abcd1234!@#5", &strict).is_ok());
        let err = assert_password_meets_policy("short", &strict).unwrap_err();
        assert!(matches!(
            err,
            UserAdminError::BadRequest {
                error_code: Some("AUTH_PASSWORD_POLICY"),
                ..
            }
        ));
    }
}
