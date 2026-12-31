//! HTTP contract tests closing 100% of `ownerPush` (3/3), `events` (8/8),
//! `sync` (11/11), and `peripherals` (15/15) — 37 newly ported procedures.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_db::owner_push::generate_vapid_keys;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "CashierPass1!";
const LOCAL: &str = "127.0.0.1:5000";
const TEST_DB_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Shop {
    _dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    fn from_conn(conn: &Connection, encryption_key: Option<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(conn, &mut file).unwrap().step(-1).unwrap();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: path.to_string_lossy().into_owned(),
            encryption_key,
            busy_timeout_ms: 5_000,
            db_pool_size: 1,
            db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
            db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
            jwt_secret: "test-jwt-secret-32-bytes-minimum!".to_string(),
            authority_mode: "device_local".to_string(),
            app_version: "test".to_string(),
            upstream_fastify_url: None,
            cors_origins: vec![],
            force_secure_cookies: false,
            disabled_procedures: HashSet::new(),
            internal_publish_token: None,
            audit_anchor_key: None,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        Self { _dir: dir, config }
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.config.db_path).unwrap()
    }

    fn new_with_key(extra_sql: &str, encryption_key: Option<String>) -> Self {
        static HASH: OnceLock<String> = OnceLock::new();
        let hash = HASH.get_or_init(|| security::hash_password_blocking(PASSWORD).unwrap());
        let conn = seeded_shop();
        conn.execute("UPDATE users SET password_hash = ?1", [hash])
            .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('m', 't', 'm@t.co', 'Admin User', ?1, 'admin')",
            [hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('mgr', 't', 'mgr@t.co', 'Manager User', ?1, 'manager')",
            [hash],
        )
        .unwrap();
        conn.execute(
            "UPDATE tenants
             SET settings = '{\"modules\":{\"companion\":true,\"operations-center\":true,\"events-api\":true}}'
             WHERE id = 't'",
            [],
        )
        .unwrap();
        conn.execute_batch(extra_sql).unwrap();
        Self::from_conn(&conn, encryption_key)
    }

    fn new(extra_sql: &str) -> Self {
        Self::new_with_key(extra_sql, None)
    }

    fn encrypted_copy(&self) -> (TempDir, ServerConfig) {
        let dir = tempfile::tempdir().unwrap();
        let enc_path = dir.path().join("enc.db");
        let src = self.open_db();
        let escaped = enc_path.to_string_lossy().replace('\'', "''");
        src.execute_batch(&format!(
            "ATTACH DATABASE '{escaped}' AS encrypted KEY \"x'{TEST_DB_KEY}'\";
             SELECT sqlcipher_export('encrypted');
             DETACH DATABASE encrypted;"
        ))
        .unwrap();
        let mut cfg = self.config.clone();
        cfg.db_path = enc_path.to_string_lossy().into_owned();
        cfg.encryption_key = Some(TEST_DB_KEY.to_string());
        (dir, cfg)
    }

    fn state(&self) -> AppState {
        AppState::open(self.config.clone()).unwrap()
    }

    fn router(&self) -> Router {
        build_router(self.state())
    }
}

struct AuthSession {
    token: String,
    cookie: String,
    csrf: String,
    device_id: String,
}

async fn body_json(resp: Response<Body>) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn extract_cookies(resp: &Response<Body>) -> (String, String) {
    let mut pairs = Vec::new();
    let mut csrf = String::new();
    for val in resp.headers().get_all(header::SET_COOKIE) {
        if let Ok(s) = val.to_str()
            && let Some(first) = s.split(';').next()
        {
            pairs.push(first.to_string());
            if let Some(rest) = first.strip_prefix("puntovivo_csrf=") {
                csrf = rest.to_string();
            }
        }
    }
    (pairs.join("; "), csrf)
}

async fn login_with_device(app: &Router, email: &str) -> AuthSession {
    let login_req = Request::post("/api/trpc/auth.login")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "email": email, "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    let login_resp = app.clone().oneshot(login_req).await.unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let (cookie, csrf) = extract_cookies(&login_resp);
    let login_json = body_json(login_resp).await;
    let token = login_json["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    let reg_req = Request::post("/api/trpc/auth.registerDevice")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "kind": "web", "name": "Test POS" }).to_string(),
        ))
        .unwrap();
    let reg_resp = app.clone().oneshot(reg_req).await.unwrap();
    assert_eq!(reg_resp.status(), StatusCode::OK);
    let reg_json = body_json(reg_resp).await;
    let device_id = reg_json["result"]["data"]["deviceId"]
        .as_str()
        .unwrap()
        .to_string();

    AuthSession {
        token,
        cookie,
        csrf,
        device_id,
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn call_query(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: Option<&Value>,
) -> (StatusCode, Value) {
    let url = match input {
        Some(v) => {
            let encoded = percent_encode(&v.to_string());
            format!("/api/trpc/{path}?input={encoded}")
        }
        None => format!("/api/trpc/{path}"),
    };
    let req = Request::get(&url)
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-device-id", &session.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn call_mutation(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: &Value,
    op_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()));
    if let Some(op) = op_id {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in op.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        let op_uuid = format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            (h >> 32) as u32,
            ((h >> 16) & 0xffff) as u16,
            (h & 0x0fff) as u16,
            ((h >> 4) & 0x0fff) as u16,
            h & 0x0000_ffff_ffff_ffff,
        );
        let h2 = h.rotate_left(17) ^ 0x9e3779b97f4a7c15;
        let idem_uuid = format!(
            "{:08x}-{:04x}-4{:03x}-9{:03x}-{:012x}",
            (h2 >> 32) as u32,
            ((h2 >> 16) & 0xffff) as u16,
            (h2 & 0x0fff) as u16,
            ((h2 >> 4) & 0x0fff) as u16,
            h2 & 0x0000_ffff_ffff_ffff,
        );
        let envelope = json!({
            "operationId": op_uuid,
            "idempotencyKey": idem_uuid,
            "clientCreatedAt": "2026-05-10T12:00:00.000Z",
        });
        builder = builder
            .header("x-site-id", "s")
            .header("x-puntovivo-envelope", envelope.to_string());
    }
    let req = builder.body(Body::from(input.to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

// ============================================================================
// 1. ownerPush (3/3): status, subscribe, unsubscribe
// ============================================================================

#[tokio::test]
async fn owner_push_lifecycle_with_and_without_encryption_key() {
    // Without DB key -> available=false, subscribe fails PRECONDITION_FAILED.
    let shop_nokey = Shop::new("");
    let app_nokey = shop_nokey.router();
    let admin_nokey = login_with_device(&app_nokey, "m@t.co").await;

    let (st, res) = call_query(
        &app_nokey,
        &admin_nokey,
        "ownerPush.status",
        Some(&json!({ "endpoint": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["result"]["data"]["available"], false);
    assert!(res["result"]["data"]["publicKey"].is_null());

    // With DB key -> generates VAPID pair, subscribes on public HTTPS IP, unsubscribes.
    let shop = Shop::new("");
    let (_enc_dir, enc_cfg) = shop.encrypted_copy();
    let app = build_router(AppState::open(enc_cfg).unwrap());
    let admin = login_with_device(&app, "m@t.co").await;
    let mgr = login_with_device(&app, "mgr@t.co").await;

    let (st, res) = call_query(
        &app,
        &admin,
        "ownerPush.status",
        Some(&json!({ "endpoint": null })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["result"]["data"]["available"], true);
    assert!(res["result"]["data"]["publicKey"].as_str().unwrap().len() > 60);
    assert_eq!(res["result"]["data"]["subscribed"], false);

    // Generate valid P-256 subscription keys
    let client_vapid = generate_vapid_keys().unwrap();
    let auth_b64 = URL_SAFE_NO_PAD.encode([7u8; 16]);
    let endpoint = "https://1.1.1.1/push/sub-1";

    // Reject private endpoint (localhost / 127.0.0.1)
    let (st_priv, _) = call_mutation(
        &app,
        &admin,
        "ownerPush.subscribe",
        &json!({
            "endpoint": "https://127.0.0.1/push/bad",
            "keys": { "p256dh": client_vapid.public_key, "auth": auth_b64 },
            "language": "es"
        }),
        None,
    )
    .await;
    assert_eq!(st_priv, StatusCode::BAD_REQUEST);

    // Valid subscribe
    let (st_sub, res_sub) = call_mutation(
        &app,
        &admin,
        "ownerPush.subscribe",
        &json!({
            "endpoint": endpoint,
            "keys": { "p256dh": client_vapid.public_key, "auth": auth_b64 },
            "language": "es"
        }),
        None,
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK);
    assert_eq!(res_sub["result"]["data"]["subscribed"], true);

    // Status reflects active subscription
    let (st_chk, res_chk) = call_query(
        &app,
        &admin,
        "ownerPush.status",
        Some(&json!({ "endpoint": endpoint })),
    )
    .await;
    assert_eq!(st_chk, StatusCode::OK);
    assert_eq!(res_chk["result"]["data"]["subscribed"], true);
    assert_eq!(res_chk["result"]["data"]["language"], "es");

    // Another user trying to hijack the same endpoint with different keys -> CONFLICT
    let other_vapid = generate_vapid_keys().unwrap();
    let (st_conflict, _) = call_mutation(
        &app,
        &mgr,
        "ownerPush.subscribe",
        &json!({
            "endpoint": endpoint,
            "keys": { "p256dh": other_vapid.public_key, "auth": auth_b64 },
            "language": "en"
        }),
        None,
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);

    // Unsubscribe
    let (st_unsub, res_unsub) = call_mutation(
        &app,
        &admin,
        "ownerPush.unsubscribe",
        &json!({ "endpoint": endpoint }),
        None,
    )
    .await;
    assert_eq!(st_unsub, StatusCode::OK);
    assert_eq!(res_unsub["result"]["data"]["subscribed"], false);
}

// ============================================================================
// 2. events (8/8): contract, subscriptions, deliveries, retry, peekOutbox
// ============================================================================

#[tokio::test]
async fn events_contract_subscriptions_deliveries_and_outbox_retry() {
    let shop = Shop::new(
        "INSERT INTO operational_alerts (
            id, tenant_id, area, severity, status, sequence, count,
            first_observed_at, last_observed_at, created_at, updated_at
         ) VALUES (
            'alert-1', 't', 'device', 'warning', 'open', 1, 2,
            '2026-05-10T10:00:00.000Z', '2026-05-10T10:00:00.000Z',
            '2026-05-10T10:00:00.000Z', '2026-05-10T10:00:00.000Z'
         );
         INSERT INTO webhook_outbox (
            id, tenant_id, event_type, event_version, payload, payload_version,
            status, attempts, priority, created_at, updated_at
         ) VALUES (
            'wh-out-1', 't', 'sale.completed', 1, '{}', 1,
            'dead_letter', 6, 5.0, '2026-05-10T09:00:00.000Z', '2026-05-10T09:05:00.000Z'
         );",
    );
    let (_enc_dir, enc_cfg) = shop.encrypted_copy();
    let app = build_router(AppState::open(enc_cfg).unwrap());
    let admin = login_with_device(&app, "m@t.co").await;

    // 1. getContract
    let (st, contract) = call_query(&app, &admin, "events.getContract", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(contract["result"]["data"]["version"], 1);
    assert_eq!(
        contract["result"]["data"]["eventTypes"]
            .as_array()
            .unwrap()
            .len(),
        9
    );

    // 2. createSubscription (public HTTPS IP + operational_alert backfill)
    let (st_c, created) = call_mutation(
        &app,
        &admin,
        "events.createSubscription",
        &json!({
            "name": "ERP Hook",
            "destinationUrl": "https://1.1.1.1/webhooks/pv",
            "eventTypes": ["sale.completed", "operational_alert.opened"]
        }),
        None,
    )
    .await;
    assert_eq!(st_c, StatusCode::OK, "createSubscription: {created}");
    let sub_id = created["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !created["result"]["data"]["signingSecret"]
            .as_str()
            .unwrap()
            .is_empty()
    );

    // 3. listSubscriptions (never leaks sealedSecret)
    let (st_l, listed) = call_query(&app, &admin, "events.listSubscriptions", None).await;
    assert_eq!(st_l, StatusCode::OK);
    let subs = listed["result"]["data"].as_array().unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0]["id"], sub_id);
    assert!(subs[0].get("sealedSecret").is_none());

    // 4. disableSubscription -> then revokeSubscription
    let (st_d, dis) = call_mutation(
        &app,
        &admin,
        "events.disableSubscription",
        &json!({ "id": sub_id }),
        None,
    )
    .await;
    assert_eq!(st_d, StatusCode::OK);
    assert_eq!(dis["result"]["data"]["enabled"], false);

    let (st_r, rev) = call_mutation(
        &app,
        &admin,
        "events.revokeSubscription",
        &json!({ "id": sub_id }),
        None,
    )
    .await;
    assert_eq!(st_r, StatusCode::OK);
    assert!(rev["result"]["data"]["revokedAt"].is_string());

    // Disabling a revoked subscription -> CONFLICT
    let (st_d2, _) = call_mutation(
        &app,
        &admin,
        "events.disableSubscription",
        &json!({ "id": sub_id }),
        None,
    )
    .await;
    assert_eq!(st_d2, StatusCode::CONFLICT);

    // 5. listDeliveries + peekOutbox + retryDelivery
    let (st_del, deliveries) = call_query(
        &app,
        &admin,
        "events.listDeliveries",
        Some(&json!({ "limit": 20, "offset": 0 })),
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);
    assert!(deliveries["result"]["data"].is_array());

    let (st_peek, peek) = call_query(
        &app,
        &admin,
        "events.peekOutbox",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st_peek, StatusCode::OK);
    assert_eq!(peek["result"]["data"][0]["id"], "wh-out-1");
    assert_eq!(peek["result"]["data"][0]["status"], "dead_letter");

    let (st_retry, retried) = call_mutation(
        &app,
        &admin,
        "events.retryDelivery",
        &json!({ "outboxId": "wh-out-1" }),
        None,
    )
    .await;
    assert_eq!(st_retry, StatusCode::OK);
    assert_eq!(retried["result"]["data"]["status"], "queued");
}

// ============================================================================
// 3. sync (11/11): contract, status, queue, push, pull, conflicts, resolve, retry
// ============================================================================

#[tokio::test]
async fn sync_full_lifecycle_queue_push_conflicts_resolve_and_retry() {
    let shop = Shop::new(
        "INSERT INTO customers (id, tenant_id, name, created_at, updated_at)
         VALUES ('cust-1', 't', 'Cliente Uno', '2026-05-10T08:00:00.000Z', '2026-05-10T08:00:00.000Z');
         INSERT INTO sync_outbox (
            id, tenant_id, status, entity_type, entity_id, operation, conflict_policy,
            payload, payload_version, attempts, last_error, priority, created_at, updated_at
         ) VALUES (
            'out-retry-1', 't', 'retrying', 'customers', 'cust-1', 'update', 'auto_lww',
            '{\"name\":\"Cliente Uno\"}', 4, 2, '{\"kind\":\"UNKNOWN\",\"message\":\"blip\"}',
            0, '2026-05-10T08:01:00.000Z', '2026-05-10T08:02:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // 1. getContract
    let (st, contract) = call_query(&app, &admin, "sync.getContract", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(contract["result"]["data"]["payloadVersion"], 4);
    assert!(
        contract["result"]["data"]["entities"]
            .as_array()
            .unwrap()
            .len()
            >= 90
    );

    // 2. status + peekOutbox + retry
    let (st, status_res) = call_query(&app, &admin, "sync.status", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_res["result"]["data"]["pendingCount"], 1);
    assert_eq!(status_res["result"]["data"]["status"], "pending");

    let (st, peek) = call_query(
        &app,
        &admin,
        "sync.peekOutbox",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(peek["result"]["data"][0]["id"], "out-retry-1");

    let (st, ret) = call_mutation(
        &app,
        &admin,
        "sync.retry",
        &json!({ "id": "out-retry-1" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ret["result"]["data"]["ok"], true);

    // 3. addToQueue (blocked inventory entity -> BAD_REQUEST + SYNC_REMOTE_APPLY_BLOCKED)
    let (st_blk, blk) = call_mutation(
        &app,
        &admin,
        "sync.addToQueue",
        &json!({
            "entityType": "inventory_movements",
            "entityId": "mov-1",
            "operation": "update",
            "data": {}
        }),
        None,
    )
    .await;
    assert_eq!(st_blk, StatusCode::BAD_REQUEST);
    assert_eq!(
        blk["error"]["data"]["errorCode"],
        "SYNC_REMOTE_APPLY_BLOCKED"
    );

    // addToQueue valid customer + missing customer (will open conflict on push)
    let (st_add, added) = call_mutation(
        &app,
        &admin,
        "sync.addToQueue",
        &json!({
            "entityType": "customers",
            "entityId": "cust-missing",
            "operation": "update",
            "data": { "name": "Ghost" }
        }),
        None,
    )
    .await;
    assert_eq!(st_add, StatusCode::OK);
    let ghost_outbox_id = added["result"]["data"]["id"].as_str().unwrap().to_string();

    // 4. listQueue
    let (st_lq, lq) = call_query(
        &app,
        &admin,
        "sync.listQueue",
        Some(&json!({ "limit": 50 })),
    )
    .await;
    assert_eq!(st_lq, StatusCode::OK);
    assert_eq!(lq["result"]["data"]["count"], 2);

    // 5. push -> syncs cust-1 and opens conflict for cust-missing
    let (st_push, pushed) =
        call_mutation(&app, &admin, "sync.push", &json!({ "limit": 50 }), None).await;
    assert_eq!(st_push, StatusCode::OK);
    assert_eq!(pushed["result"]["data"]["synced"], 1);
    assert_eq!(pushed["result"]["data"]["conflictsCount"], 1);
    assert_eq!(pushed["result"]["data"]["status"], "conflict");
    let conflict_id = pushed["result"]["data"]["conflictIds"][0]
        .as_str()
        .unwrap()
        .to_string();

    // 6. pull + listConflicts
    let (st_pull, pulled) = call_query(
        &app,
        &admin,
        "sync.pull",
        Some(&json!({ "queueLimit": 20, "conflictLimit": 20 })),
    )
    .await;
    assert_eq!(st_pull, StatusCode::OK);
    assert_eq!(
        pulled["result"]["data"]["conflicts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        pulled["result"]["data"]["conflicts"][0]["localRecordExists"],
        false
    );

    let (st_lc, lc) = call_query(
        &app,
        &admin,
        "sync.listConflicts",
        Some(&json!({ "limit": 20 })),
    )
    .await;
    assert_eq!(st_lc, StatusCode::OK);
    assert_eq!(lc["result"]["data"]["count"], 1);

    // 7. resolve conflict with remote_wins (discards stale queued change)
    let (st_res, resolved) = call_mutation(
        &app,
        &admin,
        "sync.resolve",
        &json!({ "id": conflict_id, "resolution": "remote_wins" }),
        None,
    )
    .await;
    assert_eq!(st_res, StatusCode::OK, "resolve: {resolved}");
    assert_eq!(resolved["result"]["data"]["success"], true);
    assert_eq!(resolved["result"]["data"]["conflictsCount"], 0);
    assert_eq!(resolved["result"]["data"]["status"], "synced");

    // 8. addToQueue + removeFromQueue
    let (st_add2, added2) = call_mutation(
        &app,
        &admin,
        "sync.addToQueue",
        &json!({
            "entityType": "customers",
            "entityId": "cust-1",
            "operation": "update",
            "data": { "name": "Temp" }
        }),
        None,
    )
    .await;
    assert_eq!(st_add2, StatusCode::OK);
    let temp_id = added2["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(temp_id, ghost_outbox_id);

    let (st_rm, rm) = call_mutation(
        &app,
        &admin,
        "sync.removeFromQueue",
        &json!({ "id": temp_id }),
        None,
    )
    .await;
    assert_eq!(st_rm, StatusCode::OK);
    assert_eq!(rm["result"]["data"]["success"], true);
}

// ============================================================================
// 4. peripherals (15/15): CRUD, test, receipt HTML/share/bytes, print, drawer, outbox
// ============================================================================

#[tokio::test]
async fn peripherals_crud_receipts_print_drawer_and_hardware_outbox() {
    let shop = Shop::new(
        "INSERT INTO cash_sessions (
            id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status, opened_at
         ) VALUES (
            'cs-1', 't', 's', 'm', 'Caja 1', 0, '{}', 0, 'open', '2026-05-10T08:00:00.000Z'
         );
         INSERT INTO sales (
            id, tenant_id, sale_number, subtotal, tax_amount, discount_amount, total,
            payment_method, payment_status, status, cash_session_id, created_by, created_at, updated_at
         ) VALUES (
            'sale-1', 't', 'V-0001', 10000, 1900, 0, 11900,
            'cash', 'paid', 'completed', 'cs-1', 'm', '2026-05-10T10:00:00.000Z', '2026-05-10T10:00:00.000Z'
         );
         INSERT INTO sale_items (
            id, sale_id, product_id, product_name_snapshot, quantity, unit_price,
            discount, tax_rate, tax_kind, tax_amount, cost_at_sale, total
         ) VALUES (
            'si-1', 'sale-1', 'p', 'Café 500g', 1, 10000,
            0, 19, 'iva', 1900, 5000, 11900
         );
         INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, created_at
         ) VALUES (
            'sp-1', 't', 'sale-1', 'cash', 11900, '2026-05-10T10:00:00.000Z'
         );
         INSERT INTO hardware_outbox (
            id, tenant_id, status, kind, payload, payload_version, attempts,
            last_error, priority, created_at, updated_at
         ) VALUES (
            'hw-comanda-1', 't', 'retrying', 'print-kitchen-ticket',
            '{\"orderId\":\"k1\"}', 1, 1, '{\"errorCode\":\"PROTOCOL_ERROR\"}',
            0, '2026-05-10T10:01:00.000Z', '2026-05-10T10:01:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1. Register mock ESC/POS printer + reject invalid TCP public IP
    let (st_bad_tcp, bad_tcp) = call_mutation(
        &app,
        &admin,
        "peripherals.register",
        &json!({
            "siteId": "s",
            "kind": "printer",
            "driver": "escpos",
            "config": { "channel": "tcp", "host": "8.8.8.8", "port": 9100 }
        }),
        None,
    )
    .await;
    assert_eq!(st_bad_tcp, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_tcp["error"]["data"]["errorCode"],
        "PERIPHERAL_CONFIG_INVALID"
    );

    let (st_reg, reg) = call_mutation(
        &app,
        &admin,
        "peripherals.register",
        &json!({
            "siteId": "s",
            "kind": "printer",
            "driver": "escpos",
            "config": { "channel": "mock", "paperWidth": "80mm", "characterSet": "cp858" },
            "displayName": "Caja 1 Térmica"
        }),
        None,
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK, "register printer: {reg}");
    let printer_id = reg["result"]["data"]["id"].as_str().unwrap().to_string();

    // Duplicate active printer on same site -> CONFLICT PERIPHERAL_ACTIVE_DUPLICATE
    let (st_dup, dup) = call_mutation(
        &app,
        &admin,
        "peripherals.register",
        &json!({
            "siteId": "s",
            "kind": "printer",
            "driver": "system",
            "config": {}
        }),
        None,
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);
    assert_eq!(
        dup["error"]["data"]["errorCode"],
        "PERIPHERAL_ACTIVE_DUPLICATE"
    );

    // 2. list + activeForSite + test + update + setActive
    let (st_list, listed) = call_query(
        &app,
        &admin,
        "peripherals.list",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(listed["result"]["data"].as_array().unwrap().len(), 1);

    let (st_act, active) = call_query(
        &app,
        &cashier,
        "peripherals.activeForSite",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st_act, StatusCode::OK);
    assert_eq!(active["result"]["data"][0]["driver"], "escpos");
    assert!(active["result"]["data"][0].get("displayName").is_none());

    let (st_test, tested) = call_mutation(
        &app,
        &admin,
        "peripherals.test",
        &json!({ "id": printer_id }),
        None,
    )
    .await;
    assert_eq!(st_test, StatusCode::OK);
    assert_eq!(tested["result"]["data"]["status"], "ok");
    assert_eq!(
        tested["result"]["data"]["peripheral"]["lastTestResult"],
        "ok"
    );

    let (st_upd, updated) = call_mutation(
        &app,
        &admin,
        "peripherals.update",
        &json!({ "id": printer_id, "displayName": "Caja Principal" }),
        None,
    )
    .await;
    assert_eq!(st_upd, StatusCode::OK);
    assert_eq!(updated["result"]["data"]["displayName"], "Caja Principal");

    // 3. renderReceiptHtml, renderReceiptShare, buildReceiptBytes, printReceipt
    let (st_html, html_res) = call_query(
        &app,
        &cashier,
        "peripherals.renderReceiptHtml",
        Some(&json!({ "saleId": "sale-1", "siteId": "s" })),
    )
    .await;
    assert_eq!(st_html, StatusCode::OK);
    assert!(matches!(
        html_res["result"]["data"]["status"].as_str(),
        Some("ready" | "legacy-fallback")
    ));

    let (st_share, share_res) = call_query(
        &app,
        &cashier,
        "peripherals.renderReceiptShare",
        Some(&json!({ "saleId": "sale-1", "siteId": "s" })),
    )
    .await;
    assert_eq!(st_share, StatusCode::OK);
    assert_eq!(share_res["result"]["data"]["saleNumber"], "V-0001");
    assert!(
        share_res["result"]["data"]["text"]
            .as_str()
            .unwrap()
            .contains("V-0001")
    );

    let (st_bytes, bytes_res) = call_query(
        &app,
        &cashier,
        "peripherals.buildReceiptBytes",
        Some(&json!({ "saleId": "sale-1", "siteId": "s" })),
    )
    .await;
    assert_eq!(st_bytes, StatusCode::OK);
    assert_eq!(bytes_res["result"]["data"]["status"], "ready");
    assert!(
        bytes_res["result"]["data"]["bytes"]
            .as_array()
            .unwrap()
            .len()
            > 20
    );

    let (st_print, print_res) = call_mutation(
        &app,
        &cashier,
        "peripherals.printReceipt",
        &json!({ "saleId": "sale-1", "siteId": "s" }),
        None,
    )
    .await;
    assert_eq!(st_print, StatusCode::OK);
    assert_eq!(print_res["result"]["data"]["status"], "printed");

    // 4. Cash drawer register + kickCashDrawer + buildDrawerKickBytes (critical command envelope)
    let (st_dr, dr) = call_mutation(
        &app,
        &admin,
        "peripherals.register",
        &json!({
            "siteId": "s",
            "kind": "cash_drawer",
            "driver": "escpos",
            "config": { "channel": "mock" }
        }),
        None,
    )
    .await;
    assert_eq!(st_dr, StatusCode::OK);
    let drawer_id = dr["result"]["data"]["id"].as_str().unwrap().to_string();

    // Cashier without manager approval -> FORBIDDEN MANAGER_APPROVAL_REQUIRED
    let (st_no_app, no_app) = call_mutation(
        &app,
        &cashier,
        "peripherals.kickCashDrawer",
        &json!({ "siteId": "s" }),
        Some("drawer-cashier-no-approval"),
    )
    .await;
    assert_eq!(st_no_app, StatusCode::FORBIDDEN);
    assert_eq!(
        no_app["error"]["data"]["errorCode"],
        "MANAGER_APPROVAL_REQUIRED"
    );

    // Admin direct kick + buildDrawerKickBytes
    let (st_kick, kick) = call_mutation(
        &app,
        &admin,
        "peripherals.kickCashDrawer",
        &json!({ "siteId": "s" }),
        Some("drawer-admin-kick-1"),
    )
    .await;
    assert_eq!(st_kick, StatusCode::OK, "kick: {kick}");
    assert_eq!(kick["result"]["data"]["status"], "ok");

    let (st_dkb, dkb) = call_mutation(
        &app,
        &admin,
        "peripherals.buildDrawerKickBytes",
        &json!({ "siteId": "s" }),
        Some("drawer-admin-bytes-1"),
    )
    .await;
    assert_eq!(st_dkb, StatusCode::OK, "buildDrawerKickBytes: {dkb}");
    assert_eq!(dkb["result"]["data"]["status"], "ready");
    assert_eq!(dkb["result"]["data"]["bytes"], json!([27, 112, 0, 25, 250]));

    // 5. peekHardwareOutbox + retryHardwareOutbox (marks comanda mayHavePrinted=true)
    let (st_hp, hp) = call_query(
        &app,
        &admin,
        "peripherals.peekHardwareOutbox",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st_hp, StatusCode::OK);
    assert_eq!(hp["result"]["data"][0]["id"], "hw-comanda-1");

    let (st_hr, hr) = call_mutation(
        &app,
        &admin,
        "peripherals.retryHardwareOutbox",
        &json!({ "id": "hw-comanda-1" }),
        None,
    )
    .await;
    assert_eq!(st_hr, StatusCode::OK);
    assert_eq!(hr["result"]["data"]["ok"], true);

    let payload_after: String = shop
        .open_db()
        .query_row(
            "SELECT payload FROM hardware_outbox WHERE id = 'hw-comanda-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let parsed_after: Value = serde_json::from_str(&payload_after).unwrap();
    assert_eq!(parsed_after["mayHavePrinted"], true);

    // 6. setActive(false) + remove
    let (st_sa, sa) = call_mutation(
        &app,
        &admin,
        "peripherals.setActive",
        &json!({ "id": drawer_id, "isActive": false }),
        None,
    )
    .await;
    assert_eq!(st_sa, StatusCode::OK);
    assert_eq!(sa["result"]["data"]["isActive"], false);

    let (st_rem, rem) = call_mutation(
        &app,
        &admin,
        "peripherals.remove",
        &json!({ "id": drawer_id }),
        None,
    )
    .await;
    assert_eq!(st_rem, StatusCode::OK);
    assert_eq!(rem["result"]["data"]["ok"], true);
}

#[tokio::test]
async fn paired_site_blocks_business_wide_events_and_sync_but_allows_terminal_ops() {
    let extra = "
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s2', 't', 'co', 'Sede 2', 1);
    ";
    let shop = Shop::new(extra);
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    shop.open_db()
        .execute(
            "UPDATE devices SET authority_role = 'hub_client', paired_site_id = 's' WHERE id = ?1",
            [&admin.device_id],
        )
        .unwrap();

    for path in ["events.listSubscriptions", "sync.pull"] {
        let (st, body) = call_query(&app, &admin, path, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(
            body["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
            "{path}"
        );
    }
    for path in ["events.getContract", "sync.getContract", "sync.status"] {
        let (st, body) = call_query(&app, &admin, path, None).await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
    }
}

#[tokio::test]
async fn peripherals_auth_precedes_input_validation_and_sync_remove_fails_closed() {
    let shop = Shop::new(
        "INSERT INTO sync_outbox (id, tenant_id, entity_type, entity_id, operation, payload, status, priority, attempts, created_at, updated_at)
         VALUES ('so-corrupt', 't', 'products', 'p1', 'update', '{corrupt', 'pending', 5, 0, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let app = shop.router();

    let req = Request::builder()
        .method("POST")
        .uri("/api/trpc/peripherals.register")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo::<SocketAddr>(LOCAL.parse().unwrap()))
        .body(Body::from("{}"))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let admin = login_with_device(&app, "m@t.co").await;
    let (st, body) = call_mutation(
        &app,
        &admin,
        "sync.removeFromQueue",
        &json!({ "id": "so-corrupt" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "SYNC_REMOTE_APPLY_BLOCKED"
    );
}

#[tokio::test]
async fn cash_drawer_approval_validates_distinct_approvers_legacy_and_public_sync_enqueue() {
    let shop = Shop::new(
        "INSERT INTO site_peripherals (id, tenant_id, site_id, kind, driver, config_json, is_active, created_at, updated_at)
         VALUES ('drw-1', 't', 's', 'cash_drawer', 'escpos', '{\"channel\":\"mock\"}', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO manager_approval_requests (id, tenant_id, site_id, requester_id, action, status, reason, resource_type, resource_id, summary, decision_context, required_approvals, approval_evidence, requested_at, expires_at, decided_at, decided_by, decision_reason, grant_expires_at, claim_token, claim_expires_at, created_at, updated_at)
         VALUES
           ('apr-dup', 't', 's', 'u', 'cash_drawer_open', 'approved', 'Need drawer', 'site', 's', '{\"a\":1}', '{}', 2, '[{\"approverId\":\"m\",\"approverRole\":\"admin\",\"approvedAt\":\"2026-12-30T10:00:00.000Z\"},{\"approverId\":\"m\",\"approverRole\":\"admin\",\"approvedAt\":\"2026-12-30T10:01:00.000Z\"}]', '2026-12-30T10:00:00.000Z', '2099-01-01T00:00:00.000Z', '2026-12-30T10:00:00.000Z', 'm', 'ok', '2099-01-01T00:00:00.000Z', NULL, NULL, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
           ('apr-legacy', 't', 's', 'u', 'cash_drawer_open', 'approved', 'Legacy', 'site', 's', '{\"k\":\"v\"}', '{}', 1, '[]', '2026-12-30T10:00:00.000Z', '2099-01-01T00:00:00.000Z', '2026-12-30T10:00:00.000Z', 'm', 'ok', '2099-01-01T00:00:00.000Z', NULL, NULL, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;

    let (st_dup, body_dup) = call_mutation(
        &app,
        &cashier,
        "peripherals.buildDrawerKickBytes",
        &json!({ "siteId": "s", "approvalRequestId": "apr-dup" }),
        Some("idem-dup-1"),
    )
    .await;
    assert_eq!(st_dup, StatusCode::FORBIDDEN, "{body_dup}");
    assert_eq!(
        body_dup["error"]["data"]["errorCode"],
        "MANAGER_APPROVAL_REQUIRED"
    );

    let (st_leg, body_leg) = call_mutation(
        &app,
        &cashier,
        "peripherals.buildDrawerKickBytes",
        &json!({ "siteId": "s", "approvalRequestId": "apr-legacy" }),
        Some("idem-leg-1"),
    )
    .await;
    assert_eq!(st_leg, StatusCode::OK, "{body_leg}");

    let (priority, payload_raw): (f64, String) = shop
        .open_db()
        .query_row(
            "SELECT priority, payload FROM sync_outbox WHERE entity_type = 'manager_approval_requests' AND entity_id = 'apr-legacy' ORDER BY created_at DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(priority, 10.0);
    let payload: Value = serde_json::from_str(&payload_raw).unwrap();
    assert!(
        payload.get("claimToken").is_none(),
        "claimToken leaked: {payload}"
    );
    assert!(
        payload.get("claimExpiresAt").is_none(),
        "claimExpiresAt leaked: {payload}"
    );
    assert!(
        payload["summary"].is_object(),
        "summary double-encoded: {payload}"
    );
}

#[tokio::test]
async fn declarative_escpos_receipt_emits_cp858_charset_and_spanish_bytes() {
    let layout = json!({
        "paperWidth": "80mm",
        "blocks": [
            { "type": "text", "value": "Café 500g" }
        ]
    });
    let shop = Shop::new(&format!(
        "INSERT INTO receipt_templates (id, tenant_id, kind, name, paper_width, layout, is_default, is_active, created_by, created_at, updated_at)
         VALUES ('tpl-1', 't', 'sale', 'Default', '80mm', '{}', 1, 1, 'm', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO site_peripherals (id, tenant_id, site_id, kind, driver, config_json, is_active, created_at, updated_at)
         VALUES ('prt-1', 't', 's', 'printer', 'escpos', '{{\"channel\":\"tcp\",\"host\":\"192.168.1.51\",\"port\":9100,\"paperWidth\":\"80mm\",\"characterSet\":\"cp858\",\"kickDrawerAfterReceipt\":false}}', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO sales (id, tenant_id, sale_number, subtotal, tax_amount, discount_amount, total, payment_method, payment_status, status, currency_code, exchange_rate_at_sale, created_by, cash_session_id, created_at, updated_at)
         VALUES ('sale-es', 't', 'VTA-1', 1000, 0, 0, 1000, 'cash', 'pending', 'draft', 'COP', 1, 'm', NULL, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
        layout.to_string().replace('\'', "''")
    ));
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let (st, body) = call_query(
        &app,
        &admin,
        "peripherals.buildReceiptBytes",
        Some(&json!({ "saleId": "sale-es", "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let bytes: Vec<u8> = body["result"]["data"]["bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u8)
        .collect();
    assert!(
        bytes.windows(3).any(|w| w == [0x1b, 0x74, 19]),
        "missing ESC t 19"
    );
    assert!(bytes.contains(&0x82), "missing CP858 byte for é");
}
