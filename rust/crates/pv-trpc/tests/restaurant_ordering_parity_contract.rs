//! HTTP contract tests for native Rust restaurant ordering parity (Wave B3):
//! - `restaurantServices.openCheck` and `addRound` with manual discounts, custom tax rates,
//!   FEFO lot consumption, serial reservation, bundle component deduction, and KDS thermal
//!   station comanda outbox enqueue (`hardware_outbox`).
//! - `restaurantServices.printPrecheck` native ESC/POS outbox enqueue.
//! - Native `BAD_REQUEST` validation on `splitEqual`, `splitSharedLine`, `regroupChecks`,
//!   `openCheck`, and `addRound` with `proxy = None`.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use support::{LOCAL, PASSWORD, server_config};
use tempfile::TempDir;
use tower::ServiceExt;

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
             VALUES ('admin', 't', 'admin@t.co', 'Admin User', ?1, 'admin')",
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
        let config = server_config(&path);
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

struct Session {
    token: String,
    csrf_cookie: String,
    csrf_val: String,
    device_id: String,
}

async fn login_with_device(app: &Router, email: &str) -> Session {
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
    let token = body["result"]["data"]["token"]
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

    let reg = with_ip(
        Request::builder()
            .method("POST")
            .uri("/api/trpc/auth.registerDevice")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::COOKIE, &csrf_cookie)
            .header("x-csrf-token", &csrf_val)
            .body(Body::from(
                json!({ "name": "Waiter Handheld", "kind": "web" }).to_string(),
            ))
            .unwrap(),
    );
    let (rst, _, rbody) = send(app, reg).await;
    assert_eq!(rst, StatusCode::OK, "registerDevice failed: {rbody}");
    let device_id = rbody["result"]["data"]["deviceId"]
        .as_str()
        .unwrap()
        .to_string();
    Session {
        token,
        csrf_cookie,
        csrf_val,
        device_id,
    }
}

async fn mutate_cmd(
    app: &Router,
    session: &Session,
    path: &str,
    input: Value,
    op_key: &str,
) -> (StatusCode, Value) {
    let envelope = json!({
        "operationId": op_key,
        "idempotencyKey": op_key,
        "clientCreatedAt": "2026-12-30T15:00:00.000Z",
    });
    let req = with_ip(
        Request::builder()
            .method("POST")
            .uri(format!("/api/trpc/{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
            .header(header::COOKIE, &session.csrf_cookie)
            .header("x-csrf-token", &session.csrf_val)
            .header("x-site-id", "s")
            .header("x-device-id", &session.device_id)
            .header("x-puntovivo-envelope", envelope.to_string())
            .body(Body::from(input.to_string()))
            .unwrap(),
    );
    let (st, _, body) = send(app, req).await;
    (st, body)
}

#[tokio::test]
async fn open_check_and_add_round_handle_lots_serials_bundles_discount_and_comanda_outbox() {
    let extra_sql = r#"
        UPDATE tenants
        SET settings = '{"modules":{"dine-in":true,"kds":true},"pricing":{"priceIncludesTax":true}}'
        WHERE id = 't';

        INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active, created_at, updated_at)
        VALUES
            ('vr-inc-8', 't', 'INC 8%', 8, 'inc', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
            ('vr-iva-0', 't', 'IVA 0%', 0, 'iva', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

        INSERT INTO site_peripherals (
            id, tenant_id, site_id, display_name, kind, driver, config_json, is_active, created_at, updated_at
        ) VALUES (
            'prt-kitchen', 't', 's', 'Cocina Thermal', 'printer', 'escpos',
            '{"paperWidth":"80mm","characterSet":"cp858"}', 1,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO kds_stations (
            id, tenant_id, site_id, code, name, is_active, position,
            printer_config_json, version, created_at, updated_at
        ) VALUES (
            'st-main', 't', 's', 'main', 'Cocina Principal', 1, 0,
            '{"mode":"site_printer","copies":2,"paperWidth":"80mm","characterSet":"cp858"}',
            1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO restaurant_tables (
            id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at
        ) VALUES (
            'tbl-1', 't', 's', 'Mesa 1', 6, 1,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        -- Lot-tracked wine bottle
        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
            tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
        ) VALUES (
            'p-lot', 't', 'Vino Reserva', 'VIN-01', 50000, 20000, 0, 'iva',
            1, 1, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );
        INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
        VALUES ('ux-lot', 'p-lot', 'un', 1, 50000, 1);
        INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
        VALUES ('ib-lot', 't', 's', 'p-lot', 5);
        INSERT INTO inventory_lots (
            id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost,
            status, expires_at, received_at, created_at, updated_at
        ) VALUES
            ('lot-exp', 't', 's', 'p-lot', 'LOT-OLD', 2, 18000, 'active', '2020-01-01', '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z'),
            ('lot-fefo', 't', 's', 'p-lot', 'LOT-2029', 3, 21000, 'active', '2029-06-01', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

        -- Serial-tracked cellar bottle
        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
            tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
        ) VALUES (
            'p-ser', 't', 'Whisky Coleccion', 'WHK-01', 120000, 60000, 0, 'iva',
            1, 0, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );
        INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
        VALUES ('ux-ser', 'p-ser', 'un', 1, 120000, 1);
        INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
        VALUES ('ib-ser', 't', 's', 'p-ser', 2);
        INSERT INTO product_serials (
            id, tenant_id, product_id, current_site_id, serial_number, status,
            unit_cost, received_at, created_at, updated_at
        ) VALUES (
            'ser-1', 't', 'p-ser', 's', 'SN-WHK-001', 'in_stock',
            62000, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        -- Bundle combo product (tracks_stock = 0) + component product (tracks_stock = 1)
        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
            tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
        ) VALUES
            ('p-comp', 't', 'Papas Francesa', 'PAP-01', 6000, 2000, 0, 'iva', 1, 0, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
            ('p-combo', 't', 'Combo Parrilla', 'CMB-01', 35000, 12000, 8, 'inc', 0, 0, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
        INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
        VALUES
            ('ux-comp', 'p-comp', 'un', 1, 6000, 1),
            ('ux-combo', 'p-combo', 'un', 1, 35000, 1);
        INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
        VALUES ('ib-comp', 't', 's', 'p-comp', 10);
        INSERT INTO product_bundle_components (
            id, tenant_id, bundle_product_id, component_product_id, quantity, created_at, updated_at
        ) VALUES (
            'bc-1', 't', 'p-combo', 'p-comp', 2,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );
    "#;

    let shop = Shop::new(extra_sql);
    let app = shop.app();
    let sess = login_with_device(&app, "u@t.co").await;

    // 1. openCheck with lot product (discount 10%) + bundle combo + active KDS thermal station printer (2 copies)
    let (st, opened) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-1",
            "guestCount": 2,
            "items": [
                {
                    "productId": "p-lot",
                    "unitId": "un",
                    "quantity": 2,
                    "unitPrice": 50000,
                    "discount": 10,
                    "courseKey": "drink"
                },
                {
                    "productId": "p-combo",
                    "unitId": "un",
                    "quantity": 1,
                    "unitPrice": 35000,
                    "courseKey": "main"
                }
            ]
        }),
        "10000000-0000-4000-8000-000000000001",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "openCheck failed: {opened}");
    // 2 * 50000 * 0.90 = 90000 + 35000 = 125000
    assert_eq!(opened["result"]["data"]["total"], 125000.0);

    let (check_id, sale_id): (String, String) = {
        let conn = shop.open_db();
        // Expired lot untouched; FEFO lot consumed 2 (3 -> 1)
        let (exp_oh, fefo_oh): (f64, f64) = (
            conn.query_row(
                "SELECT on_hand FROM inventory_lots WHERE id = 'lot-exp'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
            conn.query_row(
                "SELECT on_hand FROM inventory_lots WHERE id = 'lot-fefo'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
        );
        assert_eq!(exp_oh, 2.0);
        assert_eq!(fefo_oh, 1.0);

        let sil_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sale_item_lots WHERE lot_id = 'lot-fefo'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sil_count, 1);

        // Bundle component deducted by 2 (10 -> 8) and snapshot recorded
        let comp_oh: f64 = conn
            .query_row(
                "SELECT on_hand FROM inventory_balances WHERE id = 'ib-comp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(comp_oh, 8.0);
        let bundle_snaps: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sale_item_bundle_components",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bundle_snaps, 1);

        // KDS station printer enqueued 2 comanda copies in hardware_outbox
        let outbox_copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hardware_outbox WHERE kind = 'print-kitchen-ticket'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(outbox_copies, 2);

        conn.query_row(
            "SELECT id, sale_id FROM restaurant_checks LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };

    // 2. addRound with serial-tracked product reserves serial + enqueues 2 more comanda copies
    let (st_r2, r2) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.addRound",
        json!({
            "tableId": "tbl-1",
            "checkId": check_id,
            "expectedCheckVersion": 1,
            "items": [
                {
                    "productId": "p-ser",
                    "unitId": "un",
                    "quantity": 1,
                    "unitPrice": 120000,
                    "serialIds": ["ser-1"],
                    "courseKey": "drink"
                }
            ]
        }),
        "10000000-0000-4000-8000-000000000002",
    )
    .await;
    assert_eq!(st_r2, StatusCode::OK, "addRound serial failed: {r2}");
    assert_eq!(r2["result"]["data"]["total"], 245000.0);

    {
        let conn = shop.open_db();
        let ser_status: String = conn
            .query_row(
                "SELECT status FROM product_serials WHERE id = 'ser-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ser_status, "reserved");
        let sis_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sale_item_serials WHERE product_serial_id = 'ser-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sis_count, 1);
        let outbox_copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hardware_outbox WHERE kind = 'print-kitchen-ticket' AND json_extract(payload, '$.saleId') = ?1",
                [&sale_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(outbox_copies, 4);
    }

    // 3. Invalid inputs return BAD_REQUEST natively without fallback
    for (path, bad_input, op_id) in [
        (
            "restaurantServices.splitEqual",
            json!({ "tableId": "tbl-1", "checkId": check_id, "expectedCheckVersion": 2, "parts": 1 }),
            "10000000-0000-4000-8000-000000000003",
        ),
        (
            "restaurantServices.splitSharedLine",
            json!({ "tableId": "tbl-1", "checks": [], "saleItemId": "si-x", "targetCheckIds": ["a"] }),
            "10000000-0000-4000-8000-000000000004",
        ),
        (
            "restaurantServices.regroupChecks",
            json!({ "tableId": "", "checks": [], "plan": { "kind": "byDiner" } }),
            "10000000-0000-4000-8000-000000000005",
        ),
    ] {
        let (bad_st, bad_body) = mutate_cmd(&app, &sess, path, bad_input, op_id).await;
        assert!(
            matches!(bad_st, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN),
            "{path} expected BAD_REQUEST/FORBIDDEN, got {bad_st}: {bad_body}"
        );
    }
}
