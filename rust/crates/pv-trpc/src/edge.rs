//! Checks every request passes before routing, which Fastify applies as global hooks:
//! the per-IP rate limit and the same-machine rule for creating the installation owner.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderValue, Request, Response, header};
use axum::middleware::Next;
use axum::response::IntoResponse;
use percent_encoding::percent_decode_str;

use crate::AppState;
use crate::context::resolve_client_ip;
use crate::error::{TrpcCode, TrpcError};

pub const DEFAULT_GLOBAL_RATE_LIMIT: u32 = 100;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const RATE_MAX_CLIENTS: usize = 5_000;

#[derive(Clone, Default)]
pub struct RateLimiter {
    windows: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

impl RateLimiter {
    /// Counts one request and returns the time left in the window once `max` is passed.
    fn hit(&self, client: &str, max: u32, now: Instant) -> Option<Duration> {
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if windows.len() >= RATE_MAX_CLIENTS && !windows.contains_key(client) {
            windows.retain(|_, (start, _)| now.duration_since(*start) < RATE_WINDOW);
            if windows.len() >= RATE_MAX_CLIENTS {
                return Some(RATE_WINDOW);
            }
        }
        let (start, count) = windows.entry(client.to_string()).or_insert((now, 0));
        if now.duration_since(*start) >= RATE_WINDOW {
            (*start, *count) = (now, 0);
        }
        *count = count.saturating_add(1);
        (*count > max).then(|| RATE_WINDOW.saturating_sub(now.duration_since(*start)))
    }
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

    if config.authority_mode != "device_local" || !is_local {
        let client = resolve_client_ip(req.headers(), peer, &config.authority_mode);
        if let Some(wait) =
            state
                .rate_limiter
                .hit(&client, config.global_rate_limit_max, Instant::now())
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

    if !is_local && creates_installation_owner(req.uri().path()) {
        let err = TrpcError::new(
            TrpcCode::Forbidden,
            "Create the installation owner from this computer, not a remote HTTP connection",
        )
        .with_error_code("SETUP_LOCAL_ACCESS_REQUIRED");
        return reject(req.uri().path(), &err);
    }

    next.run(req).await
}
