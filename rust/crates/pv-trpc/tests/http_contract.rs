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
    for body in [Body::from(chunk.repeat(4)), Body::from_stream(chunks)] {
        let mut req = request("auth.login", LOCAL, &json!({}));
        *req.body_mut() = body;
        let status = app.clone().oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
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
async fn fastify_learns_the_client_address_only_from_this_process() {
    for (mode, told) in [
        ("site_hub", json!("192.168.1.50")),
        ("device_local", Value::Null),
    ] {
        let mut shop = Shop::new("").with_fastify().await;
        shop.config.authority_mode = mode.to_string();
        let app = shop.router();
        let direct = send(&app, request("companies.list", REMOTE, &json!({}))).await;
        assert_eq!(direct["result"]["data"]["client"], told, "{mode}");

        let mut spoofed = request("companies.list", REMOTE, &json!({}));
        spoofed
            .headers_mut()
            .insert("x-forwarded-for", "6.6.6.6, 10.0.0.9".parse().unwrap());
        let seen = send(&app, spoofed).await["result"]["data"]["client"].clone();
        let expected = if mode == "site_hub" {
            json!("10.0.0.9")
        } else {
            Value::Null
        };
        assert_eq!(seen, expected, "{mode}");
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
