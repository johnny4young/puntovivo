//! HTTP contract tests closing 100% of `auth`, `companies`, `sales`,
//! `receiptTemplates`, `inventory`, and `reports` (28 newly ported procedures).

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use common::{migrated_db, seeded_shop};
use http_body_util::BodyExt;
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
    fn from_conn(conn: &Connection) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(conn, &mut file).unwrap().step(-1).unwrap();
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
        conn.execute(
            "UPDATE tenants
             SET settings = '{\"modules\":{\"operations-center\":true,\"promotions\":true}}'
             WHERE id = 't'",
            [],
        )
        .unwrap();
        conn.execute_batch(extra_sql).unwrap();
        Self::from_conn(&conn)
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
// 1. auth.setupStatus + auth.completeSetup
// ============================================================================

#[tokio::test]
async fn installation_setup_status_and_complete_setup_flow() {
    let conn = migrated_db();
    conn.execute_batch(
        "INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('COP', 'Peso', 'Peso', '$', 2, 0);
         INSERT INTO country_catalog (code, name_en, name_es, default_locale, general_locale,
                                      default_currency_code, default_timezone, first_day_of_week,
                                      date_format_short, date_format_long)
           VALUES ('CO', 'Colombia', 'Colombia', 'es-CO', 'es', 'COP', 'America/Bogota', 0, '', '');",
    )
    .unwrap();
    let shop = Shop::from_conn(&conn);
    let state = shop.state();
    let setup_token = state.setup_token().expect("fresh DB has setup token");
    let app = build_router(state);

    let status_req = Request::get("/api/trpc/auth.setupStatus")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let status_resp = app.clone().oneshot(status_req).await.unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let (cookie, csrf) = extract_cookies(&status_resp);
    let status_json = body_json(status_resp).await;
    assert_eq!(status_json["result"]["data"]["required"], json!(true));
    assert_eq!(
        status_json["result"]["data"]["countries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let complete_req = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:3000")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({
                "token": setup_token,
                "ownerName": "Laura Owner",
                "email": "laura@drogueria.co",
                "password": "StrongPassword99!",
                "businessName": "Drogueria Central",
                "siteName": "Sede Principal",
                "countryCode": "CO",
                "presetId": "retail"
            })
            .to_string(),
        ))
        .unwrap();
    let complete_resp = app.clone().oneshot(complete_req).await.unwrap();
    let status = complete_resp.status();
    let complete_json = body_json(complete_resp).await;
    assert_eq!(status, StatusCode::OK, "completeSetup: {complete_json}");
    let data = &complete_json["result"]["data"];
    assert_eq!(data["created"], json!(true));
    assert_eq!(data["recoveryCodes"].as_array().unwrap().len(), 5);

    // Setup is now marked complete
    let after_req = Request::get("/api/trpc/auth.setupStatus")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let after_resp = app.clone().oneshot(after_req).await.unwrap();
    assert_eq!(after_resp.status(), StatusCode::OK);
    let after_json = body_json(after_resp).await;
    assert_eq!(after_json["result"]["data"]["required"], json!(false));
}

// ============================================================================
// 2. companies.updateTelemetryOptIn + sales.quotePromotions + receiptTemplates.renderPreview
// ============================================================================

#[tokio::test]
async fn telemetry_opt_in_quote_promotions_and_receipt_preview() {
    let shop = Shop::new(
        "INSERT INTO promotions (
            id, tenant_id, name, status, discount_pct, min_quantity, priority,
            combinable, source, created_by, updated_by, created_at, updated_at
         ) VALUES (
            'promo-10', 't', 'Descuento 10%', 'active', 10, 1, 10,
            1, 'manual', 'm', 'm', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // Telemetry opt-in: admin succeeds, cashier forbidden
    let (st_forb, _) = call_mutation(
        &app,
        &cashier,
        "companies.updateTelemetryOptIn",
        &json!({ "optedIn": true }),
        None,
    )
    .await;
    assert_eq!(st_forb, StatusCode::FORBIDDEN);

    let (st_ok, body_ok) = call_mutation(
        &app,
        &admin,
        "companies.updateTelemetryOptIn",
        &json!({ "optedIn": true }),
        None,
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "telemetryOptIn: {body_ok}");
    assert_eq!(body_ok["result"]["data"]["telemetryOptIn"], json!(true));

    // sales.quotePromotions (fresh mode — product `p` price is 1000)
    let (st_q, body_q) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
            "siteId": "s",
            "items": [{
                "productId": "p",
                "unitId": "un",
                "quantity": 2,
                "unitPrice": 1000
            }]
        })),
    )
    .await;
    assert_eq!(st_q, StatusCode::OK, "quotePromotions body: {body_q}");
    let qdata = &body_q["result"]["data"];
    assert_eq!(qdata["promotionDiscountAmount"].as_f64().unwrap(), 200.0);
    assert_eq!(qdata["lines"].as_array().unwrap().len(), 1);
    assert_eq!(qdata["fingerprint"].as_str().unwrap().len(), 64);

    // receiptTemplates.renderPreview
    let (st_r, body_r) = call_query(
        &app,
        &admin,
        "receiptTemplates.renderPreview",
        Some(&json!({
            "kind": "sale",
            "layout": {
                "paperWidth": "80mm",
                "blocks": [
                    { "type": "text", "value": "{{company.name}}", "align": "center", "bold": true },
                    { "type": "text", "value": "Gracias por su compra", "align": "center" },
                    { "type": "barcode128", "source": "{{sale.number}}" }
                ]
            }
        })),
    )
    .await;
    assert_eq!(st_r, StatusCode::OK, "renderPreview body: {body_r}");
    let rdata = &body_r["result"]["data"];
    assert!(
        rdata["html"]
            .as_str()
            .unwrap()
            .contains("Gracias por su compra")
    );
    assert!(rdata["escposByteLength"].as_i64().unwrap() > 0);
}

// ============================================================================
// 3. inventory count session lifecycle + countable + replenishment + movement source
// ============================================================================

#[tokio::test]
async fn inventory_count_lifecycle_replenishment_and_movement_source() {
    let shop = Shop::new(
        "UPDATE products SET min_stock = 20 WHERE id = 'p';
         INSERT INTO inventory_movements (
            id, tenant_id, site_id, product_id, type, quantity,
            previous_stock, new_stock, reference, notes, created_by, created_at
         ) VALUES (
            'mov-adj-1', 't', 's', 'p', 'adjustment', -2,
            10, 8, 'manual-check', 'Merma de prueba', 'm', '2026-05-01T10:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // Countable products
    let (st_cp, body_cp) = call_query(
        &app,
        &admin,
        "inventory.listCountableProducts",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st_cp, StatusCode::OK, "countable: {body_cp}");
    assert!(
        !body_cp["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Replenishment suggestions (stock 10 < min_stock 20)
    let (st_rep, body_rep) = call_query(
        &app,
        &admin,
        "inventory.listReplenishmentSuggestions",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st_rep, StatusCode::OK, "replenishment: {body_rep}");
    assert!(
        !body_rep["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Resolve movement source
    let (st_ms, body_ms) = call_query(
        &app,
        &admin,
        "inventory.resolveMovementSource",
        Some(&json!({ "movementId": "mov-adj-1" })),
    )
    .await;
    assert_eq!(st_ms, StatusCode::OK, "resolveMovementSource: {body_ms}");
    assert!(body_ms["result"]["data"]["source"].is_null());

    // Create -> Save -> Submit -> Approve count session
    let (st_cr, body_cr) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["p"], "notes": "Conteo mensual" }),
        Some("op-count-create-1"),
    )
    .await;
    assert_eq!(st_cr, StatusCode::OK, "createCountSession: {body_cr}");
    let session_id = body_cr["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st_list, body_list) = call_query(
        &app,
        &admin,
        "inventory.listCountSessions",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(
        body_list["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (st_get, body_get) = call_query(
        &app,
        &admin,
        "inventory.getCountSession",
        Some(&json!({ "id": session_id })),
    )
    .await;
    assert_eq!(st_get, StatusCode::OK, "getCountSession: {body_get}");
    let session_ver = body_get["result"]["data"]["version"].as_i64().unwrap();
    let line_id = body_get["result"]["data"]["lines"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let line_ver = body_get["result"]["data"]["lines"][0]["version"]
        .as_i64()
        .unwrap();

    let (st_save, body_save) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": session_id,
            "version": session_ver,
            "lines": [{ "lineId": line_id, "countedQuantity": 8, "version": line_ver }]
        }),
        Some("op-count-save-1"),
    )
    .await;
    assert_eq!(st_save, StatusCode::OK, "saveCountSession: {body_save}");
    let ver_after_save = body_save["result"]["data"]["version"].as_i64().unwrap();

    let (st_sub, body_sub) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": session_id, "version": ver_after_save }),
        Some("op-count-submit-1"),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "submitCountSession: {body_sub}");
    assert_eq!(body_sub["result"]["data"]["status"], json!("submitted"));
    let ver_after_sub = body_sub["result"]["data"]["version"].as_i64().unwrap();

    let (st_app, body_app) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": session_id, "version": ver_after_sub }),
        Some("op-count-approve-1"),
    )
    .await;
    assert_eq!(st_app, StatusCode::OK, "approveCountSession: {body_app}");
    assert_eq!(body_app["result"]["data"]["status"], json!("approved"));

    // Create a second session, save a count, submit, and reject it
    let (st_cr2, body_cr2) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["p"] }),
        Some("op-count-create-2"),
    )
    .await;
    assert_eq!(st_cr2, StatusCode::OK);
    let session2_id = body_cr2["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let s2_ver = body_cr2["result"]["data"]["version"].as_i64().unwrap();
    let s2_line_id = body_cr2["result"]["data"]["lines"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let s2_line_ver = body_cr2["result"]["data"]["lines"][0]["version"]
        .as_i64()
        .unwrap();

    let (st_save2, body_save2) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": session2_id,
            "version": s2_ver,
            "lines": [{ "lineId": s2_line_id, "countedQuantity": 7, "version": s2_line_ver }]
        }),
        Some("op-count-save-2"),
    )
    .await;
    assert_eq!(st_save2, StatusCode::OK, "saveCountSession2: {body_save2}");
    let s2_ver2 = body_save2["result"]["data"]["version"].as_i64().unwrap();

    let (st_sub2, body_sub2) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": session2_id, "version": s2_ver2 }),
        Some("op-count-submit-2"),
    )
    .await;
    assert_eq!(st_sub2, StatusCode::OK, "submitCountSession2: {body_sub2}");
    let s2_ver3 = body_sub2["result"]["data"]["version"].as_i64().unwrap();

    let (st_rej, body_rej) = call_mutation(
        &app,
        &admin,
        "inventory.rejectCountSession",
        &json!({ "id": session2_id, "version": s2_ver3, "reason": "Volver a contar" }),
        Some("op-count-reject-2"),
    )
    .await;
    assert_eq!(st_rej, StatusCode::OK, "rejectCountSession: {body_rej}");
    assert_eq!(body_rej["result"]["data"]["status"], json!("rejected"));
}

// ============================================================================
// 4. reports.diagnostics.{preview,export} + reports.fiscal.{getXml,getByCufe,retryDocument,retryIntent}
// ============================================================================

#[tokio::test]
async fn reports_diagnostics_and_fiscal_endpoints() {
    let cufe = "a".repeat(96);
    let extra = format!(
        "INSERT OR IGNORE INTO fiscal_identification_types (
            country_code, code, abbr, name_es, name_en, natural_person
         ) VALUES (
            'CO', '13', 'CC', 'Cédula de ciudadanía', 'National ID', 1
         );
         INSERT INTO sync_outbox (
            id, tenant_id, status, entity_type, entity_id, operation, conflict_policy,
            payload, payload_version, attempts, priority, created_at, updated_at
         ) VALUES (
            'so-1', 't', 'queued', 'sale', 's1', 'create', 'auto_lww',
            '{{\"apiKey\":\"secret-123\",\"passwordHash\":\"hash-xyz\",\"safe\":\"ok\"}}',
            1, 0, 0, '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z'
         );
         INSERT INTO fiscal_numbering_resolutions (
            id, tenant_id, site_id, kind, resolution_number,
            prefix, from_number, to_number, current_number, technical_key,
            valid_from, valid_until, is_active, created_at, updated_at
         ) VALUES (
            'res-1', 't', 's', 'invoice', '18760000001',
            'SETP', 1, 1000, 1, 'tech-key-1',
            '2026-01-01', '2027-01-01', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO sales (
            id, tenant_id, cash_session_id, sale_number, status, payment_method,
            payment_status, currency_code, subtotal, discount_amount, tax_amount,
            tip_amount, service_charge_amount, rounding_adjustment, total,
            created_by, checkout_completed_at, created_at, updated_at
         ) VALUES (
            'sale-f1', 't', 'cs', 'V-001', 'completed', 'cash',
            'paid', 'COP', 100, 0, 19,
            0, 0, 0, 119,
            'm', '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z'
         );
         INSERT INTO fiscal_documents (
            id, tenant_id, resolution_id, source, source_id, kind, document_number,
            consecutive, cufe, status, buyer_tax_id, buyer_tax_id_type_code, buyer_name,
            subtotal, tax_amount, total_amount, currency_code, locale_code, xml_ref,
            provider_id, retries, emitted_by_user_id, emitted_at, updated_at
         ) VALUES (
            'fd-1', 't', 'res-1', 'sale', 'sale-f1', 'invoice', 'SETP1',
            1, '{cufe}', 'rejected', '222222222222', '13', 'Consumidor Final',
            100, 19, 119, 'COP', 'es-CO', '<Invoice>ok</Invoice>',
            'mock-co', 1, 'm', '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z'
         );
         INSERT INTO fiscal_document_items (
            id, fiscal_document_id, line_number, product_name, product_sku,
            unit_measure_code, quantity, unit_price, discount_amount, tax_rate,
            tax_amount, tax_category_code, line_total
         ) VALUES (
            'fdi-1', 'fd-1', 1, 'Producto Uno', 'SKU1',
            '94', 1, 100, 0, 19, 19, '01', 119
         );
         INSERT INTO fiscal_outbox (
            id, tenant_id, status, kind, fiscal_document_id, provider_id, cufe,
            payload, payload_version, attempts, priority, created_at, updated_at
         ) VALUES (
            'fo-1', 't', 'dead_letter', 'emit', 'fd-1', 'mock-co', '{cufe}',
            '{{}}', 1, 3, 0, '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z'
         );
         INSERT INTO fiscal_emission_intents (
            id, tenant_id, source, source_id, sale_id, kind, status,
            payload, attempts, requested_by_user_id, created_at, updated_at
         ) VALUES (
            'fei-1', 't', 'sale', 'sale-f1', 'sale-f1', 'invoice', 'retrying',
            '{{\"countryCode\":\"CO\"}}', 2, 'm', '2026-05-10T12:00:00.000Z', '2026-05-10T12:00:00.000Z'
         );"
    );

    let shop = Shop::new(&extra);
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // Diagnostics preview & export
    let (st_dp, body_dp) = call_query(
        &app,
        &admin,
        "reports.diagnostics.preview",
        Some(&json!({
            "fromDate": "2026-05-01T00:00:00.000Z",
            "toDate": "2026-05-31T23:59:59.000Z"
        })),
    )
    .await;
    assert_eq!(st_dp, StatusCode::OK, "diagnostics.preview: {body_dp}");
    assert_eq!(body_dp["result"]["data"]["counts"]["sync_outbox"], json!(1));

    let (st_de, body_de) = call_query(
        &app,
        &admin,
        "reports.diagnostics.export",
        Some(&json!({
            "fromDate": "2026-05-01T00:00:00.000Z",
            "toDate": "2026-05-31T23:59:59.000Z",
            "includeOutboxes": ["sync"]
        })),
    )
    .await;
    assert_eq!(st_de, StatusCode::OK, "diagnostics.export: {body_de}");
    let exp = &body_de["result"]["data"];
    assert_eq!(exp["manifest"]["sanitized"], json!(true));
    assert_eq!(
        exp["tables"]["sync_outbox"][0]["payload"]["apiKey"],
        json!("[REDACTED]")
    );
    assert_eq!(
        exp["tables"]["sync_outbox"][0]["payload"]["safe"],
        json!("ok")
    );
    let redacted = exp["manifest"]["redactedKeysByTable"]["sync_outbox"]
        .as_array()
        .unwrap();
    assert!(redacted.contains(&json!("apiKey")));
    assert!(redacted.contains(&json!("passwordHash")));

    // Fiscal getXml
    let (st_xml, body_xml) = call_query(
        &app,
        &admin,
        "reports.fiscal.getXml",
        Some(&json!({ "documentId": "fd-1" })),
    )
    .await;
    assert_eq!(st_xml, StatusCode::OK, "fiscal.getXml: {body_xml}");
    assert_eq!(
        body_xml["result"]["data"]["data"],
        json!("<Invoice>ok</Invoice>")
    );
    assert_eq!(
        body_xml["result"]["data"]["filename"],
        json!("cfdi-co-SETP1.xml")
    );

    // Fiscal getByCufe
    let (st_cufe, body_cufe) = call_query(
        &app,
        &admin,
        "reports.fiscal.getByCufe",
        Some(&json!({ "cufe": cufe })),
    )
    .await;
    assert_eq!(st_cufe, StatusCode::OK, "fiscal.getByCufe: {body_cufe}");
    assert_eq!(body_cufe["result"]["data"]["header"]["id"], json!("fd-1"));
    assert_eq!(
        body_cufe["result"]["data"]["lines"][0]["taxComponents"][0]["taxKind"],
        json!("iva")
    );

    // Fiscal retryDocument (dead_letter -> requeues fresh outbox row)
    let (st_rd, body_rd) = call_mutation(
        &app,
        &admin,
        "reports.fiscal.retryDocument",
        &json!({ "fiscalDocumentId": "fd-1" }),
        None,
    )
    .await;
    assert_eq!(st_rd, StatusCode::OK, "fiscal.retryDocument: {body_rd}");
    assert!(body_rd["result"]["data"]["requeuedAs"].as_str().is_some());

    // Fiscal retryIntent (retrying -> queued)
    let (st_ri, body_ri) = call_mutation(
        &app,
        &admin,
        "reports.fiscal.retryIntent",
        &json!({ "intentId": "fei-1" }),
        None,
    )
    .await;
    assert_eq!(st_ri, StatusCode::OK, "fiscal.retryIntent: {body_ri}");
    assert_eq!(body_ri["result"]["data"]["rearmed"], json!(true));
    assert_eq!(body_ri["result"]["data"]["status"], json!("queued"));
}

// ============================================================================
// 5. reports.accounting.* + reports.profit.margin + reports.dayClose.{preview,signOff}
// ============================================================================

#[tokio::test]
async fn reports_accounting_profit_and_day_close_signoff() {
    let shop = Shop::new(
        "UPDATE cash_sessions
         SET status = 'closed', closed_at = '2026-05-10T22:00:00.000Z',
             expected_balance = 119, actual_count = 119, over_short = 0
         WHERE id = 'cs';
         INSERT INTO sales (
            id, tenant_id, cash_session_id, sale_number, status, payment_method,
            payment_status, currency_code, subtotal, discount_amount, tax_amount,
            tip_amount, service_charge_amount, rounding_adjustment, total,
            created_by, checkout_completed_at, created_at, updated_at
         ) VALUES (
            'sale-r1', 't', 'cs', 'V-100', 'completed', 'cash',
            'paid', 'COP', 100, 0, 19,
            0, 0, 0, 119,
            'm', '2026-05-10T15:00:00.000Z', '2026-05-10T15:00:00.000Z', '2026-05-10T15:00:00.000Z'
         );
         INSERT INTO sale_items (
            id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
            unit_id, unit_equivalence, quantity, unit_price, cost_at_sale,
            discount, tax_rate, tax_kind, tax_amount, total
         ) VALUES (
            'si-r1', 'sale-r1', 'p', 'Producto Uno', 'SKU1',
            'un', 1, 2, 50, 30,
            0, 19, 'iva', 19, 119
         );
         INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, created_at
         ) VALUES (
            'sp-r1', 't', 'sale-r1', 'cash', 119, '2026-05-10T15:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;

    // Accounting settings + updateAccounts + rememberSite + vouchers
    let (st_as, body_as) = call_query(&app, &admin, "reports.accounting.settings", None).await;
    assert_eq!(st_as, StatusCode::OK);
    assert_eq!(body_as["result"]["data"]["schemaVersion"], json!(3));

    let (st_ua, body_ua) = call_mutation(
        &app,
        &admin,
        "reports.accounting.updateAccounts",
        &json!({
            "paymentMethods": {
                "cash": "110510",
                "card": "111005",
                "transfer": "111005",
                "credit": "130505",
                "other": "110505"
            },
            "income": "413595",
            "iva": "240802",
            "inc": "246205",
            "tips": "238095",
            "receivable": "130505",
            "storeCredit": "280505",
            "loyalty": "280505",
            "refunds": "417595"
        }),
        None,
    )
    .await;
    assert_eq!(st_ua, StatusCode::OK, "updateAccounts: {body_ua}");
    assert_eq!(
        body_ua["result"]["data"]["accounts"]["paymentMethods"]["cash"],
        json!("110510")
    );

    let (st_rs, body_rs) = call_mutation(
        &app,
        &admin,
        "reports.accounting.rememberSite",
        &json!({ "siteId": "s" }),
        None,
    )
    .await;
    assert_eq!(st_rs, StatusCode::OK);
    assert_eq!(body_rs["result"]["data"]["lastSiteId"], json!("s"));

    let (st_av, body_av) = call_query(
        &app,
        &admin,
        "reports.accounting.vouchers",
        Some(&json!({ "from": "2026-05-10", "to": "2026-05-10", "siteId": "s" })),
    )
    .await;
    assert_eq!(st_av, StatusCode::OK, "accounting.vouchers: {body_av}");
    let vouchers = body_av["result"]["data"]["vouchers"].as_array().unwrap();
    assert_eq!(vouchers.len(), 1);
    assert_eq!(vouchers[0]["kind"], json!("sale"));
    assert_eq!(vouchers[0]["taxReconciled"], json!(true));
    assert_eq!(vouchers[0]["paymentReconciled"], json!(true));

    // Profit margin: manager forbidden by default, admin succeeds
    let (st_pm_forb, _) = call_query(
        &app,
        &manager,
        "reports.profit.margin",
        Some(&json!({ "fromDay": "2026-05-10", "toDay": "2026-05-10" })),
    )
    .await;
    assert_eq!(st_pm_forb, StatusCode::FORBIDDEN);

    let (st_pm, body_pm) = call_query(
        &app,
        &admin,
        "reports.profit.margin",
        Some(&json!({ "fromDay": "2026-05-10", "toDay": "2026-05-10" })),
    )
    .await;
    assert_eq!(st_pm, StatusCode::OK, "profit.margin: {body_pm}");
    assert_eq!(
        body_pm["result"]["data"]["summary"]["revenue"]
            .as_f64()
            .unwrap(),
        100.0
    );
    assert_eq!(
        body_pm["result"]["data"]["summary"]["cogs"]
            .as_f64()
            .unwrap(),
        60.0
    );
    assert_eq!(
        body_pm["result"]["data"]["summary"]["grossProfit"]
            .as_f64()
            .unwrap(),
        40.0
    );

    // Day close preview -> signOff -> verify round-trip with dayClose.signoff
    let (st_dcp, body_dcp) = call_query(
        &app,
        &admin,
        "reports.dayClose.preview",
        Some(&json!({ "date": "2026-05-10" })),
    )
    .await;
    assert_eq!(st_dcp, StatusCode::OK, "dayClose.preview: {body_dcp}");
    assert_eq!(
        body_dcp["result"]["data"]["readiness"]["readyToSign"],
        json!(true)
    );
    assert_eq!(body_dcp["result"]["data"]["sales"]["count"], json!(1));

    let (st_dcs, body_dcs) = call_mutation(
        &app,
        &admin,
        "reports.dayClose.signOff",
        &json!({ "date": "2026-05-10", "attestationAccepted": true }),
        Some("op-day-close-sign-1"),
    )
    .await;
    assert_eq!(st_dcs, StatusCode::OK, "dayClose.signOff: {body_dcs}");
    assert_eq!(body_dcs["result"]["data"]["date"], json!("2026-05-10"));
    assert!(
        body_dcs["result"]["data"]["pdf"]["byteSize"]
            .as_i64()
            .unwrap()
            > 100
    );

    // Duplicate sign-off fails with CONFLICT
    let (st_dup, _) = call_mutation(
        &app,
        &admin,
        "reports.dayClose.signOff",
        &json!({ "date": "2026-05-10", "attestationAccepted": true }),
        Some("op-day-close-sign-2"),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);

    // Read back via reports.dayClose.signoff — proves hash & PDF SHA-256 verification match!
    let (st_verify, body_verify) = call_query(
        &app,
        &admin,
        "reports.dayClose.signoff",
        Some(&json!({ "date": "2026-05-10" })),
    )
    .await;
    assert_eq!(
        st_verify,
        StatusCode::OK,
        "dayClose.signoff verify: {body_verify}"
    );
    assert_eq!(
        body_verify["result"]["data"]["reportHash"],
        body_dcs["result"]["data"]["reportHash"]
    );
}
