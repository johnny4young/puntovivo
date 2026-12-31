//! HTTP contract tests for `fiscalSettings` (6/6), `products` semantic (4/4),
//! and `upload.uploadInvoice` (1/1).

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use axum::routing::any;
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::procedures::fiscal_settings::probe_dian_server_clock;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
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
             VALUES ('mgr', 't', 'mgr@t.co', 'Manager User', ?1, 'manager')",
            [hash],
        )
        .unwrap();
        if !extra_sql.is_empty() {
            conn.execute_batch(extra_sql).unwrap();
        }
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
        Self { _dir: dir, config }
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.config.db_path).unwrap()
    }

    fn app(&self) -> Router {
        let state = AppState::open(self.config.clone()).unwrap();
        build_router(state)
    }
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<String>, Value) {
    let resp: Response<Body> = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookies: Vec<String> = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(ToString::to_string))
        .collect();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cookies, json)
}

fn with_ip(mut req: Request<Body>) -> Request<Body> {
    req.extensions_mut()
        .insert(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()));
    req
}

async fn login(app: &Router, email: &str) -> (String, String, String) {
    let req = with_ip(
        Request::builder()
            .method("POST")
            .uri("/api/trpc/auth.login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "email": email, "password": PASSWORD }).to_string(),
            ))
            .unwrap(),
    );
    let (status, cookies, body) = send(app, req).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    let access = body["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();
    let csrf_cookie = cookies
        .iter()
        .find(|c| c.starts_with("puntovivo_csrf="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf_val = csrf_cookie
        .strip_prefix("puntovivo_csrf=")
        .unwrap()
        .to_string();
    (access, csrf_cookie, csrf_val)
}

async fn query(
    app: &Router,
    token: &str,
    path: &str,
    input: Option<Value>,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let uri = match input {
        Some(v) => format!(
            "/api/trpc/{path}?input={}",
            percent_encoding::utf8_percent_encode(
                &v.to_string(),
                percent_encoding::NON_ALPHANUMERIC
            )
        ),
        None => format!("/api/trpc/{path}"),
    };
    let mut b = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(s) = site_id {
        b = b.header("x-site-id", s);
    }
    let (status, _, body) = send(app, with_ip(b.body(Body::empty()).unwrap())).await;
    (status, body)
}

async fn mutate(
    app: &Router,
    token: &str,
    csrf_cookie: &str,
    csrf_val: &str,
    path: &str,
    input: Value,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/trpc/{path}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, csrf_cookie)
        .header("x-csrf-token", csrf_val);
    if let Some(s) = site_id {
        b = b.header("x-site-id", s);
    }
    let (status, _, body) =
        send(app, with_ip(b.body(Body::from(input.to_string())).unwrap())).await;
    (status, body)
}

#[tokio::test]
async fn upload_invoice_validates_strips_prefix_and_persists_hash() {
    let shop = Shop::new("");
    let app = shop.app();
    let (mgr_tok, mgr_ck, mgr_csrf) = login(&app, "mgr@t.co").await;
    let (cash_tok, cash_ck, cash_csrf) = login(&app, "u@t.co").await;

    // Cashier is forbidden
    let (status, _) = mutate(
        &app,
        &cash_tok,
        &cash_ck,
        &cash_csrf,
        "upload.uploadInvoice",
        json!({ "mimeType": "image/png", "imageBase64": "AAAA" }),
        Some("s"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Unsupported MIME type rejected (WebP is rejected by Textract path)
    let (status, _) = mutate(
        &app,
        &mgr_tok,
        &mgr_ck,
        &mgr_csrf,
        "upload.uploadInvoice",
        json!({ "mimeType": "image/webp", "imageBase64": "AAAA" }),
        Some("s"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Valid upload with data URL prefix stripped and SHA-256 computed
    let (status, body) = mutate(
        &app,
        &mgr_tok,
        &mgr_ck,
        &mgr_csrf,
        "upload.uploadInvoice",
        json!({
            "fileName": "  factura-001.pdf  ",
            "mimeType": "application/pdf",
            "imageBase64": "data:application/pdf;base64,SGVsbG8="
        }),
        Some("s"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "upload failed: {body}");
    let data = &body["result"]["data"];
    let upload_id = data["uploadId"].as_str().unwrap();
    assert_eq!(data["sizeBytes"], 5);
    assert_eq!(data["payloadHash"].as_str().unwrap().len(), 64);

    let db = shop.open_db();
    let (stored_name, stored_b64): (Option<String>, String) = db
        .query_row(
            "SELECT file_name, payload_base64 FROM invoice_uploads WHERE id = ?1",
            [upload_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored_name.as_deref(), Some("factura-001.pdf"));
    assert_eq!(stored_b64, "SGVsbG8=");
}

#[tokio::test]
async fn semantic_product_procedures_enforce_module_and_report_drift() {
    let shop = Shop::new(
        "UPDATE products
         SET embedding = '[0.1, 0.2]', embedding_model = 'text-embedding-3-small',
             embedded_at = '2026-06-01T10:00:00.000Z'
         WHERE id = 'p';",
    );
    let app = shop.app();
    let (admin_tok, admin_ck, admin_csrf) = login(&app, "m@t.co").await;
    let (mgr_tok, mgr_ck, mgr_csrf) = login(&app, "mgr@t.co").await;

    // Explicitly disable semantic-search -> MODULE_NOT_ACTIVATED
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE tenants SET settings = ?1 WHERE id = 't'",
            [json!({ "modules": { "semantic-search": false } }).to_string()],
        )
        .unwrap();
    }
    let (status, body) = query(&app, &mgr_tok, "products.embeddingHealth", None, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("MODULE_NOT_ACTIVATED")
    );

    // Activate semantic-search module + configure Ollama provider in tenants.settings
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE tenants SET settings = ?1 WHERE id = 't'",
            [json!({
                "modules": { "semantic-search": true },
                "ai": { "enabled": true, "providerId": "ollama", "monthlyBudgetUsd": 10 }
            })
            .to_string()],
        )
        .unwrap();
    }

    // embeddingHealth detects drift from text-embedding-3-small vs active embeddinggemma
    let (status, body) = query(&app, &mgr_tok, "products.embeddingHealth", None, None).await;
    assert_eq!(status, StatusCode::OK, "embeddingHealth failed: {body}");
    let health = &body["result"]["data"];
    assert_eq!(health["mode"], "available");
    assert_eq!(health["activeModelId"], "embeddinggemma");
    assert_eq!(health["totalProducts"], 1);
    assert_eq!(health["embeddedCount"], 1);
    assert_eq!(health["staleCount"], 1);
    assert_eq!(
        health["staleSampleModelIds"],
        json!(["text-embedding-3-small"])
    );

    // Disable AI -> unavailable mode across semanticSearch, regenerateEmbeddings, suggestCategory
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE tenants SET settings = ?1 WHERE id = 't'",
            [json!({
                "modules": { "semantic-search": true },
                "ai": { "enabled": false }
            })
            .to_string()],
        )
        .unwrap();
    }

    let (status, body) = query(
        &app,
        &mgr_tok,
        "products.semanticSearch",
        Some(json!({ "query": "vino tinto", "limit": 10 })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["result"]["data"],
        json!({ "mode": "unavailable", "results": [] })
    );

    // regenerateEmbeddings requires admin
    let (status, _) = mutate(
        &app,
        &mgr_tok,
        &mgr_ck,
        &mgr_csrf,
        "products.regenerateEmbeddings",
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "products.regenerateEmbeddings",
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["result"]["data"],
        json!({ "ok": false, "reason": "ai-disabled-or-empty", "embedded": 0 })
    );

    let (status, body) = mutate(
        &app,
        &mgr_tok,
        &mgr_ck,
        &mgr_csrf,
        "products.suggestCategory",
        json!({ "name": "Ibuprofeno 400mg" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["result"]["data"],
        json!({ "ok": false, "suggestion": null })
    );
}

#[tokio::test]
async fn fiscal_settings_crud_validation_and_caf_contract() {
    let shop = Shop::new(
        "INSERT INTO fiscal_cafs (
            id, tenant_id, tipo_dte, rut_emisor, folio_desde, folio_hasta,
            current_folio, fecha_autorizacion, raw_xml, status, created_at, updated_at
        ) VALUES (
            'caf-1', 't', '39', '76123456-K', 1, 100, 15, '2026-01-10',
            '<AUTORIZACION/>', 'active', '2026-01-10T00:00:00.000Z', '2026-01-10T00:00:00.000Z'
        );",
    );
    let app = shop.app();
    let (admin_tok, admin_ck, admin_csrf) = login(&app, "m@t.co").await;

    // 1) CO getByCountry default
    let (status, body) = query(
        &app,
        &admin_tok,
        "fiscalSettings.getByCountry",
        Some(json!({ "countryCode": "CO" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "CO get failed: {body}");
    assert_eq!(body["result"]["data"]["countryCode"], "CO");
    assert_eq!(body["result"]["data"]["providerId"], "mock-co");
    assert_eq!(body["result"]["data"]["maturity"], "mock");
    assert_eq!(body["result"]["data"]["validation"]["ok"], false);

    // 2) CO update rejects bad NIT DV and DANE mismatch
    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateCo",
        json!({ "nit": "900373115-9" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("FISCAL_NIT_INVALID")
    );

    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateCo",
        json!({
            "enabled": true,
            "nit": "900373115-3",
            "environment": "produccion",
            "softwareId": "sw-1",
            "softwarePin": "12345",
            "organizationType": "1",
            "taxLevelCode": "O-47; O-13; O-47",
            "taxRegimeCode": "48",
            "municipalityCode": "11001",
            "municipalityName": "Bogotá, D.C.",
            "departmentCode": "11",
            "departmentName": "Bogotá",
            "addressLine": "Cra 7 # 71-21",
            "clockSkewThresholdSeconds": 180
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "updateCo failed: {body}");
    assert_eq!(body["result"]["data"]["ok"], true);
    assert_eq!(body["result"]["data"]["validation"]["ok"], true);
    assert_eq!(
        body["result"]["data"]["settings"]["softwarePinConfigured"],
        true
    );
    assert!(
        body["result"]["data"]["settings"]
            .get("softwarePin")
            .is_none()
    );
    assert_eq!(
        body["result"]["data"]["settings"]["taxLevelCode"],
        "O-47;O-13"
    );

    // 3) MX update validates RFC + regimen catalog
    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateMx",
        json!({
            "enabled": true,
            "rfc": "xaxx010101000",
            "regimenFiscalCode": "601",
            "lugarExpedicion": "06600",
            "environment": "sandbox"
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "updateMx failed: {body}");
    assert_eq!(body["result"]["data"]["settings"]["rfc"], "XAXX010101000");
    assert_eq!(body["result"]["data"]["validation"]["ok"], true);

    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateMx",
        json!({ "regimenFiscalCode": "999" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("FISCAL_REGIMEN_INVALID")
    );

    // 4) CL update validates RUT + giro + comuna + getActiveCaf
    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateCl",
        json!({
            "enabled": true,
            "rut": "55555555-5",
            "giroCode": "4711",
            "comunaCode": 13101,
            "casaMatriz": "Av. Providencia 1234",
            "environment": "certificacion"
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "updateCl failed: {body}");
    assert_eq!(body["result"]["data"]["validation"]["ok"], true);

    let (status, body) = query(
        &app,
        &admin_tok,
        "fiscalSettings.getActiveCaf",
        Some(json!({ "countryCode": "CL", "tipoDte": "39" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["data"]["caf"]["cafId"], "caf-1");
    assert_eq!(body["result"]["data"]["caf"]["rangeRemaining"], 86);

    let (status, body) = query(
        &app,
        &admin_tok,
        "fiscalSettings.getActiveCaf",
        Some(json!({ "countryCode": "CO", "tipoDte": "39" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["result"]["data"]["caf"].is_null());
}

#[tokio::test]
async fn probe_dian_server_clock_parses_rfc2822_date_header() {
    let mock_dian = Router::new().route(
        "/WcfDianCustomerServices.svc",
        any(|| async {
            Response::builder()
                .status(StatusCode::OK)
                .header(header::DATE, "Wed, 21 Oct 2026 15:00:00 GMT")
                .body(Body::empty())
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_dian).await;
    });

    let sample = probe_dian_server_clock(&format!("http://{addr}/WcfDianCustomerServices.svc"))
        .await
        .expect("should parse Date header");
    assert_eq!(sample.server_date_iso, "2026-10-21T15:00:00.000Z");
    assert!(!sample.measured_at_iso.is_empty());

    server.abort();
}

#[tokio::test]
async fn fiscal_settings_update_co_rejects_multiple_at_email() {
    let shop = Shop::new("");
    let app = shop.app();
    let (admin_tok, admin_ck, admin_csrf) = login(&app, "m@t.co").await;
    let (status, body) = mutate(
        &app,
        &admin_tok,
        &admin_ck,
        &admin_csrf,
        "fiscalSettings.updateCo",
        json!({ "fiscalEmail": "a@b@c.com" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
}
