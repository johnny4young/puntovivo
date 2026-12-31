// Each suite uses only some of these.
#![allow(dead_code)]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use pv_trpc::{ServerConfig, edge};
use serde_json::{Value, json};
use tower::ServiceExt;

pub const PASSWORD: &str = "CashierPass1!";
pub const LOCAL: &str = "127.0.0.1:5000";

/// A standalone device over the database at `path`, as the contract suites start it.
pub fn server_config(path: &Path) -> ServerConfig {
    ServerConfig {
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
    }
}

pub struct AuthSession {
    pub token: String,
    pub cookie: String,
    pub csrf: String,
    pub device_id: String,
}

pub async fn body_json(resp: Response<Body>) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

pub fn extract_cookies(resp: &Response<Body>) -> (String, String) {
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

pub async fn login_with_device(app: &Router, email: &str) -> AuthSession {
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

pub async fn call_query(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: Option<&Value>,
) -> (StatusCode, Value) {
    let url = match input {
        Some(v) => {
            let raw = v.to_string();
            let encoded = utf8_percent_encode(&raw, NON_ALPHANUMERIC);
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

pub async fn call_mutation(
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

/// Stands in for Fastify: answers every forwarded call with `{"forwarded": true}`.
pub async fn mock_upstream() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .fallback(|| async { axum::Json(json!({ "result": { "data": { "forwarded": true } } })) });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}
