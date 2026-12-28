//! Per-request context extraction, authentication, CSRF validation, and
//! tenant/site confinement matching `trpc/context.ts`, `middleware/auth.ts`,
//! `middleware/tenant.ts`, and `server/plugins.ts`.

use std::net::SocketAddr;

use axum::http::{HeaderMap, Method};
use pv_db::DbPool;
use pv_db::auth::{
    SiteSelectionError, find_user_created_at, is_access_family_active, is_live_refresh_family,
    is_refresh_family_revoked_by_device, resolve_password_change_state, resolve_site_selection,
    verify_live_user_claims,
};
use pv_db::{now_epoch_ms, now_iso_utc};

use crate::error::{TrpcCode, TrpcError};
use crate::security::{
    AuthTokenPayload, CSRF_COOKIE_NAME, CSRF_HEADER_NAME, REFRESH_COOKIE_NAME, SessionCsrfIdentity,
    create_legacy_session_csrf_token, create_session_csrf_token, csrf_tokens_match_expected, ct_eq,
    format_csrf_set_cookie, generate_pre_auth_csrf_token, is_session_csrf_token,
    is_valid_csrf_token, parse_cookie_header, verify_jwt,
};

const PASSWORD_EXPIRED_EXEMPT_PATHS: &[&str] = &[
    "auth.me",
    "auth.changePassword",
    "auth.logout",
    "auth.registerDevice",
    "auth.refresh",
    "passwordPolicy.get",
];

const STALE_SITE_HEADER_RECOVERY_PATHS: &[&str] = &[
    "sites.list",
    "auth.registerDevice",
    "auth.me",
    "auth.logout",
];

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub role: String,
    pub tenant_id: String,
    pub session_version: i64,
    pub family_id: Option<String>,
    pub auth_method: Option<String>,
    pub auth_session_expires_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub user: Option<AuthUser>,
    pub tenant_id: Option<String>,
    pub site_id: Option<String>,
    pub request_device_id: Option<String>,
    pub bound_device_id: Option<String>,
    pub device_header_mismatch: bool,
    pub paired_site_id: Option<String>,
    pub site_selection_error: Option<SiteSelectionError>,
    pub client_ip: String,
    pub secure_cookies: bool,
    pub refresh_cookie: Option<String>,
    pub csrf_cookie: Option<String>,
    pub csrf_header: Option<String>,
    pub command_envelope_header: Option<String>,
    pub has_authorization_header: bool,
}

pub fn first_header_trimmed(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
        Some(token.trim().to_string())
    } else {
        None
    }
}

pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    authority_mode: &str,
) -> String {
    let fallback = peer_addr
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    // Trust exactly 1 proxy hop only in `site_hub` mode (matches resolveTrustProxy).
    if authority_mode == "site_hub"
        && let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(rightmost) = xff.split(',').next_back().map(str::trim)
        && !rightmost.is_empty()
    {
        return rightmost.to_string();
    }
    fallback
}

pub fn should_use_secure_cookies(headers: &HeaderMap, force_secure: bool) -> bool {
    if force_secure {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// Verifies either an access or refresh JWT against the live database.
pub fn verify_token_against_db(
    db: &DbPool,
    jwt_secret: &str,
    token: &str,
    expected_type: &str,
) -> Result<Option<AuthTokenPayload>, TrpcError> {
    let Some(payload) = verify_jwt(jwt_secret, token) else {
        return Ok(None);
    };
    if payload.token_type != expected_type {
        return Ok(None);
    }
    if payload.auth_method.as_deref() == Some("staff_pin") {
        let now_ms = now_epoch_ms();
        match payload.auth_session_expires_at {
            Some(exp_ms) if exp_ms > now_ms => {}
            _ => return Ok(None),
        }
    }

    let now_iso = now_iso_utc();
    let valid = db.with_conn(|conn| -> Result<bool, pv_db::DbError> {
        if !verify_live_user_claims(
            conn,
            &payload.user_id,
            &payload.tenant_id,
            &payload.email,
            &payload.role,
            payload.session_version,
        )? {
            return Ok(false);
        }
        if let Some(ref fid) = payload.family_id {
            if expected_type == "access"
                && !is_access_family_active(
                    conn,
                    fid,
                    &payload.tenant_id,
                    &payload.user_id,
                    &now_iso,
                )?
            {
                return Ok(false);
            }
            if expected_type == "refresh" && is_refresh_family_revoked_by_device(conn, fid)? {
                return Ok(false);
            }
        }
        Ok(true)
    })?;

    Ok(if valid { Some(payload) } else { None })
}

pub fn build_request_context(
    db: &DbPool,
    jwt_secret: &str,
    authority_mode: &str,
    force_secure_cookies: bool,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
) -> Result<RequestContext, TrpcError> {
    let cookie_header = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let refresh_cookie = parse_cookie_header(cookie_header, REFRESH_COOKIE_NAME);
    let csrf_cookie = parse_cookie_header(cookie_header, CSRF_COOKIE_NAME);
    let csrf_header = first_header_trimmed(headers, CSRF_HEADER_NAME);
    let command_envelope_header = first_header_trimmed(headers, "x-puntovivo-envelope");
    let request_device_id = first_header_trimmed(headers, "x-device-id");
    let requested_site_id = first_header_trimmed(headers, "x-site-id");
    let has_authorization_header = headers.contains_key(axum::http::header::AUTHORIZATION);

    let bearer = extract_bearer_token(headers);
    let user = if let Some(tok) = bearer {
        verify_token_against_db(db, jwt_secret, &tok, "access")?.map(|p| AuthUser {
            id: p.user_id,
            email: p.email,
            role: p.role,
            tenant_id: p.tenant_id,
            session_version: p.session_version,
            family_id: p.family_id,
            auth_method: p.auth_method,
            auth_session_expires_at: p.auth_session_expires_at,
        })
    } else {
        None
    };

    let tenant_id = user.as_ref().map(|u| u.tenant_id.clone());
    let (site_id, bound_device_id, paired_site_id, device_header_mismatch, site_selection_error) =
        if let Some(ref tid) = tenant_id {
            let fid = user.as_ref().and_then(|u| u.family_id.as_deref());
            let res = db.with_conn(|conn| {
                resolve_site_selection(
                    conn,
                    tid,
                    requested_site_id.as_deref(),
                    fid,
                    request_device_id.as_deref(),
                )
            })?;
            (
                res.site_id,
                res.bound_device_id,
                res.paired_site_id,
                res.device_header_mismatch,
                res.site_selection_error,
            )
        } else {
            (None, None, None, false, None)
        };

    Ok(RequestContext {
        user,
        tenant_id,
        site_id,
        request_device_id,
        bound_device_id,
        device_header_mismatch,
        paired_site_id,
        site_selection_error,
        client_ip: resolve_client_ip(headers, peer_addr, authority_mode),
        secure_cookies: should_use_secure_cookies(headers, force_secure_cookies),
        refresh_cookie,
        csrf_cookie,
        csrf_header,
        command_envelope_header,
        has_authorization_header,
    })
}

/// Validates the CSRF boundary on `/api/` requests handled natively in Rust,
/// returning an optional `Set-Cookie` header when a CSRF cookie must be minted.
pub fn enforce_csrf_hook(
    db: &DbPool,
    jwt_secret: &str,
    method: &Method,
    path_and_query: &str,
    ctx: &RequestContext,
) -> Result<Option<String>, TrpcError> {
    if !path_and_query.starts_with("/api/") {
        return Ok(None);
    }

    let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    let only_refresh = path_and_query == "/api/trpc/auth.refresh"
        || path_and_query.starts_with("/api/trpc/auth.refresh?");
    let csrf_err = || {
        TrpcError::new(
            TrpcCode::Forbidden,
            "CSRF_VALIDATION_FAILED: missing or invalid CSRF token",
        )
    };

    if let Some(ref refresh_raw) = ctx.refresh_cookie {
        let refresh = verify_token_against_db(db, jwt_secret, refresh_raw, "refresh")?;
        if let Some(ref r) = refresh
            && let (Some(fid), Some(_jti)) = (r.family_id.as_deref(), r.jti.as_deref())
        {
            let identity = SessionCsrfIdentity {
                family_id: fid,
                tenant_id: &r.tenant_id,
                user_id: &r.user_id,
                session_version: r.session_version,
            };
            let now_iso = now_iso_utc();
            let live = db.with_conn(|c| {
                is_live_refresh_family(c, fid, &r.tenant_id, &r.user_id, &now_iso)
            })?;
            if !live {
                if !unsafe_method {
                    return Ok(ensure_pre_auth_csrf_cookie(ctx));
                }
                if only_refresh {
                    return Ok(None);
                }
                return Err(csrf_err());
            }
            let expected = create_session_csrf_token(jwt_secret, &identity);
            if !unsafe_method {
                let cookie_matches = csrf_tokens_match_expected(
                    &expected,
                    ctx.csrf_cookie.as_deref(),
                    ctx.csrf_cookie.as_deref(),
                );
                return Ok(if cookie_matches {
                    None
                } else {
                    Some(format_csrf_set_cookie(&expected, ctx.secure_cookies))
                });
            }
            if csrf_tokens_match_expected(
                &expected,
                ctx.csrf_cookie.as_deref(),
                ctx.csrf_header.as_deref(),
            ) {
                return Ok(None);
            }
            return Err(csrf_err());
        }

        if let Some(ref r) = refresh {
            if r.family_id.is_none() && r.jti.is_none() {
                let expected = create_legacy_session_csrf_token(jwt_secret, refresh_raw);
                if !unsafe_method {
                    let cookie_matches = csrf_tokens_match_expected(
                        &expected,
                        ctx.csrf_cookie.as_deref(),
                        ctx.csrf_cookie.as_deref(),
                    );
                    return Ok(if cookie_matches {
                        None
                    } else {
                        Some(format_csrf_set_cookie(&expected, ctx.secure_cookies))
                    });
                }
                if only_refresh
                    && csrf_tokens_match_expected(
                        &expected,
                        ctx.csrf_cookie.as_deref(),
                        ctx.csrf_header.as_deref(),
                    )
                {
                    return Ok(None);
                }
            }
            if unsafe_method {
                return Err(csrf_err());
            }
            return Ok(ensure_pre_auth_csrf_cookie(ctx));
        }

        if only_refresh
            && let (Some(c), Some(h)) = (ctx.csrf_cookie.as_deref(), ctx.csrf_header.as_deref())
            && is_session_csrf_token(c)
            && ct_eq(c, h)
        {
            return Ok(None);
        }
    }

    let minted = ensure_pre_auth_csrf_cookie(ctx);
    if ctx.refresh_cookie.is_none() || !unsafe_method {
        return Ok(minted);
    }
    if ctx.has_authorization_header {
        return Err(csrf_err());
    }
    if let (Some(c), Some(h)) = (ctx.csrf_cookie.as_deref(), ctx.csrf_header.as_deref())
        && is_valid_csrf_token(c)
        && is_valid_csrf_token(h)
        && ct_eq(c, h)
    {
        return Ok(minted);
    }
    Err(csrf_err())
}

fn ensure_pre_auth_csrf_cookie(ctx: &RequestContext) -> Option<String> {
    if ctx.csrf_cookie.as_deref().is_some_and(is_valid_csrf_token) {
        return None;
    }
    let token = generate_pre_auth_csrf_token();
    Some(format_csrf_set_cookie(&token, ctx.secure_cookies))
}

/// Mirrors `protectedProcedure` in `trpc/middleware/auth.ts`.
pub fn require_protected<'a>(
    db: &DbPool,
    ctx: &'a RequestContext,
    procedure_path: &str,
) -> Result<&'a AuthUser, TrpcError> {
    let Some(ref user) = ctx.user else {
        return Err(TrpcError::new(
            TrpcCode::Unauthorized,
            "You must be logged in to perform this action",
        ));
    };

    if !PASSWORD_EXPIRED_EXEMPT_PATHS.contains(&procedure_path) {
        let state = db.with_conn(|conn| {
            let created_at = find_user_created_at(conn, &user.id, &user.tenant_id)?;
            resolve_password_change_state(
                conn,
                &user.id,
                &user.tenant_id,
                user.auth_method.as_deref(),
                created_at.as_deref(),
                now_epoch_ms(),
            )
        })?;

        if state.must_change {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Your password was set by an administrator and must be changed before continuing",
            )
            .with_error_code("AUTH_PASSWORD_CHANGE_REQUIRED"));
        }
        if state.expired {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Your password has expired and must be changed before continuing",
            )
            .with_error_code("AUTH_PASSWORD_EXPIRED"));
        }
    }

    Ok(user)
}

/// Mirrors `tenantProcedure` in `trpc/middleware/tenant.ts`.
pub fn require_tenant<'a>(
    db: &DbPool,
    ctx: &'a RequestContext,
    procedure_path: &str,
    requested_site_id: Option<&str>,
) -> Result<(&'a AuthUser, &'a str), TrpcError> {
    let user = require_protected(db, ctx, procedure_path)?;
    let Some(ref tenant_id) = ctx.tenant_id else {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Restricted access - tenant context required",
        ));
    };

    if ctx.device_header_mismatch {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Device header does not match the paired terminal bound to this session",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }

    let is_recovery = STALE_SITE_HEADER_RECOVERY_PATHS.contains(&procedure_path);
    if !is_recovery
        && ctx.site_selection_error == Some(SiteSelectionError::DevicePairedSiteMismatch)
    {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }

    if !is_recovery
        && ctx.paired_site_id.is_some()
        && ctx.site_selection_error == Some(SiteSelectionError::SiteInvalid)
    {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "The site paired to this terminal is inactive or unavailable",
        )
        .with_error_code("SITE_INVALID"));
    }

    if !is_recovery
        && let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), requested_site_id)
        && req_site != paired
    {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }

    Ok((user, tenant_id.as_str()))
}
