//! User administration procedures:
//! `users.{list,create,update,resetPassword,setStaffPin}`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pv_db::now_epoch_ms;
use pv_db::password_policy::{PASSWORD_MIN_LENGTH_FLOOR, resolve_password_policy};
use pv_db::users::{
    CreateUserInput, ListUsersInput, PASSWORD_MAX_LENGTH, UpdateUserInput, UserAdminError,
    assert_password_meets_policy, create_user_tx, find_user_pin_target, list_users,
    reset_user_password_tx, set_user_staff_pin_tx, update_user_tx, user_email_exists,
    user_exists_in_tenant,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    format_clear_refresh_cookie, hash_password_blocking, is_valid_staff_pin, staff_pin_credential,
};
use crate::{AppState, ServerConfig};

const USER_ROLES: &[&str] = &["admin", "manager", "cashier", "viewer"];

#[derive(Debug)]
struct RateBucket {
    count: usize,
    expires_at_ms: i64,
}

fn rate_buckets() -> &'static Mutex<HashMap<String, RateBucket>> {
    static BUCKETS: OnceLock<Mutex<HashMap<String, RateBucket>>> = OnceLock::new();
    BUCKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Only a development runtime may ask for it, as for sign-in.
fn is_rate_limit_bypassed(config: &ServerConfig) -> bool {
    if !config.is_development {
        return false;
    }
    let runtime_env = std::env::var("PUNTOVIVO_RUNTIME_ENV")
        .or_else(|_| std::env::var("NODE_ENV"))
        .unwrap_or_default();
    if std::env::var("PUNTOVIVO_E2E").as_deref() == Ok("1") && runtime_env != "production" {
        return true;
    }
    std::env::var("NODE_ENV").as_deref() == Ok("test")
        || std::env::var("VITEST").as_deref() == Ok("true")
        || std::env::var("VITEST_WORKER_ID").is_ok()
}

fn check_user_rate_limit(
    config: &ServerConfig,
    name: &str,
    user_id: &str,
    max: usize,
    window_ms: i64,
) -> Result<(), TrpcError> {
    if is_rate_limit_bypassed(config) {
        return Ok(());
    }
    let key = format!("{name}|user={user_id}");
    let now = now_epoch_ms();
    let mut map = rate_buckets().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, b| b.expires_at_ms > now);
    if map.len() >= 4096 && !map.contains_key(&key) {
        map.clear();
    }
    let entry = map.entry(key).or_insert(RateBucket {
        count: 0,
        expires_at_ms: now + window_ms,
    });
    if now >= entry.expires_at_ms {
        entry.count = 0;
        entry.expires_at_ms = now + window_ms;
    }
    if entry.count >= max {
        return Err(TrpcError::new(
            TrpcCode::TooManyRequests,
            "Too many requests, please try again later",
        )
        .with_error_code("RATE_LIMIT_EXCEEDED"));
    }
    entry.count += 1;
    Ok(())
}

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn normalize_strict_email(raw: &str) -> Result<String, TrpcError> {
    if raw.chars().count() < 3 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    let normalized = raw.trim().to_lowercase();
    let Some((local, domain)) = normalized.split_once('@') else {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || normalized.chars().any(char::is_whitespace)
    {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    Ok(normalized)
}

fn validate_baseline_password(raw: &str, field: &str) -> Result<(), TrpcError> {
    let len = raw.encode_utf16().count();
    if len < PASSWORD_MIN_LENGTH_FLOOR {
        let msg = format!("Password must be at least {PASSWORD_MIN_LENGTH_FLOOR} characters");
        return Err(
            TrpcError::new(TrpcCode::BadRequest, msg.clone()).with_zod_field_error(field, &msg)
        );
    }
    if len > PASSWORD_MAX_LENGTH {
        let msg = format!("Password must be at most {PASSWORD_MAX_LENGTH} characters");
        return Err(
            TrpcError::new(TrpcCode::BadRequest, msg.clone()).with_zod_field_error(field, &msg)
        );
    }
    Ok(())
}

fn map_user_err(err: UserAdminError) -> TrpcError {
    match err {
        UserAdminError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        UserAdminError::Conflict(msg) => TrpcError::new(TrpcCode::Conflict, msg),
        UserAdminError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        UserAdminError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        UserAdminError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListUsersInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreateUserInput {
    email: String,
    name: String,
    password: String,
    role: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdateUserInput {
    id: String,
    email: Option<String>,
    name: Option<String>,
    role: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawResetPasswordInput {
    id: String,
    new_password: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSetStaffPinInput {
    id: String,
    #[serde(deserialize_with = "super::required_nullable")]
    pin: Option<String>,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListUsersInput = match raw_input {
        None | Some(Value::Null) => RawListUsersInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid users.list input: {e}"),
                )));
            }
        },
    };
    if parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination bounds",
        )));
    }

    let (_, tenant_id) = match require_admin(state, ctx, "users.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = ListUsersInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_users(conn, &tenant_id, &input))?;
        let val = serde_json::to_value(out)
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawCreateUserInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid users.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let email = match normalize_strict_email(&parsed.email) {
        Ok(e) => e,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    if let Err(err) = validate_baseline_password(&parsed.password, "password") {
        return ProcedureOutcome::Handled(Err(err));
    }
    if !USER_ROLES.contains(&parsed.role.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid role",
        )
        .with_zod_field_error("role", "Invalid role")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "users.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "users.create",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if let Err(err) =
        check_user_rate_limit(&state.config, "users.create", &user.id, 20, 60 * 60_000)
    {
        finish_critical_command_err(&state.db, &tenant_id, "users.create", &cmd, &err);
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let password = parsed.password;
    let name = parsed.name;
    let role = parsed.role;
    let is_active = parsed.is_active;
    let cmd_clone = cmd.clone();
    let tenant_clone = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        let policy = db.with_conn(|conn| resolve_password_policy(conn, &tenant_clone))?;
        assert_password_meets_policy(&password, &policy).map_err(map_user_err)?;

        if db.with_conn(|conn| user_email_exists(conn, &email))? {
            return Err(TrpcError::new(
                TrpcCode::Conflict,
                "A user with this email already exists",
            ));
        }

        let password_hash = hash_password_blocking(&password)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;

        let input = CreateUserInput {
            email,
            name,
            password_hash,
            role,
            is_active,
            must_change_password: policy.require_change_after_admin_set,
        };
        let created = db
            .with_immediate_tx(|tx| {
                create_user_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_clone,
                    &user.id,
                    Some(&cmd_clone.device_id),
                    Some(&cmd_clone.envelope.operation_id),
                    Some(&cmd_clone.envelope.idempotency_key),
                    &input,
                )
            })
            .map_err(map_user_err)?;
        serde_json::to_value(created)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    })
    .await;

    match res {
        Ok(Ok(val)) => {
            finish_critical_command_ok(&state.db, &tenant_id, "users.create", &cmd, &val, &[]);
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err(&state.db, &tenant_id, "users.create", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err(&state.db, &tenant_id, "users.create", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
    }
}

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawUpdateUserInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid users.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    let email = match parsed.email.as_deref() {
        Some(e) => match normalize_strict_email(e) {
            Ok(v) => Some(v),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    if let Some(ref role) = parsed.role
        && !USER_ROLES.contains(&role.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid role",
        )
        .with_zod_field_error("role", "Invalid role")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "users.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "users.update",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let input = UpdateUserInput {
        id: parsed.id,
        email,
        name: parsed.name,
        role: parsed.role,
        is_active: parsed.is_active,
    };
    let cmd_clone = cmd.clone();
    let tenant_clone = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        let updated = db
            .with_immediate_tx(|tx| {
                update_user_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_clone,
                    &user.id,
                    Some(&cmd_clone.device_id),
                    Some(&cmd_clone.envelope.operation_id),
                    Some(&cmd_clone.envelope.idempotency_key),
                    &input,
                )
            })
            .map_err(map_user_err)?;
        serde_json::to_value(updated)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    })
    .await;

    match res {
        Ok(Ok(val)) => {
            finish_critical_command_ok(&state.db, &tenant_id, "users.update", &cmd, &val, &[]);
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err(&state.db, &tenant_id, "users.update", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err(&state.db, &tenant_id, "users.update", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
    }
}

pub async fn reset_password(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawResetPasswordInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid users.resetPassword input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Err(err) = validate_baseline_password(&parsed.new_password, "newPassword") {
        return ProcedureOutcome::Handled(Err(err));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "users.resetPassword") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = check_user_rate_limit(
        &state.config,
        "users.resetPassword",
        &user.id,
        10,
        60 * 60_000,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let is_self = parsed.id == user.id;
    let secure_cookies = ctx.secure_cookies;
    let device_id = active_device_id(ctx);
    let target_id = parsed.id;
    let new_password = parsed.new_password;

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if !db.with_conn(|conn| user_exists_in_tenant(conn, &tenant_id, &target_id))? {
            return Err(TrpcError::new(TrpcCode::NotFound, "User not found"));
        }
        let policy = db.with_conn(|conn| resolve_password_policy(conn, &tenant_id))?;
        assert_password_meets_policy(&new_password, &policy).map_err(map_user_err)?;

        let password_hash = hash_password_blocking(&new_password)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;

        db.with_immediate_tx(|tx| {
            reset_user_password_tx(
                tx,
                &tenant_id,
                &user.id,
                device_id.as_deref(),
                &target_id,
                &password_hash,
                policy.require_change_after_admin_set,
            )
        })
        .map_err(map_user_err)?;

        let data = json!({ "success": true, "id": target_id });
        if is_self {
            Ok(ProcedureOutput::with_cookies(
                data,
                vec![format_clear_refresh_cookie(secure_cookies)],
            ))
        } else {
            Ok(ProcedureOutput::ok(data))
        }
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

pub async fn set_staff_pin(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawSetStaffPinInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid users.setStaffPin input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref pin) = parsed.pin
        && !is_valid_staff_pin(pin)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "PIN must be 6 digits",
        )
        .with_zod_field_error("pin", "PIN must be 6 digits")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "users.setStaffPin") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "users.setStaffPin",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if let Err(err) = check_user_rate_limit(
        &state.config,
        "users.setStaffPin",
        &user.id,
        20,
        60 * 60_000,
    ) {
        finish_critical_command_err(&state.db, &tenant_id, "users.setStaffPin", &cmd, &err);
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let target_id = parsed.id;
    let pin = parsed.pin;
    let cmd_clone = cmd.clone();
    let tenant_clone = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        let target = db
            .with_conn(|conn| find_user_pin_target(conn, &tenant_clone, &target_id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "User not found"))?;
        if !target.was_configured && pin.is_none() {
            return Ok(json!({ "success": true, "id": target_id, "hasPin": false }));
        }

        let pin_hash = match pin {
            None => None,
            Some(raw_pin) => {
                let credential = staff_pin_credential(&raw_pin);
                let h = hash_password_blocking(&credential)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;
                Some(h)
            }
        };

        let has_pin = db
            .with_immediate_tx(|tx| {
                set_user_staff_pin_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_clone,
                    &user.id,
                    Some(&cmd_clone.device_id),
                    Some(&cmd_clone.envelope.operation_id),
                    Some(&cmd_clone.envelope.idempotency_key),
                    &target_id,
                    pin_hash.as_deref(),
                )
            })
            .map_err(map_user_err)?;
        Ok(json!({ "success": true, "id": target_id, "hasPin": has_pin }))
    })
    .await;

    match res {
        Ok(Ok(val)) => {
            finish_critical_command_ok(&state.db, &tenant_id, "users.setStaffPin", &cmd, &val, &[]);
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err(&state.db, &tenant_id, "users.setStaffPin", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err(&state.db, &tenant_id, "users.setStaffPin", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
    }
}
