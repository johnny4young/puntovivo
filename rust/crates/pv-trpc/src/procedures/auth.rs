//! Auth Wave 1 procedures: `auth.login`, `auth.me`, `auth.refresh`,
//! `auth.logout`, and `auth.switchableCashiers`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pv_db::auth::{
    RefreshRotationResult, bind_device_session, check_login_ip, check_login_username,
    create_refresh_family, find_active_device, find_tenant_by_id, find_user_by_email,
    find_user_by_id, has_active_resumed_drafts, list_switchable_cashiers,
    logout_user_without_drafts, project_tenant_settings_for_client, prune_expired_refresh_families,
    register_login_failure, register_login_success, resolve_password_change_state,
    rotate_refresh_family, update_user_password_hash,
};
use pv_db::{Connection, now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_protected, require_tenant, verify_token_against_db};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    ACCESS_TOKEN_TTL_SECS, AuthTokenPayload, REFRESH_TOKEN_TTL_SECS, SessionCsrfIdentity,
    argon2_slot, create_session_csrf_token, dummy_password_hash_blocking, format_clear_csrf_cookie,
    format_clear_refresh_cookie, format_csrf_set_cookie, format_refresh_set_cookie,
    hash_password_blocking, needs_rehash, sign_jwt, verify_password_blocking,
};

const REFRESH_RATE_LIMIT_MAX: u32 = 30;
const REFRESH_RATE_LIMIT_WINDOW_MS: i64 = 60_000;
const REFRESH_RATE_LIMIT_MAX_BUCKETS: usize = 4096;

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

/// Mirrors `isE2eBypassEnabled` in `trpc/middleware/procedureRateLimit.ts`.
fn is_e2e_rate_limit_bypass() -> bool {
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

fn check_refresh_rate_limit(ip: &str, now_ms: i64) -> Option<i64> {
    if is_e2e_rate_limit_bypass() {
        return None;
    }
    static BUCKETS: OnceLock<Mutex<HashMap<String, (u32, i64)>>> = OnceLock::new();
    let mut map = BUCKETS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, &mut (_, reset_at)| reset_at > now_ms);
    if map.len() >= REFRESH_RATE_LIMIT_MAX_BUCKETS && !map.contains_key(ip) {
        map.clear();
    }
    let entry = map
        .entry(ip.to_string())
        .or_insert((0, now_ms + REFRESH_RATE_LIMIT_WINDOW_MS));
    if entry.1 <= now_ms {
        *entry = (1, now_ms + REFRESH_RATE_LIMIT_WINDOW_MS);
        return None;
    }
    if entry.0 >= REFRESH_RATE_LIMIT_MAX {
        return Some(((entry.1 - now_ms + 999) / 1000).max(1));
    }
    entry.0 += 1;
    None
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

fn assert_login_allowed(conn: &Connection, ip: &str, email: &str) -> Result<(), TrpcError> {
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
    if let Some(retry_secs) = check_refresh_rate_limit(&ctx.client_ip, now_epoch_ms()) {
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
    let has_upstream = state.proxy.is_some();
    let secure_cookies = ctx.secure_cookies;

    let res = tokio::task::spawn_blocking(move || -> Result<Option<ProcedureOutput>, TrpcError> {
        let has_drafts = db.with_conn(|conn| {
            has_active_resumed_drafts(conn, &auth_user.tenant_id, &auth_user.id)
        })?;
        // Delegate to Fastify when active resumed drafts exist so Fastify parks
        // them through its audit hash-chain anchor and sync outbox.
        if has_drafts && has_upstream {
            return Ok(None);
        }

        db.with_conn(|conn| {
            logout_user_without_drafts(conn, &auth_user.tenant_id, &auth_user.id, &now_iso_utc())
        })?;

        let cookies = vec![
            format_clear_refresh_cookie(secure_cookies),
            format_clear_csrf_cookie(secure_cookies),
        ];
        Ok(Some(ProcedureOutput::with_cookies(
            json!({
                "success": true,
                "message": "Logged out successfully",
            }),
            cookies,
        )))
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

#[cfg(test)]
mod tests {
    use super::is_e2e_rate_limit_bypass_from;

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
