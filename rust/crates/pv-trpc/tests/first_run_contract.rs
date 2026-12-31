//! First run without Fastify: an empty file becomes a business with its owner signed in.

use std::collections::HashSet;
use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use pv_db::DbError;
use pv_trpc::first_run::claim_installation;
use pv_trpc::{AppState, ServerConfig, build_router, edge};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const LOCAL: &str = "127.0.0.1:5000";
const LAN: &str = "192.168.1.20:5000";

fn empty_install() -> (TempDir, ServerConfig) {
    let dir = tempfile::tempdir().unwrap();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        db_path: dir.path().join("new.db").to_string_lossy().into_owned(),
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
    (dir, config)
}

fn owner_form() -> Value {
    json!({
        "ownerName": "Laura Owner",
        "email": "laura@drogueria.co",
        "password": "StrongPassword99!",
        "businessName": "Drogueria Central",
        "siteName": "Sede Principal",
        "countryCode": "CO",
        "presetId": "retail"
    })
}

async fn send(state: &AppState, request: Request<Body>) -> (StatusCode, String) {
    let response = build_router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn setup_status(state: &AppState, peer: &str) -> String {
    let request = Request::get("/api/trpc/auth.setupStatus")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    send(state, request).await.1
}

fn count(config: &ServerConfig, table: &str) -> i64 {
    Connection::open(&config.db_path)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn an_empty_file_becomes_a_business_whose_owner_can_sign_in() {
    let (_dir, config) = empty_install();
    let state = AppState::open(config.clone()).unwrap();
    assert!(state.awaits_first_run());
    assert_eq!(count(&config, "pharmacy_evidence_keys"), 1);
    let status: Value = serde_json::from_str(&setup_status(&state, LOCAL).await).unwrap();
    assert_eq!(status["result"]["data"]["required"], json!(true));
    assert_eq!(
        status["result"]["data"]["countries"]
            .as_array()
            .unwrap()
            .len(),
        21
    );

    let token = state.setup_token().unwrap().unwrap();
    let mut form = owner_form();
    form["token"] = json!("0".repeat(64));
    let claimed = claim_installation(&state, form).await;
    assert_eq!(claimed["ok"], json!(true), "{claimed}");
    assert_eq!(claimed["recoveryCodes"].as_array().unwrap().len(), 5);
    assert_eq!(claimed.as_object().unwrap().len(), 2);
    assert!(!claimed.to_string().contains(&token));
    assert_eq!(count(&config, "tenants"), 1);
    assert!(!state.awaits_first_run());

    let login = Request::post("/api/trpc/auth.login")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "email": "laura@drogueria.co", "password": "StrongPassword99!" }).to_string(),
        ))
        .unwrap();
    let (status, body) = send(&state, login).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_eq!(
        claim_installation(&state, owner_form()).await,
        json!({ "ok": false, "errorCode": "SETUP_ALREADY_COMPLETED" })
    );
    // Opening the file again must not rebuild or reopen it.
    assert!(!AppState::open(config).unwrap().awaits_first_run());
}

#[tokio::test]
async fn a_rejected_form_reports_only_safe_codes_and_can_be_retried() {
    let (_dir, config) = empty_install();
    let state = AppState::open(config.clone()).unwrap();
    let with = |field: &str, value: Value| {
        let mut form = owner_form();
        form[field] = value;
        form
    };
    for (form, code) in [
        (json!([]), "VALIDATION_ERROR"),
        (Value::Null, "VALIDATION_ERROR"),
        (with("email", json!("nope")), "VALIDATION_ERROR"),
        (with("isAdmin", json!(true)), "VALIDATION_ERROR"),
        (with("countryCode", json!("ZZ")), "SETUP_COUNTRY_INVALID"),
    ] {
        assert_eq!(
            claim_installation(&state, form).await,
            json!({ "ok": false, "errorCode": code })
        );
    }
    assert_eq!(count(&config, "tenants"), 0);
    assert_eq!(
        claim_installation(&state, owner_form()).await["ok"],
        json!(true)
    );
}

#[tokio::test]
async fn an_http_client_gains_nothing_from_the_shell() {
    let (_dir, config) = empty_install();
    let state = AppState::open(config.clone()).unwrap();
    let token = state.setup_token().unwrap().unwrap();
    for (peer, origin) in [
        (LAN, "http://192.168.1.10:8090"),
        (LAN, "puntovivo-app://app"),
        (LOCAL, "https://evil.example"),
    ] {
        assert!(!setup_status(&state, peer).await.contains(&token));
        let csrf = "a".repeat(43);
        let mut form = owner_form();
        form["token"] = json!(token);
        let request = Request::post("/api/trpc/auth.completeSetup")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, format!("puntovivo_csrf={csrf}"))
            .header("x-csrf-token", &csrf)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
            .body(Body::from(form.to_string()))
            .unwrap();
        let (status, body) = send(&state, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{peer} {origin}");
        assert!(body.contains("SETUP_LOCAL_ACCESS_REQUIRED"), "{body}");
        assert!(!body.contains(&token));
    }
    assert_eq!(count(&config, "tenants"), 0);
}

#[tokio::test]
async fn an_upstream_or_a_hub_keeps_the_first_run() {
    let (_dir, mut config) = empty_install();
    config.upstream_fastify_url = Some("http://127.0.0.1:9".to_string());
    let state = AppState::open(config.clone()).unwrap();
    assert!(!state.awaits_first_run());
    assert_eq!(count(&config, "sqlite_master"), 0);

    let (_dir, mut config) = empty_install();
    config.authority_mode = "hub_client".to_string();
    let state = AppState::open(config.clone()).unwrap();
    assert_eq!(count(&config, "sqlite_master"), 0);
    refuses_first_run(&state).await;
    drop(state);

    // Also with the schema already there, as when this till was a standalone one.
    config.authority_mode = "device_local".to_string();
    assert!(AppState::open(config.clone()).unwrap().awaits_first_run());
    config.authority_mode = "hub_client".to_string();
    let state = AppState::open(config.clone()).unwrap();
    refuses_first_run(&state).await;
    assert_eq!(count(&config, "tenants"), 0);
}

async fn refuses_first_run(state: &AppState) {
    let closed = json!({ "ok": false, "errorCode": "SETUP_ALREADY_COMPLETED" });
    assert_eq!(claim_installation(state, owner_form()).await, closed);
    assert!(!state.awaits_first_run());
    assert_eq!(state.setup_token().unwrap(), None);
    let status: Value = serde_json::from_str(&setup_status(state, LOCAL).await).unwrap();
    assert_eq!(status["result"]["data"]["required"], json!(false));

    let csrf = "a".repeat(43);
    let mut form = owner_form();
    form["token"] = json!("0".repeat(64));
    let request = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://localhost:8090")
        .header(header::COOKIE, format!("puntovivo_csrf={csrf}"))
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(form.to_string()))
        .unwrap();
    let (status, body) = send(state, request).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("SETUP_ALREADY_COMPLETED"), "{body}");
}

#[tokio::test]
async fn outside_development_nothing_is_created_without_a_key_and_a_path() {
    let (dir, mut config) = empty_install();
    config.is_development = false;
    config.db_path = dir
        .path()
        .join("data/new.db")
        .to_string_lossy()
        .into_owned();
    assert!(matches!(
        AppState::open(config.clone()).err(),
        Some(DbError::MissingEncryptionKey)
    ));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);

    config.encryption_key = Some("ab".repeat(32));
    let state = AppState::open(config.clone()).unwrap();
    assert!(state.awaits_first_run());
    let header = std::fs::read(&config.db_path).unwrap();
    assert!(!header.starts_with(b"SQLite format 3"));

    config.db_path = "packages/server/data/local.db".to_string();
    assert!(matches!(
        AppState::open(config).err(),
        Some(DbError::MissingDatabasePath(_))
    ));
    assert!(!std::path::Path::new("packages").exists());
}

#[tokio::test]
async fn a_database_error_is_not_a_completed_setup() {
    let (_dir, config) = empty_install();
    let state = AppState::open(config).unwrap();
    state
        .db
        .with_conn(|conn| -> Result<(), DbError> {
            conn.execute_batch("ALTER TABLE installation_setup RENAME TO moved")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        claim_installation(&state, owner_form()).await,
        json!({ "ok": false, "errorCode": "INTERNAL_SERVER_ERROR" })
    );
}

#[tokio::test]
async fn only_the_process_that_owns_a_database_upgrades_it() {
    let (_dir, mut config) = empty_install();
    drop(AppState::open(config.clone()).unwrap());
    let file = Connection::open(&config.db_path).unwrap();
    file.execute_batch("DELETE FROM country_catalog WHERE code = 'UY'")
        .unwrap();
    drop(AppState::open(config.clone()).unwrap());
    assert_eq!(count(&config, "country_catalog"), 21);

    // As if the last migration had not run yet.
    file.execute_batch(
        "ALTER TABLE cash_sessions DROP cashier_closing_note;
         ALTER TABLE cash_sessions DROP cashier_closing_note_at;
         DELETE FROM __drizzle_migrations
         WHERE rowid = (SELECT max(rowid) FROM __drizzle_migrations)",
    )
    .unwrap();
    let recorded = count(&config, "__drizzle_migrations");

    // Behind an upstream, Fastify decides.
    let mut behind = config.clone();
    behind.upstream_fastify_url = Some("http://127.0.0.1:9".to_string());
    drop(AppState::open(behind).unwrap());
    assert_eq!(count(&config, "__drizzle_migrations"), recorded);

    assert!(matches!(
        AppState::open(config.clone()).err(),
        Some(DbError::InUse)
    ));
    drop(file);
    drop(AppState::open(config.clone()).unwrap());
    assert_eq!(count(&config, "__drizzle_migrations"), recorded + 1);

    // A database without history is only accepted in development.
    let file = Connection::open(&config.db_path).unwrap();
    file.execute_batch("DELETE FROM __drizzle_migrations")
        .unwrap();
    drop(file);
    drop(AppState::open(config.clone()).unwrap());
    config.is_development = false;
    config.encryption_key = Some("ab".repeat(32));
    assert!(AppState::open(config).is_err_and(|err| err.is_unreadable()));
}
