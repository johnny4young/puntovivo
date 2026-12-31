//! What a client sees over HTTP, on the real schema and next to a stand-in Fastify.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, Response, StatusCode, header};
use common::seeded_shop;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use pv_db::DbError;
use pv_trpc::envelope::{ActiveCommand, finish_critical_command_err};
use pv_trpc::error::{TrpcCode, TrpcError};
use pv_trpc::{AppState, SERVER_BODY_LIMIT_BYTES, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "CashierPass1!";
const LOCAL: &str = "127.0.0.1:5000";
const REMOTE: &str = "192.168.1.50:5000";

struct Shop {
    dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    /// The seeded shop with a password for its cashier and an administrator `m`.
    fn new(extra_sql: &str) -> Self {
        static HASH: OnceLock<String> = OnceLock::new();
        let hash = HASH.get_or_init(|| security::hash_password_blocking(PASSWORD).unwrap());
        let conn = seeded_shop();
        conn.execute("UPDATE users SET password_hash = ?1", [hash])
            .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('m', 't', 'm@t.co', 'M', ?1, 'admin')",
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
        Self { dir, config }
    }

    fn router(&self) -> Router {
        build_router(AppState::open(self.config.clone()).unwrap())
    }

    /// Answers every forwarded call with the client address it was told about.
    async fn with_fastify(mut self) -> Self {
        let fastify = Router::new().fallback(|headers: HeaderMap| async move {
            let client = headers
                .get("x-forwarded-for")
                .map(|v| v.to_str().unwrap().to_string());
            axum::Json(json!({ "result": { "data": { "fastify": true, "client": client } } }))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        self.config.upstream_fastify_url =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(listener, fastify).await.unwrap() });
        self
    }
}

fn request(path: &str, peer: &str, input: &Value) -> Request<Body> {
    Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap()
}

/// A request as it arrives from a reverse proxy, with one header per forwarded line.
fn proxied(path: &str, input: &Value, forwarded: &[&str]) -> Request<Body> {
    proxied_by(REMOTE, path, input, forwarded)
}

fn proxied_by(proxy: &str, path: &str, input: &Value, forwarded: &[&str]) -> Request<Body> {
    let mut req = request(path, proxy, input);
    for line in forwarded {
        req.headers_mut()
            .append("x-forwarded-for", line.parse().unwrap());
    }
    req
}

async fn json_body(response: Response<Body>) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&bytes)))
}

async fn send(app: &Router, request: Request<Body>) -> Value {
    json_body(app.clone().oneshot(request).await.unwrap()).await
}

async fn login(app: &Router, email: &str) -> String {
    let input = json!({ "email": email, "password": PASSWORD });
    let res = send(app, request("auth.login", LOCAL, &input)).await;
    let token = res["result"]["data"]["token"].as_str();
    token.unwrap_or_else(|| panic!("{res}")).to_string()
}

fn signed(token: &str, mut request: Request<Body>) -> Request<Body> {
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

#[tokio::test]
async fn an_oversized_body_is_refused_with_or_without_a_declared_length() {
    let shop = Shop::new("");
    let app = shop.router();
    let chunk = vec![b' '; SERVER_BODY_LIMIT_BYTES / 4 + 1];
    let chunks = futures_util::stream::iter(vec![chunk.clone(); 5]).map(Ok::<_, std::io::Error>);
    for (body, declared) in [
        (Body::from(chunk.repeat(4)), Some(chunk.len() * 4)),
        (Body::from_stream(chunks), None),
    ] {
        let mut req = request("auth.login", LOCAL, &json!({}));
        if let Some(length) = declared {
            req.headers_mut()
                .insert(header::CONTENT_LENGTH, length.into());
        }
        *req.body_mut() = body;
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let res = json_body(res).await;
        assert_eq!(res["error"]["data"]["code"], "PAYLOAD_TOO_LARGE");
    }
}

#[tokio::test]
async fn only_this_computer_can_create_the_installation_owner() {
    let shop = Shop::new("").with_fastify().await;
    let app = shop.router();
    for path in ["auth.completeSetup", "auth%252EcompleteSetup"] {
        let refused = send(&app, request(path, REMOTE, &json!({}))).await;
        assert_eq!(
            refused["error"]["data"]["errorCode"], "SETUP_LOCAL_ACCESS_REQUIRED",
            "{path}"
        );
    }
    let local = send(&app, request("auth.completeSetup", LOCAL, &json!({}))).await;
    assert_eq!(local["result"]["data"]["fastify"], true);
}

#[tokio::test]
async fn a_proxy_on_the_hub_does_not_make_a_remote_caller_local() {
    for (mode, forwarded, allowed) in [
        ("site_hub", &[][..], true),
        ("site_hub", &["192.168.1.50", "127.0.0.1"], true),
        ("site_hub", &["[::1]:51234"], true),
        ("site_hub", &["::ffff:127.0.0.1"], true),
        ("site_hub", &["192.168.1.50"], false),
        ("site_hub", &["127.0.0.1", "192.168.1.50:51234"], false),
        ("site_hub", &["127.0.0.1, fe80::9%eth0"], false),
        // The proxy hid who called, so the caller may be remote.
        ("site_hub", &["unknown"], false),
        ("site_hub", &["127.0.0.1", ""], false),
        // No proxy is trusted here, so only the connection counts.
        ("device_local", &["192.168.1.50"], true),
    ] {
        let mut shop = Shop::new("").with_fastify().await;
        shop.config.authority_mode = mode.to_string();
        let app = shop.router();
        for path in ["auth.completeSetup", "auth%252EcompleteSetup"] {
            let res = send(&app, proxied_by(LOCAL, path, &json!({}), forwarded)).await;
            let refused = res["error"]["data"]["errorCode"] == "SETUP_LOCAL_ACCESS_REQUIRED";
            assert_eq!(refused, !allowed, "{mode} {forwarded:?} {path}: {res}");
        }
        // A forwarded loopback address does not rescue a remote connection.
        let req = proxied_by(REMOTE, "auth.completeSetup", &json!({}), &["127.0.0.1"]);
        let res = send(&app, req).await;
        assert_eq!(
            res["error"]["data"]["errorCode"], "SETUP_LOCAL_ACCESS_REQUIRED",
            "{mode}"
        );
    }
}

#[tokio::test]
async fn link_local_tills_do_not_share_a_credential_limit() {
    let mut shop = Shop::new("");
    shop.config.authority_mode = "site_hub".to_string();
    // They do share the global budget, as in Fastify.
    shop.config.global_rate_limit_max = 1_000;
    let app = shop.router();
    for (path, max) in [("auth.login", 10), ("auth.refresh", 30)] {
        for till in ["[fe80::7%eth0]:4001", "fe80::8%eth0", "[fe80::9]%eth0:4001"] {
            for i in 0..=max {
                let email = format!("{}-{i}@t.co", till.len());
                let input = json!({ "email": email, "password": "wrong" });
                let res = send(&app, proxied(path, &input, &[till])).await;
                let limited = res["error"]["data"]["errorCode"] == "AUTH_RATE_LIMIT_EXCEEDED";
                assert_eq!(limited, i == max, "{path}, {till}, attempt {i}: {res}");
            }
        }
    }
}

#[tokio::test]
async fn each_remote_client_has_its_own_request_budget() {
    let mut shop = Shop::new("");
    shop.config.global_rate_limit_max = 2;
    let app = shop.router();
    let status = |peer: &'static str| {
        let app = app.clone();
        async move {
            let res = app
                .oneshot(request("sites.list", peer, &json!({})))
                .await
                .unwrap();
            (
                res.status(),
                res.headers().contains_key(header::RETRY_AFTER),
            )
        }
    };
    for _ in 0..2 {
        assert_ne!(status(REMOTE).await.0, StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(status(REMOTE).await, (StatusCode::TOO_MANY_REQUESTS, true));
    for _ in 0..4 {
        assert_ne!(status(LOCAL).await.0, StatusCode::TOO_MANY_REQUESTS);
    }
    assert_ne!(
        status("192.168.1.51:5000").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn tills_behind_a_proxy_that_adds_ports_have_their_own_budget() {
    let mut shop = Shop::new("");
    shop.config.authority_mode = "site_hub".to_string();
    shop.config.global_rate_limit_max = 1;
    let app = shop.router();
    for (first, again) in [
        ("10.0.0.7:4001", "10.0.0.7:4002"),
        ("10.0.0.8:4001", "10.0.0.8:4002"),
        ("[2001:db8:0:1::7]:4001", "[2001:db8:0:1::7]:4002"),
        ("[2001:db8:0:2::7]:4001", "2001:db8:0:2::7"),
    ] {
        for (client, limited) in [(first, false), (again, true)] {
            let req = proxied("sites.list", &json!({}), &["6.6.6.6", client]);
            let status = app.clone().oneshot(req).await.unwrap().status();
            assert_eq!(status == StatusCode::TOO_MANY_REQUESTS, limited, "{client}");
        }
    }
}

#[tokio::test]
async fn a_client_cannot_choose_the_address_its_credentials_are_limited_by() {
    let mut shop = Shop::new("");
    shop.config.authority_mode = "site_hub".to_string();
    let app = shop.router();
    for (path, max) in [("auth.login", 10), ("auth.refresh", 30)] {
        for (case, client) in [("forged line", "10.0.1.7"), ("new port", "10.0.1.8")] {
            for i in 0..=max {
                let input = json!({ "email": format!("{i}@t.co"), "password": "wrong" });
                let forged = format!("6.6.6.{i}");
                let with_port = format!("{client}:{}", 4000 + i);
                let lines = match case {
                    "forged line" => vec![forged.as_str(), client],
                    _ => vec![with_port.as_str()],
                };
                let res = send(&app, proxied(path, &input, &lines)).await;
                let limited = res["error"]["data"]["errorCode"] == "AUTH_RATE_LIMIT_EXCEEDED";
                assert_eq!(limited, i == max, "{path}, {case}, attempt {i}: {res}");
            }
        }
    }
}

#[tokio::test]
async fn only_api_calls_spend_the_request_budget() {
    let mut shop = Shop::new("");
    std::fs::write(shop.dir.path().join("index.html"), "<html></html>").unwrap();
    shop.config.static_web_dir = Some(shop.dir.path().to_path_buf());
    shop.config.authority_mode = "site_hub".to_string();
    shop.config.internal_publish_token = Some("token".to_string());
    shop.config.global_rate_limit_max = 1;
    let app = shop.router();
    let status = |req: Request<Body>| {
        let app = app.clone();
        async move { app.oneshot(req).await.unwrap().status() }
    };
    let page = |path: &str| {
        let peer = ConnectInfo(REMOTE.parse::<SocketAddr>().unwrap());
        Request::get(path)
            .extension(peer)
            .body(Body::empty())
            .unwrap()
    };
    let publish = |peer: &str| {
        let event = json!({ "eventName": "sales.changed", "tenantId": "t", "data": {} });
        let mut req = request("x", peer, &event);
        *req.uri_mut() = edge::INTERNAL_PUBLISH_PATH.parse().unwrap();
        req.headers_mut()
            .insert("x-puntovivo-internal-token", "token".parse().unwrap());
        req
    };
    for _ in 0..3 {
        assert_eq!(status(page("/assets/app.js")).await, StatusCode::OK);
        for peer in [LOCAL, "[::ffff:127.0.0.1]:5000"] {
            assert_eq!(status(publish(peer)).await, StatusCode::ACCEPTED, "{peer}");
        }
    }
    let call = |peer: &str| status(request("sites.list", peer, &json!({})));
    for peer in [LOCAL, REMOTE] {
        assert_ne!(call(peer).await, StatusCode::TOO_MANY_REQUESTS, "{peer}");
        assert_eq!(call(peer).await, StatusCode::TOO_MANY_REQUESTS, "{peer}");
    }
    assert_eq!(status(publish(REMOTE)).await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_logins_cannot_outrun_the_account_limit() {
    let shop = Shop::new("");
    let app = shop.router();
    let attempts = (0..30).map(|i| {
        let input = json!({ "email": "u@t.co", "password": format!("guess-{i}") });
        let app = app.clone();
        tokio::spawn(async move { send(&app, request("auth.login", LOCAL, &input)).await })
    });
    let mut verified = 0;
    for attempt in futures_util::future::join_all(attempts).await {
        match attempt.unwrap()["error"]["data"]["errorCode"].as_str() {
            Some("AUTH_INVALID_CREDENTIALS") => verified += 1,
            other => assert_eq!(other, Some("AUTH_RATE_LIMIT_EXCEEDED")),
        }
    }
    // The limit is 5, and up to 4 attempts hash at the same time.
    assert!((5..=8).contains(&verified), "{verified} guesses verified");
}

#[tokio::test]
async fn a_busy_database_ends_no_session_and_lets_a_command_retry() {
    let mut shop = Shop::new("");
    shop.config.busy_timeout_ms = 200;
    let app = shop.router();
    let input = json!({ "email": "u@t.co", "password": PASSWORD });
    let logged_in = app
        .clone()
        .oneshot(request("auth.login", LOCAL, &input))
        .await
        .unwrap();
    let cookies: Vec<String> = logged_in
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|c| c.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect();
    let csrf = cookies
        .iter()
        .find_map(|c| c.strip_prefix("puntovivo_csrf="))
        .unwrap()
        .to_string();
    let body = json_body(logged_in).await;
    let token = body["result"]["data"]["token"].as_str().unwrap();

    let writer = Connection::open(shop.dir.path().join("shop.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let mut refresh = request("auth.refresh", LOCAL, &json!({}));
    refresh
        .headers_mut()
        .insert(header::COOKIE, cookies.join("; ").parse().unwrap());
    refresh
        .headers_mut()
        .insert("x-csrf-token", csrf.parse().unwrap());
    let refresh = app.clone().oneshot(refresh).await.unwrap();
    assert_eq!(refresh.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        json_body(refresh).await["error"]["data"]["errorCode"],
        "COMMAND_DATABASE_BUSY"
    );

    let item = json!({ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000 });
    let mut sale = signed(
        token,
        request("sales.create", LOCAL, &json!({ "items": [item] })),
    );
    let envelope = json!({
        "operationId": "0f8fad5b-d9cb-469f-a165-70867728950e",
        "idempotencyKey": "sale-key-1",
        "clientCreatedAt": "2026-12-28T10:00:00.000Z",
    });
    for (name, value) in [
        ("x-site-id", "s".to_string()),
        ("x-device-id", "d".to_string()),
        ("x-puntovivo-envelope", envelope.to_string()),
    ] {
        sale.headers_mut().insert(name, value.parse().unwrap());
    }
    let sale = app.clone().oneshot(sale).await.unwrap();
    assert_eq!(sale.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(sale).await["error"]["data"]["errorCode"],
        "COMMAND_DATABASE_BUSY"
    );
}

#[test]
fn an_attempt_that_lost_its_lease_leaves_the_journal_to_the_retry() {
    let failure = |err: TrpcError, status: &str| -> String {
        let shop = Shop::new(&format!(
            "INSERT INTO operation_events (id, tenant_id, operation_id, operation_kind, device_id,
                                           user_id, request_hash, status, started_at, created_at)
             VALUES ('e', 't', 'op', 'purchases.create', 'd', 'u', 'hash', '{status}', '2026-01-01', '2026-01-01')"
        ));
        let state = AppState::open(shop.config.clone()).unwrap();
        let cmd = ActiveCommand {
            device_id: "d".to_string(),
            user_id: "u".to_string(),
            role: "cashier".to_string(),
            session_version: 1,
            device_identity_version: 1,
            envelope: serde_json::from_value(json!({
                "operationId": "op", "idempotencyKey": "key-1", "clientCreatedAt": "",
            }))
            .unwrap(),
            operation_event_id: "e".to_string(),
            reservation_id: "gone".to_string(),
            request_hash: "hash".to_string(),
        };
        finish_critical_command_err(&state.db, "t", "purchases.create", &cmd, &err);
        let sql = "SELECT status FROM operation_events";
        state
            .db
            .with_conn(|conn| conn.query_row(sql, [], |r| r.get(0)).map_err(DbError::from))
            .unwrap()
    };
    let lost = || TrpcError::from(DbError::CommandLeaseLost);
    let broken = || TrpcError::new(TrpcCode::InternalServerError, "broken");
    assert_eq!(failure(lost(), "started"), "started");
    assert_eq!(failure(broken(), "succeeded"), "succeeded");
    assert_eq!(failure(broken(), "started"), "failed");
}

#[tokio::test]
async fn fastify_learns_the_client_address_only_from_this_process() {
    let events_on = r#"UPDATE tenants SET settings = '{"modules":{"events-api":true}}'"#;
    let declined = "inventory.adjustStock";
    let stock = json!({ "productId": "p", "newStock": 3, "notes": "count" });
    for (mode, told) in [
        ("site_hub", json!("192.168.1.50")),
        ("device_local", Value::Null),
    ] {
        let mut shop = Shop::new(events_on).with_fastify().await;
        shop.config.authority_mode = mode.to_string();
        let app = shop.router();
        let token = login(&app, "m@t.co").await;
        let direct = send(&app, request("companies.list", REMOTE, &json!({}))).await;
        assert_eq!(direct["result"]["data"]["client"], told, "{mode}");

        for (lines, client) in [
            (&["6.6.6.6, 10.0.0.9"][..], "10.0.0.9"),
            (&["6.6.6.6", "7.7.7.7, 10.0.0.9"], "10.0.0.9"),
            (&["10.0.0.9:51234"], "10.0.0.9"),
            (&["[2001:db8::9]:51234"], "2001:db8::9"),
            (&["6.6.6.6", "unknown"], "192.168.1.50"),
        ] {
            let expected = if mode == "site_hub" {
                json!(client)
            } else {
                Value::Null
            };
            // One call is streamed to Fastify as is; the other is rebuilt after Rust declines it.
            for (path, input) in [("companies.list", &json!({})), (declined, &stock)] {
                let req = signed(&token, proxied(path, input, lines));
                let seen = send(&app, req).await["result"]["data"]["client"].clone();
                assert_eq!(seen, expected, "{mode} {path} {lines:?}");
            }
        }
    }
}

#[tokio::test]
async fn the_web_app_answers_any_page_and_may_frame_a_preview() {
    let mut shop = Shop::new("");
    std::fs::write(shop.dir.path().join("index.html"), "<html></html>").unwrap();
    shop.config.static_web_dir = Some(shop.dir.path().to_path_buf());
    let page = shop
        .router()
        .oneshot(Request::get("/sales").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("frame-src 'self' blob:"), "{csp}");
}

#[tokio::test]
async fn a_failed_login_that_cannot_be_counted_is_an_error() {
    let shop = Shop::new(
        "CREATE TRIGGER broken BEFORE INSERT ON login_attempts
         BEGIN SELECT RAISE(ABORT, 'broken'); END;",
    );
    let input = json!({ "email": "u@t.co", "password": "wrong" });
    let res = send(&shop.router(), request("auth.login", LOCAL, &input)).await;
    assert_eq!(res["error"]["data"]["code"], "INTERNAL_SERVER_ERROR");
}

#[tokio::test]
async fn work_only_fastify_can_finish_is_forwarded() {
    let events_on = r#"UPDATE tenants SET settings = '{"modules":{"events-api":true}}'"#;
    let stock = json!({ "productId": "p", "newStock": 3, "notes": "count" });
    let close = json!({ "actualCount": 500, "denominations": [] });
    for (path, input) in [
        ("inventory.adjustStock", stock),
        ("cashSessions.close", close),
        (
            "tenantLocale.update",
            json!({ "countryCode": "CO", "timezoneOverride": "US/Eastern" }),
        ),
        (
            "companies.updateTelemetryOptIn",
            json!({ "optedIn": false }),
        ),
    ] {
        let shop = Shop::new(events_on).with_fastify().await;
        let app = shop.router();
        let token = login(&app, "m@t.co").await;
        let res = send(&app, signed(&token, request(path, LOCAL, &input))).await;
        assert_eq!(res["result"]["data"]["fastify"], true, "{path}: {res}");
    }
}

#[tokio::test]
async fn parked_sales_are_found_despite_stray_spaces() {
    let shop = Shop::new(
        "INSERT INTO sales (id, tenant_id, sale_number, status, suspended_at, suspended_by,
                            suspended_label, created_by, subtotal, tax_amount, total,
                            currency_code, payment_method)
         VALUES ('x', 't', 'D-1', 'draft', '2026-01-01', 'm', 'Mesa 4', 'm', 0, 0, 0,
                 'COP', 'cash');",
    );
    let app = shop.router();
    let token = login(&app, "m@t.co").await;
    let search = |text: String| {
        let input = json!({ "search": text }).to_string();
        let query: String = url::form_urlencoded::byte_serialize(input.as_bytes()).collect();
        let req = Request::get(format!("/api/trpc/sales.listDrafts?input={query}"))
            .body(Body::empty())
            .unwrap();
        send(&app, signed(&token, req))
    };
    for (text, found) in [(" Mesa 4 ", 1), ("  ", 1), ("Mesa 5", 0)] {
        let res = search(text.to_string()).await;
        assert_eq!(
            res["result"]["data"]["items"].as_array().map(Vec::len),
            Some(found),
            "{text:?}: {res}"
        );
    }
    let res = search("x".repeat(121)).await;
    assert_eq!(res["error"]["data"]["code"], "BAD_REQUEST");
}

/// Runs only in a process whose environment looks like the one of an e2e run.
#[tokio::test]
#[ignore = "started by the test below"]
async fn limits_with_an_e2e_environment() {
    let shop = Shop::new("");
    for is_development in [true, false] {
        let mut state = AppState::open(shop.config.clone()).unwrap();
        state.config.is_development = is_development;
        let app = build_router(state);
        let token = login(&app, "m@t.co").await;
        let reset = json!({ "id": "nobody", "newPassword": "StrongPassword99!" });
        for (path, method, input, max) in [
            ("auth.refresh", "POST", json!({}), 30),
            ("users.resetPassword", "POST", reset, 10),
            ("auditLogs.verifyChain", "GET", json!({}), 3),
        ] {
            let mut limited = Vec::new();
            for call in 1..=max + 1 {
                let mut req = signed(&token, request(path, LOCAL, &input));
                *req.method_mut() = method.parse().unwrap();
                let res = app.clone().oneshot(req).await.unwrap();
                if res.status() == StatusCode::TOO_MANY_REQUESTS {
                    limited.push(call);
                }
            }
            let expected = if is_development {
                vec![]
            } else {
                vec![max + 1]
            };
            assert_eq!(limited, expected, "{path} {is_development}");
        }
    }
}

#[test]
fn inherited_test_variables_do_not_lift_the_limits_of_a_release() {
    for vars in [
        vec![("PUNTOVIVO_E2E", "1"), ("NODE_ENV", "test"), ("CI", "true")],
        vec![("PUNTOVIVO_E2E", "1"), ("NODE_ENV", "development")],
    ] {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "limits_with_an_e2e_environment", "--ignored"])
            .env_remove("PUNTOVIVO_RUNTIME_ENV")
            .envs(vars.clone())
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success(), "{vars:?}: {output}");
        assert!(output.contains("1 passed"), "{output}");
    }
}
