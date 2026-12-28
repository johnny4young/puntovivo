//! Native Rust Server-Sent Events (SSE) hub matching
//! `packages/server/src/realtime/sse/*`:
//! - `GET /api/realtime/subscribe` (auth + role/module authorization + replay + 30s re-auth heartbeat)
//! - `GET /api/realtime/status` (tenant-scoped subscriber count)
//! - `POST /api/internal/realtime/publish` (loopback-only Fastify -> Rust broadcast bridge)

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::Stream;
use pv_db::auth::resolve_device_site_confinement;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::now_iso_utc;
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::AppState;
use crate::context::{extract_bearer_token, first_header_trimmed, verify_token_against_db};
use crate::security::ct_eq;

pub const SSE_REPLAY_LIMIT: usize = 500;
pub const SSE_CLIENT_QUEUE_LIMIT_BYTES: usize = 256 * 1024;
pub const SSE_REPLAY_GAP_EVENT: &str = "realtime.replay_gap";
pub const INTERNAL_PUBLISH_TOKEN_HEADER: &str = "x-puntovivo-internal-token";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

struct CollectionPolicy {
    name: &'static str,
    roles: &'static [&'static str],
    module: Option<&'static str>,
}

const REALTIME_POLICIES: &[CollectionPolicy] = &[
    CollectionPolicy {
        name: "kds",
        roles: &["admin", "manager", "cashier"],
        module: Some("kds"),
    },
    CollectionPolicy {
        name: "companion",
        roles: &["admin", "manager", "viewer"],
        module: Some("companion"),
    },
    CollectionPolicy {
        name: "sales",
        roles: &["admin", "manager"],
        module: None,
    },
];

#[derive(Debug, Clone)]
pub struct RealtimeIdentity {
    pub tenant_id: String,
    pub role: String,
    pub paired_site_id: Option<String>,
    pub paired_site_mismatch: bool,
}

#[derive(Debug, Clone)]
struct BufferedSseEvent {
    id: u64,
    collection: String,
    site_id: Option<String>,
    message: String,
}

struct ClientEntry {
    tenant_id: String,
    paired_site_id: Option<String>,
    collections: Vec<String>,
    tx: mpsc::UnboundedSender<Bytes>,
    pending_bytes: Arc<AtomicUsize>,
}

#[derive(Default)]
struct HubInner {
    clients: HashMap<String, ClientEntry>,
    event_ids_by_tenant: HashMap<String, u64>,
    replay_by_tenant: HashMap<String, VecDeque<BufferedSseEvent>>,
}

const MAX_SSE_CLIENTS_PER_TENANT: usize = 64;
const MAX_SSE_CLIENTS_GLOBAL: usize = 512;

#[derive(Clone, Default)]
pub struct SseHub {
    inner: Arc<Mutex<HubInner>>,
}

impl SseHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn client_count(&self, tenant_id: &str) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .clients
            .values()
            .filter(|c| c.tenant_id == tenant_id)
            .count()
    }

    fn add_client(
        &self,
        client_id: String,
        tenant_id: String,
        paired_site_id: Option<String>,
        collections: Vec<String>,
    ) -> Option<(mpsc::UnboundedReceiver<Bytes>, Arc<AtomicUsize>)> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clients.len() >= MAX_SSE_CLIENTS_GLOBAL {
            return None;
        }
        let tenant_clients = guard
            .clients
            .values()
            .filter(|c| c.tenant_id == tenant_id)
            .count();
        if tenant_clients >= MAX_SSE_CLIENTS_PER_TENANT {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let pending_bytes = Arc::new(AtomicUsize::new(0));
        guard.clients.insert(
            client_id,
            ClientEntry {
                tenant_id,
                paired_site_id,
                collections,
                tx,
                pending_bytes: Arc::clone(&pending_bytes),
            },
        );
        Some((rx, pending_bytes))
    }

    pub fn remove_client(&self, client_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clients.remove(client_id);
    }

    /// Sends one formatted SSE frame to a specific client, enforcing the
    /// 256 KiB per-client backpressure cap.
    pub fn send_to(&self, client_id: &str, event: &str, data: &Value, id: Option<&str>) -> bool {
        let frame = format_sse_message(id, event, data);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.clients.get(client_id) else {
            return false;
        };
        if !try_enqueue(entry, &frame) {
            guard.clients.remove(client_id);
            return false;
        }
        true
    }

    /// Broadcasts an event to all authorized subscribers of `tenant_id` (and
    /// records it in the tenant's bounded replay ring buffer).
    pub fn broadcast(
        &self,
        event_name: &str,
        data: &Value,
        tenant_id: &str,
        site_id: Option<&str>,
    ) -> usize {
        let collection = event_name.split('.').next().unwrap_or(event_name);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        let next_id = {
            let counter = guard
                .event_ids_by_tenant
                .entry(tenant_id.to_string())
                .or_insert(0);
            *counter += 1;
            *counter
        };
        let id_str = next_id.to_string();
        let frame = format_sse_message(Some(&id_str), event_name, data);

        let history = guard
            .replay_by_tenant
            .entry(tenant_id.to_string())
            .or_default();
        history.push_back(BufferedSseEvent {
            id: next_id,
            collection: collection.to_string(),
            site_id: site_id.map(ToString::to_string),
            message: frame.clone(),
        });
        while history.len() > SSE_REPLAY_LIMIT {
            history.pop_front();
        }

        let mut delivered = 0usize;
        let mut slow_clients = Vec::new();
        for (client_id, entry) in &guard.clients {
            if entry.tenant_id != tenant_id {
                continue;
            }
            if let (Some(paired), Some(ev_site)) = (entry.paired_site_id.as_deref(), site_id)
                && paired != ev_site
            {
                continue;
            }
            if !entry.collections.iter().any(|c| c == collection) {
                continue;
            }
            if try_enqueue(entry, &frame) {
                delivered += 1;
            } else {
                slow_clients.push(client_id.clone());
            }
        }
        for id in slow_clients {
            guard.clients.remove(&id);
        }
        delivered
    }

    fn replay_to(&self, client_id: &str, last_event_id: Option<&str>) {
        let Some(raw_cursor) = last_event_id else {
            return;
        };
        let parsed_cursor = parse_event_id(raw_cursor);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.clients.get(client_id) else {
            return;
        };
        let tenant_id = entry.tenant_id.clone();
        let paired_site_id = entry.paired_site_id.clone();
        let collections = entry.collections.clone();

        let history: Vec<BufferedSseEvent> = guard
            .replay_by_tenant
            .get(&tenant_id)
            .map(|dq| dq.iter().cloned().collect())
            .unwrap_or_default();

        let gap_reason = resolve_replay_gap(parsed_cursor, &history);
        let mut frames_to_send: Vec<String> = Vec::new();
        if let Some(reason) = gap_reason {
            let oldest = history.first().map(|e| e.id.to_string());
            let latest = history.last().map(|e| e.id.to_string());
            frames_to_send.push(format_sse_message(
                None,
                SSE_REPLAY_GAP_EVENT,
                &json!({
                    "reason": reason,
                    "requestedId": raw_cursor,
                    "oldestAvailableId": oldest,
                    "latestAvailableId": latest,
                }),
            ));
        }

        if let Some(cursor) = parsed_cursor {
            for ev in &history {
                if ev.id <= cursor || !collections.iter().any(|c| c == &ev.collection) {
                    continue;
                }
                if let (Some(paired), Some(ev_site)) =
                    (paired_site_id.as_deref(), ev.site_id.as_deref())
                    && paired != ev_site
                {
                    continue;
                }
                frames_to_send.push(ev.message.clone());
            }
        }

        if let Some(entry) = guard.clients.get(client_id) {
            for frame in frames_to_send {
                if !try_enqueue(entry, &frame) {
                    guard.clients.remove(client_id);
                    break;
                }
            }
        }
    }
}

fn try_enqueue(entry: &ClientEntry, frame: &str) -> bool {
    let bytes = Bytes::copy_from_slice(frame.as_bytes());
    let len = bytes.len();
    let prev = entry.pending_bytes.fetch_add(len, Ordering::SeqCst);
    if prev + len > SSE_CLIENT_QUEUE_LIMIT_BYTES {
        entry.pending_bytes.fetch_sub(len, Ordering::SeqCst);
        return false;
    }
    if entry.tx.send(bytes).is_err() {
        entry.pending_bytes.fetch_sub(len, Ordering::SeqCst);
        return false;
    }
    true
}

fn generate_client_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("sse_{}", hex::encode(bytes))
}

pub fn format_sse_message(id: Option<&str>, event: &str, data: &Value) -> String {
    let mut msg = String::new();
    if let Some(id_val) = id {
        msg.push_str("id: ");
        msg.push_str(id_val);
        msg.push('\n');
    }
    if !event.is_empty() {
        msg.push_str("event: ");
        msg.push_str(event);
        msg.push('\n');
    }
    let data_str = match data {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    };
    for line in data_str.split('\n') {
        msg.push_str("data: ");
        msg.push_str(line);
        msg.push('\n');
    }
    msg.push('\n');
    msg
}

fn parse_event_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

fn resolve_replay_gap(cursor: Option<u64>, history: &[BufferedSseEvent]) -> Option<&'static str> {
    let Some(c) = cursor else {
        return Some("cursor-invalid");
    };
    if history.is_empty() {
        return (c > 0).then_some("history-unavailable");
    }
    let oldest = history.first()?.id;
    let latest = history.last()?.id;
    if c > latest {
        return Some("cursor-ahead");
    }
    if c + 1 < oldest {
        return Some("history-evicted");
    }
    None
}

fn is_valid_collections_query(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 256 {
        return false;
    }
    raw.split(',').all(|part| {
        let mut chars = part.bytes();
        let Some(first) = chars.next() else {
            return false;
        };
        first.is_ascii_lowercase()
            && chars.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    })
}

fn is_valid_last_event_id_query(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= 20 && raw.bytes().all(|b| b.is_ascii_digit())
}

fn authorize_collections_for_role(
    role: &str,
    requested: &[String],
) -> Vec<&'static CollectionPolicy> {
    REALTIME_POLICIES
        .iter()
        .filter(|p| p.roles.contains(&role))
        .filter(|p| requested.is_empty() || requested.iter().any(|r| r == p.name))
        .collect()
}

fn resolve_realtime_subscription(
    db: &pv_db::DbPool,
    tenant_id: &str,
    role: &str,
    requested: &[String],
) -> Result<Vec<String>, pv_db::DbError> {
    let candidates = authorize_collections_for_role(role, requested);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    db.with_conn(|conn| {
        let mut granted = Vec::new();
        for policy in candidates {
            if let Some(module_id) = policy.module
                && !is_module_active_for_tenant(conn, tenant_id, module_id)?
            {
                continue;
            }
            granted.push(policy.name.to_string());
        }
        Ok(granted)
    })
}

fn resolve_realtime_identity(state: &AppState, headers: &HeaderMap) -> Option<RealtimeIdentity> {
    let bearer = extract_bearer_token(headers)?;
    let payload =
        verify_token_against_db(&state.db, &state.config.jwt_secret, &bearer, "access").ok()??;
    let site_header = first_header_trimmed(headers, "x-site-id");
    let device_header = first_header_trimmed(headers, "x-device-id");
    let confinement = state
        .db
        .with_conn(|conn| {
            resolve_device_site_confinement(
                conn,
                &payload.tenant_id,
                payload.family_id.as_deref(),
                device_header.as_deref(),
            )
        })
        .ok()?;

    let mut paired_site_mismatch = confinement.device_header_mismatch;
    if let (Some(paired), Some(site)) = (
        confinement.paired_site_id.as_deref(),
        site_header.as_deref(),
    ) && paired != site
    {
        paired_site_mismatch = true;
    }

    Some(RealtimeIdentity {
        tenant_id: payload.tenant_id,
        role: payload.role,
        paired_site_id: confinement.paired_site_id,
        paired_site_mismatch,
    })
}

/// Stream wrapper that accounts dequeued bytes against the per-client cap and
/// removes the client + aborts its heartbeat task immediately on disconnect.
struct SseClientStream {
    rx: mpsc::UnboundedReceiver<Bytes>,
    pending_bytes: Arc<AtomicUsize>,
    hub: SseHub,
    client_id: String,
    heartbeat_handle: tokio::task::JoinHandle<()>,
}

impl Stream for SseClientStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => {
                self.pending_bytes.fetch_sub(chunk.len(), Ordering::SeqCst);
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseClientStream {
    fn drop(&mut self) {
        self.heartbeat_handle.abort();
        self.hub.remove_client(&self.client_id);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeQuery {
    pub collections: Option<String>,
    pub last_event_id: Option<String>,
}

pub async fn subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SubscribeQuery>,
) -> Response {
    if let Some(ref cols) = query.collections
        && !is_valid_collections_query(cols)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid collections parameter" })),
        )
            .into_response();
    }
    if let Some(ref last_id) = query.last_event_id
        && !is_valid_last_event_id_query(last_id)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid lastEventId parameter" })),
        )
            .into_response();
    }

    let requested: Vec<String> = query
        .collections
        .as_deref()
        .map(|s| s.split(',').map(|c| c.trim().to_string()).collect())
        .unwrap_or_default();

    let state_for_auth = state.clone();
    let headers_for_auth = headers.clone();
    let identity_and_collections = tokio::task::spawn_blocking(move || {
        let Some(identity) = resolve_realtime_identity(&state_for_auth, &headers_for_auth) else {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Realtime subscription requires authentication",
            ));
        };
        if identity.paired_site_mismatch {
            return Err((
                StatusCode::FORBIDDEN,
                "This terminal is paired to a different site",
            ));
        }
        let granted = resolve_realtime_subscription(
            &state_for_auth.db,
            &identity.tenant_id,
            &identity.role,
            &requested,
        )
        .unwrap_or_default();
        if granted.is_empty() {
            return Err((
                StatusCode::FORBIDDEN,
                "Realtime subscription is not authorized for this role",
            ));
        }
        Ok((identity, granted))
    })
    .await;

    let (identity, granted) = match identity_and_collections {
        Ok(Ok(pair)) => pair,
        Ok(Err((code, msg))) => {
            return (code, Json(json!({ "error": msg }))).into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Realtime authorization failed" })),
            )
                .into_response();
        }
    };

    let client_id = generate_client_id();
    let Some((rx, pending_bytes)) = state.sse.add_client(
        client_id.clone(),
        identity.tenant_id.clone(),
        identity.paired_site_id.clone(),
        granted.clone(),
    ) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many active realtime subscriptions" })),
        )
            .into_response();
    };

    state.sse.send_to(
        &client_id,
        "connected",
        &json!({
            "clientId": client_id,
            "collections": granted,
            "timestamp": now_iso_utc(),
        }),
        None,
    );

    let last_event_id = first_header_trimmed(&headers, "last-event-id").or(query.last_event_id);
    state.sse.replay_to(&client_id, last_event_id.as_deref());

    // Periodic heartbeat that re-verifies session validity and mutable module state.
    let hb_state = state.clone();
    let hb_headers = headers.clone();
    let hb_client_id = client_id.clone();
    let hb_tenant = identity.tenant_id.clone();
    let hb_role = identity.role.clone();
    let hb_paired_site = identity.paired_site_id.clone();
    let hb_granted = granted.clone();

    let heartbeat_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
        interval.tick().await;
        loop {
            interval.tick().await;
            let check_state = hb_state.clone();
            let check_headers = hb_headers.clone();
            let check_tenant = hb_tenant.clone();
            let check_role = hb_role.clone();
            let check_paired = hb_paired_site.clone();
            let check_granted = hb_granted.clone();

            let still_ok = tokio::task::spawn_blocking(move || {
                let Some(active) = resolve_realtime_identity(&check_state, &check_headers) else {
                    return false;
                };
                if active.paired_site_mismatch
                    || active.tenant_id != check_tenant
                    || active.role != check_role
                    || active.paired_site_id != check_paired
                {
                    return false;
                }
                match resolve_realtime_subscription(
                    &check_state.db,
                    &check_tenant,
                    &check_role,
                    &check_granted,
                ) {
                    Ok(current) => current == check_granted,
                    Err(_) => false,
                }
            })
            .await
            .unwrap_or(false);

            if !still_ok {
                hb_state.sse.remove_client(&hb_client_id);
                break;
            }

            if !hb_state.sse.send_to(
                &hb_client_id,
                "heartbeat",
                &json!({ "timestamp": now_iso_utc() }),
                None,
            ) {
                break;
            }
        }
    });

    let stream = SseClientStream {
        rx,
        pending_bytes,
        hub: state.sse.clone(),
        client_id,
        heartbeat_handle,
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .header(
            header::HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )
        .body(Body::from_stream(stream))
        .expect("sse response builds")
}

pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let state_for_auth = state.clone();
    let identity =
        tokio::task::spawn_blocking(move || resolve_realtime_identity(&state_for_auth, &headers))
            .await
            .ok()
            .flatten();

    let Some(identity) = identity else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Realtime status requires authentication" })),
        )
            .into_response();
    };

    (
        StatusCode::OK,
        Json(json!({
            "clients": state.sse.client_count(&identity.tenant_id),
            "timestamp": now_iso_utc(),
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InternalPublishPayload {
    pub event_name: String,
    pub data: Value,
    pub tenant_id: String,
    #[serde(default)]
    pub audience: InternalPublishAudience,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InternalPublishAudience {
    pub site_id: Option<String>,
}

/// Loopback-authenticated internal publish endpoint allowing Fastify mutations
/// to fan out live SSE events through Rust's single SSE hub during coexistence.
pub async fn internal_publish(
    State(state): State<AppState>,
    extensions: axum::http::Extensions,
    headers: HeaderMap,
    Json(payload): Json<InternalPublishPayload>,
) -> Response {
    let Some(ref expected_token) = state.config.internal_publish_token else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let is_loopback = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(addr)| addr.ip().to_canonical().is_loopback());
    if !is_loopback {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Loopback access required" })),
        )
            .into_response();
    }

    let provided = first_header_trimmed(&headers, INTERNAL_PUBLISH_TOKEN_HEADER);
    if !provided
        .as_deref()
        .is_some_and(|tok| ct_eq(tok, expected_token))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Invalid internal publish token" })),
        )
            .into_response();
    }

    let delivered = state.sse.broadcast(
        &payload.event_name,
        &payload.data,
        &payload.tenant_id,
        payload.audience.site_id.as_deref(),
    );

    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "delivered": delivered })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sse_frames_matching_ts_protocol() {
        let msg = format_sse_message(Some("42"), "sales.completed", &json!({"id": "s1"}));
        assert_eq!(
            msg,
            "id: 42\nevent: sales.completed\ndata: {\"id\":\"s1\"}\n\n"
        );
    }

    #[test]
    fn validates_collection_query_pattern() {
        assert!(is_valid_collections_query("sales,kds,companion"));
        assert!(!is_valid_collections_query("*"));
        assert!(!is_valid_collections_query("Sales"));
        assert!(!is_valid_collections_query("kds,"));
    }

    #[test]
    fn enforces_replay_ring_and_gap_reasons() {
        let hub = SseHub::new();
        let (mut rx, _) = hub
            .add_client("c1".into(), "t1".into(), None, vec!["sales".into()])
            .unwrap();
        assert_eq!(
            hub.broadcast("sales.completed", &json!({"n": 1}), "t1", None),
            1
        );
        assert_eq!(
            hub.broadcast("sales.completed", &json!({"n": 2}), "t1", None),
            1
        );
        let _ = rx.try_recv().unwrap();
        let _ = rx.try_recv().unwrap();

        // Reconnect with cursor=1 replays only event #2.
        let (mut rx2, _) = hub
            .add_client("c2".into(), "t1".into(), None, vec!["sales".into()])
            .unwrap();
        hub.replay_to("c2", Some("1"));
        let replayed = String::from_utf8(rx2.try_recv().unwrap().to_vec()).unwrap();
        assert!(replayed.contains("id: 2\n"));
        assert!(rx2.try_recv().is_err());

        // Cursor ahead triggers realtime.replay_gap.
        let (mut rx3, _) = hub
            .add_client("c3".into(), "t1".into(), None, vec!["sales".into()])
            .unwrap();
        hub.replay_to("c3", Some("99"));
        let gap = String::from_utf8(rx3.try_recv().unwrap().to_vec()).unwrap();
        assert!(gap.contains("event: realtime.replay_gap\n"));
        assert!(gap.contains("\"reason\":\"cursor-ahead\""));
    }
}
