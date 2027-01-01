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
    let setup_token = state
        .setup_token()
        .unwrap()
        .expect("fresh DB has setup token");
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
        21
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
    {
        let c = shop.open_db();
        let raw_val: String = c
            .query_row(
                "SELECT json_extract(settings, '$.telemetryOptIn') || ':' || json_type(settings, '$.telemetryOptIn')
                 FROM tenants WHERE id = 't'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            raw_val, "1:true",
            "telemetryOptIn must be JSON boolean true"
        );
        let audit_cnt: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE tenant_id = 't' AND action = 'telemetry.opt_in.updated'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit_cnt, 1, "expected telemetry.opt_in.updated audit log");
    }

    // sales.quotePromotions (fresh mode — product `p` price is 1000)
    let (st_q, body_q) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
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

    // Unknown field (`siteId`) is rejected strictly (`deny_unknown_fields`)
    let (st_unk, _) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
            "siteId": "s",
            "items": [{
                "productId": "p",
                "unitId": "un",
                "quantity": 1,
                "unitPrice": 1000
            }]
        })),
    )
    .await;
    assert_eq!(st_unk, StatusCode::BAD_REQUEST);

    // receiptTemplates.renderPreview with exact web editor labels omitting `tendersTable.points`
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
                    { "type": "text", "value": "{{concat(\"Hola \\\"mundo, ok\\\"\", \"!\")}}", "align": "center" },
                    { "type": "totalsBlock", "show": ["subtotal", "grandTotal"] },
                    { "type": "qr", "source": "https://catalogo-vpfe.dian.gov.co/document/searchqr?documentkey=abc123" },
                    { "type": "barcode128", "source": "{{sale.saleNumber}}" }
                ]
            },
            "labels": {
                "documentTitle": "Recibo de venta",
                "itemColumns": {
                    "name": "Producto",
                    "qty": "Cant.",
                    "unitPrice": "Precio",
                    "taxPercent": "IVA",
                    "discount": "Desc.",
                    "total": "Total"
                },
                "totalsLines": {
                    "subtotal": "Subtotal",
                    "discount": "Descuento",
                    "taxTotal": "Impuestos",
                    "taxIva": "IVA",
                    "taxInc": "INC",
                    "tip": "Propina",
                    "serviceCharge": "Servicio",
                    "grandTotal": "Total"
                },
                "tendersTable": {
                    "method": "Medio",
                    "reference": "Ref.",
                    "amount": "Valor",
                    "received": "Recibido",
                    "change": "Cambio",
                    "methods": {
                        "cash": "Efectivo",
                        "card": "Tarjeta",
                        "transfer": "Transferencia",
                        "credit": "Crédito",
                        "other": "Otro"
                    }
                }
            }
        })),
    )
    .await;
    assert_eq!(st_r, StatusCode::OK, "renderPreview body: {body_r}");
    let rdata = &body_r["result"]["data"];
    let html = rdata["html"].as_str().unwrap();
    assert!(html.contains("Hola &quot;mundo, ok&quot;!"), "html={html}");
    assert!(
        html.contains(
            ".thermal .block-totals tr.grand-total .totals-value{letter-spacing:0;font-size:clamp("
        ),
        "missing grand-total clamp rule"
    );
    assert!(
        html.contains("<div class=\"qr-svg\""),
        "expected real QR SVG container"
    );
    assert!(
        html.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""),
        "expected inline SVG QR code"
    );
    assert!(html.contains("<path d=\"M"), "expected QR path modules");
    assert!(html.contains(".qr-svg{"), "expected .qr-svg CSS rule");
    assert!(
        html.contains("<svg"),
        "expected Code 128 SVG for sale.saleNumber"
    );
    assert!(rdata["escposByteLength"].as_i64().unwrap() > 0);

    // Oversized label is rejected
    let (st_lbl, _) = call_query(
        &app,
        &admin,
        "receiptTemplates.renderPreview",
        Some(&json!({
            "kind": "sale",
            "layout": { "paperWidth": "80mm", "blocks": [] },
            "labels": {
                "documentTitle": "A".repeat(101),
                "itemColumns": { "name": "a", "qty": "a", "unitPrice": "a", "taxPercent": "a", "discount": "a", "total": "a" },
                "totalsLines": { "subtotal": "a", "discount": "a", "taxTotal": "a", "taxIva": "a", "taxInc": "a", "tip": "a", "serviceCharge": "a", "grandTotal": "a" },
                "tendersTable": { "method": "a", "reference": "a", "amount": "a", "change": "a", "methods": { "cash": "a", "card": "a", "transfer": "a", "credit": "a", "other": "a" } }
            }
        })),
    )
    .await;
    assert_eq!(st_lbl, StatusCode::BAD_REQUEST);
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

    // Stored PDF includes /Info metadata and complete sections (no silent truncation)
    let artifact_pdf: Vec<u8> = shop
        .open_db()
        .query_row(
            "SELECT payload FROM day_close_artifacts WHERE tenant_id = 't' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let pdf_text = String::from_utf8_lossy(&artifact_pdf);
    assert!(pdf_text.contains("/Info 5 0 R"));
    assert!(pdf_text.contains("/Creator (Puntovivo)"));
    assert!(pdf_text.contains("/CreationDate (D:"));
    assert!(
        pdf_text.contains("Resumen de ventas") || pdf_text.contains("Sales summary"),
        "missing sales section in PDF"
    );
    assert!(
        pdf_text.contains("Propinas") || pdf_text.contains("Tips"),
        "missing tips line in PDF"
    );
    assert!(
        pdf_text.contains("Cargos por servicio") || pdf_text.contains("Service charges"),
        "missing service charges line in PDF"
    );
    assert!(
        pdf_text.contains("Confirmaciones por transferencia")
            || pdf_text.contains("Transfer confirmations"),
        "missing transfer confirmations section in PDF"
    );
    assert!(
        pdf_text.contains("Cobertura y preparaci") || pdf_text.contains("Coverage and readiness"),
        "missing readiness section in PDF"
    );
}

#[tokio::test]
async fn hybrid_proxy_delegates_day_close_push_and_fiscal_recovery() {
    use std::sync::{Arc, Mutex};

    let hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let hits_srv = Arc::clone(&hits);
    let mock_app = axum::Router::new().fallback(move |req: axum::http::Request<Body>| {
        let hits_inner = Arc::clone(&hits_srv);
        let path = req.uri().path().to_string();
        async move {
            hits_inner.lock().unwrap().push(path);
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "result": { "data": { "forwarded": true } } }).to_string(),
                ))
                .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let mut shop = Shop::new(
        "UPDATE tenants SET settings = json_set(COALESCE(settings, '{}'), '$.modules.companion', json('true')) WHERE id = 't';
         INSERT INTO users (id, tenant_id, email, name, role, password_hash, is_active, created_at, updated_at)
           VALUES ('owner2', 't', 'o2@t.co', 'Owner Two', 'admin', 'unused', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO push_subscriptions (id, tenant_id, user_id, endpoint, sealed_keys, language, session_version)
           VALUES ('ps-owner2', 't', 'owner2', 'https://push.example/owner2', 'sealed', 'es', 1);",
    );
    shop.config.upstream_fastify_url = Some(format!("http://{addr}"));
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // D3: fiscal retryDocument & retryIntent delegate to Fastify in hybrid mode
    let (st_rd, body_rd) = call_mutation(
        &app,
        &admin,
        "reports.fiscal.retryDocument",
        &json!({ "fiscalDocumentId": "fd-any" }),
        None,
    )
    .await;
    assert_eq!(st_rd, StatusCode::OK, "hybrid retryDocument: {body_rd}");
    assert_eq!(body_rd["result"]["data"]["forwarded"], json!(true));

    let (st_ri, body_ri) = call_mutation(
        &app,
        &admin,
        "reports.fiscal.retryIntent",
        &json!({ "intentId": "int-any" }),
        None,
    )
    .await;
    assert_eq!(st_ri, StatusCode::OK, "hybrid retryIntent: {body_ri}");
    assert_eq!(body_ri["result"]["data"]["forwarded"], json!(true));

    // D2: dayClose.signOff delegates to Fastify when another active admin/manager has push enabled
    let (st_dc, body_dc) = call_mutation(
        &app,
        &admin,
        "reports.dayClose.signOff",
        &json!({ "date": "2026-05-10", "attestationAccepted": true }),
        Some("op-hybrid-sign-1"),
    )
    .await;
    assert_eq!(st_dc, StatusCode::OK, "hybrid dayClose.signOff: {body_dc}");
    assert_eq!(body_dc["result"]["data"]["forwarded"], json!(true));

    let recorded = hits.lock().unwrap().clone();
    assert!(
        recorded
            .iter()
            .any(|p| p.contains("reports.fiscal.retryDocument"))
    );
    assert!(
        recorded
            .iter()
            .any(|p| p.contains("reports.fiscal.retryIntent"))
    );
    assert!(
        recorded
            .iter()
            .any(|p| p.contains("reports.dayClose.signOff"))
    );
    srv.abort();
}

// ============================================================================
// 5. Review regressions: auth guards, CSRF/email/password, RAII slot,
//    promotion quote precision & tax validation, LIKE escape, FNE standalone,
//    inventory cents rounding & sync outbox, reports role-before-validation.
// ============================================================================

#[tokio::test]
async fn setup_rejects_bad_csrf_email_short_password_and_sets_no_store_on_errors() {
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
    let setup_token = state
        .setup_token()
        .unwrap()
        .expect("fresh DB has setup token");
    let app = build_router(state.clone());

    // Arbitrary non-base64url CSRF pair must be rejected with Cache-Control: no-store
    let bad_csrf_req = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:3000")
        .header(header::COOKIE, "pv_csrf=x")
        .header("x-csrf-token", "x")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({
                "token": setup_token,
                "ownerName": "Laura",
                "email": "laura@example.co",
                "password": "abcd",
                "businessName": "Tienda",
                "siteName": "Principal",
                "countryCode": "CO",
                "presetId": "retail"
            })
            .to_string(),
        ))
        .unwrap();
    let bad_csrf_resp = app.clone().oneshot(bad_csrf_req).await.unwrap();
    assert_eq!(bad_csrf_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bad_csrf_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Get valid CSRF cookie from setupStatus
    let status_req = Request::get("/api/trpc/auth.setupStatus")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let status_resp = app.clone().oneshot(status_req).await.unwrap();
    assert_eq!(
        status_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let (cookie, csrf) = extract_cookies(&status_resp);

    // Invalid email rejected
    let bad_email_req = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:3000")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({
                "token": setup_token,
                "ownerName": "Laura",
                "email": "foo bar@example.co",
                "password": "abcd",
                "businessName": "Tienda",
                "siteName": "Principal",
                "countryCode": "CO",
                "presetId": "retail"
            })
            .to_string(),
        ))
        .unwrap();
    let bad_email_resp = app.clone().oneshot(bad_email_req).await.unwrap();
    assert_eq!(bad_email_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_email_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 3-char password rejected; 4-char password accepted (PASSWORD_MIN_LENGTH_FLOOR = 4)
    let short_pwd_req = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:3000")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({
                "token": setup_token,
                "ownerName": "Laura",
                "email": "laura@example.co",
                "password": "abc",
                "businessName": "Tienda",
                "siteName": "Principal",
                "countryCode": "CO",
                "presetId": "retail"
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(short_pwd_req).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // Dropping SetupHashingGuard without mark_completed releases the hashing lock
    {
        let guard = state
            .db
            .with_conn(|c| {
                state
                    .installation_setup
                    .begin_complete(c, &setup_token, "CO")
            })
            .expect("first begin_complete acquires slot");
        drop(guard);
    }

    let ok_req = Request::post("/api/trpc/auth.completeSetup")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://127.0.0.1:3000")
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({
                "token": setup_token,
                "ownerName": "Laura",
                "email": "laura@example.co",
                "password": "abcd",
                "businessName": "Tienda",
                "siteName": "Principal",
                "countryCode": "CO",
                "presetId": "retail"
            })
            .to_string(),
        ))
        .unwrap();
    let ok_resp = app.clone().oneshot(ok_req).await.unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn promotion_quote_precision_tax_guard_and_reports_role_before_validation() {
    let shop = Shop::new(
        "INSERT INTO promotions (
            id, tenant_id, name, status, rule_kind, discount_pct, discount_amount,
            min_quantity, priority, combinable, source, created_by, updated_by,
            created_at, updated_at
         ) VALUES (
            'promo-third', 't', '10k off 30k', 'active', 'fixed_amount', 1, 10000,
            1, 10, 1, 'manual', 'm', 'm', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 10000 off 30000 => 33.333333% (6 decimals), discount must be exact 10000.00 (not 9999.99)
    let (st_q, body_q) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
            "items": [{
                "productId": "p",
                "unitId": "un",
                "quantity": 1,
                "unitPrice": 30000
            }]
        })),
    )
    .await;
    assert_eq!(st_q, StatusCode::OK, "quote third: {body_q}");
    assert_eq!(
        body_q["result"]["data"]["promotionDiscountAmount"]
            .as_f64()
            .unwrap(),
        10000.0
    );

    // Inactive unit must fail with SALE_UNIT_INVALID
    shop.open_db()
        .execute("UPDATE units SET is_active = 0 WHERE id = 'un'", [])
        .unwrap();
    let (st_u, body_u) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
            "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000 }]
        })),
    )
    .await;
    assert_eq!(st_u, StatusCode::BAD_REQUEST, "inactive unit: {body_u}");
    assert_eq!(
        body_u["error"]["data"]["errorCode"],
        json!("SALE_UNIT_INVALID")
    );
    shop.open_db()
        .execute("UPDATE units SET is_active = 1 WHERE id = 'un'", [])
        .unwrap();

    // Unvalidated tax rate override rejected
    let (st_t, body_t) = call_query(
        &app,
        &admin,
        "sales.quotePromotions",
        Some(&json!({
            "mode": "fresh",
            "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000, "taxRate": 17 }]
        })),
    )
    .await;
    assert_eq!(st_t, StatusCode::BAD_REQUEST, "bad tax override: {body_t}");
    assert_eq!(
        body_t["error"]["data"]["errorCode"],
        json!("TAX_RATE_KIND_INVALID")
    );

    // All 5 report sub-routers enforce role BEFORE input validation (403, not 400)
    for proc_path in [
        "reports.diagnostics.preview",
        "reports.fiscal.getByCufe",
        "reports.accounting.vouchers",
        "reports.profit.margin",
        "reports.dayClose.preview",
    ] {
        let (st, _) = call_query(&app, &cashier, proc_path, Some(&json!({}))).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{proc_path} must return 403 before 400"
        );
    }
    for proc_path in [
        "reports.diagnostics.export",
        "reports.fiscal.retryDocument",
        "reports.fiscal.retryIntent",
        "reports.accounting.updateAccounts",
        "reports.accounting.rememberSite",
        "reports.dayClose.signOff",
    ] {
        let (st, _) = call_mutation(&app, &cashier, proc_path, &json!({}), None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{proc_path} must return 403 before 400"
        );
    }
}

#[tokio::test]
async fn inventory_like_escape_site_not_found_and_fne_standalone_conflict() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, tracks_stock, tracks_lots, min_stock, is_active, sell_by_fraction, fraction_step, fraction_minimum, created_at, updated_at)
           VALUES ('p_ab', 't', 'Item A_B', 'SKU-AB', 1, 0, 10, 1, 0, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
                  ('p_axb', 't', 'Item AXB', 'SKU-AXB', 1, 0, 10, 1, 0, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
                  ('p_ctrl', 't', 'Ctrl Med', 'SKU-CTRL', 1, 1, 0, 1, 0, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
                  ('p_lot', 't', 'Legacy Lot', 'SKU-LOT', 1, 1, 0, 1, 1, 0.5, 0.5, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, is_base)
           VALUES ('uxp_ab', 'p_ab', 'un', 1, 1), ('uxp_axb', 'p_axb', 'un', 1, 1), ('uxp_ctrl', 'p_ctrl', 'un', 1, 1), ('uxp_lot', 'p_lot', 'un', 1, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand, reserved, updated_at)
           VALUES ('ib_ab', 't', 's', 'p_ab', 0, 0, '2026-01-01T00:00:00.000Z'),
                  ('ib_axb', 't', 's', 'p_axb', 0, 0, '2026-01-01T00:00:00.000Z'),
                  ('ib_ctrl', 't', 's', 'p_ctrl', 1, 0, '2026-01-01T00:00:00.000Z'),
                  ('ib_lot', 't', 's', 'p_lot', 0, 0, '2026-01-01T00:00:00.000Z');
         INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, received_at, on_hand, unit_cost, carrying_value_cents, valuation_quantity, status, custody_version, created_at, updated_at)
           VALUES ('lot-ctrl', 't', 's', 'p_ctrl', 'L-CTRL', '2026-01-01T00:00:00.000Z', 1, 10, 1000, 1, 'active', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
                  ('lot-leg', 't', 's', 'p_lot', 'L-LEG', '2026-01-01T00:00:00.000Z', 0, 2.01, NULL, NULL, 'depleted', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO pharmacy_product_profiles (tenant_id, product_id, classification, created_at, updated_at)
           VALUES ('t', 'p_ctrl', 'controlled', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO fiscal_emission_intents (id, tenant_id, source, source_id, sale_id, kind, status, attempts, payload, last_error, requested_by_user_id, created_at, updated_at)
           VALUES ('int-cfg', 't', 'sale', 'sale-missing', 'sale-missing', 'invoice', 'retrying', 1, '{}', '{\"reason\":\"adapter_configuration_invalid\"}', 'm', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // Missing site returns NOT_FOUND (ensureTenantSite parity)
    let (st_nf, _) = call_query(
        &app,
        &admin,
        "inventory.listCountableProducts",
        Some(&json!({ "siteId": "other-tenant-site" })),
    )
    .await;
    assert_eq!(st_nf, StatusCode::NOT_FOUND);

    // LIKE wildcard escaping: search `A_B` must match only `Item A_B`, not `Item AXB`
    let (st_lk, body_lk) = call_query(
        &app,
        &admin,
        "inventory.listReplenishmentSuggestions",
        Some(&json!({ "siteId": "s", "search": "A_B" })),
    )
    .await;
    assert_eq!(st_lk, StatusCode::OK, "replenishment: {body_lk}");
    let items = body_lk["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["productId"], json!("p_ab"));

    // Controlled pharmacy lot count without active FNE auth fails cleanly in standalone (409, not 404)
    let (st_cr, body_cr) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["p_ctrl"], "notes": "ctrl test" }),
        Some("op-ctrl-create-1"),
    )
    .await;
    assert_eq!(st_cr, StatusCode::OK, "create ctrl: {body_cr}");
    let sid = body_cr["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ver = body_cr["result"]["data"]["version"].as_i64().unwrap();
    let line = &body_cr["result"]["data"]["lines"][0];
    let lid = line["id"].as_str().unwrap();
    let lver = line["version"].as_i64().unwrap();
    let code = line["identities"][0]["code"].as_str().unwrap();

    let (st_sv, body_sv) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": sid,
            "version": ver,
            "lines": [{
                "lineId": lid,
                "countedQuantity": 0,
                "version": lver,
                "identities": [{ "code": code, "quantity": 0 }]
            }]
        }),
        Some("op-ctrl-save-1"),
    )
    .await;
    assert_eq!(st_sv, StatusCode::OK, "save ctrl: {body_sv}");
    let ver = body_sv["result"]["data"]["version"].as_i64().unwrap();

    let (st_sub, body_sub) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": sid, "version": ver }),
        Some("op-ctrl-submit-1"),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "submit ctrl: {body_sub}");
    let ver = body_sub["result"]["data"]["version"].as_i64().unwrap();

    let (st_app, body_app) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": sid, "version": ver }),
        Some("op-ctrl-approve-1"),
    )
    .await;
    assert_eq!(st_app, StatusCode::CONFLICT, "approve ctrl: {body_app}");
    assert_eq!(
        body_app["error"]["data"]["errorCode"],
        json!("CONTROLLED_PHARMACY_FNE_REQUIRES_UPSTREAM")
    );

    // Non-blocked fiscal intent with `adapter_configuration_invalid` fails cleanly in standalone
    let (st_fi, body_fi) = call_mutation(
        &app,
        &admin,
        "reports.fiscal.retryIntent",
        &json!({ "intentId": "int-cfg" }),
        None,
    )
    .await;
    assert_eq!(st_fi, StatusCode::CONFLICT, "retryIntent cfg: {body_fi}");
    assert_eq!(
        body_fi["error"]["data"]["errorCode"],
        json!("FISCAL_INTENT_REARM_REQUIRES_UPSTREAM")
    );

    // Rediscovered depleted legacy lot (0.5 * 2.01 = 1.005) => quarantined, 101 cents, sync_outbox rows
    let (st_lcr, body_lcr) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["p_lot"], "notes": "legacy lot" }),
        Some("op-lot-create-1"),
    )
    .await;
    assert_eq!(st_lcr, StatusCode::OK, "create lot: {body_lcr}");
    let lsid = body_lcr["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let lver_s = body_lcr["result"]["data"]["version"].as_i64().unwrap();
    let lline = &body_lcr["result"]["data"]["lines"][0];
    let llid = lline["id"].as_str().unwrap();
    let llver = lline["version"].as_i64().unwrap();
    let lcode = lline["identities"][0]["code"].as_str().unwrap();

    let (st_lsv, body_lsv) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({
            "id": lsid,
            "version": lver_s,
            "lines": [{
                "lineId": llid,
                "countedQuantity": 0.5,
                "version": llver,
                "identities": [{ "code": lcode, "quantity": 0.5 }]
            }]
        }),
        Some("op-lot-save-1"),
    )
    .await;
    assert_eq!(st_lsv, StatusCode::OK, "save lot: {body_lsv}");
    let lver_s = body_lsv["result"]["data"]["version"].as_i64().unwrap();

    let (st_lsub, body_lsub) = call_mutation(
        &app,
        &admin,
        "inventory.submitCountSession",
        &json!({ "id": lsid, "version": lver_s }),
        Some("op-lot-submit-1"),
    )
    .await;
    assert_eq!(st_lsub, StatusCode::OK, "submit lot: {body_lsub}");
    let lver_s = body_lsub["result"]["data"]["version"].as_i64().unwrap();

    let (st_lapp, body_lapp) = call_mutation(
        &app,
        &admin,
        "inventory.approveCountSession",
        &json!({ "id": lsid, "version": lver_s }),
        Some("op-lot-approve-1"),
    )
    .await;
    assert_eq!(st_lapp, StatusCode::OK, "approve lot: {body_lapp}");

    {
        let c = shop.open_db();
        let (status, cents): (String, i64) = c
            .query_row(
                "SELECT status, carrying_value_cents FROM inventory_lots WHERE id = 'lot-leg'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "quarantined");
        assert_eq!(
            cents, 101,
            "0.5 * 2.01 (1.005) must round half-away-from-zero to 101 cents"
        );
        let ev_sync: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE tenant_id = 't' AND entity_type = 'inventory_lot_events' AND operation = 'create'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ev_sync, 1, "expected inventory_lot_events sync_outbox row");
        let id_sync: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM sync_outbox
                 WHERE tenant_id = 't'
                   AND entity_type = 'inventory_count_identities'
                   AND operation = 'update'
                   AND entity_id IN (SELECT id FROM inventory_count_identities WHERE source_id = 'lot-leg')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            id_sync, 2,
            "expected inventory_count_identities sync_outbox rows for save and approve"
        );
    }
}

// ============================================================================
// 6. Parity with the TypeScript cart checks, sync payloads, day close and first run
// ============================================================================

async fn quote_fresh(app: &Router, session: &AuthSession, items: Value) -> (StatusCode, Value) {
    call_query(
        app,
        session,
        "sales.quotePromotions",
        Some(&json!({ "mode": "fresh", "items": items })),
    )
    .await
}

fn cart_line(product_id: &str, quantity: f64) -> Value {
    json!({ "productId": product_id, "unitId": "un", "quantity": quantity, "unitPrice": 1000 })
}

#[tokio::test]
async fn fresh_quote_applies_the_checkout_cart_checks() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, is_active, tracks_stock,
                               tracks_serials, sell_by_fraction, fraction_step, fraction_minimum)
           VALUES ('off', 't', 'Off', 'OFF', 1000, 0, 1, 0, 0, NULL, NULL),
                  ('svc', 't', 'Service', 'SVC', 1000, 1, 0, 0, 0, NULL, NULL),
                  ('ser', 't', 'Serial', 'SER', 1000, 1, 1, 1, 0, NULL, NULL),
                  ('nop', 't', 'No policy', 'NOP', 1000, 1, 1, 0, 1, NULL, NULL),
                  ('fra', 't', 'Fraction', 'FRA', 1000, 1, 1, 0, 1, 0.25, 0.5);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           SELECT 'ux-' || id, id, 'un', 1, 1000, 1 FROM products WHERE id != 'p';
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
           VALUES ('b-ser', 't', 's', 'ser', 5), ('b-fra', 't', 's', 'fra', 5);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    let mut with_serial = cart_line("p", 1.0);
    with_serial["serialIds"] = json!(["sn-1"]);
    let mut repeated_serial = cart_line("ser", 2.0);
    repeated_serial["serialIds"] = json!(["sn-1", "sn-1"]);
    let bad = StatusCode::BAD_REQUEST;
    for (items, status, code) in [
        (
            json!([cart_line("ghost", 1.0)]),
            StatusCode::NOT_FOUND,
            "SALE_PRODUCT_INVALID",
        ),
        (
            json!([cart_line("off", 1.0)]),
            StatusCode::NOT_FOUND,
            "SALE_PRODUCT_INVALID",
        ),
        (json!([cart_line("p", 1.5)]), bad, "SALE_QUANTITY_NOT_WHOLE"),
        (
            json!([cart_line("nop", 1.0)]),
            bad,
            "SALE_FRACTION_POLICY_MISSING",
        ),
        (
            json!([cart_line("fra", 0.25)]),
            bad,
            "SALE_QUANTITY_BELOW_MINIMUM",
        ),
        (
            json!([cart_line("fra", 0.6)]),
            bad,
            "SALE_QUANTITY_NOT_ALIGNED",
        ),
        (
            json!([with_serial]),
            bad,
            "PRODUCT_SERIAL_SELECTION_NOT_ALLOWED",
        ),
        (
            json!([cart_line("ser", 1.0)]),
            bad,
            "PRODUCT_SERIAL_SELECTION_REQUIRED",
        ),
        (
            json!([repeated_serial]),
            bad,
            "PRODUCT_SERIAL_SELECTION_REQUIRED",
        ),
        // Two lines of one product cannot jointly oversell its ten units.
        (
            json!([cart_line("p", 6.0), cart_line("p", 6.0)]),
            StatusCode::CONFLICT,
            "SALE_INSUFFICIENT_STOCK",
        ),
    ] {
        let (st, body) = quote_fresh(&app, &admin, items).await;
        assert_eq!(
            (st, &body["error"]["data"]["errorCode"]),
            (status, &json!(code)),
            "{body}"
        );
    }

    let (st, body) = quote_fresh(
        &app,
        &admin,
        json!([cart_line("p", 10.0), cart_line("svc", 50.0)]),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn fresh_quote_accepts_the_unrounded_catalog_rate_of_a_multi_tax_product() {
    let shop = Shop::new(
        "INSERT INTO product_tax_components
           (id, tenant_id, product_id, component_key, tax_kind, tax_rate, position)
           VALUES ('c1', 't', 'p', 'state', 'iva', 6.25, 0),
                  ('c2', 't', 'p', 'city', 'inc', 2.625, 1);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    let mut line = cart_line("p", 1.0);
    line["taxRate"] = json!(8.875);
    let (st, body) = quote_fresh(&app, &admin, json!([line])).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    line["taxRate"] = json!(8.88);
    let (_, body) = quote_fresh(&app, &admin, json!([line])).await;
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("TAX_COMPONENTS_INVALID")
    );
}

fn camel_case(column: &str) -> String {
    let mut parts = column.split('_');
    let mut out = parts.next().unwrap().to_string();
    for part in parts {
        out.push_str(&part[..1].to_uppercase());
        out.push_str(&part[1..]);
    }
    out
}

#[tokio::test]
async fn count_of_lots_and_serials_enqueues_complete_rows() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, tracks_lots, tracks_serials)
           VALUES ('lot', 't', 'Lot', 'LOT', 1000, 1, 0), ('ser', 't', 'Serial', 'SER', 1000, 0, 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('ux-lot', 'lot', 'un', 1, 1000, 1), ('ux-ser', 'ser', 'un', 1, 1000, 1);
         INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost)
           VALUES ('l1', 't', 's', 'lot', 'L-1', 5, 10);
         INSERT INTO product_serials (id, tenant_id, current_site_id, product_id, serial_number, unit_cost)
           VALUES ('sn1', 't', 's', 'ser', 'SN-1', 10), ('sn2', 't', 's', 'ser', 'SN-2', 10);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
           VALUES ('b-lot', 't', 's', 'lot', 5), ('b-ser', 't', 's', 'ser', 2);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    let (st, session) = call_mutation(
        &app,
        &admin,
        "inventory.createCountSession",
        &json!({ "siteId": "s", "productIds": ["lot", "ser"] }),
        Some("op-identity-create"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{session}");
    let session = &session["result"]["data"];
    let lines: Vec<Value> = session["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let identities = if line["productId"] == json!("lot") {
                json!([{ "code": "L-1", "quantity": 3 }])
            } else {
                json!([{ "code": "SN-1", "quantity": 1 }])
            };
            let counted = if line["productId"] == json!("lot") {
                3
            } else {
                1
            };
            json!({
                "lineId": line["id"], "version": line["version"],
                "countedQuantity": counted, "identities": identities,
            })
        })
        .collect();
    let (st, saved) = call_mutation(
        &app,
        &admin,
        "inventory.saveCountSession",
        &json!({ "id": session["id"], "version": session["version"], "lines": lines }),
        Some("op-identity-save"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    let mut version = saved["result"]["data"]["version"].clone();
    for (path, op) in [
        ("inventory.submitCountSession", "op-identity-submit"),
        ("inventory.approveCountSession", "op-identity-approve"),
    ] {
        let input = json!({ "id": session["id"], "version": version });
        let (st, body) = call_mutation(&app, &admin, path, &input, Some(op)).await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
        version = body["result"]["data"]["version"].clone();
    }

    let conn = shop.open_db();
    for (table, id, expected) in [
        ("inventory_count_identities", None, 5),
        ("inventory_lots", Some("l1"), 1),
        ("product_serials", Some("sn2"), 1),
    ] {
        let columns: Vec<String> = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let payloads: Vec<(String, String)> = conn
            .prepare(
                "SELECT entity_id, payload FROM sync_outbox
                 WHERE entity_type = ?1 AND operation = 'update' AND (?2 IS NULL OR entity_id = ?2)",
            )
            .unwrap()
            .query_map(rusqlite::params![table, id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(payloads.len(), expected, "{table}");
        for (entity_id, payload) in payloads {
            let payload: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(payload["id"], json!(entity_id), "{table}");
            for column in &columns {
                assert!(
                    payload.get(camel_case(column)).is_some(),
                    "{table} payload lacks {column}: {payload}"
                );
            }
        }
    }
}

const CLOSED_DRAWER: &str = "UPDATE cash_sessions
     SET status = 'closed', closed_at = '2026-05-10T22:00:00.000Z',
         expected_balance = 0, actual_count = 0, over_short = 0
     WHERE id = 'cs';";

#[tokio::test]
async fn day_close_is_blocked_by_a_draft_parked_again_after_carry_over() {
    let shop = Shop::new(&format!(
        "{CLOSED_DRAWER}
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            created_at, suspended_at, carried_over_at)
           VALUES ('parked', 't', 'cs', 'V-1', 'draft', 'u', '2026-05-10T15:00:00.000Z',
                   '2026-05-10T23:00:00.000Z', '2026-05-10T16:00:00.000Z');"
    ));
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let day = json!({ "date": "2026-05-10" });

    let (_, preview) = call_query(&app, &admin, "reports.dayClose.preview", Some(&day)).await;
    assert_eq!(
        preview["result"]["data"]["readiness"]["blockers"],
        json!(["unresolved_drafts"]),
        "{preview}"
    );
    let sign = json!({ "date": "2026-05-10", "attestationAccepted": true });
    let (st, body) = call_mutation(
        &app,
        &admin,
        "reports.dayClose.signOff",
        &sign,
        Some("op-parked-1"),
    )
    .await;
    assert_ne!(st, StatusCode::OK, "{body}");

    // Carried over after the last park: the day can close.
    shop.open_db()
        .execute(
            "UPDATE sales SET carried_over_at = '2026-05-10T23:30:00.000Z' WHERE id = 'parked'",
            [],
        )
        .unwrap();
    let (st, body) = call_mutation(
        &app,
        &admin,
        "reports.dayClose.signOff",
        &sign,
        Some("op-parked-2"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn day_close_audits_the_most_severe_anomaly_of_the_day() {
    let shop = Shop::new(&format!(
        "{CLOSED_DRAWER}
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 77)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by, created_at)
         SELECT 'a' || i, 't', 'cs', 'A-' || i, 'completed', 'u',
                CASE WHEN i < 60 THEN strftime('%Y-%m-%dT%H:00:00.000Z', '2026-04-20', '+' || i || ' hours')
                     WHEN i < 66 THEN '2026-05-10T13:00:00.000Z'
                     ELSE '2026-05-10T18:00:00.000Z' END
         FROM n;"
    ));
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let (st, body) = call_query(
        &app,
        &admin,
        "reports.dayClose.preview",
        Some(&json!({ "date": "2026-05-10" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let anomalies = &body["result"]["data"]["anomalies"];
    assert_eq!(
        (&anomalies["high"], &anomalies["medium"]),
        (&json!(1), &json!(1))
    );

    let severities: Vec<String> = shop
        .open_db()
        .prepare(
            "SELECT json_extract(metadata, '$.severity') FROM audit_logs
             WHERE action = 'ai.anomaly.detected'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(severities, ["high"]);
}

#[tokio::test]
async fn setup_status_defers_to_fastify_until_the_installation_is_settled() {
    let mock = axum::Router::new()
        .fallback(|| async { axum::Json(json!({ "result": { "data": { "forwarded": true } } })) });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await });
    let status = |shop: &Shop| {
        let app = shop.router();
        async move {
            let request = Request::get("/api/trpc/auth.setupStatus")
                .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                .body(Body::empty())
                .unwrap();
            body_json(app.oneshot(request).await.unwrap()).await["result"]["data"].clone()
        }
    };

    // Fastify has not migrated this database yet.
    let mut empty = Shop::from_conn(&Connection::open_in_memory().unwrap());
    empty.config.upstream_fastify_url = Some(upstream.clone());
    assert_eq!(status(&empty).await, json!({ "forwarded": true }));

    let mut settled = Shop::new("");
    settled.config.upstream_fastify_url = Some(upstream);
    assert_eq!(
        status(&settled).await,
        json!({ "required": false, "countries": [] })
    );
    server.abort();
}

/// Everything the binary prints until it reports that it listens.
fn startup_output(shop: &Shop, upstream: Option<&str>) -> String {
    use std::io::{BufRead, BufReader};
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_pv-trpc"));
    command
        .env("PUNTOVIVO_RS_PORT", "0")
        .env("PUNTOVIVO_DB_PATH", &shop.config.db_path)
        .env("RUST_LOG", "info")
        .env_remove("PUNTOVIVO_FASTIFY_UPSTREAM")
        .stdout(std::process::Stdio::piped());
    if let Some(url) = upstream {
        command.env("PUNTOVIVO_FASTIFY_UPSTREAM", url);
    }
    let mut child = command.spawn().unwrap();
    let mut output = String::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        output.push_str(&line);
        output.push('\n');
        if line.contains("front-door listening") {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    output
}

#[test]
fn standalone_startup_prints_the_installation_code() {
    let pending = Shop::from_conn(&migrated_db());
    let output = startup_output(&pending, None);
    let code = output
        .split_once("Installation code: ")
        .map(|(_, rest)| rest.lines().next().unwrap().trim())
        .unwrap_or_else(|| panic!("no installation code: {output}"));
    assert_eq!(code.len(), 64);

    // Behind Fastify only Fastify's code works, and a settled shop has none.
    let hybrid = startup_output(&pending, Some("http://127.0.0.1:9"));
    let settled = startup_output(&Shop::new(""), None);
    assert!(!hybrid.contains("Installation code"));
    assert!(!settled.contains("Installation code"));
}
