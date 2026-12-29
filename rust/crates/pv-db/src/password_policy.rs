//! Per-tenant password policy settings and audited updates,
//! matching `packages/server/src/services/password-policy.ts`.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::{DbError, now_iso_utc};

pub const PASSWORD_MIN_LENGTH_FLOOR: i64 = 4;
pub const PASSWORD_MIN_LENGTH_CEILING: i64 = 64;
pub const PASSWORD_EXPIRATION_MIN_DAYS: i64 = 1;
pub const PASSWORD_EXPIRATION_MAX_DAYS: i64 = 3650;
pub const PASSWORD_EXPIRATION_STARTED_AT_KEY: &str = "passwordExpirationStartedAt";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordPolicy {
    pub min_length: i64,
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

#[derive(Debug, Clone, Default)]
pub struct PasswordPolicyPatch {
    pub min_length: Option<i64>,
    pub require_uppercase: Option<bool>,
    pub require_lowercase: Option<bool>,
    pub require_number: Option<bool>,
    pub require_special_char: Option<bool>,
    pub expiration_days: Option<Option<i64>>,
    pub require_change_after_admin_set: Option<bool>,
}

pub fn is_valid_password_min_length(value: i64) -> bool {
    (PASSWORD_MIN_LENGTH_FLOOR..=PASSWORD_MIN_LENGTH_CEILING).contains(&value)
}

pub fn is_valid_password_expiration_days(value: i64) -> bool {
    (PASSWORD_EXPIRATION_MIN_DAYS..=PASSWORD_EXPIRATION_MAX_DAYS).contains(&value)
}

fn json_strict_int(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0)
                    .map(|f| f as i64)
            }
        }
        _ => None,
    }
}

pub fn normalize_password_policy(raw: Option<&Value>) -> PasswordPolicy {
    let Some(Value::Object(map)) = raw else {
        return PasswordPolicy::default();
    };
    let defaults = PasswordPolicy::default();

    let min_length = json_strict_int(map.get("minLength"))
        .filter(|&v| is_valid_password_min_length(v))
        .unwrap_or(defaults.min_length);
    let require_uppercase = map
        .get("requireUppercase")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.require_uppercase);
    let require_lowercase = map
        .get("requireLowercase")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.require_lowercase);
    let require_number = map
        .get("requireNumber")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.require_number);
    let require_special_char = map
        .get("requireSpecialChar")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.require_special_char);
    let expiration_days = match map.get("expirationDays") {
        Some(Value::Null) => None,
        other => json_strict_int(other)
            .filter(|&v| is_valid_password_expiration_days(v))
            .or(defaults.expiration_days),
    };
    let require_change_after_admin_set = map
        .get("requireChangeAfterAdminSet")
        .and_then(Value::as_bool)
        .unwrap_or(defaults.require_change_after_admin_set);

    PasswordPolicy {
        min_length,
        require_uppercase,
        require_lowercase,
        require_number,
        require_special_char,
        expiration_days,
        require_change_after_admin_set,
    }
}

pub fn resolve_password_policy(
    conn: &Connection,
    tenant_id: &str,
) -> Result<PasswordPolicy, DbError> {
    let mut stmt = conn.prepare_cached("SELECT settings FROM tenants WHERE id = ?1 LIMIT 1")?;
    let raw: Option<String> = stmt
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?
        .flatten();
    let parsed = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    Ok(normalize_password_policy(
        parsed.as_ref().and_then(|v| v.get("passwordPolicy")),
    ))
}

pub fn update_password_policy_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    patch: &PasswordPolicyPatch,
) -> Result<PasswordPolicy, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();

    let mut settings_map: Map<String, Value> = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let before = normalize_password_policy(settings_map.get("passwordPolicy"));
    let mut merged = serde_json::to_value(&before).unwrap_or_else(|_| json!({}));
    if let Value::Object(ref mut m) = merged {
        if let Some(v) = patch.min_length {
            m.insert("minLength".to_string(), json!(v));
        }
        if let Some(v) = patch.require_uppercase {
            m.insert("requireUppercase".to_string(), json!(v));
        }
        if let Some(v) = patch.require_lowercase {
            m.insert("requireLowercase".to_string(), json!(v));
        }
        if let Some(v) = patch.require_number {
            m.insert("requireNumber".to_string(), json!(v));
        }
        if let Some(v) = patch.require_special_char {
            m.insert("requireSpecialChar".to_string(), json!(v));
        }
        if let Some(v) = patch.expiration_days {
            m.insert("expirationDays".to_string(), json!(v));
        }
        if let Some(v) = patch.require_change_after_admin_set {
            m.insert("requireChangeAfterAdminSet".to_string(), json!(v));
        }
    }
    let after = normalize_password_policy(Some(&merged));
    if before == after {
        tx.commit()?;
        return Ok(before);
    }

    let now = now_iso_utc();
    let after_val = serde_json::to_value(&after).unwrap_or_else(|_| json!({}));
    settings_map.insert("passwordPolicy".to_string(), after_val.clone());
    if after.expiration_days.is_none() {
        settings_map.remove(PASSWORD_EXPIRATION_STARTED_AT_KEY);
    } else if before.expiration_days.is_none() {
        settings_map.insert(
            PASSWORD_EXPIRATION_STARTED_AT_KEY.to_string(),
            Value::String(now.clone()),
        );
    }

    let serialized = Value::Object(settings_map).to_string();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![serialized, now, tenant_id],
    )?;

    let before_val = serde_json::to_value(&before).unwrap_or_else(|_| json!({}));
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "password_policy.update",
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

    tx.commit()?;
    Ok(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_password_policy_with_safe_bounds() {
        let out = normalize_password_policy(Some(&json!({
            "minLength": 12,
            "requireUppercase": true,
            "expirationDays": 90,
            "requireChangeAfterAdminSet": true
        })));
        assert_eq!(out.min_length, 12);
        assert!(out.require_uppercase);
        assert!(!out.require_lowercase);
        assert_eq!(out.expiration_days, Some(90));
        assert!(out.require_change_after_admin_set);

        let fallback = normalize_password_policy(Some(&json!({
            "minLength": 2,
            "expirationDays": 99999
        })));
        assert_eq!(fallback, PasswordPolicy::default());
    }
}
