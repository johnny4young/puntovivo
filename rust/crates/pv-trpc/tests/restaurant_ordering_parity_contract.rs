//! HTTP contract tests for native Rust restaurant ordering parity:
//! - `restaurantServices.openCheck` and `addRound` with manual discounts, custom tax rates,
//!   FEFO lot consumption, serial reservation, bundle component deduction, and KDS thermal
//!   station comanda outbox enqueue (`hardware_outbox`).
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

/// Statuses of every restaurant ticket once none is waiting or being printed.
async fn settled_ticket_statuses(shop: &Shop) -> Vec<String> {
    for _ in 0..600 {
        let statuses: Vec<String> = {
            let conn = shop.open_db();
            let mut stmt = conn
                .prepare("SELECT status FROM hardware_outbox ORDER BY rowid")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        if !statuses.iter().any(|s| s == "queued" || s == "submitting") {
            return statuses;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("restaurant tickets were never dispatched");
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
            '{"channel":"mock","paperWidth":"80mm","characterSet":"cp858"}', 1,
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
                    "discount": 33.335,
                    "courseKey": "main"
                }
            ]
        }),
        "10000000-0000-4000-8000-000000000001",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "openCheck failed: {opened}");
    // 2 * 50000 * 0.90 = 90000, plus 35000 - 11667.25: the percent is not rounded first.
    assert_eq!(opened["result"]["data"]["total"], 113332.75);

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
    assert_eq!(r2["result"]["data"]["total"], 233332.75);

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
    // No upstream runs the outbox worker, so the tickets print from here.
    assert_eq!(settled_ticket_statuses(&shop).await, vec!["printed"; 4]);

    // 3. Invalid inputs return BAD_REQUEST natively without fallback (regroupChecks as admin)
    let admin_sess = login_with_device(&app, "admin@t.co").await;
    for (session, path, bad_input, op_id) in [
        (
            &sess,
            "restaurantServices.splitEqual",
            json!({ "tableId": "tbl-1", "checkId": check_id, "expectedCheckVersion": 2, "parts": 1 }),
            "10000000-0000-4000-8000-000000000003",
        ),
        (
            &sess,
            "restaurantServices.splitSharedLine",
            json!({ "tableId": "tbl-1", "checks": [], "saleItemId": "si-x", "targetCheckIds": ["a"] }),
            "10000000-0000-4000-8000-000000000004",
        ),
        (
            &admin_sess,
            "restaurantServices.regroupChecks",
            json!({ "tableId": "", "checks": [], "plan": { "kind": "byDiner" } }),
            "10000000-0000-4000-8000-000000000005",
        ),
        (
            &admin_sess,
            "restaurantServices.regroupChecks",
            json!({
                "tableId": "tbl-1",
                "checks": [{ "checkId": check_id, "version": 2 }],
                "plan": { "kind": "accounts", "accounts": [{ "saleItemIds": ["si-x"] }] }
            }),
            "10000000-0000-4000-8000-000000000006",
        ),
    ] {
        let (bad_st, bad_body) = mutate_cmd(&app, session, path, bad_input, op_id).await;
        assert_eq!(
            bad_st,
            StatusCode::BAD_REQUEST,
            "{path} expected BAD_REQUEST, got {bad_st}: {bad_body}"
        );
    }
}

#[tokio::test]
async fn restaurant_lot_exact_valuation_serial_guards_multitax_and_kds_void() {
    let shop = Shop::new(
        "UPDATE tenants
         SET settings = '{\"modules\":{\"dine-in\":true,\"kds\":true},\"pricing\":{\"priceIncludesTax\":true}}'
         WHERE id = 't';
         INSERT INTO restaurant_tables (
             id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at
         ) VALUES (
             'tbl-2', 't', 's', 'Mesa 2', 6, 1,
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO kds_stations (
             id, tenant_id, site_id, code, name, is_active, position, printer_config_json,
             version, created_at, updated_at
         ) VALUES (
             'st-void', 't', 's', 'main', 'Cocina', 1, 0,
             '{\"mode\":\"site_printer\",\"paperWidth\":\"80mm\",\"characterSet\":\"cp858\",\"copies\":2}',
             1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         -- Exact-carrying-value lot (5000 cents across 3 units = 16.67 / unit)
         INSERT INTO products (
             id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
             tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
         ) VALUES (
             'p-val-lot', 't', 'Lote Exacto', 'LOT-EX-1', 100, 16.67, 0, 'iva',
             1, 1, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('ux-val-lot', 'p-val-lot', 'un', 1, 100, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('ib-val-lot', 't', 's', 'p-val-lot', 3);
         INSERT INTO inventory_lots (
             id, tenant_id, site_id, product_id, lot_number, on_hand, unit_cost,
             carrying_value_cents, valuation_quantity, valuation_version,
             status, expires_at, received_at, created_at, updated_at
         ) VALUES (
             'lot-exact', 't', 's', 'p-val-lot', 'EXACT-1', 3, 16.67,
             5000, 3, 1, 'active', '2029-12-31',
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         -- Non-base unit for serialized product
         INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
         VALUES ('u-pack', 't', 'Pack x2', 'PK2', 1);
         INSERT INTO products (
             id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
             tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
         ) VALUES (
             'p-ser-2', 't', 'Botella Serial', 'SER-2', 200, 100, 0, 'iva',
             1, 0, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES
             ('ux-ser-2-base', 'p-ser-2', 'un', 1, 200, 1),
             ('ux-ser-2-pack', 'p-ser-2', 'u-pack', 2, 380, 0);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('ib-ser-2', 't', 's', 'p-ser-2', 2);
         INSERT INTO product_serials (
             id, tenant_id, product_id, current_site_id, serial_number, status,
             unit_cost, warranty_expires_at, received_at, created_at, updated_at
         ) VALUES
             ('ser-a', 't', 'p-ser-2', 's', 'SN-A', 'in_stock', 100, '2028-01-01', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
             ('ser-b', 't', 'p-ser-2', 's', 'SN-B', 'in_stock', 100, '2028-01-01', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         -- Variant parent product (cannot be sold)
         INSERT INTO products (
             id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
             catalog_type, tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
         ) VALUES (
             'p-vparent', 't', 'Camisa Matriz', 'MAT-1', 50, 20, 0, 'iva',
             'variant_parent', 1, 0, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('ux-vparent', 'p-vparent', 'un', 1, 50, 1);
         -- 3-component tax product (IVA 19% + INC 8% + IBUA 10%)
         INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active)
         VALUES
             ('vr-1', 't', 'IVA 19', 19, 'iva', 1),
             ('vr-2', 't', 'INC 8', 8, 'inc', 1),
             ('vr-3', 't', 'IBUA 10', 10, 'ibua', 1);
         INSERT INTO products (
             id, tenant_id, name, sku, price, cost, tax_rate, tax_kind, vat_rate_id,
             tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
         ) VALUES (
             'p-tax3', 't', 'Bebida 3 Impuestos', 'TAX3-1', 137, 50, 37, 'iva', 'vr-1',
             0, 0, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO product_tax_components (
             id, tenant_id, product_id, component_key, vat_rate_id, tax_kind, tax_rate, position, created_at, updated_at
         ) VALUES
             ('ptc-1', 't', 'p-tax3', 'iva:vr-1', 'vr-1', 'iva', 19, 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
             ('ptc-2', 't', 'p-tax3', 'inc:vr-2', 'vr-2', 'inc', 8, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
             ('ptc-3', 't', 'p-tax3', 'ibua:vr-3', 'vr-3', 'ibua', 10, 2, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('ux-tax3', 'p-tax3', 'un', 1, 137, 1);",
    );
    let app = shop.app();
    let sess = login_with_device(&app, "u@t.co").await;

    // 0. A tenant timezone nobody can read is a failed precondition, not a conflict.
    shop.open_db()
        .execute_batch(
            "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
             VALUES ('t', 'CO', 'Nowhere/Nope')",
        )
        .unwrap();
    let (st, body) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{ "productId": "p-val-lot", "unitId": "un", "quantity": 1, "unitPrice": 100 }]
        }),
        "20000000-0000-4000-8000-000000000000",
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "TENANT_TIMEZONE_INVALID"
    );
    shop.open_db()
        .execute("DELETE FROM tenant_locale_settings", [])
        .unwrap();

    // 1. Reject serialIds on non-serialized product
    let (st, body) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{ "productId": "p-tax3", "unitId": "un", "quantity": 1, "unitPrice": 137, "serialIds": ["ser-a"] }]
        }),
        "20000000-0000-4000-8000-000000000001",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_SELECTION_NOT_ALLOWED"
    );

    // 2. Reject serialized product on non-base unit (equivalence = 2)
    let (st, body) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{ "productId": "p-ser-2", "unitId": "u-pack", "quantity": 1, "unitPrice": 380, "serialIds": ["ser-a", "ser-b"] }]
        }),
        "20000000-0000-4000-8000-000000000002",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_SERIAL_SELECTION_REQUIRED"
    );

    // 3. Reject variant_parent product
    let (st, body) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{ "productId": "p-vparent", "unitId": "un", "quantity": 1, "unitPrice": 50 }]
        }),
        "20000000-0000-4000-8000-000000000003",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PRODUCT_VARIANT_PARENT_NOT_SELLABLE"
    );

    // 4. Reject invalid modifierGroups and duplicate vatRateId in taxComponents at schema boundary
    let (st, _) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{
                "productId": "p-tax3", "unitId": "un", "quantity": 1, "unitPrice": 137,
                "modifierGroups": [{ "id": "", "version": 0 }]
            }]
        }),
        "20000000-0000-4000-8000-000000000004",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [{
                "productId": "p-tax3", "unitId": "un", "quantity": 1, "unitPrice": 137,
                "taxComponents": [{ "vatRateId": "vr-1" }, { "vatRateId": "vr-1" }]
            }]
        }),
        "20000000-0000-4000-8000-000000000005",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. Open check with exact-carrying-value lot (qty 1 of 3) + 3-component tax product + serial
    let (st, open_body) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.openCheck",
        json!({
            "tableId": "tbl-2",
            "guestCount": 2,
            "items": [
                { "productId": "p-val-lot", "unitId": "un", "quantity": 1, "unitPrice": 100 },
                {
                    "productId": "p-tax3",
                    "unitId": "un",
                    "quantity": 1,
                    "unitPrice": 137,
                    "taxComponents": [
                        { "vatRateId": "vr-1" },
                        { "vatRateId": "vr-2" },
                        { "vatRateId": "vr-3" }
                    ]
                },
                { "productId": "p-ser-2", "unitId": "un", "quantity": 1, "unitPrice": 200, "serialIds": ["ser-a"] }
            ]
        }),
        "20000000-0000-4000-8000-000000000006",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "openCheck exact lot + 3-tax failed: {open_body}"
    );

    let (check_id, sale_id): (String, String) = {
        let conn = shop.open_db();
        let (oh, val_qty, cents): (f64, Option<f64>, Option<i64>) = conn
            .query_row(
                "SELECT on_hand, valuation_quantity, carrying_value_cents
                 FROM inventory_lots WHERE id = 'lot-exact'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(oh, 2.0);
        assert_eq!(val_qty, Some(2.0));
        assert_eq!(cents, Some(3333));

        let sil_cents: i64 = conn
            .query_row(
                "SELECT total_cost_cents FROM sale_item_lots WHERE lot_id = 'lot-exact'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sil_cents, 1667);

        // Lot sync snapshot contains expiresAt, receivedAt, saleId
        let lot_sync: String = conn
            .query_row(
                "SELECT payload FROM sync_outbox
                 WHERE tenant_id = 't' AND entity_type = 'inventory_lots' AND entity_id = 'lot-exact'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let lot_sync_val: Value = serde_json::from_str(&lot_sync).unwrap();
        assert_eq!(lot_sync_val["expiresAt"], "2029-12-31");
        assert!(lot_sync_val["receivedAt"].is_string());
        assert!(lot_sync_val["saleId"].is_string());

        // Serial sync snapshot contains warrantyExpiresAt, receivedAt, createdAt
        let ser_sync: String = conn
            .query_row(
                "SELECT payload FROM sync_outbox
                 WHERE tenant_id = 't' AND entity_type = 'product_serials' AND entity_id = 'ser-a'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ser_sync_val: Value = serde_json::from_str(&ser_sync).unwrap();
        assert_eq!(ser_sync_val["warrantyExpiresAt"], "2028-01-01");
        assert!(ser_sync_val["receivedAt"].is_string());
        assert!(ser_sync_val["createdAt"].is_string());

        conn.query_row(
            "SELECT id, sale_id FROM restaurant_checks LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };

    // 6. Second round consuming remaining 2 units from `lot-exact` succeeds without LOT_COST_INVALID
    //    and depletes carrying_value_cents to 0 exactly (1667 + 3333 = 5000).
    let (st, r2) = mutate_cmd(
        &app,
        &sess,
        "restaurantServices.addRound",
        json!({
            "tableId": "tbl-2",
            "checkId": check_id,
            "expectedCheckVersion": 1,
            "items": [{ "productId": "p-val-lot", "unitId": "un", "quantity": 2, "unitPrice": 100 }]
        }),
        "20000000-0000-4000-8000-000000000007",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "second lot round failed: {r2}");

    // The station prints on the site printer and the site has none: visible, never silent.
    assert_eq!(settled_ticket_statuses(&shop).await, vec!["dead_letter"; 4]);
    {
        let mut conn = shop.open_db();
        let (oh, val_qty, cents, status): (f64, Option<f64>, Option<i64>, String) = conn
            .query_row(
                "SELECT on_hand, valuation_quantity, carrying_value_cents, status
                 FROM inventory_lots WHERE id = 'lot-exact'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(oh, 0.0);
        assert_eq!(val_qty, Some(0.0));
        assert_eq!(cents, Some(0));
        assert_eq!(status, "depleted");

        // 7. KDS void settles queued comandas and enqueues void tickets when a comanda was printed.
        // Mark the first order's comanda as printed, leave the second order's comanda queued.
        let order_ids: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT id FROM kds_orders WHERE tenant_id = 't' ORDER BY rowid ASC")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(order_ids.len(), 2);
        conn.execute(
            "UPDATE hardware_outbox SET status = 'printed'
             WHERE tenant_id = 't' AND idempotency_key LIKE ?1",
            [format!("kds-comanda:{}:%", order_ids[0])],
        )
        .unwrap();
        conn.execute(
            "UPDATE hardware_outbox SET status = 'queued', attempts = 0, last_error = NULL
             WHERE tenant_id = 't' AND idempotency_key LIKE ?1",
            [format!("kds-comanda:{}:%", order_ids[1])],
        )
        .unwrap();

        let tx = conn.transaction().unwrap();
        let voided = pv_db::kds::reconcile_kitchen_sale_void_in_tx(
            &tx, None, "t", "s", "u", &sale_id, "discard",
        )
        .unwrap();
        tx.commit().unwrap();
        assert!(!voided.is_empty());

        // Second order's queued comandas were cancelled and no void ticket was enqueued for it.
        let second_cancelled: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hardware_outbox
                 WHERE tenant_id = 't' AND status = 'cancelled' AND idempotency_key LIKE ?1",
                [format!("kds-comanda:{}:%", order_ids[1])],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(second_cancelled, 2);
        let second_void_tickets: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hardware_outbox
                 WHERE tenant_id = 't' AND idempotency_key LIKE ?1",
                [format!("kds-void:{}:%", order_ids[1])],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(second_void_tickets, 0);

        // First order's printed comanda triggered 2 priority-10 void tickets.
        let first_void_tickets: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM hardware_outbox
                 WHERE tenant_id = 't' AND status = 'queued' AND priority = 10
                   AND json_extract(payload, '$.ticketKind') = 'void'
                   AND idempotency_key LIKE ?1",
                [format!("kds-void:{}:sale-{sale_id}:%", order_ids[0])],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(first_void_tickets, 2);
    }
}

/// Only tickets that still print as stored are taken; the rest need the outbox worker.
#[test]
fn a_print_claim_skips_stale_tickets_and_a_failure_leaves_its_trace() {
    use pv_db::peripherals::{claim_restaurant_print_job, settle_print_job};
    let shop = Shop::new(
        r#"PRAGMA foreign_keys = OFF;
           INSERT INTO kds_orders (id, tenant_id, site_id, sale_id, sale_number, station, dispatch_key, items_json)
           VALUES ('ord', 't', 's', 'sale-x', 'V-X', 'main', 'dk', '[]');
           INSERT INTO kds_order_lines (id, tenant_id, order_id, source_sale_item_id, product_id, product_name, quantity, current_sale_id, modifiers, status)
           VALUES ('line', 't', 'ord', 'item-x', 'p', 'Sopa', 1, 'sale-x', '[]', 'voided');"#,
    );
    let conn = shop.open_db();
    let add = |id: &str, tenant: &str, order: &str, kind: &str, created: &str, attempts: i64| {
        let payload = json!({
            "siteId": "s", "orderId": order, "ticketKind": kind, "escposBytes": [27, 64],
            "stationPrinterConfig": { "mode": "tcp", "host": "10.0.0.9" },
        });
        conn.execute(
            "INSERT INTO hardware_outbox (id, tenant_id, status, kind, payload, attempts, created_at, updated_at)
             VALUES (?1, ?2, 'queued', 'print-kitchen-ticket', ?3, ?4, ?5, ?5)",
            rusqlite::params![id, tenant, payload.to_string(), attempts, created],
        )
        .unwrap();
    };
    let now = pv_db::now_iso_utc();
    add("voided-dish", "t", "ord", "order", &now, 0);
    add("void-ticket", "t", "ord-2", "void", &now, 0);
    add("late", "t", "ord-2", "order", "2026-01-01T00:00:00.000Z", 0);
    add("tried", "t", "ord-2", "order", &now, 1);
    assert!(claim_restaurant_print_job(&conn, "t").unwrap().is_none());

    add("fresh", "t", "ord-2", "order", &now, 0);
    assert!(
        claim_restaurant_print_job(&conn, "other")
            .unwrap()
            .is_none()
    );
    let job = claim_restaurant_print_job(&conn, "t").unwrap().unwrap();
    assert_eq!(job.id, "fresh");
    assert_eq!(job.bytes, [27, 64]);
    assert_eq!(
        job.printer.as_ref().unwrap().host.as_deref(),
        Some("10.0.0.9")
    );
    // A second process finds it taken.
    assert!(claim_restaurant_print_job(&conn, "t").unwrap().is_none());

    let error = json!({ "errorCode": "PROTOCOL_ERROR" });
    settle_print_job(
        &conn,
        "t",
        &job,
        Some(&error),
        Some("2030-01-01T00:00:00.000Z"),
    )
    .unwrap();
    let row: (String, i64, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT status, attempts, claim_token, json_extract(payload, '$.mayHavePrinted')
             FROM hardware_outbox WHERE id = 'fresh'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, ("retrying".to_string(), 1, None, Some(1)));
}
