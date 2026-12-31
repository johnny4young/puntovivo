//! Account recovery code procedures (`auth.{recoveryCodeStatus,
//! updateAccountRecoveryPolicy, acknowledgeEmergencyRecovery,
//! generateRecoveryCode, confirmRecoveryCodes, recoverWithCode}`).

use std::sync::atomic::{AtomicUsize, Ordering};

use pv_db::auth::{find_user_by_id, register_login_failure, register_login_success};
use pv_db::auth_recovery::{
    AckNoticeInput, HashedRecoveryCodeEntry, RECOVERY_CODE_BATCH_SIZE, RecoverWithCodeError,
    acknowledge_emergency_recovery_tx, apply_recovered_password_tx, confirm_recovery_codes_tx,
    find_recovery_target_and_candidates, generate_recovery_code_batch, get_recovery_code_status,
    normalize_recovery_code, replace_recovery_code_batch_tx, update_account_recovery_policy_tx,
};
use pv_db::password_policy::resolve_password_policy;
use pv_db::users::{PASSWORD_MAX_LENGTH, assert_password_meets_policy};
use pv_db::{js_string_len, nanoid_21, now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::auth::{
    assert_login_allowed, check_procedure_rate_limit, map_password_policy_err,
};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    argon2_slot, dummy_password_hash_blocking, hash_password_blocking, verify_password_blocking,
};

const PASSWORD_MIN_LENGTH_FLOOR: usize = 4;
const RECOVERY_VERIFICATION_SLOTS: usize = 2;
const RECOVERY_VERIFICATION_MAX_IN_FLIGHT: usize = RECOVERY_VERIFICATION_SLOTS + 4;

static RECOVERY_SEMAPHORE: Semaphore = Semaphore::const_new(RECOVERY_VERIFICATION_SLOTS);
static RECOVERY_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

struct RecoveryPermitGuard {
    _permit: SemaphorePermit<'static>,
}

impl Drop for RecoveryPermitGuard {
    fn drop(&mut self) {
        RECOVERY_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

struct RecoveryReservation;

impl RecoveryReservation {
    fn try_reserve() -> Option<Self> {
        let mut current = RECOVERY_IN_FLIGHT.load(Ordering::Acquire);
        loop {
            if current >= RECOVERY_VERIFICATION_MAX_IN_FLIGHT {
                return None;
            }
            match RECOVERY_IN_FLIGHT.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => current = actual,
            }
        }
    }

    async fn acquire(self) -> RecoveryPermitGuard {
        let permit = RECOVERY_SEMAPHORE.acquire().await.expect("never closed");
        std::mem::forget(self);
        RecoveryPermitGuard { _permit: permit }
    }
}

impl Drop for RecoveryReservation {
    fn drop(&mut self) {
        RECOVERY_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

fn require_admin<'a>(
    state: &AppState,
    ctx: &'a RequestContext,
    procedure: &str,
) -> Result<(&'a AuthUser, &'a str), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user, tenant_id))
}

fn invalid_recovery_err() -> TrpcError {
    TrpcError::new(
        TrpcCode::Unauthorized,
        "The email or recovery code is incorrect",
    )
    .with_error_code("AUTH_RECOVERY_INVALID")
}

pub async fn recovery_code_status(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auth.recoveryCodeStatus") {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let status = db.with_conn(|conn| get_recovery_code_status(conn, &tenant_id, &user.id))?;
        let val = serde_json::to_value(&status)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateAccountRecoveryPolicyInput {
    allow_os_auth: bool,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    current_password: Option<String>,
}

pub async fn update_account_recovery_policy(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auth.updateAccountRecoveryPolicy") {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = check_procedure_rate_limit(
        &state.config,
        state.db.db_path_fingerprint(),
        "auth.updateAccountRecoveryPolicy",
        &format!("user={}", user.id),
        10,
        15 * 60_000,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: UpdateAccountRecoveryPolicyInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid updateAccountRecoveryPolicy input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "updateAccountRecoveryPolicy input is required",
            )));
        }
    };
    if let Some(ref pwd) = parsed.current_password
        && pwd.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "currentPassword cannot be empty",
        )
        .with_zod_field_error("currentPassword", "currentPassword cannot be empty")));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let slot = if parsed.allow_os_auth {
        Some(argon2_slot().await)
    } else {
        None
    };

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if parsed.allow_os_auth {
            let db_user = db.with_conn(|conn| find_user_by_id(conn, &user.id))?;
            let matches_pwd = match (
                db_user.filter(|u| u.tenant_id == tenant_id),
                parsed.current_password.as_deref(),
                slot.as_ref(),
            ) {
                (Some(u), Some(pwd), Some(s)) => verify_password_blocking(s, &u.password_hash, pwd),
                _ => false,
            };
            drop(slot);
            if !matches_pwd {
                return Err(TrpcError::new(
                    TrpcCode::Unauthorized,
                    "Current password is incorrect",
                )
                .with_error_code("AUTH_CURRENT_PASSWORD_INCORRECT"));
            }
        }

        db.with_conn(|conn| {
            update_account_recovery_policy_tx(
                conn,
                anchor_key.as_ref(),
                &tenant_id,
                &user.id,
                parsed.allow_os_auth,
            )
        })?;
        Ok(ProcedureOutput::ok(json!({
            "allowOsAuth": parsed.allow_os_auth,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AckNoticeItemInput {
    recovered_user_id: String,
    at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcknowledgeEmergencyRecoveryInput {
    notices: Vec<AckNoticeItemInput>,
}

pub async fn acknowledge_emergency_recovery(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auth.acknowledgeEmergencyRecovery") {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: AcknowledgeEmergencyRecoveryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid acknowledgeEmergencyRecovery input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "acknowledgeEmergencyRecovery input is required",
            )));
        }
    };
    if parsed.notices.is_empty() || parsed.notices.len() > 100 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "notices must contain between 1 and 100 entries",
        )
        .with_zod_field_error("notices", "notices must contain between 1 and 100 entries")));
    }
    let mut acks = Vec::with_capacity(parsed.notices.len());
    for n in parsed.notices {
        let uid_len = js_string_len(&n.recovered_user_id);
        let at_len = js_string_len(&n.at);
        if !(1..=64).contains(&uid_len) || !(1..=64).contains(&at_len) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each notice must specify valid recoveredUserId and at values",
            )));
        }
        acks.push(AckNoticeInput {
            recovered_user_id: n.recovered_user_id,
            at: n.at,
        });
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            acknowledge_emergency_recovery_tx(
                conn,
                anchor_key.as_ref(),
                &tenant_id,
                &user.id,
                &acks,
            )
        })?;
        Ok(ProcedureOutput::ok(json!({ "acknowledged": true })))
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GenerateRecoveryCodeInput {
    current_password: String,
}

pub async fn generate_recovery_code(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auth.generateRecoveryCode") {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = check_procedure_rate_limit(
        &state.config,
        state.db.db_path_fingerprint(),
        "auth.generateRecoveryCode",
        &format!("user={}", user.id),
        5,
        15 * 60_000,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: GenerateRecoveryCodeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid generateRecoveryCode input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "generateRecoveryCode input is required",
            )));
        }
    };
    if parsed.current_password.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Current password is required",
        )
        .with_zod_field_error("currentPassword", "Current password is required")));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let slot = argon2_slot().await;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let db_user = db.with_conn(|conn| find_user_by_id(conn, &user.id))?;
        let valid = db_user
            .filter(|u| u.tenant_id == tenant_id)
            .is_some_and(|u| {
                verify_password_blocking(&slot, &u.password_hash, &parsed.current_password)
            });
        drop(slot);
        if !valid {
            return Err(
                TrpcError::new(TrpcCode::Unauthorized, "Current password is incorrect")
                    .with_error_code("AUTH_CURRENT_PASSWORD_INCORRECT"),
            );
        }

        let codes = generate_recovery_code_batch(RECOVERY_CODE_BATCH_SIZE);
        let mut entries = Vec::with_capacity(codes.len());
        for code in &codes {
            let norm = normalize_recovery_code(code);
            let hash = hash_password_blocking(&norm)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;
            entries.push(HashedRecoveryCodeEntry {
                id: nanoid_21(),
                code_hash: hash,
            });
        }

        db.with_conn(|conn| {
            replace_recovery_code_batch_tx(
                conn,
                anchor_key.as_ref(),
                &tenant_id,
                &user.id,
                &entries,
            )
        })?;

        Ok(ProcedureOutput::ok(json!({
            "code": codes[0],
            "codes": codes,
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

pub async fn confirm_recovery_codes(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "auth.confirmRecoveryCodes") {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            confirm_recovery_codes_tx(conn, anchor_key.as_ref(), &tenant_id, &user.id)
        })?;
        let val = serde_json::to_value(&out)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoverWithCodeInput {
    email: String,
    recovery_code: String,
    new_password: String,
}

pub async fn recover_with_code(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RecoverWithCodeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid recoverWithCode input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "recoverWithCode input is required",
            )));
        }
    };

    if js_string_len(&parsed.email) < 3 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid email address",
        )
        .with_zod_field_error("email", "Invalid email address")));
    }
    let email = parsed.email.trim().to_lowercase();
    let recovery_code = parsed.recovery_code.trim().to_string();
    if recovery_code.is_empty() || js_string_len(&recovery_code) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Recovery code is required",
        )
        .with_zod_field_error("recoveryCode", "Recovery code is required")));
    }
    let pwd_len = js_string_len(&parsed.new_password);
    if pwd_len < PASSWORD_MIN_LENGTH_FLOOR {
        let msg = format!("Password must be at least {PASSWORD_MIN_LENGTH_FLOOR} characters");
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, msg.clone())
            .with_zod_field_error("newPassword", &msg)));
    }
    if pwd_len > PASSWORD_MAX_LENGTH {
        let msg = format!("Password must be at most {PASSWORD_MAX_LENGTH} characters");
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, msg.clone())
            .with_zod_field_error("newPassword", &msg)));
    }

    let attempt_key = format!("recovery:{email}");
    let ip = ctx.client_ip.clone();
    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();

    let precheck = {
        let db = db.clone();
        let ip = ip.clone();
        let attempt_key = attempt_key.clone();
        move || -> Result<(&'static str, RecoveryReservation), TrpcError> {
            let dummy_hash = dummy_password_hash_blocking();
            // Check limits, reserve an in-flight slot, and count the attempt before queueing.
            let reservation =
                db.with_immediate_tx(|tx| -> Result<RecoveryReservation, TrpcError> {
                    assert_login_allowed(tx, &ip, &attempt_key)?;
                    let reservation = RecoveryReservation::try_reserve().ok_or_else(|| {
                        TrpcError::new(
                            TrpcCode::TooManyRequests,
                            "Too many recovery attempts in progress. Try again shortly.",
                        )
                        .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
                    })?;
                    register_login_failure(tx, &ip, &attempt_key, now_epoch_ms())?;
                    Ok(reservation)
                })?;
            Ok((dummy_hash, reservation))
        }
    };
    let (dummy_hash, reservation) = match tokio::task::spawn_blocking(precheck).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    let _recovery_permit = reservation.acquire().await;
    let slot = argon2_slot().await;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let now_iso = now_iso_utc();
        let (target_opt, candidate_rows) =
            db.with_conn(|conn| find_recovery_target_and_candidates(conn, &email, &now_iso))?;

        let normalized_code = normalize_recovery_code(&recovery_code);
        let slot_count = (RECOVERY_CODE_BATCH_SIZE + 1).max(candidate_rows.len());
        let mut matched_index: Option<usize> = None;
        for idx in 0..slot_count {
            let hash = candidate_rows
                .get(idx)
                .map(|r| r.code_hash.as_str())
                .unwrap_or(dummy_hash);
            let matched = verify_password_blocking(&slot, hash, &normalized_code);
            if matched && idx < candidate_rows.len() && matched_index.is_none() {
                matched_index = Some(idx);
            }
        }
        drop(slot);

        let matched_row = matched_index.and_then(|i| candidate_rows.get(i));
        let (Some(target), Some(matched_row)) = (target_opt, matched_row) else {
            return Err(invalid_recovery_err());
        };
        if !target.is_active || !target.tenant_active || target.role != "admin" {
            return Err(invalid_recovery_err());
        }

        let _ = db.with_conn(|conn| register_login_success(conn, &attempt_key));

        let policy = db.with_conn(|conn| resolve_password_policy(conn, &target.tenant_id))?;
        assert_password_meets_policy(&parsed.new_password, &policy)
            .map_err(map_password_policy_err)?;

        let new_password_hash = hash_password_blocking(&parsed.new_password)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;

        let remaining_count = db
            .with_conn(|conn| {
                apply_recovered_password_tx(
                    conn,
                    anchor_key.as_ref(),
                    &target.tenant_id,
                    &target.id,
                    &new_password_hash,
                    &matched_row.id,
                    &matched_row.code_hash,
                    &matched_row.kind,
                )
            })
            .map_err(|err| match err {
                RecoverWithCodeError::Invalid => invalid_recovery_err(),
                RecoverWithCodeError::Db(e) => TrpcError::from(e),
            })?;

        let _ = db.with_conn(|conn| register_login_success(conn, &email));

        Ok(ProcedureOutput::ok(json!({
            "success": true,
            "remainingCount": remaining_count,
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
