//! End-to-end HTTP contract tests for native Rust `products.create` and
//! `products.update` with `upstream_fastify_url = None` (fallback impossible).
//!
//! Covers Zod-compatible validation errors, full pharmacy + multi-tax +
//! multi-unit + multi-provider + returnable-container creates/updates,
//! FTS5 indexing, lot/serial/pharmacy/variant-parent/bundle transition guards,
//! stored invalid unit domain errors, stock & cost-rebase valuation,
//! optimistic concurrency `STALE_VERSION`, and tenant isolation.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use common::seeded_shop;
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup, params};
use serde_json::{Value, json};
use support::{AuthSession, LOCAL, PASSWORD, body_json, login_with_device, server_config};
use tempfile::TempDir;
use tower::ServiceExt;

struct Shop {
    _dir: TempDir,
    db_path: String,
    config: ServerConfig,
}

impl Shop {
    fn new(extra_sql: &str) -> Self {
        static HASH: OnceLock<String> = OnceLock::new();
        let hash = HASH.get_or_init(|| security::hash_password_blocking(PASSWORD).unwrap());
        let conn = seeded_shop();
        conn.execute("UPDATE users SET password_hash = ?1", [hash])
            .unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('mgr', 't', 'mgr@t.co', 'Manager One', '{hash}', 'manager'),
                    ('adm', 't', 'adm@t.co', 'Admin One', '{hash}', 'admin');
             INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active)
             VALUES ('vat_iva19', 't', 'IVA 19%', 19, 'iva', 1),
                    ('vat_inc8', 't', 'INC 8%', 8, 'inc', 1),
                    ('vat_inactive', 't', 'Old VAT', 5, 'iva', 0);
             INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
             VALUES ('u_box', 't', 'Caja', 'CAJ', 1),
                    ('u_inactive', 't', 'Vieja', 'OLD', 0);
             INSERT INTO providers (id, tenant_id, name, is_active)
             VALUES ('prov1', 't', 'FarmaLab', 1),
                    ('prov2', 't', 'Distribuidora Sur', 1),
                    ('prov_inactive', 't', 'Inactive Prov', 0);
             INSERT INTO categories (id, tenant_id, name)
             VALUES ('cat1', 't', 'Medicamentos');
             INSERT INTO locations (id, tenant_id, code, name, is_active)
             VALUES ('loc1', 't', 'A1', 'Estante A1', 1);
             INSERT INTO tenants (id, name, slug) VALUES ('t2', 'Other Shop', 'other');
             INSERT INTO companies (id, tenant_id, name, tax_id) VALUES ('c2', 't2', 'Other Co', '900000002');
             INSERT INTO sites (id, tenant_id, company_id, name, is_active)
             VALUES ('s2', 't2', 'c2', 'Other Site', 1);
             INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('adm2', 't2', 'adm2@t2.co', 'Admin Two', '{hash}', 'admin');
             {extra_sql}"
        ))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("products_write.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
        let db_path = path.to_string_lossy().into_owned();
        let config = ServerConfig {
            upstream_fastify_url: None,
            audit_anchor_key: Some("test-audit-anchor-secret-32bytes!".to_string()),
            ..server_config(&path)
        };
        Self {
            _dir: dir,
            db_path,
            config,
        }
    }

    fn router(&self) -> Router {
        build_router(AppState::open(self.config.clone()).unwrap())
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.db_path).unwrap()
    }
}

async fn call_query(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: Option<&Value>,
) -> (StatusCode, Value) {
    let uri = match input {
        Some(v) => {
            let raw = v.to_string();
            let encoded =
                percent_encoding::utf8_percent_encode(&raw, percent_encoding::NON_ALPHANUMERIC);
            format!("/api/trpc/{path}?input={encoded}")
        }
        None => format!("/api/trpc/{path}"),
    };
    let req = Request::get(&uri)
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
) -> (StatusCode, Value) {
    let req = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

#[tokio::test]
async fn create_and_update_return_zod_compatible_validation_errors_natively() {
    let shop = Shop::new("");
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Empty name
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({ "name": "", "sku": "SKU-1", "price": 1000 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["code"], "BAD_REQUEST");
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["name"].is_array());

    // Blocked imageUrl scheme
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Bad Image",
            "sku": "SKU-IMG",
            "price": 1000,
            "imageUrl": " JavaScript:alert(1)"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["imageUrl"].is_array());

    // Negative price & taxRate > 100
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({ "name": "Neg", "sku": "SKU-NEG", "price": -10 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["price"].is_array());

    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({ "name": "Tax", "sku": "SKU-TAX", "price": 100, "taxRate": 120 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["taxRate"].is_array());

    // Strict pharmacy unknown field rejected
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Pharm Strict",
            "sku": "SKU-PS",
            "tracksLots": true,
            "pharmacy": { "classification": "otc", "bogusField": 123 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["code"], "BAD_REQUEST");

    // Pharmacy invalid date & dosesPerPack out of range
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Pharm Date",
            "sku": "SKU-PD",
            "tracksLots": true,
            "pharmacy": { "classification": "otc", "registrationExpiresAt": "2026-02-30" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["pharmacy"].is_array());

    // Duplicate providerAssignments
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Dup Prov",
            "sku": "SKU-DP",
            "providerAssignments": [{ "providerId": "prov1" }, { "providerId": "prov1" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["providerAssignments"].is_array());

    // Duplicate taxComponents
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Dup Tax",
            "sku": "SKU-DT",
            "taxComponents": [{ "vatRateId": "vat_iva19" }, { "vatRateId": "vat_iva19" }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["taxComponents"].is_array());

    // Service item with opening stock / lot tracking
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Svc",
            "sku": "SKU-SVC",
            "tracksStock": false,
            "tracksLots": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["tracksStock"].is_array());

    // Non-nullable field explicitly null on update
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "p", "version": 0, "price": null }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["price"].is_array());

    // Negative margin on update
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "p", "version": 0, "marginPercent1": -5 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"]["fieldErrors"]["marginPercent1"].is_array());
}

#[tokio::test]
async fn pharmacy_multi_tax_multi_unit_provider_returnable_full_lifecycle_and_locks() {
    let shop = Shop::new("");
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Pharmacy without tracksLots is rejected with domain code
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Amoxicilina 500mg",
            "sku": "AMOX-BAD",
            "price": 12000,
            "tracksLots": false,
            "pharmacy": { "classification": "prescription" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PHARMACY_PRODUCT_LOT_TRACKING_REQUIRED"
    );

    // Full complex create: pharmacy + tracksLots + multi-tax (IVA 19 + INC 8)
    // + multi-unit with packaging barcode + multi-provider + returnable container
    let (status, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Amoxicilina 500mg",
            "sku": "AMOX-500",
            "categoryId": "cat1",
            "locationId": "loc1",
            "price": 12000,
            "price2": 11000,
            "cost": 7000,
            "barcode": "7701234567897",
            "tracksLots": true,
            "isReturnableContainer": true,
            "returnableDepositAmount": 1500.556,
            "taxComponents": [
                { "vatRateId": "vat_iva19" },
                { "vatRateId": "vat_inc8" }
            ],
            "unitAssignments": [
                {
                    "unitId": "un",
                    "equivalence": 1,
                    "price": 12000,
                    "price2": 11000,
                    "price3": 0,
                    "isBase": true
                },
                {
                    "unitId": "u_box",
                    "equivalence": 12,
                    "price": 135000,
                    "price2": 128000,
                    "price3": 0,
                    "isBase": false,
                    "barcode": "96385074"
                }
            ],
            "providerId": "prov2",
            "providerAssignments": [
                { "providerId": "prov1" },
                { "providerId": "prov2" }
            ],
            "pharmacy": {
                "activeIngredient": "  Amoxicilina Trihidrato  ",
                "genericName": "Amoxicilina",
                "concentration": "500 mg",
                "dosageForm": "Capsula",
                "administrationRoute": "Oral",
                "presentation": "Caja x 30",
                "dosesPerPack": 30,
                "cumCode": "19982341-01",
                "manufacturer": "Genfar",
                "sanitaryRegistration": " invima  2024m-0001234 ",
                "registrationExpiresAt": "2028-12-31",
                "classification": "prescription",
                "storageConditions": "Mantener refrigerado",
                "requiresColdChain": true
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {body}");
    let created = &body["result"]["data"];
    let prod_id = created["id"].as_str().unwrap().to_string();

    assert_eq!(created["tracksLots"], true);
    assert_eq!(created["isReturnableContainer"], true);
    assert_eq!(created["returnableDepositAmount"], 1500.56);
    assert_eq!(created["taxRate"], 27.0);
    assert_eq!(created["taxKind"], "iva");
    assert_eq!(created["vatRateId"], "vat_iva19");
    assert_eq!(created["taxComponents"].as_array().unwrap().len(), 2);
    assert_eq!(created["unitAssignments"].as_array().unwrap().len(), 2);
    assert_eq!(created["providerId"], "prov2");
    assert_eq!(created["providerAssignments"].as_array().unwrap().len(), 2);
    assert_eq!(
        created["pharmacy"]["activeIngredient"],
        "Amoxicilina Trihidrato"
    );
    assert_eq!(created["pharmacy"]["dosesPerPack"], 30);
    assert_eq!(created["pharmacy"]["cumCode"], "19982341-01");
    assert_eq!(created["pharmacy"]["classification"], "prescription");
    assert_eq!(created["pharmacy"]["requiresColdChain"], true);

    // Verify sanitary_registration_normalized & local_only sync outbox
    {
        let db = shop.open_db();
        let norm: String = db
            .query_row(
                "SELECT sanitary_registration_normalized FROM pharmacy_product_profiles WHERE product_id = ?1",
                params![prod_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(norm, "INVIMA 2024M-0001234");

        let prod_sync_status: String = db
            .query_row(
                "SELECT status FROM sync_outbox WHERE entity_type = 'products' AND entity_id = ?1",
                params![prod_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prod_sync_status, "local_only");

        let pharm_sync_status: String = db
            .query_row(
                "SELECT status FROM sync_outbox WHERE entity_type = 'pharmacy_product_profiles' AND entity_id = ?1",
                params![prod_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pharm_sync_status, "local_only");
    }

    // Verify FTS5 indexes pharmacy active_ingredient
    let (s_status, s_body) = call_query(
        &app,
        &mgr,
        "products.search",
        Some(&json!({ "q": "Trihidrato", "pharmacyOnly": true })),
    )
    .await;
    assert_eq!(s_status, StatusCode::OK, "search failed: {s_body}");
    let items = s_body["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], prod_id);

    // Duplicate packaging barcode on another active product is rejected
    let (dup_st, dup_body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Other Product",
            "sku": "OTHER-BC",
            "price": 5000,
            "barcode": "96385074"
        }),
    )
    .await;
    assert_eq!(dup_st, StatusCode::CONFLICT);
    assert_eq!(
        dup_body["error"]["data"]["errorCode"],
        "PRODUCT_BARCODE_CONFLICT"
    );

    // Seed lot history + on_hand balance to exercise pharmacy lock guards
    {
        let db = shop.open_db();
        db.execute_batch(&format!(
            "INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand, reserved)
             VALUES ('bal_amox', 't', 's', '{prod_id}', 10, 0);
             INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost, status)
             VALUES ('lot_amox', 't', 's', '{prod_id}', 'L-001', 10, 7000, 'active');"
        ))
        .unwrap();
    }

    // 1) Relaxing classification while in stock -> PHARMACY_PRODUCT_PROFILE_LOCKED
    let (st, err) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "pharmacy": {
                "classification": "otc",
                "requiresColdChain": true,
                "sanitaryRegistration": "INVIMA 2024M-0001234"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        err["error"]["data"]["errorCode"],
        "PHARMACY_PRODUCT_PROFILE_LOCKED"
    );
    assert_eq!(
        err["error"]["data"]["errorDetails"]["reason"],
        "classification_in_use"
    );

    // 2) Removing cold chain while in stock -> cold_chain_in_use
    let (st, err) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "pharmacy": {
                "classification": "prescription",
                "requiresColdChain": false,
                "sanitaryRegistration": "INVIMA 2024M-0001234"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        err["error"]["data"]["errorDetails"]["reason"],
        "cold_chain_in_use"
    );

    // 3) Changing sanitary registration with lot history -> sanitary_registration_has_lot_history
    let (st, err) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "pharmacy": {
                "classification": "prescription",
                "requiresColdChain": true,
                "sanitaryRegistration": "INVIMA 2025M-9999999"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        err["error"]["data"]["errorDetails"]["reason"],
        "sanitary_registration_has_lot_history"
    );

    // 4) Disabling tracksLots while lot has active stock -> PRODUCT_LOT_TRACKING_HAS_ACTIVE_LOTS
    let (st, err) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "tracksLots": false
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        err["error"]["data"]["errorCode"],
        "PHARMACY_PRODUCT_LOT_TRACKING_REQUIRED"
    );

    // 5) Direct stock edit on lot-tracked product -> PRODUCT_LOT_TRACKING_STOCK_MANAGED
    let (st, err) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "stock": 20
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        err["error"]["data"]["errorCode"],
        "PRODUCT_LOT_TRACKING_STOCK_MANAGED"
    );

    // 6) Tightening classification (prescription -> controlled) + formatting-only registration update + clearing returnable succeeds!
    let (st, ok_body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": prod_id,
            "version": 0,
            "isReturnableContainer": false,
            "taxComponents": [{ "vatRateId": "vat_iva19" }],
            "providerAssignments": [{ "providerId": "prov1" }],
            "pharmacy": {
                "activeIngredient": "Amoxicilina Trihidrato",
                "genericName": "Amoxicilina",
                "concentration": "500 mg",
                "dosageForm": "Capsula",
                "administrationRoute": "Oral",
                "presentation": "Caja x 30",
                "dosesPerPack": 30,
                "cumCode": "19982341-01",
                "manufacturer": "Genfar",
                "sanitaryRegistration": "INVIMA 2024M-0001234",
                "registrationExpiresAt": "2028-12-31",
                "classification": "controlled",
                "storageConditions": "2C a 8C",
                "requiresColdChain": true
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update failed: {ok_body}");
    let updated = &ok_body["result"]["data"];
    assert_eq!(updated["version"], 1);
    assert_eq!(updated["isReturnableContainer"], false);
    assert_eq!(updated["returnableDepositAmount"], 0.0);
    assert_eq!(updated["taxRate"], 19.0);
    assert_eq!(updated["taxComponents"].as_array().unwrap().len(), 1);
    assert_eq!(updated["providerId"], "prov1");
    assert_eq!(updated["providerAssignments"].as_array().unwrap().len(), 1);
    assert_eq!(updated["pharmacy"]["classification"], "controlled");
}

#[tokio::test]
async fn serial_tracking_creation_and_transition_guards() {
    let shop = Shop::new("");
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Opening stock with tracksSerials -> PRODUCT_SERIAL_TRACKING_REQUIRES_ZERO_STOCK
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "iPhone 16",
            "sku": "IPH-16-BAD1",
            "price": 4500000,
            "tracksSerials": true,
            "stock": 2
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_TRACKING_REQUIRES_ZERO_STOCK"
    );

    // Serial + fractional -> PRODUCT_SERIAL_TRACKING_CONFLICT
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "iPhone 16",
            "sku": "IPH-16-BAD2",
            "price": 4500000,
            "tracksSerials": true,
            "sellByFraction": true,
            "fractionStep": 0.5,
            "fractionMinimum": 0.5
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_TRACKING_CONFLICT"
    );

    // Serial + non-1 unit equivalence -> PRODUCT_SERIAL_UNIT_EQUIVALENCE_REQUIRED
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "iPhone 16",
            "sku": "IPH-16-BAD3",
            "price": 4500000,
            "tracksSerials": true,
            "unitAssignments": [
                { "unitId": "un", "equivalence": 1, "price": 4500000, "isBase": true },
                { "unitId": "u_box", "equivalence": 5, "price": 22000000, "isBase": false }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_UNIT_EQUIVALENCE_REQUIRED"
    );

    // Valid serialized product creation
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "iPhone 16",
            "sku": "IPH-16-OK",
            "price": 4500000,
            "cost": 3800000,
            "tracksSerials": true
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "serial create failed: {body}");
    let serial_prod_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["result"]["data"]["tracksSerials"], true);

    // Updating stock directly on serialized product -> PRODUCT_SERIAL_TRACKING_STOCK_MANAGED
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": serial_prod_id,
            "version": 0,
            "stock": 5
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_TRACKING_STOCK_MANAGED"
    );

    // Record a serial identity, then verify disabling tracksSerials fails with PRODUCT_SERIAL_TRACKING_HAS_SERIALS
    {
        let db = shop.open_db();
        db.execute(
            "INSERT INTO product_serials (id, tenant_id, product_id, current_site_id, serial_number, status)
             VALUES ('ser1', 't', ?1, 's', 'SN-0001', 'in_stock')",
            params![serial_prod_id],
        )
        .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": serial_prod_id,
            "version": 0,
            "tracksSerials": false
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_TRACKING_HAS_SERIALS"
    );
}

#[tokio::test]
async fn stored_invalid_units_return_domain_errors_instead_of_fallback() {
    let shop = Shop::new(
        "INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base, barcode)
         VALUES ('uxp_box', 'p', 'u_box', 12, 9000, 0, 'BOX-999');",
    );
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // 1) Updating product barcode to match an existing non-base packaging barcode
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": "p",
            "version": 0,
            "barcode": "BOX-999"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["error"]["data"]["code"], "CONFLICT");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("packaging barcode")
    );

    // 2) Corrupt stored units to have an inactive unit -> returns BAD_REQUEST domain error
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE unit_x_product SET unit_id = 'u_inactive' WHERE id = 'uxp_box'",
            [],
        )
        .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": "p",
            "version": 0,
            "name": "Renamed"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not found or is inactive")
    );
}

#[tokio::test]
async fn stock_and_cost_rebase_update_and_variant_parent_guard() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, cost, initial_cost, catalog_type, is_active, tracks_stock)
         VALUES ('vp1', 't', 'Camisa Parent', 'CAM-P', 50000, 20000, 20000, 'variant_parent', 0, 1);",
    );
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Variant parent cannot be activated or hold stock
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "vp1", "version": 0, "isActive": true }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_VARIANT_PARENT_NOT_SELLABLE"
    );

    // Standard product `p` starts with on_hand = 10 at site `s` (from seeded_shop).
    // Update both cost (revaluation) and stock (delta +5 -> 15) atomically!
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": "p",
            "version": 0,
            "cost": 600,
            "initialCost": 550,
            "stock": 15,
            "sellByFraction": true,
            "fractionStep": 0.25,
            "fractionMinimum": 0.5
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cost/stock update failed: {body}");
    let updated = &body["result"]["data"];
    assert_eq!(updated["version"], 1);
    assert_eq!(updated["cost"], 600.0);
    assert_eq!(updated["initialCost"], 550.0);
    assert_eq!(updated["stock"], 15.0);
    assert_eq!(updated["sellByFraction"], true);
    assert_eq!(updated["fractionStep"], 0.25);
    assert_eq!(updated["fractionMinimum"], 0.5);

    // Verify valuation pool & audit logs (inventory.revalue + inventory.adjust_stock + product.update)
    let db = shop.open_db();
    let (inv_cents, cogs_cents, val_qty): (i64, i64, f64) = db
        .query_row(
            "SELECT inventory_value_cents, cogs_value_cents, valuation_quantity FROM products WHERE id = 'p'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(val_qty, 15.0);
    assert_eq!(inv_cents, 15 * 550 * 100);
    assert_eq!(cogs_cents, 15 * 600 * 100);

    let revalue_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE resource_id = 'p' AND action = 'inventory.revalue'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(revalue_count, 1);

    let adjust_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE resource_id = 'p' AND action = 'inventory.adjust_stock'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(adjust_count, 1);
}

#[tokio::test]
async fn optimistic_concurrency_and_tenant_isolation() {
    let shop = Shop::new("");
    let app = shop.router();
    let mgr_t1 = login_with_device(&app, "mgr@t.co").await;
    let adm_t2 = login_with_device(&app, "adm2@t2.co").await;

    // First update advances version 0 -> 1
    let (st, body) = call_mutation(
        &app,
        &mgr_t1,
        "products.update",
        &json!({ "id": "p", "version": 0, "name": "Updated Once" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "first update failed: {body}");
    assert_eq!(body["result"]["data"]["version"], 1);

    // Stale version 0 -> CONFLICT STALE_VERSION
    let (st, body) = call_mutation(
        &app,
        &mgr_t1,
        "products.update",
        &json!({ "id": "p", "version": 0, "name": "Stale Write" }),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(body["error"]["data"]["errorCode"], "STALE_VERSION");
    assert_eq!(body["error"]["data"]["errorDetails"]["expectedVersion"], 0);

    // Tenant isolation: tenant t2 cannot update tenant t's product `p`
    let (st, body) = call_mutation(
        &app,
        &adm_t2,
        "products.update",
        &json!({ "id": "p", "version": 1, "name": "Cross Tenant Hack" }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["data"]["code"], "NOT_FOUND");

    // Tenant isolation: tenant t2 cannot create a product referencing tenant t's category/vat_rate/provider
    let (st, _) = call_mutation(
        &app,
        &adm_t2,
        "products.create",
        &json!({
            "name": "Cross Cat",
            "sku": "T2-CAT",
            "categoryId": "cat1"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, body) = call_mutation(
        &app,
        &adm_t2,
        "products.create",
        &json!({
            "name": "Cross Tax",
            "sku": "T2-TAX",
            "taxComponents": [{ "vatRateId": "vat_iva19" }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["errorCode"], "TAX_COMPONENTS_INVALID");

    let (st, _) = call_mutation(
        &app,
        &adm_t2,
        "products.create",
        &json!({
            "name": "Cross Prov",
            "sku": "T2-PROV",
            "providerAssignments": [{ "providerId": "prov1" }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unknown_nullable_fields_stripped_and_envelope_ignored_on_non_critical_writes() {
    let shop = Shop::new("");
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Unknown top-level keys with null values (e.g. spreading a read model) are stripped like Zod.
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Stripped Nulls Product",
            "sku": "STRIP-01",
            "price": 1500,
            "categoryName": null,
            "siteStock": null,
            "variantParentId": null
        }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "create with unknown nulls failed: {body}"
    );
    let created_id = body["result"]["data"]["id"].as_str().unwrap().to_string();

    // Known non-nullable fields with null must still return 400 BAD_REQUEST + zodError.
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.create",
        &json!({
            "name": "Null Price",
            "sku": "STRIP-02",
            "price": null
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(body["error"]["data"]["zodError"].is_object());

    // Update also strips unknown null keys (including siteId: null which is create-only).
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({
            "id": created_id,
            "version": 0,
            "name": "Updated Stripped",
            "categoryName": null,
            "siteStock": null,
            "siteId": null
        }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "update with unknown nulls failed: {body}"
    );

    // Non-critical products.update ignores raw x-puntovivo-envelope so reusing an idempotencyKey
    // header never deduplicates/drops sync_outbox rows across separate updates.
    let reused_env = json!({
        "operationId": "reused-op-id",
        "idempotencyKey": "reused-idem-key-12345",
        "clientCreatedAt": "not-a-date"
    })
    .to_string();
    for (ver, name) in [(1, "Env Update 1"), (2, "Env Update 2")] {
        let req = Request::post("/api/trpc/products.update")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", mgr.token))
            .header(header::COOKIE, &mgr.cookie)
            .header("x-csrf-token", &mgr.csrf)
            .header("x-device-id", &mgr.device_id)
            .header("x-puntovivo-envelope", &reused_env)
            .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
            .body(Body::from(
                json!({ "id": created_id, "version": ver, "name": name }).to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let db = shop.open_db();
    let sync_updates: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sync_outbox
             WHERE tenant_id = 't' AND entity_type = 'products'
               AND entity_id = ?1 AND operation = 'update'",
            params![created_id],
            |r| r.get(0),
        )
        .unwrap();
    // 1st update (ver 0->1) + 2 envelope updates (1->2, 2->3) = 3 distinct sync_outbox rows
    assert_eq!(sync_updates, 3);

    let leaked_op: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit_logs
             WHERE tenant_id = 't' AND resource_id = ?1 AND operation_id = 'reused-op-id'",
            params![created_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked_op, 0);
}

#[tokio::test]
async fn bundle_modifier_bom_and_role_guards() {
    let shop = Shop::new(
        "INSERT INTO products (
            id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials,
            is_active, version, created_at, updated_at
         ) VALUES
            ('p_bundle', 't', 'Combo', 'CMB-1', 100, 40, 0, 0, 0, 1, 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
            ('p_comp', 't', 'Ingrediente', 'ING-1', 20, 10, 1, 0, 0, 1, 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO product_bundle_components (
            id, tenant_id, bundle_product_id, component_product_id, quantity, created_at, updated_at
         ) VALUES (
            'pbc-1', 't', 'p_bundle', 'p_comp', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES
            ('ux-p-bundle', 'p_bundle', 'un', 1, 100, 1),
            ('ux-p-comp', 'p_comp', 'un', 1, 20, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('ib-p-comp', 't', 's', 'p_comp', 5);",
    );
    let app = shop.router();
    let mgr = login_with_device(&app, "mgr@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // Cashier is forbidden from creating/updating products
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "products.create",
        &json!({ "name": "Nope", "sku": "NOPE-1" }),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Bundle product cannot enable tracksStock
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "p_bundle", "version": 0, "tracksStock": true }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_BUNDLE_TRACKS_STOCK"
    );

    // Bundle component cannot enable tracksLots
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "p_comp", "version": 0, "tracksLots": true }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_BUNDLE_COMPONENT_CUSTODY"
    );

    // Stocked product cannot become a service item (tracksStock: false) while stock > 0
    let (st, body) = call_mutation(
        &app,
        &mgr,
        "products.update",
        &json!({ "id": "p_comp", "version": 0, "tracksStock": false }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "expected BAD_REQUEST: {body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERVICE_REQUIRES_ZERO_STOCK"
    );
}
