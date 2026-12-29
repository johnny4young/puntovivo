//! Tenant password-policy procedures: `passwordPolicy.{get,update}`.

use pv_db::password_policy::{
    PasswordPolicy, PasswordPolicyPatch, is_valid_password_expiration_days,
    is_valid_password_min_length, resolve_password_policy, update_password_policy_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn deserialize_tri_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_optional_non_null<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdatePasswordPolicyInput {
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    min_length: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    require_uppercase: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    require_lowercase: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    require_number: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    require_special_char: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    expiration_days: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    require_change_after_admin_set: Option<bool>,
}

pub async fn get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "passwordPolicy.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let policy = db.with_conn(|conn| resolve_password_policy(conn, &tenant_id))?;
        let defaults = PasswordPolicy::default();
        Ok(ProcedureOutput::ok(json!({
            "minLength": policy.min_length,
            "requireUppercase": policy.require_uppercase,
            "requireLowercase": policy.require_lowercase,
            "requireNumber": policy.require_number,
            "requireSpecialChar": policy.require_special_char,
            "expirationDays": policy.expiration_days,
            "requireChangeAfterAdminSet": policy.require_change_after_admin_set,
            "defaults": defaults,
        })))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "passwordPolicy.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: RawUpdatePasswordPolicyInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid passwordPolicy.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid passwordPolicy.update input: input is required",
            )));
        }
    };

    if let Some(min_len) = parsed.min_length
        && !is_valid_password_min_length(min_len)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "minLength must be between 4 and 64",
        )));
    }
    if let Some(Some(days)) = parsed.expiration_days
        && !is_valid_password_expiration_days(days)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "expirationDays must be between 1 and 3650",
        )));
    }

    let patch = PasswordPolicyPatch {
        min_length: parsed.min_length,
        require_uppercase: parsed.require_uppercase,
        require_lowercase: parsed.require_lowercase,
        require_number: parsed.require_number,
        require_special_char: parsed.require_special_char,
        expiration_days: parsed.expiration_days,
        require_change_after_admin_set: parsed.require_change_after_admin_set,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let actor_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let policy = db.with_conn(|conn| {
            update_password_policy_tx(conn, anchor.as_ref(), &tenant_id, &actor_id, &patch)
        })?;
        let val = serde_json::to_value(policy)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
