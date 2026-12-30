//! Checks every request passes before routing, which Fastify applies as global hooks:
//! the per-IP rate limit, the body size and the same-machine rule for creating the owner.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, Request, Response, header};
use axum::middleware::Next;
use axum::response::IntoResponse;
use percent_encoding::percent_decode_str;

use crate::context::{forwarded_client_ip, resolve_client_ip};
use crate::error::{TrpcCode, TrpcError};
use crate::{AppState, SERVER_BODY_LIMIT_BYTES};

pub const DEFAULT_GLOBAL_RATE_LIMIT: u32 = 100;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const RATE_MAX_CLIENTS: usize = 5_000;
pub const INTERNAL_PUBLISH_PATH: &str = "/api/internal/realtime/publish";

struct Window {
    start: Instant,
    last_seen: Instant,
    count: u32,
}

#[derive(Clone, Default)]
pub struct RateLimiter {
    windows: Arc<Mutex<HashMap<IpAddr, Window>>>,
}

impl RateLimiter {
    /// Counts one request and returns the time left in the window once `max` is passed.
    fn hit(&self, client: IpAddr, max: u32, now: Instant) -> Option<Duration> {
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        // Forget the quietest client, as Fastify does: refusing new ones would let a flood
        // of invented addresses lock every till out.
        if windows.len() >= RATE_MAX_CLIENTS
            && !windows.contains_key(&client)
            && let Some(quietest) = windows
                .iter()
                .min_by_key(|(_, window)| window.last_seen)
                .map(|(ip, _)| *ip)
        {
            windows.remove(&quietest);
        }
        let window = windows.entry(client).or_insert(Window {
            start: now,
            last_seen: now,
            count: 0,
        });
        if now.duration_since(window.start) >= RATE_WINDOW {
            (window.start, window.count) = (now, 0);
        }
        window.last_seen = now;
        window.count = window.count.saturating_add(1);
        (window.count > max).then(|| RATE_WINDOW.saturating_sub(now.duration_since(window.start)))
    }
}

/// The network a client is counted under. IPv6 counts by /64, as in `@fastify/rate-limit`.
pub(crate) fn rate_limit_network(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & (u128::MAX << 64))),
        v4 => v4,
    }
}

fn rate_key(headers: &HeaderMap, peer: Option<SocketAddr>, authority_mode: &str) -> IpAddr {
    rate_limit_network(resolve_client_ip(headers, peer, authority_mode))
}

/// Only API calls have a budget: one page load can ask for more files than the limit allows.
/// Events that Fastify publishes from this machine are not client traffic either.
fn is_rate_limited(req: &Request<Body>, is_local: bool, state: &AppState) -> bool {
    let path = req.uri().path();
    if !path.starts_with("/api/") && state.config.web_app_dir().is_some() {
        return false;
    }
    let from_fastify =
        path == INTERNAL_PUBLISH_PATH && is_local && !req.headers().contains_key("x-forwarded-for");
    !from_fastify && (state.config.authority_mode != "device_local" || !is_local)
}

pub fn body_too_large() -> TrpcError {
    TrpcError::new(TrpcCode::PayloadTooLarge, "Request body is too large")
}

fn declares_an_oversized_body(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|length| length > SERVER_BODY_LIMIT_BYTES)
}

/// Fastify sees this process as its peer, so it cannot tell a LAN client from a local one.
fn creates_installation_owner(raw_path: &str) -> bool {
    let mut path = raw_path.to_string();
    loop {
        let decoded = percent_decode_str(&path).decode_utf8_lossy().into_owned();
        if decoded == path {
            return path.contains("auth.completeSetup");
        }
        path = decoded;
    }
}

/// A proxy on this machine makes every caller look local, so its report must say so too. One
/// that hides the address may be hiding a remote caller.
fn is_proxied_from_elsewhere(headers: &HeaderMap, authority_mode: &str) -> bool {
    authority_mode == "site_hub"
        && headers.contains_key("x-forwarded-for")
        && !forwarded_client_ip(headers).is_some_and(|ip| ip.is_loopback())
}

fn reject(path: &str, err: &TrpcError) -> Response<Body> {
    let body = if path.starts_with("/api/trpc/") {
        err.to_wire_json(None)
    } else {
        serde_json::json!({ "error": err.code.as_str(), "message": err.message })
    };
    (err.code.http_status(), axum::Json(body)).into_response()
}

pub async fn guard_edge(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response<Body> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    let is_local = peer.is_some_and(|addr| addr.ip().to_canonical().is_loopback());
    let config = &state.config;

    if is_rate_limited(&req, is_local, &state) {
        let client = rate_key(req.headers(), peer, &config.authority_mode);
        if let Some(wait) =
            state
                .rate_limiter
                .hit(client, config.global_rate_limit_max, Instant::now())
        {
            let err = TrpcError::new(
                TrpcCode::TooManyRequests,
                "Too many requests. Wait before trying again.",
            )
            .with_error_code("AUTH_RATE_LIMIT_EXCEEDED");
            let mut res = reject(req.uri().path(), &err);
            res.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from(wait.as_secs().max(1)),
            );
            return res;
        }
    }

    if (!is_local || is_proxied_from_elsewhere(req.headers(), &config.authority_mode))
        && creates_installation_owner(req.uri().path())
    {
        let err = TrpcError::new(
            TrpcCode::Forbidden,
            "Create the installation owner from this computer, not a remote HTTP connection",
        )
        .with_error_code("SETUP_LOCAL_ACCESS_REQUIRED");
        return reject(req.uri().path(), &err);
    }

    // The body limit layer would refuse this in plain text, which the web client cannot read.
    if declares_an_oversized_body(req.headers()) {
        return reject(req.uri().path(), &body_too_large());
    }

    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_addresses_neither_locks_out_a_till_nor_grows_the_table() {
        let limiter = RateLimiter::default();
        let start = Instant::now();
        let busy = IpAddr::from([10, 0, 0, 1]);
        for i in 0..2 * RATE_MAX_CLIENTS as u32 {
            let now = start + Duration::from_millis(i.into());
            limiter.hit(busy, 10, now);
            assert_eq!(limiter.hit(IpAddr::from(i.to_be_bytes()), 10, now), None);
        }
        let now = start + Duration::from_millis(2 * RATE_MAX_CLIENTS as u64);
        assert_eq!(limiter.hit(IpAddr::from([10, 0, 0, 2]), 10, now), None);
        assert!(limiter.hit(busy, 10, now).is_some());
        assert_eq!(limiter.windows.lock().unwrap().len(), RATE_MAX_CLIENTS);
    }

    #[test]
    fn clients_are_grouped_as_fastify_groups_them() {
        let key = |peer: &str, forwarded: &str, mode| {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", forwarded.parse().unwrap());
            rate_key(&headers, Some(peer.parse().unwrap()), mode).to_string()
        };
        for (peer, forwarded, mode, expected) in [
            (
                "[2001:db8:1:2:3::4]:5",
                "6.6.6.6",
                "device_local",
                "2001:db8:1:2::",
            ),
            ("[::ffff:10.0.0.5]:5", "6.6.6.6", "device_local", "10.0.0.5"),
            ("10.0.0.5:5", "6.6.6.6, 10.0.0.9", "site_hub", "10.0.0.9"),
            (
                "10.0.0.5:5",
                "6.6.6.6, 2001:db8::9",
                "site_hub",
                "2001:db8::",
            ),
            // Fastify groups link-local clients by /64 too.
            ("10.0.0.5:5", "[fe80::9%eth0]:51234", "site_hub", "fe80::"),
            ("10.0.0.5:5", "not-an-address", "site_hub", "10.0.0.5"),
        ] {
            assert_eq!(key(peer, forwarded, mode), expected, "{peer} {forwarded}");
        }
    }
}
