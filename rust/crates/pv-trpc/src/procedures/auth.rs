//! Auth Wave 1 procedures: `auth.login`, `auth.me`, `auth.refresh`,
//! `auth.logout`, and `auth.switchableCashiers`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pv_db::auth::{
    RefreshRotationResult, bind_device_session, check_login_ip, check_login_username,
    check_staff_pin, create_refresh_family, find_active_device, find_tenant_by_id,
    find_user_by_email, find_user_by_id, list_switchable_cashiers,
    project_tenant_settings_for_client, prune_expired_refresh_families, register_login_failure,
    register_login_success, register_staff_pin_failure, register_staff_pin_success,
    resolve_password_change_state, rotate_refresh_family, update_user_password_hash,
};
use pv_db::auth_recovery::{
    ChangePasswordError, HashedRecoveryCodeEntry, RECOVERY_CODE_BATCH_SIZE, RegisterDeviceError,
    RegisterDeviceParams, SwitchStaffError, change_password_tx, find_switch_staff_target,
    generate_recovery_code_batch, logout_user_tx, normalize_recovery_code, register_device_tx,
    switch_staff_tx,
};
use pv_db::authority::{
    ReadClaimablePairingCodeOutcome, assert_active_authority_site, read_claimable_pairing_code,
};
use pv_db::health::current_schema_version;
use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::installation::{
    CompleteInstallationParams, InstallationSetupController, InstallationSetupError,
};
use pv_db::modules::VERTICAL_PRESET_IDS;
use pv_db::password_policy::resolve_password_policy;
use pv_db::users::{PASSWORD_MAX_LENGTH, assert_password_meets_policy};
use pv_db::{Connection, DbError, epoch_ms_to_iso_utc, js_string_len, now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::context::{RequestContext, require_protected, require_tenant, verify_token_against_db};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::authority::map_err as map_authority_err;
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    ACCESS_TOKEN_TTL_SECS, AuthTokenPayload, REFRESH_TOKEN_TTL_SECS, SessionCsrfIdentity,
    argon2_slot, create_session_csrf_token, dummy_password_hash_blocking,
    dummy_staff_pin_hash_blocking, format_clear_csrf_cookie, format_clear_refresh_cookie,
    format_csrf_set_cookie, format_refresh_set_cookie, hash_password_blocking,
    hash_password_with_slot, is_valid_csrf_token, is_valid_staff_pin, needs_rehash, sign_jwt,
    staff_pin_credential, verify_password_blocking,
};
use crate::{AppState, ServerConfig};

const REFRESH_RATE_LIMIT_MAX: u32 = 30;
const REFRESH_RATE_LIMIT_WINDOW_MS: i64 = 60_000;
const RATE_LIMIT_MAX_BUCKETS: usize = 4096;
pub(crate) const STAFF_PIN_SESSION_TTL_MS: i64 = 8 * 60 * 60 * 1000;
const PASSWORD_MIN_LENGTH_FLOOR: usize = 4;

/// Pure decision helper mirroring `isE2eBypassEnabled` in
/// `trpc/middleware/procedureRateLimit.ts`.
fn is_e2e_rate_limit_bypass_from(
    e2e: Option<&str>,
    runtime_env: Option<&str>,
    node_env: Option<&str>,
    has_playwright: bool,
    ci: Option<&str>,
) -> bool {
    if e2e.map(str::trim) != Some("1") {
        return false;
    }
    let norm_runtime = runtime_env.map(str::trim).filter(|s| !s.is_empty());
    let norm_node = node_env.map(str::trim).filter(|s| !s.is_empty());
    if norm_runtime.is_some_and(|v| v.eq_ignore_ascii_case("production"))
        || norm_node.is_some_and(|v| v.eq_ignore_ascii_case("production"))
    {
        return false;
    }
    let effective = norm_runtime.or(norm_node);
    effective
        .is_some_and(|v| v.eq_ignore_ascii_case("development") || v.eq_ignore_ascii_case("test"))
        || has_playwright
        || ci
            .map(str::trim)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Mirrors `isE2eBypassEnabled` in `trpc/middleware/procedureRateLimit.ts`. Only a development
/// runtime may ask for it, so inherited variables never lift the limits of a release.
pub(crate) fn is_e2e_rate_limit_bypass(config: &ServerConfig) -> bool {
    if !config.is_development {
        return false;
    }
    let e2e = std::env::var("PUNTOVIVO_E2E").ok();
    let runtime_env = std::env::var("PUNTOVIVO_RUNTIME_ENV").ok();
    let node_env = std::env::var("NODE_ENV").ok();
    let has_playwright = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_some();
    let ci = std::env::var("CI").ok();
    is_e2e_rate_limit_bypass_from(
        e2e.as_deref(),
        runtime_env.as_deref(),
        node_env.as_deref(),
        has_playwright,
        ci.as_deref(),
    )
}

type RateBuckets = HashMap<String, (u32, i64)>;

/// Counts one call, or returns the milliseconds to wait once `max` is reached. A full map drops
/// the bucket closest to expiry, exhausted ones last. It never refuses a new key: a flood of
/// invented addresses would lock every till out.
fn hit_bucket(
    map: &mut RateBuckets,
    key: String,
    max: u32,
    window_ms: i64,
    now_ms: i64,
) -> Result<(), i64> {
    map.retain(|_, &mut (_, reset_at)| reset_at > now_ms);
    if map.len() >= RATE_LIMIT_MAX_BUCKETS
        && !map.contains_key(&key)
        && let Some(evicted) = map
            .iter()
            .min_by_key(|(_, (count, reset_at))| (*count >= max, *reset_at))
            .map(|(k, _)| k.clone())
    {
        map.remove(&evicted);
    }
    let (count, reset_at) = map.entry(key).or_insert((0, now_ms + window_ms));
    if *count >= max {
        return Err(*reset_at - now_ms);
    }
    *count += 1;
    Ok(())
}

/// Process-local procedure rate-limit bucket mirroring `rateLimitFor` in
/// `trpc/middleware/procedureRateLimit.ts`, isolated per database fingerprint.
pub(crate) fn check_procedure_rate_limit(
    config: &ServerConfig,
    db_fingerprint: &str,
    procedure: &str,
    dimension_key: &str,
    max: u32,
    window_ms: i64,
) -> Result<(), TrpcError> {
    if is_e2e_rate_limit_bypass(config) {
        return Ok(());
    }
    // One map per procedure, so a flood in one cannot displace the counters of another.
    static BUCKETS: OnceLock<Mutex<HashMap<String, RateBuckets>>> = OnceLock::new();
    let mut maps = BUCKETS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let map = maps
        .entry(format!("{db_fingerprint}|{procedure}"))
        .or_default();
    hit_bucket(
        map,
        dimension_key.to_string(),
        max,
        window_ms,
        now_epoch_ms(),
    )
    .map_err(|_| {
        TrpcError::new(
            TrpcCode::TooManyRequests,
            "Too many requests. Please slow down and try again shortly.",
        )
        .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
    })
}

pub(crate) fn map_password_policy_err(err: pv_db::users::UserAdminError) -> TrpcError {
    match err {
        pv_db::users::UserAdminError::BadRequest {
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
        pv_db::users::UserAdminError::Db(e) => TrpcError::from(e),
        other => TrpcError::new(TrpcCode::BadRequest, format!("{other:?}")),
    }
}

fn check_refresh_rate_limit(config: &ServerConfig, ip: &str, now_ms: i64) -> Option<i64> {
    if is_e2e_rate_limit_bypass(config) {
        return None;
    }
    static BUCKETS: OnceLock<Mutex<RateBuckets>> = OnceLock::new();
    let mut map = BUCKETS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    hit_bucket(
        &mut map,
        ip.to_string(),
        REFRESH_RATE_LIMIT_MAX,
        REFRESH_RATE_LIMIT_WINDOW_MS,
        now_ms,
    )
    .err()
    .map(|wait_ms| ((wait_ms + 999) / 1000).max(1))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginInput {
    email: String,
    password: String,
}

fn build_access_claims(
    user: &pv_db::auth::UserRow,
    family_id: Option<String>,
    auth_method: Option<String>,
    auth_session_expires_at: Option<i64>,
) -> AuthTokenPayload {
    let iat = chrono::Utc::now().timestamp();
    AuthTokenPayload {
        user_id: user.id.clone(),
        tenant_id: user.tenant_id.clone(),
        email: user.email.clone(),
        role: user.role.clone(),
        session_version: user.session_version,
        token_type: "access".to_string(),
        auth_method,
        auth_session_expires_at,
        family_id,
        jti: None,
        iat,
        exp: iat + ACCESS_TOKEN_TTL_SECS,
    }
}

fn build_refresh_claims(
    user: &pv_db::auth::UserRow,
    family_id: String,
    jti: String,
    auth_method: Option<String>,
    auth_session_expires_at: Option<i64>,
) -> AuthTokenPayload {
    let iat = chrono::Utc::now().timestamp();
    AuthTokenPayload {
        user_id: user.id.clone(),
        tenant_id: user.tenant_id.clone(),
        email: user.email.clone(),
        role: user.role.clone(),
        session_version: user.session_version,
        token_type: "refresh".to_string(),
        auth_method,
        auth_session_expires_at,
        family_id: Some(family_id),
        jti: Some(jti),
        iat,
        exp: iat + REFRESH_TOKEN_TTL_SECS,
    }
}

pub(crate) fn assert_login_allowed(
    conn: &Connection,
    ip: &str,
    email: &str,
) -> Result<(), TrpcError> {
    let now_ms = now_epoch_ms();
    let exceeded = match check_login_ip(conn, ip, now_ms)? {
        None => check_login_username(conn, email, now_ms)?,
        by_ip => by_ip,
    };
    let Some(exc) = exceeded else {
        return Ok(());
    };
    Err(TrpcError::new(
        TrpcCode::TooManyRequests,
        format!(
            "Too many credential attempts. Try again in {} seconds.",
            exc.seconds_until_reset
        ),
    )
    .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
    .with_details(json!({
        "kind": exc.kind,
        "key": exc.key,
        "max": exc.max,
        "secondsUntilReset": exc.seconds_until_reset,
    })))
}

pub async fn login(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: LoginInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid login input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Login input is required",
            )));
        }
    };

    let email = parsed.email.trim().to_lowercase();
    if email.is_empty() || !email.contains('@') {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid email address",
        )
        .with_zod_field_error("email", "Invalid email address")));
    }
    if parsed.password.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Password is required",
        )
        .with_zod_field_error("password", "Password is required")));
    }

    let db = state.db.clone();
    let jwt_secret = state.config.jwt_secret.clone();
    let ip = ctx.client_ip.clone();
    let device_id = ctx.request_device_id.clone();
    let secure_cookies = ctx.secure_cookies;
    let password = parsed.password;

    // Refuse a blocked client before it queues for a hashing slot.
    let check = {
        let (db, ip, email) = (db.clone(), ip.clone(), email.clone());
        move || -> Result<&'static str, TrpcError> {
            db.with_conn(|conn| assert_login_allowed(conn, &ip, &email))?;
            Ok(dummy_password_hash_blocking())
        }
    };
    let dummy_hash = match tokio::task::spawn_blocking(check).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };
    let slot = argon2_slot().await;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        // Check again: attempts that shared the queue may have used up the limit since.
        db.with_conn(|conn| assert_login_allowed(conn, &ip, &email))?;
        let user_opt = db.with_conn(|conn| find_user_by_email(conn, &email))?;

        let Some(user) = user_opt else {
            // Equalize timing against unknown-email probes.
            let _ = verify_password_blocking(&slot, dummy_hash, &password);
            db.with_conn(|conn| register_login_failure(conn, &ip, &email, now_epoch_ms()))?;
            return Err(
                TrpcError::new(TrpcCode::Unauthorized, "Email or password is incorrect")
                    .with_error_code("AUTH_INVALID_CREDENTIALS"),
            );
        };

        // Verify password BEFORE checking is_active to prevent timing enumeration.
        let valid_password = verify_password_blocking(&slot, &user.password_hash, &password);
        if !valid_password {
            db.with_conn(|conn| register_login_failure(conn, &ip, &email, now_epoch_ms()))?;
            return Err(
                TrpcError::new(TrpcCode::Unauthorized, "Email or password is incorrect")
                    .with_error_code("AUTH_INVALID_CREDENTIALS"),
            );
        }

        if !user.is_active {
            db.with_conn(|conn| register_login_failure(conn, &ip, &email, now_epoch_ms()))?;
            return Err(TrpcError::new(
                TrpcCode::Unauthorized,
                "Your account has been disabled. Please contact an administrator.",
            )
            .with_error_code("AUTH_USER_DISABLED"));
        }

        let tenant = db.with_conn(|conn| find_tenant_by_id(conn, &user.tenant_id))?;
        let Some(tenant) = tenant.filter(|t| t.is_active) else {
            db.with_conn(|conn| register_login_failure(conn, &ip, &email, now_epoch_ms()))?;
            return Err(TrpcError::new(
                TrpcCode::Unauthorized,
                "Your organization has been disabled. Please contact support.",
            )
            .with_error_code("AUTH_TENANT_DISABLED"));
        };

        db.with_conn(|conn| register_login_success(conn, &email))?;
        drop(slot);

        // Best-effort lazy rehash if stored Argon2 params are weaker than pinned defaults.
        if needs_rehash(&user.password_hash)
            && let Ok(upgraded) = hash_password_blocking(&password)
        {
            let _ = db.with_conn(|conn| {
                update_user_password_hash(conn, &user.id, &upgraded, &now_iso_utc())
            });
        }

        let family = db.with_conn(
            |conn| -> Result<pv_db::auth::RefreshFamilyGrant, TrpcError> {
                let _ = prune_expired_refresh_families(conn, now_epoch_ms());
                let grant = create_refresh_family(conn, &user.tenant_id, &user.id, now_epoch_ms())?;
                if let Some(ref req_dev) = device_id
                    && let Some(active_dev) = find_active_device(conn, &user.tenant_id, req_dev)?
                {
                    let _ = bind_device_session(
                        conn,
                        &user.tenant_id,
                        &active_dev,
                        &user.id,
                        &grant.family_id,
                    );
                }
                Ok(grant)
            },
        )?;

        let access_token = sign_jwt(
            &jwt_secret,
            &build_access_claims(&user, Some(family.family_id.clone()), None, None),
        )
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;
        let refresh_token = sign_jwt(
            &jwt_secret,
            &build_refresh_claims(
                &user,
                family.family_id.clone(),
                family.jti.clone(),
                None,
                None,
            ),
        )
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;

        let csrf_token = create_session_csrf_token(
            &jwt_secret,
            &SessionCsrfIdentity {
                family_id: &family.family_id,
                tenant_id: &user.tenant_id,
                user_id: &user.id,
                session_version: user.session_version,
            },
        );

        let cookies = vec![
            format_refresh_set_cookie(&refresh_token, secure_cookies),
            format_csrf_set_cookie(&csrf_token, secure_cookies),
        ];

        Ok(ProcedureOutput::with_cookies(
            json!({
                "token": access_token,
                "user": {
                    "id": user.id,
                    "email": user.email,
                    "name": user.name,
                    "role": user.role,
                    "tenantId": user.tenant_id,
                },
                "tenant": {
                    "id": tenant.id,
                    "name": tenant.name,
                    "slug": tenant.slug,
                },
            }),
            cookies,
        ))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")));

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(err) => ProcedureOutcome::Handled(Err(err)),
    }
}

pub async fn me(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let auth_user = match require_protected(&state.db, ctx, "auth.me") {
        Ok(u) => u.clone(),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let (user, tenant, pwd_state) = db.with_conn(|conn| {
            let Some(user) = find_user_by_id(conn, &auth_user.id)? else {
                return Err(TrpcError::new(TrpcCode::NotFound, "User not found")
                    .with_error_code("AUTH_USER_NOT_FOUND"));
            };
            let tenant = find_tenant_by_id(conn, &user.tenant_id)?;
            let pwd_state = resolve_password_change_state(
                conn,
                &user.id,
                &user.tenant_id,
                auth_user.auth_method.as_deref(),
                Some(&user.created_at),
                now_epoch_ms(),
            )?;
            Ok((user, tenant, pwd_state))
        })?;

        let tenant_json = match tenant {
            Some(t) => json!({
                "id": t.id,
                "name": t.name,
                "slug": t.slug,
                "settings": project_tenant_settings_for_client(t.settings.as_deref()),
                "createdAt": t.created_at,
                "updatedAt": t.updated_at,
            }),
            None => Value::Null,
        };

        Ok(ProcedureOutput::ok(json!({
            "user": {
                "id": user.id,
                "email": user.email,
                "name": user.name,
                "role": user.role,
                "tenantId": user.tenant_id,
                "isActive": user.is_active,
                "passwordExpired": pwd_state.expired,
                "passwordExpiresAt": pwd_state.expires_at,
                "passwordChangeRequired": pwd_state.must_change,
                "createdAt": user.created_at,
                "updatedAt": user.updated_at,
            },
            "tenant": tenant_json,
        })))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")));

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(err) => ProcedureOutcome::Handled(Err(err)),
    }
}

pub async fn refresh(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Some(retry_secs) =
        check_refresh_rate_limit(&state.config, &ctx.client_ip, now_epoch_ms())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::TooManyRequests,
            format!("Too many refresh requests. Try again in {retry_secs} seconds."),
        )
        .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
        .with_details(json!({ "secondsUntilReset": retry_secs }))));
    }

    let db = state.db.clone();
    let jwt_secret = state.config.jwt_secret.clone();
    let refresh_cookie = ctx.refresh_cookie.clone();
    let device_id = ctx.request_device_id.clone();
    let secure_cookies = ctx.secure_cookies;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let clear_cookies = || {
            vec![
                format_clear_refresh_cookie(secure_cookies),
                format_clear_csrf_cookie(secure_cookies),
            ]
        };
        let err_with_cookies = |error: TrpcError, cookies: Vec<String>| -> ProcedureOutcome {
            ProcedureOutcome::HandledError {
                error,
                set_cookies: cookies
                    .into_iter()
                    .filter_map(|c| axum::http::HeaderValue::from_str(&c).ok())
                    .collect(),
            }
        };

        let Some(ref raw_cookie) = refresh_cookie else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::Unauthorized,
                "Refresh session is invalid or missing",
            )
            .with_error_code("AUTH_REFRESH_INVALID")));
        };

        let payload = match verify_token_against_db(&db, &jwt_secret, raw_cookie, "refresh") {
            Ok(Some(p)) => p,
            Ok(None) => {
                return err_with_cookies(
                    TrpcError::new(
                        TrpcCode::Unauthorized,
                        "Refresh session is invalid or missing",
                    )
                    .with_error_code("AUTH_REFRESH_INVALID"),
                    clear_cookies(),
                );
            }
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let user_opt = match db.with_conn(|conn| find_user_by_id(conn, &payload.user_id)) {
            Ok(u) => u,
            Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        };
        let Some(user) = user_opt.filter(|u| u.is_active) else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::Unauthorized,
                "User not found or disabled",
            )
            .with_error_code("AUTH_USER_DISABLED")));
        };

        let (family_id, jti, upgraded_legacy) = if let (Some(fid), Some(presented_jti)) =
            (payload.family_id.as_deref(), payload.jti.as_deref())
        {
            let rotation = match db.with_conn(|conn| {
                rotate_refresh_family(conn, fid, presented_jti, &user.id, now_epoch_ms())
            }) {
                Ok(r) => r,
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            };
            match rotation {
                RefreshRotationResult::Rotated { family_id, jti }
                | RefreshRotationResult::Reissued { family_id, jti } => (family_id, jti, false),
                RefreshRotationResult::Reused | RefreshRotationResult::Missing => {
                    return err_with_cookies(
                        TrpcError::new(
                            TrpcCode::Unauthorized,
                            "Refresh session is invalid or missing",
                        )
                        .with_error_code("AUTH_REFRESH_INVALID"),
                        clear_cookies(),
                    );
                }
            }
        } else {
            let grant = match db.with_conn(|conn| -> Result<_, pv_db::DbError> {
                let g = create_refresh_family(conn, &user.tenant_id, &user.id, now_epoch_ms())?;
                if let Some(ref req_dev) = device_id
                    && let Some(active_dev) = find_active_device(conn, &user.tenant_id, req_dev)?
                {
                    let _ = bind_device_session(
                        conn,
                        &user.tenant_id,
                        &active_dev,
                        &user.id,
                        &g.family_id,
                    );
                }
                Ok(g)
            }) {
                Ok(g) => g,
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            };
            (grant.family_id, grant.jti, true)
        };

        let access_token = match sign_jwt(
            &jwt_secret,
            &build_access_claims(
                &user,
                Some(family_id.clone()),
                payload.auth_method.clone(),
                payload.auth_session_expires_at,
            ),
        ) {
            Ok(t) => t,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e,
                )));
            }
        };

        let refresh_token = match sign_jwt(
            &jwt_secret,
            &build_refresh_claims(
                &user,
                family_id.clone(),
                jti,
                payload.auth_method,
                payload.auth_session_expires_at,
            ),
        ) {
            Ok(t) => t,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e,
                )));
            }
        };

        let mut cookies = vec![format_refresh_set_cookie(&refresh_token, secure_cookies)];
        if upgraded_legacy {
            let csrf = create_session_csrf_token(
                &jwt_secret,
                &SessionCsrfIdentity {
                    family_id: &family_id,
                    tenant_id: &user.tenant_id,
                    user_id: &user.id,
                    session_version: user.session_version,
                },
            );
            cookies.push(format_csrf_set_cookie(&csrf, secure_cookies));
        }

        ProcedureOutcome::Handled(Ok(ProcedureOutput::with_cookies(
            json!({ "token": access_token }),
            cookies,
        )))
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn logout(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let auth_user = match require_protected(&state.db, ctx, "auth.logout") {
        Ok(u) => u.clone(),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let secure_cookies = ctx.secure_cookies;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            logout_user_tx(
                conn,
                anchor_key.as_ref(),
                &auth_user.tenant_id,
                &auth_user.id,
            )
        })?;

        let cookies = vec![
            format_clear_refresh_cookie(secure_cookies),
            format_clear_csrf_cookie(secure_cookies),
        ];
        Ok(ProcedureOutput::with_cookies(
            json!({
                "success": true,
                "message": "Logged out successfully",
            }),
            cookies,
        ))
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
struct SwitchStaffInput {
    target_user_id: String,
    pin: String,
}

fn staff_pin_rate_limit_err(exc: pv_db::auth::RateLimitExceeded) -> TrpcError {
    TrpcError::new(
        TrpcCode::TooManyRequests,
        format!(
            "Too many credential attempts. Try again in {} seconds.",
            exc.seconds_until_reset
        ),
    )
    .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
    .with_details(json!({
        "kind": exc.kind,
        "max": exc.max,
        "secondsUntilReset": exc.seconds_until_reset,
    }))
}

pub async fn switch_staff(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (actor, tenant_id) = match require_tenant(&state.db, ctx, "auth.switchStaff", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(actor.role.as_str(), "admin" | "manager" | "cashier") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Insufficient permissions",
        )));
    }

    let parsed: SwitchStaffInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid switchStaff input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "switchStaff input is required",
            )));
        }
    };
    if parsed.target_user_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Target user is required",
        )
        .with_zod_field_error("targetUserId", "Target user is required")));
    }
    if !is_valid_staff_pin(&parsed.pin) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Staff PIN must contain exactly 6 digits",
        )
        .with_zod_field_error("pin", "Staff PIN must contain exactly 6 digits")));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let jwt_secret = state.config.jwt_secret.clone();
    let requested_device_id = ctx.request_device_id.clone();
    let secure_cookies = ctx.secure_cookies;

    // Check PIN rate limit before queueing for an Argon2 slot.
    let precheck = {
        let db = db.clone();
        let tenant_id = tenant_id.clone();
        let actor_id = actor.id.clone();
        let target_id = parsed.target_user_id.clone();
        move || -> Result<&'static str, TrpcError> {
            db.with_conn(|conn| -> Result<(), TrpcError> {
                if let Some(exc) =
                    check_staff_pin(conn, &tenant_id, &actor_id, &target_id, now_epoch_ms())?
                {
                    return Err(staff_pin_rate_limit_err(exc));
                }
                Ok(())
            })?;
            Ok(dummy_staff_pin_hash_blocking())
        }
    };
    let dummy_pin_hash = match tokio::task::spawn_blocking(precheck).await {
        Ok(Ok(h)) => h,
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };
    let slot = argon2_slot().await;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exceeded = db.with_conn(|conn| {
            check_staff_pin(
                conn,
                &tenant_id,
                &actor.id,
                &parsed.target_user_id,
                now_epoch_ms(),
            )
        })?;
        if let Some(exc) = exceeded {
            drop(slot);
            return Err(staff_pin_rate_limit_err(exc));
        }
        let target = db
            .with_conn(|conn| find_switch_staff_target(conn, &tenant_id, &parsed.target_user_id))?;
        let verify_hash = target
            .as_ref()
            .and_then(|t| t.staff_pin_hash.as_deref())
            .unwrap_or(dummy_pin_hash);
        let pin_matches =
            verify_password_blocking(&slot, verify_hash, &staff_pin_credential(&parsed.pin));
        drop(slot);

        let Some(target) =
            target.filter(|t| t.staff_pin_hash.is_some() && pin_matches && t.id != actor.id)
        else {
            db.with_immediate_tx(|tx| {
                register_staff_pin_failure(
                    tx,
                    &tenant_id,
                    &actor.id,
                    &parsed.target_user_id,
                    now_epoch_ms(),
                )
            })?;
            return Err(
                TrpcError::new(TrpcCode::Unauthorized, "Cashier or PIN is invalid")
                    .with_error_code("AUTH_STAFF_PIN_INVALID"),
            );
        };
        let expected_pin_hash = target.staff_pin_hash.as_deref().unwrap_or_default();

        let Some(req_dev) = requested_device_id.filter(|s| !s.is_empty()) else {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "x-device-id header is required before switching staff",
            )
            .with_error_code("DEVICE_NOT_REGISTERED"));
        };
        let active_device_id =
            db.with_conn(|conn| find_active_device(conn, &tenant_id, &req_dev))?;
        let Some(device_id) = active_device_id else {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Device is missing, inactive, or belongs to another tenant",
            )
            .with_error_code("DEVICE_NOT_REGISTERED")
            .with_details(json!({ "deviceId": req_dev })));
        };

        let _ = db.with_conn(|conn| prune_expired_refresh_families(conn, now_epoch_ms()));
        let session_expires_at_ms = now_epoch_ms() + STAFF_PIN_SESSION_TTL_MS;

        let handoff = db
            .with_conn(|conn| {
                switch_staff_tx(
                    conn,
                    anchor_key.as_ref(),
                    &tenant_id,
                    &actor.id,
                    &actor.role,
                    actor.session_version,
                    &target.id,
                    expected_pin_hash,
                    &device_id,
                    session_expires_at_ms,
                )
            })
            .map_err(|err| match err {
                SwitchStaffError::IdentityChanged(msg) => {
                    TrpcError::new(TrpcCode::Unauthorized, msg)
                        .with_error_code("AUTH_IDENTITY_CHANGED")
                }
                SwitchStaffError::Db(e) => TrpcError::from(e),
            })?;

        let _ = db.with_conn(|conn| register_staff_pin_success(conn, &tenant_id, &target.id));

        let access_token = sign_jwt(
            &jwt_secret,
            &build_access_claims(
                &handoff.target,
                Some(handoff.family.family_id.clone()),
                Some("staff_pin".to_string()),
                Some(session_expires_at_ms),
            ),
        )
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;
        let refresh_token = sign_jwt(
            &jwt_secret,
            &build_refresh_claims(
                &handoff.target,
                handoff.family.family_id.clone(),
                handoff.family.jti.clone(),
                Some("staff_pin".to_string()),
                Some(session_expires_at_ms),
            ),
        )
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;
        let csrf_token = create_session_csrf_token(
            &jwt_secret,
            &SessionCsrfIdentity {
                family_id: &handoff.family.family_id,
                tenant_id: &handoff.target.tenant_id,
                user_id: &handoff.target.id,
                session_version: handoff.target.session_version,
            },
        );
        let cookies = vec![
            format_refresh_set_cookie(&refresh_token, secure_cookies),
            format_csrf_set_cookie(&csrf_token, secure_cookies),
        ];

        Ok(ProcedureOutput::with_cookies(
            json!({
                "token": access_token,
                "user": {
                    "id": handoff.target.id,
                    "email": handoff.target.email,
                    "name": handoff.target.name,
                    "role": handoff.target.role,
                    "tenantId": handoff.target.tenant_id,
                },
                "sessionExpiresAt": epoch_ms_to_iso_utc(session_expires_at_ms),
            }),
            cookies,
        ))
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
struct ChangePasswordInput {
    current_password: String,
    new_password: String,
}

pub async fn change_password(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "auth.changePassword", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_val = raw_input.unwrap_or(Value::Null);

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "auth.changePassword",
        &raw_val,
    )
    .await
    {
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if let Err(err) = check_procedure_rate_limit(
        &state.config,
        state.db.db_path_fingerprint(),
        "auth.changePassword",
        &format!("user={}", user.id),
        5,
        15 * 60_000,
    ) {
        finish_critical_command_err_async(&state.db, &tenant_id, "auth.changePassword", cmd, &err)
            .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: ChangePasswordInput = match serde_json::from_value(raw_val) {
        Ok(i) => i,
        Err(err) => {
            let e = TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid changePassword input: {err}"),
            );
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "auth.changePassword",
                cmd,
                &e,
            )
            .await;
            return ProcedureOutcome::Handled(Err(e));
        }
    };
    if parsed.current_password.is_empty() {
        let e = TrpcError::new(TrpcCode::BadRequest, "Current password is required")
            .with_zod_field_error("currentPassword", "Current password is required");
        finish_critical_command_err_async(&state.db, &tenant_id, "auth.changePassword", cmd, &e)
            .await;
        return ProcedureOutcome::Handled(Err(e));
    }
    let new_len = js_string_len(&parsed.new_password);
    if new_len < PASSWORD_MIN_LENGTH_FLOOR {
        let msg = format!("Password must be at least {PASSWORD_MIN_LENGTH_FLOOR} characters");
        let e = TrpcError::new(TrpcCode::BadRequest, msg.clone())
            .with_zod_field_error("newPassword", &msg);
        finish_critical_command_err_async(&state.db, &tenant_id, "auth.changePassword", cmd, &e)
            .await;
        return ProcedureOutcome::Handled(Err(e));
    }
    if new_len > PASSWORD_MAX_LENGTH {
        let msg = format!("Password must be at most {PASSWORD_MAX_LENGTH} characters");
        let e = TrpcError::new(TrpcCode::BadRequest, msg.clone())
            .with_zod_field_error("newPassword", &msg);
        finish_critical_command_err_async(&state.db, &tenant_id, "auth.changePassword", cmd, &e)
            .await;
        return ProcedureOutcome::Handled(Err(e));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let secure_cookies = ctx.secure_cookies;

    let slot = argon2_slot().await;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let result_val = json!({
            "success": true,
            "message": "Password changed successfully",
        });

        let work = (|| -> Result<ProcedureOutput, TrpcError> {
            let (policy, db_user) = db.with_conn(|conn| -> Result<_, DbError> {
                let policy = resolve_password_policy(conn, &tenant_id)?;
                let u = find_user_by_id(conn, &user.id)?;
                Ok((policy, u))
            })?;
            assert_password_meets_policy(&parsed.new_password, &policy)
                .map_err(map_password_policy_err)?;
            let Some(db_user) = db_user else {
                return Err(TrpcError::new(TrpcCode::NotFound, "User not found")
                    .with_error_code("AUTH_USER_NOT_FOUND"));
            };
            let valid =
                verify_password_blocking(&slot, &db_user.password_hash, &parsed.current_password);
            drop(slot);
            if !valid {
                return Err(TrpcError::new(
                    TrpcCode::Unauthorized,
                    "Current password is incorrect",
                )
                .with_error_code("AUTH_CURRENT_PASSWORD_INCORRECT"));
            }
            if parsed.new_password == parsed.current_password {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "New password must be different from your current password",
                )
                .with_error_code("AUTH_PASSWORD_REUSE"));
            }

            let new_hash = hash_password_blocking(&parsed.new_password)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e))?;

            let guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "auth.changePassword",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            db.with_conn(|conn| {
                change_password_tx(
                    conn,
                    anchor_key.as_ref(),
                    &tenant_id,
                    &user.id,
                    &db_user.password_hash,
                    user.session_version,
                    &new_hash,
                    &guard,
                    &result_val,
                )
            })
            .map_err(|err| match err {
                ChangePasswordError::IdentityChanged(msg) => {
                    TrpcError::new(TrpcCode::Unauthorized, msg)
                        .with_error_code("AUTH_IDENTITY_CHANGED")
                }
                ChangePasswordError::Db(e) => TrpcError::from(e),
            })?;

            finish_critical_command_ok(
                &db,
                &tenant_id,
                "auth.changePassword",
                &cmd,
                &result_val,
                &[],
            );
            let cookies = vec![
                format_clear_refresh_cookie(secure_cookies),
                format_clear_csrf_cookie(secure_cookies),
            ];
            Ok(ProcedureOutput::with_cookies(result_val.clone(), cookies))
        })();

        match work {
            Ok(out) => Ok(out),
            Err(err) => {
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, "auth.changePassword", &cmd, &err)
                {
                    let cookies = vec![
                        format_clear_refresh_cookie(secure_cookies),
                        format_clear_csrf_cookie(secure_cookies),
                    ];
                    return Ok(ProcedureOutput::with_cookies(committed, cookies));
                }
                Err(err)
            }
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterDeviceInput {
    kind: String,
    name: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    device_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    site_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    pairing_code: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
    #[serde(default)]
    db_schema_version: Option<i64>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    metadata: Option<Map<String, Value>>,
}

pub async fn register_device(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "auth.registerDevice", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = check_procedure_rate_limit(
        &state.config,
        state.db.db_path_fingerprint(),
        "auth.registerDevice",
        &format!("ip={}", ctx.client_ip),
        10,
        60 * 60_000,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: RegisterDeviceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid registerDevice input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "registerDevice input is required",
            )));
        }
    };

    if !matches!(parsed.kind.as_str(), "desktop" | "web" | "hub_client") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid device kind",
        )
        .with_zod_field_error("kind", "Invalid device kind")));
    }
    let name_len = js_string_len(&parsed.name);
    if !(1..=120).contains(&name_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Device name must be between 1 and 120 characters",
        )
        .with_zod_field_error("name", "Device name must be between 1 and 120 characters")));
    }
    if let Some(ref did) = parsed.device_id
        && !(8..=64).contains(&js_string_len(did))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "deviceId must be between 8 and 64 characters",
        )
        .with_zod_field_error("deviceId", "deviceId must be between 8 and 64 characters")));
    }
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }
    if let Some(ref code) = parsed.pairing_code
        && !(4..=32).contains(&js_string_len(code))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "pairingCode must be between 4 and 32 characters",
        )
        .with_zod_field_error(
            "pairingCode",
            "pairingCode must be between 4 and 32 characters",
        )));
    }
    if let Some(ref av) = parsed.app_version
        && !(1..=80).contains(&js_string_len(av))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "appVersion must be between 1 and 80 characters",
        )
        .with_zod_field_error(
            "appVersion",
            "appVersion must be between 1 and 80 characters",
        )));
    }
    if let Some(sv) = parsed.db_schema_version
        && sv < 0
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "dbSchemaVersion must be non-negative",
        )
        .with_zod_field_error("dbSchemaVersion", "dbSchemaVersion must be non-negative")));
    }

    if ctx.paired_site_id.is_some()
        && let Some(ref bound_dev) = ctx.bound_device_id
        && parsed.device_id.as_deref() != Some(bound_dev.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "A session bound to a paired device cannot rebind to another device",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let ctx_paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let pairing_code_row = if let Some(ref raw_code) = parsed.pairing_code {
            match db
                .with_conn(|conn| read_claimable_pairing_code(conn, &tenant_id, raw_code))
                .map_err(map_authority_err)?
            {
                ReadClaimablePairingCodeOutcome::Claimable(row) => Some(row),
                ReadClaimablePairingCodeOutcome::Expired => {
                    return Err(
                        TrpcError::new(TrpcCode::Conflict, "Pairing code has expired")
                            .with_error_code("AUTHORITY_PAIRING_CODE_EXPIRED"),
                    );
                }
            }
        } else {
            None
        };
        let code_site_id = pairing_code_row.as_ref().map(|p| p.site_id.as_str());

        if let Some(ref req_site) = parsed.site_id {
            let granted_site = code_site_id.or(ctx_paired_site_id.as_deref());
            if granted_site.is_some_and(|g| g != req_site.as_str()) {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "This terminal is paired to a different site and cannot register for another",
                )
                .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
            }
            db.with_conn(|conn| assert_active_authority_site(conn, &tenant_id, req_site))
                .map_err(map_authority_err)?;
        }

        let db_schema_version = match parsed.db_schema_version {
            Some(v) => Some(v),
            None => db.with_conn(|conn| Ok::<_, DbError>(current_schema_version(conn)))?,
        };
        let metadata_json = parsed.metadata.map(|m| Value::Object(m).to_string());

        let registered = db
            .with_conn(|conn| {
                register_device_tx(
                    conn,
                    anchor_key.as_ref(),
                    &RegisterDeviceParams {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        kind: &parsed.kind,
                        name: &parsed.name,
                        device_id: parsed.device_id.as_deref(),
                        paired_site_id: if code_site_id.is_some() {
                            None
                        } else {
                            parsed.site_id.as_deref()
                        },
                        refuse_new_site_binding: user.role != "admin" && code_site_id.is_none(),
                        app_version: parsed.app_version.as_deref(),
                        db_schema_version,
                        metadata_json,
                        pairing_claim: pairing_code_row
                            .as_ref()
                            .zip(parsed.pairing_code.as_deref()),
                        family_id: user.family_id.as_deref(),
                    },
                )
            })
            .map_err(|err| match err {
                RegisterDeviceError::PairedSiteMismatch(msg) => {
                    TrpcError::new(TrpcCode::Forbidden, msg)
                        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")
                }
                RegisterDeviceError::SiteAuthorizationRequired => TrpcError::new(
                    TrpcCode::Forbidden,
                    "Only an administrator or a valid pairing code may bind a hub client to a site",
                )
                .with_error_code("DEVICE_SITE_AUTHORIZATION_REQUIRED"),
                RegisterDeviceError::IdentityChanged => TrpcError::new(
                    TrpcCode::Unauthorized,
                    "The active user for this device changed before registration completed",
                )
                .with_error_code("AUTH_IDENTITY_CHANGED"),
                RegisterDeviceError::Authority(e) => map_authority_err(e),
                RegisterDeviceError::Db(e) => TrpcError::from(e),
            })?;

        let val = serde_json::to_value(&registered)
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

pub async fn switchable_cashiers(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "auth.switchableCashiers", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if !matches!(user.role.as_str(), "admin" | "manager" | "cashier") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Insufficient permissions",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| list_switchable_cashiers(conn, &tenant_id, &user.id))?;
        let val = serde_json::to_value(rows)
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

// ============================================================================
// auth.setupStatus & auth.completeSetup
// ============================================================================

fn is_local_setup_origin(origin: Option<&str>) -> bool {
    let Some(raw) = origin else {
        return false;
    };
    if raw == "puntovivo-app://app" {
        return true;
    }
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_ok = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    host_ok && parsed.origin().ascii_serialization() == raw
}

fn assert_installation_setup_access(ctx: &RequestContext) -> Result<(), TrpcError> {
    if !ctx.peer_is_loopback || !is_local_setup_origin(ctx.origin.as_deref()) {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Create the installation owner from this computer, not a remote HTTP connection",
        )
        .with_error_code("SETUP_LOCAL_ACCESS_REQUIRED"));
    }
    let csrf_ok = match (ctx.csrf_cookie.as_deref(), ctx.csrf_header.as_deref()) {
        (Some(cookie), Some(hdr))
            if is_valid_csrf_token(cookie)
                && is_valid_csrf_token(hdr)
                && cookie.len() == hdr.len() =>
        {
            use subtle::ConstantTimeEq as _;
            bool::from(cookie.as_bytes().ct_eq(hdr.as_bytes()))
        }
        _ => false,
    };
    if !csrf_ok {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Reload the installation page before submitting again",
        )
        .with_error_code("SETUP_CSRF_REQUIRED"));
    }
    Ok(())
}

pub async fn setup_status(state: &AppState, _ctx: &RequestContext) -> ProcedureOutcome {
    let db = state.db.clone();
    let setup = state.installation_setup.clone();
    let has_upstream = state.proxy.is_some();
    let res = tokio::task::spawn_blocking(move || -> Result<Option<ProcedureOutput>, TrpcError> {
        // In hybrid proxy mode, Fastify owns the launcher-retrieved setup token while setup is pending.
        if has_upstream && !db.with_conn(|conn| InstallationSetupController::is_settled(conn))? {
            return Ok(None);
        }
        let status = db.with_conn(|conn| setup.get_status(conn))?;
        let val = serde_json::to_value(status)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(Some(ProcedureOutput::ok(val)))
    })
    .await;

    match res {
        Ok(Ok(Some(out))) => ProcedureOutcome::Handled(Ok(out)),
        Ok(Ok(None)) => ProcedureOutcome::FallbackToFastify,
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCompleteSetupInput {
    token: String,
    owner_name: String,
    email: String,
    password: String,
    business_name: String,
    site_name: String,
    country_code: String,
    preset_id: String,
}

fn map_setup_err(err: InstallationSetupError) -> TrpcError {
    match err {
        InstallationSetupError::AlreadyCompleted => TrpcError::new(
            TrpcCode::Conflict,
            "Installation setup is not available; sign in with the existing owner",
        )
        .with_error_code("SETUP_ALREADY_COMPLETED"),
        InstallationSetupError::TokenInvalid => TrpcError::new(
            TrpcCode::Unauthorized,
            "The installation code is invalid or no longer available",
        )
        .with_error_code("SETUP_TOKEN_INVALID"),
        InstallationSetupError::Busy => TrpcError::new(
            TrpcCode::TooManyRequests,
            "Installation setup is busy; retry shortly",
        )
        .with_error_code("SETUP_BUSY"),
        InstallationSetupError::CountryInvalid => TrpcError::new(
            TrpcCode::BadRequest,
            "Select a country from the installation catalog",
        )
        .with_error_code("SETUP_COUNTRY_INVALID"),
        InstallationSetupError::Db(e) => TrpcError::from(e),
    }
}

fn is_valid_setup_email(email: &str) -> bool {
    if email.len() < 3 || email.len() > 254 || email.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) && labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
}

pub async fn complete_setup(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    // In hybrid proxy mode, Fastify owns the installation capability token;
    // `edge.rs` already enforced the loopback/proxy boundary before dispatch.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    if let Err(err) = check_procedure_rate_limit(
        &state.config,
        &state.config.db_path,
        "auth.completeSetup",
        &format!("ip={}", ctx.client_ip),
        10,
        60_000,
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Err(err) = assert_installation_setup_access(ctx) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: RawCompleteSetupInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid completeSetup input: {e}"),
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

    let token_hex = parsed.token.trim().to_ascii_lowercase();
    if token_hex.len() != 64 || !token_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid installation token",
        )
        .with_zod_field_error("token", "Invalid installation token")));
    }
    let owner_name = parsed.owner_name.trim().to_string();
    let business_name = parsed.business_name.trim().to_string();
    let site_name = parsed.site_name.trim().to_string();
    let email = parsed.email.trim().to_lowercase();
    if owner_name.is_empty() || js_string_len(&owner_name) > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid owner name",
        )
        .with_zod_field_error("ownerName", "Invalid owner name")));
    }
    if business_name.is_empty() || js_string_len(&business_name) > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid business name",
        )
        .with_zod_field_error("businessName", "Invalid business name")));
    }
    if site_name.is_empty() || js_string_len(&site_name) > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid site name",
        )
        .with_zod_field_error("siteName", "Invalid site name")));
    }
    if !is_valid_setup_email(&email) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid email address",
        )
        .with_zod_field_error("email", "Invalid email address")));
    }
    let pwd_len = js_string_len(&parsed.password);
    if !(PASSWORD_MIN_LENGTH_FLOOR..=PASSWORD_MAX_LENGTH).contains(&pwd_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Password does not meet length requirements",
        )
        .with_zod_field_error("password", "Password does not meet length requirements")));
    }
    if parsed.country_code.len() != 2
        || !parsed.country_code.bytes().all(|b| b.is_ascii_uppercase())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid countryCode",
        )
        .with_zod_field_error("countryCode", "Invalid countryCode")));
    }
    if !VERTICAL_PRESET_IDS.contains(&parsed.preset_id.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid presetId",
        )
        .with_zod_field_error("presetId", "Invalid presetId")));
    }

    let db = state.db.clone();
    let setup = state.installation_setup.clone();
    let country_for_check = parsed.country_code.clone();
    let begin_res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| setup.begin_complete(conn, &token_hex, &country_for_check))
    })
    .await;
    let mut hashing_guard = match begin_res {
        Ok(Ok(guard)) => guard,
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(map_setup_err(err))),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    let recovery_codes = generate_recovery_code_batch(RECOVERY_CODE_BATCH_SIZE);
    let password_plain = parsed.password;
    let codes_for_hash = recovery_codes.clone();
    let hash_res = async {
        let permit = argon2_slot().await;
        tokio::task::spawn_blocking(
            move || -> Result<(String, Vec<HashedRecoveryCodeEntry>), String> {
                let password_hash = hash_password_with_slot(&permit, &password_plain)?;
                let mut entries = Vec::with_capacity(codes_for_hash.len());
                for code in &codes_for_hash {
                    let normalized = normalize_recovery_code(code);
                    let code_hash = hash_password_with_slot(&permit, &normalized)?;
                    entries.push(HashedRecoveryCodeEntry {
                        id: pv_db::nanoid_21(),
                        code_hash,
                    });
                }
                Ok((password_hash, entries))
            },
        )
        .await
        .map_err(|e| format!("task join: {e}"))?
    }
    .await;

    let (password_hash, recovery_entries) = match hash_res {
        Ok(pair) => pair,
        Err(msg) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                msg,
            )));
        }
    };

    let db = state.db.clone();
    let setup = state.installation_setup.clone();
    let anchor = state.audit_anchor.clone();
    let country_code = parsed.country_code;
    let preset_id = parsed.preset_id;
    let tx_res = tokio::task::spawn_blocking(move || {
        let result = db.with_immediate_tx(|tx| {
            setup.complete_in_tx(
                tx,
                anchor.as_ref(),
                &CompleteInstallationParams {
                    owner_name: &owner_name,
                    email: &email,
                    password_hash: &password_hash,
                    business_name: &business_name,
                    site_name: &site_name,
                    country_code: &country_code,
                    preset_id: &preset_id,
                    recovery_entries: &recovery_entries,
                },
            )
        });
        if result.is_ok() {
            hashing_guard.mark_completed();
        }
        drop(hashing_guard);
        result
    })
    .await;

    match tx_res {
        Ok(Ok(())) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "created": true,
            "recoveryCodes": recovery_codes,
        })))),
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(map_setup_err(err))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_procedure_forgets_a_throttled_bucket_last() {
        const FLOOD: usize = RATE_LIMIT_MAX_BUCKETS + 1;
        const MINUTE: i64 = 60_000;
        let config = ServerConfig::from_env();
        let hit = |db: &str, procedure: &str, key: &str, max, window_ms| {
            check_procedure_rate_limit(&config, db, procedure, key, max, window_ms).is_ok()
        };

        // Another procedure with a longer window fills up.
        assert!(hit(
            "flood-other",
            "auth.changePassword",
            "user=u",
            1,
            15 * MINUTE
        ));
        for i in 0..FLOOD {
            hit(
                "flood-other",
                "auth.registerDevice",
                &i.to_string(),
                10,
                60 * MINUTE,
            );
        }
        assert!(!hit(
            "flood-other",
            "auth.changePassword",
            "user=u",
            1,
            15 * MINUTE
        ));

        // Newcomers to the same procedure, all expiring after the throttled bucket.
        for _ in 0..2 {
            assert!(hit(
                "flood-own",
                "auth.registerDevice",
                "ip=a",
                2,
                15 * MINUTE
            ));
        }
        for i in 0..FLOOD {
            assert!(hit(
                "flood-own",
                "auth.registerDevice",
                &i.to_string(),
                2,
                60 * MINUTE
            ));
        }
        assert!(!hit(
            "flood-own",
            "auth.registerDevice",
            "ip=a",
            2,
            15 * MINUTE
        ));

        // With every bucket exhausted, a newcomer still gets in: the first to expire makes room.
        assert!(hit("flood-full", "auth.registerDevice", "first", 1, MINUTE));
        for i in 1..RATE_LIMIT_MAX_BUCKETS {
            assert!(hit(
                "flood-full",
                "auth.registerDevice",
                &i.to_string(),
                1,
                60 * MINUTE
            ));
        }
        assert!(hit(
            "flood-full",
            "auth.registerDevice",
            "newcomer",
            1,
            60 * MINUTE
        ));
        assert!(!hit(
            "flood-full",
            "auth.registerDevice",
            "1",
            1,
            60 * MINUTE
        ));
    }

    #[test]
    fn e2e_rate_limit_bypass_never_triggers_in_production() {
        assert!(!is_e2e_rate_limit_bypass_from(
            Some("1"),
            Some(""),
            Some("production"),
            false,
            Some("true"),
        ));
        assert!(!is_e2e_rate_limit_bypass_from(
            Some("1"),
            Some("PRODUCTION"),
            None,
            true,
            Some("true"),
        ));
        assert!(!is_e2e_rate_limit_bypass_from(
            Some("1"),
            Some("development"),
            Some("production"),
            true,
            Some("true"),
        ));
        assert!(is_e2e_rate_limit_bypass_from(
            Some("1"),
            Some("development"),
            Some("development"),
            false,
            None,
        ));
        assert!(!is_e2e_rate_limit_bypass_from(
            None,
            Some("development"),
            None,
            true,
            Some("true"),
        ));
    }
}
