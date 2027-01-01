//! Per-request context extraction, authentication, CSRF validation, and
//! tenant/site confinement matching `trpc/context.ts`, `middleware/auth.ts`,
//! `middleware/tenant.ts`, and `server/plugins.ts`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::{HeaderMap, Method};
use pv_db::{Connection, DbPool, now_epoch_ms, now_iso_utc};

use pv_db::auth::{
    PasswordChangeState, SiteSelectionError, find_user_created_at, has_other_active_site,
    is_access_family_active, is_live_refresh_family, is_refresh_family_revoked_by_device,
    resolve_password_change_state, resolve_record_site_for_paired_guard, resolve_site_selection,
    verify_live_user_claims_with_created_at,
};
use serde_json::{Map, Value};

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
    pub password_change_state: Option<PasswordChangeState>,
    pub client_ip: String,
    pub secure_cookies: bool,
    pub refresh_cookie: Option<String>,
    pub csrf_cookie: Option<String>,
    pub csrf_header: Option<String>,
    pub command_envelope_header: Option<String>,
    pub has_authorization_header: bool,
    pub origin: Option<String>,
    pub peer_is_loopback: bool,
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

/// What the trusted proxy wrote: the last entry of the last line. Earlier ones may be forged.
fn last_forwarded_entry<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let line = headers.get_all(name).iter().next_back()?.as_bytes();
    let entry = line.rsplit(|&byte| byte == b',').next()?;
    std::str::from_utf8(entry).ok().map(str::trim)
}

/// Reads an address with an optional port. An IPv6 zone is dropped: it names a link of the
/// proxy, and `IpAddr` cannot hold it.
fn parse_forwarded_ip(value: &str) -> Option<IpAddr> {
    let Some(bracketed) = value.strip_prefix('[') else {
        return match value.split_once('%') {
            Some((v6, _zone)) => v6.parse().ok().map(IpAddr::V6),
            None => value
                .parse()
                .or_else(|_| value.parse().map(|addr: SocketAddr| addr.ip()))
                .ok(),
        };
    };
    // Some proxies write the zone after the bracket.
    let (inside, mut port) = bracketed.split_once(']')?;
    if let Some(zone) = port.strip_prefix('%') {
        port = zone.find(':').map_or("", |colon| &zone[colon..]);
    }
    if !port.is_empty() {
        port.strip_prefix(':')?.parse::<u16>().ok()?;
    }
    let v6 = inside.split_once('%').map_or(inside, |(v6, _zone)| v6);
    v6.parse().ok().map(IpAddr::V6)
}

/// The client address the proxy reports, or `None` if it does not name one.
pub fn forwarded_client_ip(headers: &HeaderMap) -> Option<IpAddr> {
    last_forwarded_entry(headers, "x-forwarded-for")
        .and_then(parse_forwarded_ip)
        .map(|ip| ip.to_canonical())
}

/// The client address that every limit, stored record and forwarded header must use.
///
/// Only `site_hub` trusts a proxy, and only one, as `resolveTrustProxy` does. A last entry that
/// is not an address counts against the proxy.
pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    authority_mode: &str,
) -> IpAddr {
    let forwarded = (authority_mode == "site_hub")
        .then(|| forwarded_client_ip(headers))
        .flatten();
    forwarded
        .or(peer_addr.map(|addr| addr.ip()))
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .to_canonical()
}

pub fn should_use_secure_cookies(
    headers: &HeaderMap,
    authority_mode: &str,
    force_secure: bool,
) -> bool {
    if force_secure {
        return true;
    }
    if authority_mode != "site_hub" {
        return false;
    }
    last_forwarded_entry(headers, "x-forwarded-proto")
        .is_some_and(|proto| proto.eq_ignore_ascii_case("https"))
}

fn parse_cookie_from_headers(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(axum::http::header::COOKIE) {
        if let Ok(raw) = val.to_str()
            && let Some(found) = parse_cookie_header(raw, name)
        {
            return Some(found);
        }
    }
    None
}

/// Verifies either an access or refresh JWT against an already checked-out connection,
/// returning both the token payload and `users.created_at`.
fn verify_token_against_conn(
    conn: &Connection,
    jwt_secret: &str,
    token: &str,
    expected_type: &str,
) -> Result<Option<(AuthTokenPayload, String)>, TrpcError> {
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
    let Some(created_at) = verify_live_user_claims_with_created_at(
        conn,
        &payload.user_id,
        &payload.tenant_id,
        &payload.email,
        &payload.role,
        payload.session_version,
    )?
    else {
        return Ok(None);
    };
    if let Some(ref fid) = payload.family_id {
        if expected_type == "access"
            && !is_access_family_active(conn, fid, &payload.tenant_id, &payload.user_id, &now_iso)?
        {
            return Ok(None);
        }
        if expected_type == "refresh" && is_refresh_family_revoked_by_device(conn, fid)? {
            return Ok(None);
        }
    }

    Ok(Some((payload, created_at)))
}

/// Verifies either an access or refresh JWT against the live database.
pub fn verify_token_against_db(
    db: &DbPool,
    jwt_secret: &str,
    token: &str,
    expected_type: &str,
) -> Result<Option<AuthTokenPayload>, TrpcError> {
    if verify_jwt(jwt_secret, token).is_none() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        Ok(
            verify_token_against_conn(conn, jwt_secret, token, expected_type)?
                .map(|(payload, _)| payload),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn build_request_context_with_conn(
    conn: Option<&Connection>,
    jwt_secret: &str,
    authority_mode: &str,
    force_secure_cookies: bool,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    refresh_cookie: Option<String>,
    csrf_cookie: Option<String>,
    bearer: Option<String>,
) -> Result<RequestContext, TrpcError> {
    let csrf_header = first_header_trimmed(headers, CSRF_HEADER_NAME);
    let command_envelope_header = first_header_trimmed(headers, "x-puntovivo-envelope");
    let request_device_id = first_header_trimmed(headers, "x-device-id");
    let requested_site_id = first_header_trimmed(headers, "x-site-id");
    let has_authorization_header = headers.contains_key(axum::http::header::AUTHORIZATION);
    let origin = first_header_trimmed(headers, "origin");
    let peer_is_loopback = peer_addr.is_some_and(|addr| match addr.ip() {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    });

    let (user, created_at) = match (bearer, conn) {
        (Some(tok), Some(c)) => match verify_token_against_conn(c, jwt_secret, &tok, "access")? {
            Some((p, created)) => (
                Some(AuthUser {
                    id: p.user_id,
                    email: p.email,
                    role: p.role,
                    tenant_id: p.tenant_id,
                    session_version: p.session_version,
                    family_id: p.family_id,
                    auth_method: p.auth_method,
                    auth_session_expires_at: p.auth_session_expires_at,
                }),
                Some(created),
            ),
            None => (None, None),
        },
        _ => (None, None),
    };

    let tenant_id = user.as_ref().map(|u| u.tenant_id.clone());
    let (
        site_id,
        bound_device_id,
        paired_site_id,
        device_header_mismatch,
        site_selection_error,
        password_change_state,
    ) = if let (Some(u), Some(tid), Some(c)) = (user.as_ref(), tenant_id.as_deref(), conn) {
        let res = resolve_site_selection(
            c,
            tid,
            requested_site_id.as_deref(),
            u.family_id.as_deref(),
            request_device_id.as_deref(),
        )?;
        let pwd_state = resolve_password_change_state(
            c,
            &u.id,
            tid,
            u.auth_method.as_deref(),
            created_at.as_deref(),
            now_epoch_ms(),
        )?;
        (
            res.site_id,
            res.bound_device_id,
            res.paired_site_id,
            res.device_header_mismatch,
            res.site_selection_error,
            Some(pwd_state),
        )
    } else {
        (None, None, None, false, None, None)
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
        password_change_state,
        client_ip: resolve_client_ip(headers, peer_addr, authority_mode).to_string(),
        secure_cookies: should_use_secure_cookies(headers, authority_mode, force_secure_cookies),
        refresh_cookie,
        csrf_cookie,
        csrf_header,
        command_envelope_header,
        has_authorization_header,
        origin,
        peer_is_loopback,
    })
}

/// Builds the authenticated request context and validates the CSRF boundary
/// using at most one pooled DB connection for the entire request preamble.
#[allow(clippy::too_many_arguments)]
pub fn build_request_context_and_csrf(
    db: &DbPool,
    jwt_secret: &str,
    authority_mode: &str,
    force_secure_cookies: bool,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
    method: &Method,
    path_and_query: &str,
) -> Result<(RequestContext, Option<String>), TrpcError> {
    let refresh_cookie = parse_cookie_from_headers(headers, REFRESH_COOKIE_NAME);
    let csrf_cookie = parse_cookie_from_headers(headers, CSRF_COOKIE_NAME);
    let bearer = extract_bearer_token(headers);

    let pooled = if bearer.is_some() || refresh_cookie.is_some() {
        Some(db.get()?)
    } else {
        None
    };
    let conn_ref = pooled.as_deref();

    let ctx = build_request_context_with_conn(
        conn_ref,
        jwt_secret,
        authority_mode,
        force_secure_cookies,
        headers,
        peer_addr,
        refresh_cookie,
        csrf_cookie,
        bearer,
    )?;
    let csrf_set_cookie =
        enforce_csrf_hook_with_conn(conn_ref, jwt_secret, method, path_and_query, &ctx)?;
    Ok((ctx, csrf_set_cookie))
}

pub fn build_request_context(
    db: &DbPool,
    jwt_secret: &str,
    authority_mode: &str,
    force_secure_cookies: bool,
    headers: &HeaderMap,
    peer_addr: Option<SocketAddr>,
) -> Result<RequestContext, TrpcError> {
    let refresh_cookie = parse_cookie_from_headers(headers, REFRESH_COOKIE_NAME);
    let csrf_cookie = parse_cookie_from_headers(headers, CSRF_COOKIE_NAME);
    let bearer = extract_bearer_token(headers);
    let pooled = if bearer.is_some() {
        Some(db.get()?)
    } else {
        None
    };
    build_request_context_with_conn(
        pooled.as_deref(),
        jwt_secret,
        authority_mode,
        force_secure_cookies,
        headers,
        peer_addr,
        refresh_cookie,
        csrf_cookie,
        bearer,
    )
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
    let pooled = if path_and_query.starts_with("/api/") && ctx.refresh_cookie.is_some() {
        Some(db.get()?)
    } else {
        None
    };
    enforce_csrf_hook_with_conn(pooled.as_deref(), jwt_secret, method, path_and_query, ctx)
}

fn enforce_csrf_hook_with_conn(
    conn: Option<&Connection>,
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

    if let (Some(refresh_raw), Some(c)) = (ctx.refresh_cookie.as_deref(), conn) {
        let refresh =
            verify_token_against_conn(c, jwt_secret, refresh_raw, "refresh")?.map(|(p, _)| p);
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
            let live = is_live_refresh_family(c, fid, &r.tenant_id, &r.user_id, &now_iso)?;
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
        let state = match ctx.password_change_state.as_ref() {
            Some(precomputed) => precomputed.clone(),
            None => db.with_conn(|conn| {
                let created_at = find_user_created_at(conn, &user.id, &user.tenant_id)?;
                resolve_password_change_state(
                    conn,
                    &user.id,
                    &user.tenant_id,
                    user.auth_method.as_deref(),
                    created_at.as_deref(),
                    now_epoch_ms(),
                )
            })?,
        };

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

fn paired_site_mismatch_err() -> TrpcError {
    TrpcError::new(
        TrpcCode::Forbidden,
        "This terminal is paired to a different site and cannot operate on the requested site",
    )
    .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")
}

fn record_site_guard_for_path(path: &str) -> Option<(&'static str, &'static str)> {
    match path {
        "sales.getById"
        | "sales.update"
        | "sales.void"
        | "sales.previewReturn"
        | "sales.returnSale" => Some(("sales", "id")),
        "sales.getForReprint"
        | "sales.suspend"
        | "sales.resume"
        | "sales.previewDiscard"
        | "sales.carryOver"
        | "sales.changeTable"
        | "sales.discardDraft"
        | "sales.completeDraft" => Some(("sales", "saleId")),
        "sales.splitDraft" => Some(("sales", "sourceSaleId")),
        "sales.create"
        | "restaurantServices.openCheck"
        | "restaurantServices.addRound"
        | "restaurantServices.getPrecheck"
        | "restaurantServices.printPrecheck"
        | "restaurantServices.splitEqual"
        | "restaurantServices.splitSharedLine"
        | "restaurantServices.regroupChecks"
        | "restaurantServices.setBillRequested"
        | "restaurantServices.setPendingRound"
        | "restaurantServices.getTableState" => Some(("restaurant_tables", "tableId")),
        "restaurantTables.getById" | "restaurantTables.update" | "restaurantTables.archive" => {
            Some(("restaurant_tables", "id"))
        }
        "kds.markReady" | "kds.recall" | "kds.resend" => Some(("kds_orders", "id")),
        "kds.transitionLine" => Some(("kds_orders", "orderId")),
        "fiscalNumbering.activate" | "fiscalNumbering.retire" | "fiscalNumbering.remove" => {
            Some(("fiscal_numbering_resolutions", "id"))
        }
        "cashSessions.movements"
        | "cashSessions.pendingChecks"
        | "cashSessions.dayCloseSummary"
        | "cashSessions.explainDifference"
        | "cashSessions.submitCashierClosingNote" => Some(("cash_sessions", "sessionId")),
        "cashSessions.receiveHandoff" => Some(("cash_session_handoffs", "handoffId")),
        "purchases.getById" | "purchases.returnPurchase" | "purchases.void" => {
            Some(("purchases", "id"))
        }
        "purchases.getDocument" | "purchases.setDocument" | "purchases.attachDocument" => {
            Some(("purchases", "purchaseId"))
        }
        "providerPayables.createInvoice" => Some(("purchases", "purchaseId")),
        "orders.getById" | "orders.void" | "orders.submitDraft" => Some(("orders", "id")),
        "purchases.createFromOrder" => Some(("orders", "orderId")),
        "inventory.getMovement" => Some(("inventory_movements", "id")),
        "inventory.resolveMovementSource" => Some(("inventory_movements", "movementId")),
        "inventory.getCountSession"
        | "inventory.saveCountSession"
        | "inventory.submitCountSession"
        | "inventory.approveCountSession"
        | "inventory.rejectCountSession" => Some(("inventory_count_sessions", "id")),
        "sales.quotePromotions" => Some(("sales", "saleId")),
        "inventoryLots.adjustUntouchedUnitCost"
        | "inventoryLots.suggestDiscount"
        | "pharmacy.transitionLot"
        | "pharmacy.destroyLot"
        | "pharmacy.createRecall" => Some(("inventory_lots", "lotId")),
        "pharmacy.fractionateLot" => Some(("inventory_lots", "sourceLotId")),
        "pharmacy.revokeAuthorization" => Some(("pharmacy_professional_authorizations", "id")),
        "pharmacy.revokeFneAuthorization" => Some(("pharmacy_fne_authorizations", "id")),
        "inventoryLots.dismissSuggestion" | "promotions.activateExpirySuggestion" => {
            Some(("price_suggestions", "suggestionId"))
        }
        "inventoryTransformations.getRecipe" | "inventoryTransformations.updateRecipe" => {
            Some(("inventory_transformation_recipes", "id"))
        }
        "inventoryTransformations.getById" | "inventoryTransformations.void" => {
            Some(("inventory_transformations", "id"))
        }
        "promotions.update" | "promotions.transition" => Some(("promotions", "id")),
        "sequentials.delete" => Some(("sequentials", "id")),
        "registerIncidents.resolve" => Some(("register_incidents", "id")),
        "lossPrevention.evaluateCheckout" | "lossPrevention.evaluateShiftAction" => {
            Some(("sales", "saleId"))
        }
        "managerApprovals.decideWithPin" | "managerApprovals.cancel" => {
            Some(("manager_approval_requests", "requestId"))
        }
        "employeeShifts.schedule.update" | "employeeShifts.schedule.cancel" => {
            Some(("scheduled_shifts", "id"))
        }
        "employeeShifts.attendance.planActual.candidates"
        | "employeeShifts.attendance.planActual.record" => {
            Some(("scheduled_shifts", "scheduledShiftId"))
        }
        "employeeShifts.attendance.corrections.list"
        | "employeeShifts.attendance.corrections.create" => {
            Some(("employee_shifts", "employeeShiftId"))
        }
        "workforce.schedulePlans.get"
        | "workforce.schedulePlans.regenerate"
        | "workforce.schedulePlans.discard"
        | "workforce.schedulePlans.publish" => Some(("employee_schedule_plans", "id")),
        "peripherals.renderReceiptHtml"
        | "peripherals.renderReceiptShare"
        | "peripherals.buildReceiptBytes"
        | "peripherals.printReceipt" => Some(("sales", "saleId")),
        "peripherals.update"
        | "peripherals.setActive"
        | "peripherals.test"
        | "peripherals.remove" => Some(("site_peripherals", "id")),
        "peripherals.retryHardwareOutbox" => Some(("hardware_outbox", "id")),
        "payments.walletChargeStatus" | "payments.cancelWalletCharge" => {
            Some(("payment_outbox", "chargeId"))
        }
        "payments.presentation" | "payments.closePresentation" => {
            Some(("payment_outbox", "presentationId"))
        }
        "payments.retryOutbox" | "payments.markSettled" => Some(("payment_outbox", "outboxId")),
        _ => None,
    }
}

fn is_optional_site_filter_path(path: &str) -> bool {
    matches!(
        path,
        "fiscalNumbering.list"
            | "fiscalNumbering.usage"
            | "employeeShifts.schedule.list"
            | "employeeShifts.attendance.list"
            | "employeeShifts.attendance.export"
            | "employeeShifts.attendance.planActual.list"
            | "employeeShifts.attendance.costs"
            | "inventory.listCountSessions"
            | "inventory.listMovements"
            | "reports.accounting.vouchers"
            | "reports.profit.margin"
            | "inventoryLots.activeSuggestions"
            | "inventoryLots.expiring"
            | "inventoryTransformations.list"
            | "inventoryTransformations.listRecipes"
            | "kds.list"
            | "managerApprovals.queue"
            | "payments.pendingTransfers"
            | "payments.transferReconciliation"
            | "registerIncidents.listOpen"
            | "sales.listDrafts"
            | "sequentials.list"
            | "workforce.assignments"
            | "workforce.contracts.list"
            | "workforce.timeOff.list"
            | "pharmacy.listAuthorizations"
            | "pharmacy.listFneAuthorizations"
            | "pharmacy.listFractionations"
    )
}

fn is_business_wide_procedure(path: &str) -> bool {
    if matches!(
        path,
        "events.getContract" | "sync.getContract" | "sync.push" | "sync.status"
    ) {
        return false;
    }
    path.starts_with("events.")
        || path.starts_with("sync.")
        || path.starts_with("workforce.payroll.")
        || matches!(
            path,
            "companion.snapshot"
                | "operations.morningRecap"
                | "payments.listProposals"
                | "payments.methodBreakdown"
                | "payments.peekOutbox"
                | "payments.reconciliation"
                | "payments.reviewProposal"
        )
}

/// Centralized paired-terminal site confinement mirroring `confineToPairedSite`
/// in `trpc/middleware/tenant.ts` and `trpc/middleware/pairedRecordSite.ts`.
pub fn confine_to_paired_site(
    db: &DbPool,
    ctx: &RequestContext,
    path: &str,
    input: Option<Value>,
) -> Result<Option<Value>, TrpcError> {
    let (Some(tenant_id), Some(paired_site)) =
        (ctx.tenant_id.as_deref(), ctx.paired_site_id.as_deref())
    else {
        return Ok(input);
    };
    if STALE_SITE_HEADER_RECOVERY_PATHS.contains(&path) {
        return Ok(input);
    }
    if is_business_wide_procedure(path)
        && db.with_conn(|conn| has_other_active_site(conn, tenant_id, paired_site))?
    {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "A site-paired terminal cannot access tenant-wide operations across other sites",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }

    if let Some(Value::Object(ref map)) = input {
        let site_key = if path == "transfers.create" {
            "fromSiteId"
        } else {
            "siteId"
        };
        if let Some(req_site) = map.get(site_key).and_then(Value::as_str)
            && !req_site.trim().is_empty()
            && req_site.trim() != paired_site
        {
            return Err(paired_site_mismatch_err());
        }
        for val in map.values() {
            if let Some(nested_site) = val
                .as_object()
                .and_then(|o| o.get("siteId"))
                .and_then(Value::as_str)
                && !nested_site.trim().is_empty()
                && nested_site.trim() != paired_site
            {
                return Err(paired_site_mismatch_err());
            }
        }

        if let Some((table_kind, input_key)) = record_site_guard_for_path(path)
            && let Some(record_id) = map.get(input_key).and_then(Value::as_str)
            && !record_id.trim().is_empty()
            && let Some(owner_site) = db.with_conn(|conn| {
                resolve_record_site_for_paired_guard(conn, tenant_id, table_kind, record_id.trim())
            })?
            && owner_site != paired_site
        {
            return Err(paired_site_mismatch_err());
        }

        // `providerPayables.createInvoice` can link multiple purchases via `purchaseIds`.
        if path == "providerPayables.createInvoice"
            && let Some(ids) = map.get("purchaseIds").and_then(Value::as_array)
        {
            for pid in ids
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(owner_site) = db.with_conn(|conn| {
                    resolve_record_site_for_paired_guard(conn, tenant_id, "purchases", pid)
                })? && owner_site != paired_site
                {
                    return Err(paired_site_mismatch_err());
                }
            }
        }
    }

    if is_optional_site_filter_path(path) {
        let mut map = match input {
            Some(Value::Object(m)) => m,
            None | Some(Value::Null) => Map::new(),
            other => return Ok(other),
        };
        let should_inject_site = match map.get("siteId") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.is_empty(),
            _ => false,
        };
        if should_inject_site {
            map.insert("siteId".to_string(), Value::String(paired_site.to_string()));
        }
        return Ok(Some(Value::Object(map)));
    }

    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn the_client_is_the_last_address_the_trusted_proxy_wrote() {
        let resolve = |peer: &str, lines: &[&[u8]], mode| {
            let mut headers = HeaderMap::new();
            for line in lines {
                headers.append("x-forwarded-for", HeaderValue::from_bytes(line).unwrap());
            }
            resolve_client_ip(&headers, Some(peer.parse().unwrap()), mode).to_string()
        };
        let proxy = "10.0.0.5:5";
        let oversized = [b"10.0.0.9".as_slice(), &[b'1'; 60_000]].concat();
        let cases: &[(&[&[u8]], &str)] = &[
            (&[], "10.0.0.5"),
            (&[b"6.6.6.6, 10.0.0.9"], "10.0.0.9"),
            (&[b"6.6.6.6", b"10.0.0.9"], "10.0.0.9"),
            (&[b"6.6.6.6", b"7.7.7.7", b"8.8.8.8,10.0.0.9"], "10.0.0.9"),
            (&[b"10.0.0.9:51234"], "10.0.0.9"),
            (&[b"[2001:db8::9]:51234"], "2001:db8::9"),
            (&[b"[2001:db8::9]"], "2001:db8::9"),
            (&[b"2001:DB8:0::9"], "2001:db8::9"),
            (&[b"fe80::9%eth0"], "fe80::9"),
            (&[b"fe80::9%eth0:51234"], "fe80::9"),
            (&[b"[fe80::9%eth0]"], "fe80::9"),
            (&[b"[fe80::9%25eth0]:51234"], "fe80::9"),
            (&[b"[fe80::9]%eth0"], "fe80::9"),
            (&[b"[fe80::9]%eth0:51234"], "fe80::9"),
            (&[b"::ffff:10.0.0.9"], "10.0.0.9"),
            (&[b"[::ffff:10.0.0.9]:51234"], "10.0.0.9"),
            (&[b"\xff\xfe, 10.0.0.9"], "10.0.0.9"),
            // Never step left to an address the client may have written.
            (&[b"6.6.6.6", b"unknown"], "10.0.0.5"),
            (&[b"6.6.6.6", b""], "10.0.0.5"),
            (&[b"6.6.6.6,"], "10.0.0.5"),
            (&[b"6.6.6.6, \xff"], "10.0.0.5"),
            (&[b"10.0.0.9:99999"], "10.0.0.5"),
            (&[b"[2001:db8::9"], "10.0.0.5"),
            (&[b"[2001:db8::9]:99999"], "10.0.0.5"),
            (&[b"[2001:db8::9]51234"], "10.0.0.5"),
            (&[b"[10.0.0.9]:51234"], "10.0.0.5"),
            (&[b"10.0.0.9%eth0"], "10.0.0.5"),
            (&[b"%eth0"], "10.0.0.5"),
            (&[&oversized], "10.0.0.5"),
        ];
        for &(lines, expected) in cases {
            let shown: Vec<_> = lines
                .iter()
                .map(|line| String::from_utf8_lossy(&line[..line.len().min(60)]))
                .collect();
            assert_eq!(resolve(proxy, lines, "site_hub"), expected, "{shown:?}");
            assert_eq!(resolve(proxy, lines, "device_local"), "10.0.0.5");
        }
        assert_eq!(
            resolve("[::ffff:10.0.0.5]:5", &[], "device_local"),
            "10.0.0.5"
        );
    }

    #[test]
    fn cookies_are_secure_when_the_trusted_proxy_received_https() {
        let cases: &[(&[&[u8]], bool)] = &[
            (&[], false),
            (&[b"https"], true),
            (&[b"http"], false),
            (&[b"http", b"https"], true),
            (&[b"https", b"http"], false),
            (&[b"http, https"], true),
            (&[b"https", b"https,http"], false),
            (&[b"\xff, https"], true),
            (&[b"https", b""], false),
        ];
        for &(lines, expected) in cases {
            let mut headers = HeaderMap::new();
            for line in lines {
                headers.append("x-forwarded-proto", HeaderValue::from_bytes(line).unwrap());
            }
            let secure = |mode| should_use_secure_cookies(&headers, mode, false);
            assert_eq!(secure("site_hub"), expected, "{headers:?}");
            assert!(!secure("device_local"), "{headers:?}");
        }
    }
}
