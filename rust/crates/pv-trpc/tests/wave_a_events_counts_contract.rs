//! HTTP contract tests verifying native Rust execution (with no Fastify proxy) for:
//! - Public event publishing into `webhook_outbox` from `inventory.adjustStock`,
//!   `cashSessions.close`, `cashSessions.startHandoff`, and `cashSessions.receiveHandoff`
//! - Controlled-medication lot count adjustments in `inventory.approveCountSession`
//!   appending `pharmacy_fne_ledger` entries with exact TS parity.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup, params};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "CashierPass1!";
const LOCAL: &str = "127.0.0.1:5000";

struct Shop {
    _dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    fn new(extra_sql: &str) -> Self {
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
             VALUES ('c2', 't', 'c2@t.co', 'Cashier Two', ?1, 'cashier')",
            [hash],
        )
        .unwrap();
        conn.execute_batch(extra_sql).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: path.to_string_lossy().into_owned(),
            encryption_key: None,
            is_development: true,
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
            external_order_key: None,
            audit_state: None,
            exclusive_database: false,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        Self { _dir: dir, config }
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.config.db_path).unwrap()
    }

    fn router(&self) -> Router {
        build_router(AppState::open(self.config.clone()).unwrap())
    }
}

struct AuthSession {
    token: String,
    cookie: String,
    csrf: String,
    device_id: String,
}

fn uuid_for(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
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

async fn login_with_device(app: &Router, email: &str, device_name: &str) -> AuthSession {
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
            json!({ "kind": "web", "name": device_name }).to_string(),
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

async fn call_mutation(
    app: &Router,
    session: &AuthSession,
    procedure: &str,
    input: &Value,
    envelope: Option<(&str, &str)>,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::post(format!("/api/trpc/{procedure}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()));
    if let Some(sid) = site_id {
        builder = builder.header("x-site-id", sid);
    }
    if let Some((op_id, idem_key)) = envelope {
        let env = json!({
            "operationId": op_id,
            "idempotencyKey": idem_key,
            "clientCreatedAt": "2026-06-01T12:00:00.000Z",
        });
        builder = builder.header("x-puntovivo-envelope", env.to_string());
    }
    let req = builder.body(Body::from(input.to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn call_query(
    app: &Router,
    session: &AuthSession,
    procedure: &str,
    input: Option<&Value>,
) -> (StatusCode, Value) {
    let uri = match input {
        Some(v) => {
            let encoded: String =
                url::form_urlencoded::byte_serialize(v.to_string().as_bytes()).collect();
            format!("/api/trpc/{procedure}?input={encoded}")
        }
        None => format!("/api/trpc/{procedure}"),
    };
    let req = Request::get(uri)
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

#[derive(Debug)]
struct OutboxRow {
    event_type: String,
    event_version: i64,
    operation_event_id: Option<String>,
    payload: Value,
    payload_version: i64,
    status: String,
    attempts: i64,
    idempotency_key: Option<String>,
}

fn read_webhook_outbox(conn: &Connection, tenant_id: &str) -> Vec<OutboxRow> {
    let mut stmt = conn
        .prepare(
            "SELECT event_type, event_version, operation_event_id, payload,
                    payload_version, status, attempts, idempotency_key
             FROM webhook_outbox
             WHERE tenant_id = ?1
             ORDER BY rowid ASC",
        )
        .unwrap();
    stmt.query_map(params![tenant_id], |r| {
        let raw_payload: String = r.get(3)?;
        Ok(OutboxRow {
            event_type: r.get(0)?,
            event_version: r.get(1)?,
            operation_event_id: r.get(2)?,
            payload: serde_json::from_str(&raw_payload).unwrap(),
            payload_version: r.get(4)?,
            status: r.get(5)?,
            attempts: r.get(6)?,
            idempotency_key: r.get(7)?,
        })
    })
    .unwrap()
    .collect::<Result<Vec<_>, _>>()
    .unwrap()
}

const EVENTS_ON_WITH_SUB_SQL: &str = "
UPDATE tenants SET settings = '{\"modules\":{\"events-api\":true}}' WHERE id = 't';
INSERT INTO webhook_subscriptions (
    id, tenant_id, name, destination_url, event_types, sealed_secret,
    enabled, revoked_at, created_by_user_id, created_at, updated_at
) VALUES (
    'sub-1', 't', 'ERP Hook', 'https://hooks.example.test/pv',
    '[\"inventory.adjusted\",\"cash_session.closed\"]', 'v1.sealed',
    1, NULL, 'm', '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z'
);
INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials)
VALUES ('p-agg', 't', 'Coffee Bag', 'SKU-AGG', 10000, 5000, 1, 0, 0);
INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
VALUES ('bal-agg', 't', 's', 'p-agg', 10);
";

#[tokio::test]
async fn inventory_adjust_stock_enqueues_public_event_natively_and_deduplicates_replay() {
    let shop = Shop::new(EVENTS_ON_WITH_SUB_SQL);
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co", "Admin POS").await;

    let op_id = uuid_for(101);
    let input = json!({
        "productId": "p-agg",
        "newStock": 17,
        "notes": "cycle count variance",
        "siteId": "s",
    });

    let (st, body) = call_mutation(
        &app,
        &admin,
        "inventory.adjustStock",
        &input,
        Some((&op_id, "idem-adjust-101")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "adjustStock: {body}");
    assert_eq!(
        body["result"]["data"]["product"]["stock"].as_f64(),
        Some(17.0)
    );

    // Replay with same envelope must return cached response without enqueueing a duplicate event.
    let (st2, body2) = call_mutation(
        &app,
        &admin,
        "inventory.adjustStock",
        &input,
        Some((&op_id, "idem-adjust-101")),
        Some("s"),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "adjustStock replay: {body2}");
    assert_eq!(body2["result"]["data"], body["result"]["data"]);

    let conn = shop.open_db();
    let op_event_id: String = conn
        .query_row(
            "SELECT id FROM operation_events WHERE tenant_id = 't' AND operation_id = ?1",
            params![op_id],
            |r| r.get(0),
        )
        .unwrap();

    let rows = read_webhook_outbox(&conn, "t");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.event_type, "inventory.adjusted");
    assert_eq!(row.event_version, 1);
    assert_eq!(row.payload_version, 1);
    assert_eq!(row.status, "queued");
    assert_eq!(row.attempts, 0);
    assert_eq!(
        row.operation_event_id.as_deref(),
        Some(op_event_id.as_str())
    );
    assert_eq!(row.idempotency_key.as_deref(), Some(op_id.as_str()));

    assert_eq!(row.payload["productId"], json!("p-agg"));
    assert_eq!(row.payload["siteId"], json!("s"));
    assert!(row.payload["locationId"].is_null());
    assert_eq!(row.payload["quantityBefore"], json!(10));
    assert_eq!(row.payload["quantityAfter"], json!(17));
    assert_eq!(row.payload["delta"], json!(7));
    assert_eq!(row.payload["reasonCode"], json!("cycle count variance"));
    assert_eq!(row.payload["adjustedByUserId"], json!("m"));
    assert!(
        row.payload["adjustedAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // Verify events.peekOutbox exposes the natively enqueued row.
    let (pst, peek) = call_query(
        &app,
        &admin,
        "events.peekOutbox",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(pst, StatusCode::OK, "peekOutbox: {peek}");
    let items = peek["result"]["data"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["eventType"], json!("inventory.adjusted"));
    assert_eq!(items[0]["idempotencyKey"], json!(op_id));
}

#[tokio::test]
async fn inventory_adjust_stock_skips_outbox_when_events_api_is_disabled() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials)
         VALUES ('p-agg', 't', 'Coffee Bag', 'SKU-AGG', 10000, 5000, 1, 0, 0);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('bal-agg', 't', 's', 'p-agg', 10);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co", "Admin POS").await;

    let op_id = uuid_for(102);
    let (st, body) = call_mutation(
        &app,
        &admin,
        "inventory.adjustStock",
        &json!({ "productId": "p-agg", "newStock": 12, "notes": "recount", "siteId": "s" }),
        Some((&op_id, "idem-adjust-102")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let conn = shop.open_db();
    assert!(read_webhook_outbox(&conn, "t").is_empty());
}

#[tokio::test]
async fn cash_session_close_enqueues_public_event_natively() {
    let shop = Shop::new(EVENTS_ON_WITH_SUB_SQL);
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co", "Cashier POS").await;

    let op_id = uuid_for(201);
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "cashSessions.close",
        &json!({
            "actualCount": 1000,
            "denominations": [{ "value": 1000, "count": 1 }]
        }),
        Some((&op_id, "idem-close-201")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cashSessions.close: {body}");
    assert_eq!(body["result"]["data"]["status"], json!("closed"));

    let conn = shop.open_db();
    let op_event_id: String = conn
        .query_row(
            "SELECT id FROM operation_events WHERE tenant_id = 't' AND operation_id = ?1",
            params![op_id],
            |r| r.get(0),
        )
        .unwrap();

    let rows = read_webhook_outbox(&conn, "t");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.event_type, "cash_session.closed");
    assert_eq!(row.event_version, 1);
    assert_eq!(row.payload_version, 1);
    assert_eq!(row.status, "queued");
    assert_eq!(
        row.operation_event_id.as_deref(),
        Some(op_event_id.as_str())
    );
    assert_eq!(row.idempotency_key.as_deref(), Some(op_id.as_str()));

    assert_eq!(row.payload["cashSessionId"], json!("cs"));
    assert_eq!(row.payload["siteId"], json!("s"));
    assert_eq!(row.payload["cashierId"], json!("u"));
    assert!(
        row.payload["openedAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        row.payload["closedAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(row.payload["expectedCashBalance"], json!(500));
    assert_eq!(row.payload["countedCashBalance"], json!(1000));
    assert_eq!(row.payload["overShortAmount"], json!(500));
    assert_eq!(row.payload["currencyCode"], json!("COP"));
}

#[tokio::test]
async fn cash_session_handoff_start_enqueues_closed_event_and_receive_runs_natively() {
    let shop = Shop::new(EVENTS_ON_WITH_SUB_SQL);
    let app = shop.router();
    let cashier1 = login_with_device(&app, "u@t.co", "Register 1").await;
    let cashier2 = login_with_device(&app, "c2@t.co", "Register 2").await;

    let start_op = uuid_for(301);
    let (st_start, start_body) = call_mutation(
        &app,
        &cashier1,
        "cashSessions.startHandoff",
        &json!({
            "actualCount": 500,
            "denominations": [{ "value": 500, "count": 1 }],
            "toCashierId": "c2",
            "note": "Shift change"
        }),
        Some((&start_op, "idem-start-handoff-301")),
        Some("s"),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK, "startHandoff: {start_body}");
    let handoff_id = start_body["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let recv_op = uuid_for(302);
    let (st_recv, recv_body) = call_mutation(
        &app,
        &cashier2,
        "cashSessions.receiveHandoff",
        &json!({
            "handoffId": handoff_id,
            "mode": "counted_drawer",
            "count": 500,
            "denominations": [{ "value": 500, "count": 1 }]
        }),
        Some((&recv_op, "idem-recv-handoff-302")),
        Some("s"),
    )
    .await;
    assert_eq!(st_recv, StatusCode::OK, "receiveHandoff: {recv_body}");
    assert_eq!(
        recv_body["result"]["data"]["handoff"]["status"],
        json!("received")
    );

    // Only startHandoff maps to cash_session.closed; receiveHandoff emits no public event.
    let conn = shop.open_db();
    let start_op_event_id: String = conn
        .query_row(
            "SELECT id FROM operation_events WHERE tenant_id = 't' AND operation_id = ?1",
            params![start_op],
            |r| r.get(0),
        )
        .unwrap();

    let rows = read_webhook_outbox(&conn, "t");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.event_type, "cash_session.closed");
    assert_eq!(row.status, "queued");
    assert_eq!(
        row.operation_event_id.as_deref(),
        Some(start_op_event_id.as_str())
    );
    assert_eq!(row.idempotency_key.as_deref(), Some(start_op.as_str()));
    assert_eq!(row.payload["cashSessionId"], json!("cs"));
    assert_eq!(row.payload["siteId"], json!("s"));
    assert_eq!(row.payload["cashierId"], json!("u"));
    assert_eq!(row.payload["expectedCashBalance"], json!(500));
    assert_eq!(row.payload["countedCashBalance"], json!(500));
    assert_eq!(row.payload["overShortAmount"], json!(0));
    assert_eq!(row.payload["currencyCode"], json!("COP"));
}

#[tokio::test]
async fn approve_count_session_appends_fne_ledger_natively_for_controlled_pharmacy_lots() {
    let shop = Shop::new(
        "UPDATE tenants SET settings = '{\"modules\":{\"pharmacy\":true,\"events-api\":true}}' WHERE id = 't';
         INSERT INTO tenant_locale_settings (tenant_id, country_code, version, updated_at)
         VALUES ('t', 'CO', 1, '2026-06-01T00:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials)
         VALUES
           ('med-ctrl', 't', 'Morfina 10mg', 'MED-CTRL', 50000, 20000, 1, 1, 0),
           ('med-otc',  't', 'Acetaminofen', 'MED-OTC',  5000,  2000,  1, 1, 0);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES
           ('ux-ctrl', 'med-ctrl', 'un', 1, 50000, 1),
           ('ux-otc',  'med-otc',  'un', 1, 5000,  1);
         INSERT INTO pharmacy_product_profiles (
             product_id, tenant_id, classification, created_at, updated_at
         ) VALUES
           ('med-ctrl', 't', 'controlled', '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z'),
           ('med-otc',  't', 'otc',        '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z');
         INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost)
         VALUES
           ('lot-c1', 't', 's', 'med-ctrl', 'CTRL-L1', 10, 20000),
           ('lot-c2', 't', 's', 'med-ctrl', 'CTRL-L2', 5,  20000),
           ('lot-o1', 't', 's', 'med-otc',  'OTC-L1',  8,  2000);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES
           ('bal-ctrl', 't', 's', 'med-ctrl', 15),
           ('bal-otc',  't', 's', 'med-otc',  8);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co", "Pharmacy POS").await;

    // Count 1: without active FNE authorization, opposite discrepancies across two lots
    // (CTRL-L1: 10 -> 8 [-2], CTRL-L2: 5 -> 7 [+2]) plus an OTC lot change (OTC-L1: 8 -> 6).
    let (st, created) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["med-ctrl", "med-otc"] }),
        Some((&uuid_for(401), "idem-cnt1-create")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createCountSession 1: {created}");
    let session1 = &created["result"]["data"];
    let session1_id = session1["id"].as_str().unwrap().to_string();

    let lines1: Vec<Value> = session1["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            if line["productId"] == json!("med-ctrl") {
                json!({
                    "lineId": line["id"],
                    "version": line["version"],
                    "countedQuantity": 15,
                    "identities": [
                        { "code": "CTRL-L1", "quantity": 8 },
                        { "code": "CTRL-L2", "quantity": 7 },
                    ],
                })
            } else {
                json!({
                    "lineId": line["id"],
                    "version": line["version"],
                    "countedQuantity": 6,
                    "identities": [
                        { "code": "OTC-L1", "quantity": 6 },
                    ],
                })
            }
        })
        .collect();

    let (st, saved1) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({ "id": session1_id, "version": session1["version"], "lines": lines1 }),
        Some((&uuid_for(402), "idem-cnt1-save")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saveCountSession 1: {saved1}");

    let (st, submitted1) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": session1_id, "version": saved1["result"]["data"]["version"] }),
        Some((&uuid_for(403), "idem-cnt1-submit")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "submitCountSession 1: {submitted1}");

    let (st, approved1) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": session1_id, "version": submitted1["result"]["data"]["version"] }),
        Some((&uuid_for(404), "idem-cnt1-approve")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "approveCountSession 1: {approved1}");
    assert_eq!(approved1["result"]["data"]["status"], json!("approved"));

    // Provision an active pharmacy authorization + FNE authorization for Count 2.
    for (n, path, input) in [
        (
            410,
            "pharmacy.createAuthorization",
            json!({
                "userId": "m",
                "siteId": "s",
                "countryCode": "CO",
                "credentialType": "professional_card",
                "credential": "RETHUS-998877",
                "validFrom": "2020-01-01",
                "validUntil": "2035-12-31"
            }),
        ),
        (
            411,
            "pharmacy.createFneAuthorization",
            json!({
                "siteId": "s",
                "countryCode": "CO",
                "resolutionNumber": "RES-FNE-2026",
                "issuingAuthority": "Fondo Nacional de Estupefacientes",
                "responsibleUserId": "m",
                "validFrom": "2020-01-01",
                "validUntil": "2035-12-31"
            }),
        ),
    ] {
        let (st, body) = call_mutation(
            &app,
            &admin,
            path,
            &input,
            Some((&uuid_for(n), &format!("idem-fne-{n}"))),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
    }

    // Count 2: with active FNE authorization, adjust only CTRL-L1 (8 -> 6, delta -2);
    // CTRL-L2 stays 7 -> 7 (must produce no ledger entry).
    let (st, created2) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["med-ctrl"] }),
        Some((&uuid_for(421), "idem-cnt2-create")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createCountSession 2: {created2}");
    let session2 = &created2["result"]["data"];
    let session2_id = session2["id"].as_str().unwrap().to_string();
    let line2 = &session2["lines"][0];

    let (st, saved2) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": session2_id,
            "version": session2["version"],
            "lines": [{
                "lineId": line2["id"],
                "version": line2["version"],
                "countedQuantity": 13,
                "identities": [
                    { "code": "CTRL-L1", "quantity": 6 },
                    { "code": "CTRL-L2", "quantity": 7 },
                ],
            }],
        }),
        Some((&uuid_for(422), "idem-cnt2-save")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saveCountSession 2: {saved2}");

    let (st, submitted2) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": session2_id, "version": saved2["result"]["data"]["version"] }),
        Some((&uuid_for(423), "idem-cnt2-submit")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "submitCountSession 2: {submitted2}");

    let (st, approved2) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": session2_id, "version": submitted2["result"]["data"]["version"] }),
        Some((&uuid_for(424), "idem-cnt2-approve")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "approveCountSession 2: {approved2}");

    let conn = shop.open_db();
    let fne_auth_id: String = conn
        .query_row(
            "SELECT id FROM pharmacy_fne_authorizations WHERE tenant_id = 't' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();

    #[derive(Debug, PartialEq)]
    struct FneRow {
        product_id: String,
        lot_id: Option<String>,
        lot_number: Option<String>,
        movement_type: String,
        quantity_delta: f64,
        balance_after: f64,
        fne_authorization_id: Option<String>,
        actor_id: String,
        notes: Option<String>,
    }

    let ledger: Vec<FneRow> = conn
        .prepare(
            "SELECT product_id, lot_id, lot_number, movement_type, quantity_delta,
                    balance_after, fne_authorization_id, actor_id, notes
             FROM pharmacy_fne_ledger
             WHERE tenant_id = 't'
             ORDER BY rowid ASC",
        )
        .unwrap()
        .query_map([], |r| {
            Ok(FneRow {
                product_id: r.get(0)?,
                lot_id: r.get(1)?,
                lot_number: r.get(2)?,
                movement_type: r.get(3)?,
                quantity_delta: r.get(4)?,
                balance_after: r.get(5)?,
                fne_authorization_id: r.get(6)?,
                actor_id: r.get(7)?,
                notes: r.get(8)?,
            })
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    assert_eq!(
        ledger,
        vec![
            FneRow {
                product_id: "med-ctrl".to_string(),
                lot_id: None,
                lot_number: None,
                movement_type: "opening_balance".to_string(),
                quantity_delta: 15.0,
                balance_after: 15.0,
                fne_authorization_id: None,
                actor_id: "m".to_string(),
                notes: None,
            },
            FneRow {
                product_id: "med-ctrl".to_string(),
                lot_id: Some("lot-c1".to_string()),
                lot_number: Some("CTRL-L1".to_string()),
                movement_type: "count_adjustment".to_string(),
                quantity_delta: -2.0,
                balance_after: 13.0,
                fne_authorization_id: None,
                actor_id: "m".to_string(),
                notes: Some(session1_id.clone()),
            },
            FneRow {
                product_id: "med-ctrl".to_string(),
                lot_id: Some("lot-c2".to_string()),
                lot_number: Some("CTRL-L2".to_string()),
                movement_type: "count_adjustment".to_string(),
                quantity_delta: 2.0,
                balance_after: 15.0,
                fne_authorization_id: None,
                actor_id: "m".to_string(),
                notes: Some(session1_id),
            },
            FneRow {
                product_id: "med-ctrl".to_string(),
                lot_id: Some("lot-c1".to_string()),
                lot_number: Some("CTRL-L1".to_string()),
                movement_type: "count_adjustment".to_string(),
                quantity_delta: -2.0,
                balance_after: 13.0,
                fne_authorization_id: Some(fne_auth_id),
                actor_id: "m".to_string(),
                notes: Some(session2_id),
            },
        ]
    );
}

#[tokio::test]
async fn cash_session_start_handoff_runs_natively_when_push_subscriber_exists() {
    let sql = format!(
        "{EVENTS_ON_WITH_SUB_SQL}
         INSERT INTO push_subscriptions (
             id, tenant_id, user_id, endpoint, sealed_keys, language, session_version, created_at
         ) VALUES (
             'ps-1', 't', 'm', 'https://push.example.invalid/sub/1', 'sealed', 'es', 1,
             '2026-06-01T00:00:00.000Z'
         );"
    );
    let shop = Shop::new(&sql);
    let app = shop.router();
    let cashier1 = login_with_device(&app, "u@t.co", "Register 1").await;

    let (st_start, start_body) = call_mutation(
        &app,
        &cashier1,
        "cashSessions.startHandoff",
        &json!({
            "actualCount": 500,
            "denominations": [{ "value": 500, "count": 1 }],
            "toCashierId": "c2",
            "note": "Shift change with push subscriber present"
        }),
        Some((&uuid_for(351), "idem-start-handoff-push")),
        Some("s"),
    )
    .await;
    assert_eq!(
        st_start,
        StatusCode::OK,
        "startHandoff must run natively even with push_subscriptions: {start_body}"
    );
}

#[tokio::test]
async fn approve_controlled_count_returns_412_on_tampered_pharmacist_credential() {
    let shop = Shop::new(
        "UPDATE tenants SET settings = '{\"modules\":{\"pharmacy\":true,\"inventory\":true}}' WHERE id = 't';
         INSERT INTO tenant_locale_settings (tenant_id, country_code, version, updated_at)
         VALUES ('t', 'CO', 1, '2026-06-01T00:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials)
         VALUES ('med-ctrl-412', 't', 'Fentanilo 50mcg', 'FNT-50', 40000, 20000, 1, 1, 0);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('ux-ctrl-412', 'med-ctrl-412', 'un', 1, 40000, 1);
         INSERT INTO pharmacy_product_profiles (
             product_id, tenant_id, classification, created_at, updated_at
         ) VALUES ('med-ctrl-412', 't', 'controlled', '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z');
         INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost)
         VALUES ('lot-412', 't', 's', 'med-ctrl-412', 'CTRL-412', 10, 20000);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('bal-412', 't', 's', 'med-ctrl-412', 10);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co", "Pharmacy POS").await;

    for (n, path, input) in [
        (
            460,
            "pharmacy.createAuthorization",
            json!({
                "userId": "m",
                "siteId": "s",
                "countryCode": "CO",
                "credentialType": "professional_card",
                "credential": "RETHUS-412",
                "validFrom": "2020-01-01",
                "validUntil": "2035-12-31"
            }),
        ),
        (
            461,
            "pharmacy.createFneAuthorization",
            json!({
                "siteId": "s",
                "countryCode": "CO",
                "resolutionNumber": "RES-FNE-412",
                "issuingAuthority": "Fondo Nacional de Estupefacientes",
                "responsibleUserId": "m",
                "validFrom": "2020-01-01",
                "validUntil": "2035-12-31"
            }),
        ),
    ] {
        let (st, body) = call_mutation(
            &app,
            &admin,
            path,
            &input,
            Some((&uuid_for(n), &format!("idem-412-{n}"))),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
    }

    let (st, created) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["med-ctrl-412"] }),
        Some((&uuid_for(462), "idem-412-create")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createCountSession: {created}");
    let session = &created["result"]["data"];
    let session_id = session["id"].as_str().unwrap().to_string();
    let line = &session["lines"][0];

    let (st, saved) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": session_id,
            "version": session["version"],
            "lines": [{
                "lineId": line["id"],
                "version": line["version"],
                "countedQuantity": 8,
                "identities": [{ "code": "CTRL-412", "quantity": 8 }],
            }]
        }),
        Some((&uuid_for(463), "idem-412-save")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saveCountSession: {saved}");

    let (st, submitted) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": session_id, "version": saved["result"]["data"]["version"] }),
        Some((&uuid_for(464), "idem-412-submit")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "submitCountSession: {submitted}");

    // Corrupt the stored sealed credential so pharmacy evidence verification fails with PreconditionFailed.
    {
        let conn = shop.open_db();
        conn.execute(
            "UPDATE pharmacy_professional_authorizations SET sealed_credential = 'v2.invalid' WHERE tenant_id = 't'",
            [],
        )
        .unwrap();
    }

    let (st, approved) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": session_id, "version": submitted["result"]["data"]["version"] }),
        Some((&uuid_for(465), "idem-412-approve")),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::PRECONDITION_FAILED,
        "tampered pharmacist credential must return 412 PRECONDITION_FAILED: {approved}"
    );
    assert_eq!(
        approved["error"]["data"]["errorCode"],
        json!("PHARMACY_AUTHORIZATION_INVALID")
    );
}
