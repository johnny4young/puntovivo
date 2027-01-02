//! End-to-end HTTP contract tests for native Rust lot-tracked and serialized
//! purchasing and inter-site transfer workflows (zero Fastify fallback):
//! - `purchases.{create,createFromOrder,returnPurchase,void}`
//! - `transfers.{create,receive,void}`
//!
//! Runs with `upstream_fastify_url = None` so any fallback would fail loudly.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use chrono::Utc;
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
             INSERT INTO sites (id, tenant_id, company_id, name, is_active)
             VALUES ('s2', 't', 'co', 'Branch Two', 1);
             INSERT INTO providers (id, tenant_id, name, is_active)
             VALUES ('prov-1', 't', 'Acme Pharma Supply', 1);
             INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
             VALUES ('unit-ea', 't', 'Unit', 'und', 1),
                    ('unit-box', 't', 'Box x2', 'bx2', 1);
             INSERT INTO sequentials (id, tenant_id, site_id, document_type, prefix, current_value, updated_at)
             VALUES ('seq-ord-s', 't', 's', 'order', 'ORD-', 0, '2026-01-01T00:00:00.000Z'),
                    ('seq-pur-s', 't', 's', 'purchase', 'PUR-', 0, '2026-01-01T00:00:00.000Z');
             INSERT OR REPLACE INTO tenant_locale_settings
               (tenant_id, country_code, currency_override, timezone_override, version, updated_at)
             VALUES ('t', 'CO', 'COP', 'America/Bogota', 1, '2026-01-01T00:00:00.000Z');
             {extra_sql}"
        ))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("purchasing_transfers.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
        let db_path = path.to_string_lossy().into_owned();
        let config = ServerConfig {
            audit_anchor_key: Some("test-audit-anchor-secret-32bytes!".to_string()),
            upstream_fastify_url: None,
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
    site_id: Option<&str>,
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
    let mut builder = Request::get(&uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-device-id", &session.device_id);
    if let Some(sid) = site_id {
        builder = builder.header("x-site-id", sid);
    }
    let req = builder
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
    op_num: u32,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let op_uuid = format!("22222222-3333-4444-8555-{op_num:012}");
    let idem_uuid = format!("33333333-4444-4555-9666-{op_num:012}");
    let env_json = json!({
        "operationId": op_uuid,
        "idempotencyKey": idem_uuid,
        "clientCreatedAt": Utc::now().to_rfc3339(),
    });
    let mut builder = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id)
        .header("x-puntovivo-envelope", env_json.to_string());
    if let Some(sid) = site_id {
        builder = builder.header("x-site-id", sid);
    }
    let req = builder
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

fn error_code(body: &Value) -> Option<&str> {
    body["error"]["data"]["errorCode"].as_str()
}

fn identities_fixture_sql() -> &'static str {
    "
    INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials, currency_code, is_active)
    VALUES
      ('prod-lot', 't', 'Vitamin C Lots', 'LOT-001', 20.0, 10.0, 1, 1, 0, 'COP', 1),
      ('prod-ctrl', 't', 'Morphine 10mg Controlled', 'CTRL-001', 100.0, 50.0, 1, 1, 0, 'COP', 1),
      ('prod-ser', 't', 'POS Barcode Scanner', 'SER-001', 300.0, 150.0, 1, 0, 1, 'COP', 1);

    INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
    VALUES
      ('uxp-lot-ea', 'prod-lot', 'unit-ea', 1, 20.0, 1),
      ('uxp-lot-box', 'prod-lot', 'unit-box', 2, 38.0, 0),
      ('uxp-ctrl-ea', 'prod-ctrl', 'unit-ea', 1, 100.0, 1),
      ('uxp-ser-ea', 'prod-ser', 'unit-ea', 1, 300.0, 1);

    INSERT INTO pharmacy_product_profiles (
      product_id, tenant_id, active_ingredient, generic_name, concentration, dosage_form,
      presentation, doses_per_pack, cum_code, manufacturer, sanitary_registration,
      sanitary_registration_normalized, registration_expires_at, classification, requires_cold_chain
    ) VALUES (
      'prod-ctrl', 't', 'Morphine HCl', 'Morphine', '10 mg/mL', 'Solution',
      'Box x 10 ampoules', 10, '19900099-01', 'Lab FNE', 'INVIMA 2025M-0099',
      'INVIMA 2025M-0099', '2030-12-31', 'controlled', 0
    );
    "
}

#[tokio::test]
async fn purchases_create_return_void_and_order_receipt_with_lots_serials_and_fne() {
    let shop = Shop::new(identities_fixture_sql());
    let app = shop.router();
    let admin = login_with_device(&app, "adm@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;

    // 1. Direct purchase receiving 2 lots (prod-lot), 1 controlled pharmacy lot (prod-ctrl),
    //    and 3 serialized units with odd total cents (prod-ser: 3 units at $10.00 each, wait 3 @ $3.33 = $9.99, or 10.00 / 3).
    let (st, created) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "notes": "Initial identity delivery",
            "items": [
                {
                    "productId": "prod-lot",
                    "unitId": "unit-box",
                    "quantity": 3,
                    "costPerUnit": 20.0,
                    "lotReceipts": [
                        { "lotNumber": "LOT-A", "expiresAt": "2028-06-30", "baseQuantity": 4 },
                        { "lotNumber": "LOT-B", "expiresAt": "2028-12-31", "baseQuantity": 2 }
                    ]
                },
                {
                    "productId": "prod-ctrl",
                    "unitId": "unit-ea",
                    "quantity": 5,
                    "costPerUnit": 50.0,
                    "lotReceipts": [
                        { "lotNumber": "FNE-L1", "expiresAt": "2029-01-31", "baseQuantity": 5, "notes": "Sealed FNE batch" }
                    ]
                },
                {
                    "productId": "prod-ser",
                    "unitId": "unit-ea",
                    "quantity": 3,
                    "costPerUnit": 150.0,
                    "serialNumbers": ["sn-alpha", "SN-BETA", " sn-gamma "]
                }
            ]
        }),
        1,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "purchases.create failed: {created}");
    let purchase = &created["result"]["data"];
    let purchase_id = purchase["id"].as_str().unwrap().to_string();
    assert_eq!(purchase["status"], "completed");
    assert_eq!(purchase["items"].as_array().unwrap().len(), 3);

    // Find item IDs and lot/serial IDs from purchases.getById response.
    let lot_item = purchase["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-lot")
        .unwrap();
    let ctrl_item = purchase["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ctrl")
        .unwrap();
    let ser_item = purchase["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ser")
        .unwrap();

    assert_eq!(lot_item["lots"].as_array().unwrap().len(), 2);
    assert_eq!(ctrl_item["lots"].as_array().unwrap().len(), 1);
    assert_eq!(ser_item["serials"].as_array().unwrap().len(), 3);

    let serial_numbers: Vec<&str> = ser_item["serials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["serialNumber"].as_str().unwrap())
        .collect();
    assert_eq!(serial_numbers, vec!["SN-ALPHA", "SN-BETA", "SN-GAMMA"]);

    // Verify DB state: balances, lot carrying values, pharmacy lot event, FNE ledger, sync outbox.
    {
        let db = shop.open_db();
        let lot_bal: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_balances WHERE tenant_id='t' AND site_id='s' AND product_id='prod-lot'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(lot_bal, 6.0);

        let fne_row: (String, f64, f64) = db
            .query_row(
                "SELECT movement_type, quantity_delta, balance_after
                 FROM pharmacy_fne_ledger
                 WHERE tenant_id='t' AND site_id='s' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(fne_row, ("receipt".to_string(), 5.0, 5.0));

        let lot_event_type: String = db
            .query_row(
                "SELECT event_type FROM inventory_lot_events
                 WHERE tenant_id='t' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(lot_event_type, "activation");

        let lot_sync_count: i64 = db
            .query_row(
                "SELECT count(*) FROM sync_outbox WHERE tenant_id='t' AND entity_type='inventory_lots'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(lot_sync_count, 3);
    }

    // 2. Partial return on controlled pharmacy lot + serialized unit via purchases.returnPurchase.
    let ctrl_pil_id = ctrl_item["lots"][0]["id"].as_str().unwrap().to_string();
    let ser_alpha_id = ser_item["serials"][0]["id"].as_str().unwrap().to_string();
    let (st, returned) = call_mutation(
        &app,
        &manager,
        "purchases.returnPurchase",
        &json!({
            "id": purchase_id,
            "reason": "Damaged units on arrival",
            "items": [
                {
                    "purchaseItemId": ctrl_item["id"],
                    "quantity": 2,
                    "lotAllocations": [
                        { "purchaseItemLotId": ctrl_pil_id, "baseQuantity": 2 }
                    ]
                },
                {
                    "purchaseItemId": ser_item["id"],
                    "quantity": 1,
                    "serialIds": [ser_alpha_id]
                }
            ]
        }),
        2,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "purchases.returnPurchase failed: {returned}"
    );
    assert_eq!(returned["result"]["data"]["status"], "partial_returned");

    {
        let db = shop.open_db();
        let ctrl_lot_on_hand: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_lots WHERE tenant_id='t' AND product_id='prod-ctrl' AND lot_number='FNE-L1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ctrl_lot_on_hand, 3.0);

        let fne_row: (String, f64, f64) = db
            .query_row(
                "SELECT movement_type, quantity_delta, balance_after
                 FROM pharmacy_fne_ledger
                 WHERE tenant_id='t' AND site_id='s' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(fne_row, ("supplier_return".to_string(), -2.0, 3.0));

        let alpha_status: String = db
            .query_row(
                "SELECT status FROM product_serials WHERE id = ?1",
                params![ser_alpha_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(alpha_status, "returned_to_supplier");
    }

    // 3. orders.create -> purchases.createFromOrder (partial then complete receipt) with lots & serials,
    //    then purchases.void (admin) reverting both lots/serials and order status!
    let (st, ord_res) = call_mutation(
        &app,
        &manager,
        "orders.create",
        &json!({
            "providerId": "prov-1",
            "status": "submitted",
            "items": [
                { "productId": "prod-ctrl", "unitId": "unit-ea", "quantity": 4, "costPerUnit": 50.0 },
                { "productId": "prod-ser", "unitId": "unit-ea", "quantity": 2, "costPerUnit": 150.0 }
            ]
        }),
        3,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "orders.create failed: {ord_res}");
    let order = &ord_res["result"]["data"];
    let order_id = order["id"].as_str().unwrap().to_string();
    let ord_ctrl_item_id = order["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ctrl")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ord_ser_item_id = order["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ser")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, rec_res) = call_mutation(
        &app,
        &manager,
        "purchases.createFromOrder",
        &json!({
            "orderId": order_id,
            "items": [
                {
                    "orderItemId": ord_ctrl_item_id,
                    "quantity": 4,
                    "lotReceipts": [
                        { "lotNumber": "FNE-ORD-1", "expiresAt": "2029-06-30", "baseQuantity": 4 }
                    ]
                },
                {
                    "orderItemId": ord_ser_item_id,
                    "quantity": 2,
                    "serialNumbers": ["SN-ORD-1", "SN-ORD-2"]
                }
            ]
        }),
        4,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "purchases.createFromOrder failed: {rec_res}"
    );
    let ord_purchase_id = rec_res["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Order is now `received`.
    let (st, ord_check) = call_query(
        &app,
        &manager,
        "orders.getById",
        Some(&json!({ "id": order_id })),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ord_check["result"]["data"]["status"], "received");

    // Void the order-linked purchase as admin: stock, lots, serials, FNE ledger, and order status revert!
    let (st, void_res) = call_mutation(
        &app,
        &admin,
        "purchases.void",
        &json!({ "id": ord_purchase_id, "reason": "Wrong shipment" }),
        5,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "purchases.void failed: {void_res}");
    assert_eq!(void_res["result"]["data"]["status"], "voided");

    {
        let db = shop.open_db();
        let lot_state: (f64, String) = db
            .query_row(
                "SELECT on_hand, status FROM inventory_lots WHERE tenant_id='t' AND lot_number='FNE-ORD-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(lot_state, (0.0, "depleted".to_string()));

        let ord_ser_statuses: Vec<String> = db
            .prepare(
                "SELECT status FROM product_serials WHERE serial_number IN ('SN-ORD-1', 'SN-ORD-2') ORDER BY serial_number",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            ord_ser_statuses,
            vec!["returned_to_supplier", "returned_to_supplier"]
        );

        let fne_row: (String, f64, f64) = db
            .query_row(
                "SELECT movement_type, quantity_delta, balance_after
                 FROM pharmacy_fne_ledger
                 WHERE tenant_id='t' AND site_id='s' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(fne_row, ("supplier_return".to_string(), -4.0, 3.0));

        let order_status: String = db
            .query_row(
                "SELECT status FROM orders WHERE id = ?1",
                params![order_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(order_status, "submitted");
    }
}

#[tokio::test]
async fn transfers_lot_serial_ship_receive_discrepancy_and_void_with_fne() {
    let shop = Shop::new(identities_fixture_sql());
    let app = shop.router();
    let manager = login_with_device(&app, "mgr@t.co").await;

    // Seed stock at site `s` via native purchases.create.
    let (st, pur_res) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [
                {
                    "productId": "prod-ctrl",
                    "unitId": "unit-ea",
                    "quantity": 10,
                    "costPerUnit": 50.0,
                    "lotReceipts": [
                        { "lotNumber": "CTRL-TR-1", "expiresAt": "2029-12-31", "baseQuantity": 10 }
                    ]
                },
                {
                    "productId": "prod-ser",
                    "unitId": "unit-ea",
                    "quantity": 4,
                    "costPerUnit": 150.0,
                    "serialNumbers": ["TR-SN-1", "TR-SN-2", "TR-SN-3", "TR-SN-4"]
                }
            ]
        }),
        10,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pur_res}");
    let pur_items = pur_res["result"]["data"]["items"].as_array().unwrap();
    let src_lot_id = pur_items
        .iter()
        .find(|i| i["productId"] == "prod-ctrl")
        .unwrap()["lots"][0]["inventoryLotId"]
        .as_str()
        .unwrap()
        .to_string();
    let ser_ids: Vec<String> = pur_items
        .iter()
        .find(|i| i["productId"] == "prod-ser")
        .unwrap()["serials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();

    // 1. Deferred transfer (in_transit) from `s` -> `s2`: 6 controlled lots + 2 serials.
    let (st, ship_res) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s",
            "toSiteId": "s2",
            "defer": true,
            "notes": "Cold-chain branch replenishment",
            "items": [
                {
                    "productId": "prod-ctrl",
                    "quantity": 6,
                    "lotAllocations": [{ "lotId": src_lot_id, "quantity": 6 }]
                },
                {
                    "productId": "prod-ser",
                    "quantity": 2,
                    "serialIds": [ser_ids[0], ser_ids[1]]
                }
            ]
        }),
        11,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "transfers.create failed: {ship_res}");
    let transfer = &ship_res["result"]["data"];
    let transfer_id = transfer["id"].as_str().unwrap().to_string();
    assert_eq!(transfer["status"], "in_transit");

    let ctrl_tr_item = transfer["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ctrl")
        .unwrap();
    let ctrl_tr_item_id = ctrl_tr_item["id"].as_str().unwrap().to_string();
    let ctrl_tr_lot_id = ctrl_tr_item["lots"][0]["id"].as_str().unwrap().to_string();
    let ser_tr_item_id = transfer["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ser")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Verify in_transit custody & FNE transfer_out at origin `s`.
    {
        let db = shop.open_db();
        let src_lot_oh: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_lots WHERE id = ?1",
                params![src_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(src_lot_oh, 4.0);

        let fne_out: (String, f64, f64) = db
            .query_row(
                "SELECT movement_type, quantity_delta, balance_after
                 FROM pharmacy_fne_ledger
                 WHERE tenant_id='t' AND site_id='s' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(fne_out, ("transfer_out".to_string(), -6.0, 4.0));

        let ser0_state: (String, String) = db
            .query_row(
                "SELECT current_site_id, status FROM product_serials WHERE id = ?1",
                params![ser_ids[0]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ser0_state, ("s".to_string(), "in_transit".to_string()));
    }

    // 2. Receive at `s2` with shortage discrepancy on lot line (5 received out of 6 shipped),
    //    exact 2 serials received.
    let (st, recv_res) = call_mutation(
        &app,
        &manager,
        "transfers.receive",
        &json!({
            "transferId": transfer_id,
            "discrepancyNotes": "1 vial broke in transit",
            "lines": [
                {
                    "itemId": ctrl_tr_item_id,
                    "receivedQuantity": 5,
                    "lotAllocations": [{ "transferItemLotId": ctrl_tr_lot_id, "receivedQuantity": 5 }]
                },
                {
                    "itemId": ser_tr_item_id,
                    "receivedQuantity": 2
                }
            ]
        }),
        12,
        Some("s2"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "transfers.receive failed: {recv_res}");
    assert_eq!(recv_res["result"]["data"]["status"], "completed");
    assert_eq!(recv_res["result"]["data"]["hasDiscrepancy"], true);
    assert_eq!(
        recv_res["result"]["data"]["discrepancyNotes"],
        "1 vial broke in transit"
    );

    // Verify destination lot, FNE transfer_in at `s2`, serials moved to `s2` `in_stock`,
    // and sync outbox transfer aggregate includes lots & serialTransfers.
    {
        let db = shop.open_db();
        let dest_lot: (String, Option<String>, f64, f64, String) = db
            .query_row(
                "SELECT lot_number, expires_at, on_hand, unit_cost, status
                 FROM inventory_lots
                 WHERE tenant_id='t' AND site_id='s2' AND product_id='prod-ctrl'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            dest_lot,
            (
                "CTRL-TR-1".to_string(),
                Some("2029-12-31".to_string()),
                5.0,
                50.0,
                "active".to_string()
            )
        );

        let fne_in: (String, f64, f64) = db
            .query_row(
                "SELECT movement_type, quantity_delta, balance_after
                 FROM pharmacy_fne_ledger
                 WHERE tenant_id='t' AND site_id='s2' AND product_id='prod-ctrl'
                 ORDER BY rowid DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(fne_in, ("transfer_in".to_string(), 5.0, 5.0));

        let ser0_state: (String, String) = db
            .query_row(
                "SELECT current_site_id, status FROM product_serials WHERE id = ?1",
                params![ser_ids[0]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ser0_state, ("s2".to_string(), "in_stock".to_string()));

        let sync_data_raw: String = db
            .query_row(
                "SELECT payload FROM sync_outbox
                 WHERE tenant_id='t' AND entity_type='transfer_orders' AND entity_id = ?1
                 ORDER BY rowid DESC LIMIT 1",
                params![transfer_id],
                |r| r.get(0),
            )
            .unwrap();
        let sync_data: Value = serde_json::from_str(&sync_data_raw).unwrap();
        assert_eq!(sync_data["lots"].as_array().unwrap().len(), 1);
        assert_eq!(sync_data["serialTransfers"].as_array().unwrap().len(), 2);
    }

    // 3. Void the COMPLETED transfer: returns the 5 received lot units & 2 serials back to `s`,
    //    leaving the 1 lost unit uncoined, and logs FNE transfer_out at `s2` + transfer_in at `s`.
    let (st, void_comp) = call_mutation(
        &app,
        &manager,
        "transfers.void",
        &json!({ "transferId": transfer_id, "reason": "Reversal test" }),
        13,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "transfers.void (completed) failed: {void_comp}"
    );
    assert_eq!(void_comp["result"]["data"]["status"], "void");

    {
        let db = shop.open_db();
        let src_oh: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_lots WHERE id = ?1",
                params![src_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(src_oh, 9.0); // 4 remaining + 5 returned (1 transit loss stays shrinkage)

        let dest_oh: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_lots WHERE tenant_id='t' AND site_id='s2' AND product_id='prod-ctrl'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dest_oh, 0.0);

        let ser0_state: (String, String) = db
            .query_row(
                "SELECT current_site_id, status FROM product_serials WHERE id = ?1",
                params![ser_ids[0]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ser0_state, ("s".to_string(), "in_stock".to_string()));
    }

    // 4. Deferred transfer -> void while still `in_transit`: restores entire shipment to `s` cleanly!
    let (st, ship2) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s",
            "toSiteId": "s2",
            "defer": true,
            "items": [
                {
                    "productId": "prod-ctrl",
                    "quantity": 3,
                    "lotAllocations": [{ "lotId": src_lot_id, "quantity": 3 }]
                },
                {
                    "productId": "prod-ser",
                    "quantity": 2,
                    "serialIds": [ser_ids[2], ser_ids[3]]
                }
            ]
        }),
        14,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ship2}");
    let tr2_id = ship2["result"]["data"]["id"].as_str().unwrap().to_string();

    let (st, void_transit) = call_mutation(
        &app,
        &manager,
        "transfers.void",
        &json!({ "transferId": tr2_id, "reason": "Driver cancelled" }),
        15,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "transfers.void (in_transit) failed: {void_transit}"
    );

    {
        let db = shop.open_db();
        let src_oh: f64 = db
            .query_row(
                "SELECT on_hand FROM inventory_lots WHERE id = ?1",
                params![src_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(src_oh, 9.0);

        let ser2_state: (String, String) = db
            .query_row(
                "SELECT current_site_id, status FROM product_serials WHERE id = ?1",
                params![ser_ids[2]],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ser2_state, ("s".to_string(), "in_stock".to_string()));
    }
}

#[tokio::test]
async fn identity_validation_and_conflict_guards_match_ts_error_codes() {
    let shop = Shop::new(identities_fixture_sql());
    let app = shop.router();
    let admin = login_with_device(&app, "adm@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;

    // 1. Missing lotReceipts on lot-tracked purchase -> LOT_ALLOCATION_REQUIRED
    let (st, body) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [
                { "productId": "prod-lot", "unitId": "unit-ea", "quantity": 2, "costPerUnit": 10.0 }
            ]
        }),
        20,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(error_code(&body), Some("LOT_ALLOCATION_REQUIRED"));

    // An explicit null is not an omitted list.
    for (key, path, input) in [
        (
            200,
            "purchases.create",
            json!({
                "providerId": "prov-1",
                "items": [{
                    "productId": "prod-ser", "unitId": "unit-ea", "quantity": 1,
                    "costPerUnit": 10.0, "serialNumbers": null
                }]
            }),
        ),
        (
            201,
            "transfers.create",
            json!({
                "fromSiteId": "s", "toSiteId": "s2",
                "items": [{ "productId": "prod-lot", "quantity": 1, "lotAllocations": null }]
            }),
        ),
    ] {
        let (st, body) = call_mutation(&app, &admin, path, &input, key, Some("s")).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(error_code(&body), None, "{path}: {body}");
    }

    // 2. Seed valid lot + serial purchase first
    let (st, ok_pur) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [
                {
                    "productId": "prod-lot",
                    "unitId": "unit-ea",
                    "quantity": 5,
                    "costPerUnit": 10.0,
                    "lotReceipts": [{ "lotNumber": "GUARD-L1", "expiresAt": "2028-05-01", "baseQuantity": 5 }]
                },
                {
                    "productId": "prod-ser",
                    "unitId": "unit-ea",
                    "quantity": 2,
                    "costPerUnit": 100.0,
                    "serialNumbers": ["DUP-SN-1", "DUP-SN-2"]
                }
            ]
        }),
        21,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ok_pur}");
    let pur_id = ok_pur["result"]["data"]["id"].as_str().unwrap().to_string();
    let lot_item = ok_pur["result"]["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-lot")
        .unwrap();
    let lot_id = lot_item["lots"][0]["inventoryLotId"]
        .as_str()
        .unwrap()
        .to_string();
    let ser_id = ok_pur["result"]["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["productId"] == "prod-ser")
        .unwrap()["serials"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. Duplicate serial number in DB (case-insensitive) -> 409 PRODUCT_SERIAL_DUPLICATE
    let (st, body) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [
                {
                    "productId": "prod-ser",
                    "unitId": "unit-ea",
                    "quantity": 1,
                    "costPerUnit": 100.0,
                    "serialNumbers": ["dup-sn-1"]
                }
            ]
        }),
        22,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_code(&body), Some("PRODUCT_SERIAL_DUPLICATE"));

    // 4. Lot expiry conflict on same lotNumber -> 409 LOT_EXPIRY_CONFLICT
    let (st, body) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [
                {
                    "productId": "prod-lot",
                    "unitId": "unit-ea",
                    "quantity": 1,
                    "costPerUnit": 10.0,
                    "lotReceipts": [{ "lotNumber": "GUARD-L1", "expiresAt": "2029-05-01", "baseQuantity": 1 }]
                }
            ]
        }),
        23,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_code(&body), Some("LOT_EXPIRY_CONFLICT"));

    // 5. Insufficient lot quantity on transfer -> 409 LOT_INSUFFICIENT_STOCK
    //    (give site balance 10 so balance check passes and lot-level check fires!)
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE inventory_balances SET on_hand = 10 WHERE tenant_id='t' AND site_id='s' AND product_id='prod-lot'",
            [],
        )
        .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s",
            "toSiteId": "s2",
            "items": [
                {
                    "productId": "prod-lot",
                    "quantity": 8,
                    "lotAllocations": [{ "lotId": lot_id, "quantity": 8 }]
                }
            ]
        }),
        24,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_code(&body), Some("LOT_INSUFFICIENT_STOCK"));

    // 6. Wrong-site serial on transfer (s2 -> s, but serial is at s) -> 409 PRODUCT_SERIAL_UNAVAILABLE
    {
        let db = shop.open_db();
        db.execute(
            "INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
             VALUES ('bal-s2-ser', 't', 's2', 'prod-ser', 2)",
            [],
        )
        .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s2",
            "toSiteId": "s",
            "items": [
                {
                    "productId": "prod-ser",
                    "quantity": 1,
                    "serialIds": [ser_id]
                }
            ]
        }),
        25,
        Some("s2"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_code(&body), Some("PRODUCT_SERIAL_UNAVAILABLE"));

    // 7. Quarantined lot cannot be erased by purchases.void -> 409 LOT_STOCK_INCONSISTENT
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE inventory_lots SET status = 'quarantined' WHERE id = ?1",
            params![lot_id],
        )
        .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &admin,
        "purchases.void",
        &json!({ "id": pur_id, "reason": "Try voiding quarantined lot" }),
        26,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(error_code(&body), Some("LOT_STOCK_INCONSISTENT"));
}

#[tokio::test]
async fn pharmacy_recall_overlay_inherits_on_purchase_and_propagates_across_transfer() {
    let shop = Shop::new(&format!(
        "{}
        INSERT INTO pharmacy_recalls (
          id, tenant_id, scope_type, provider_id, reason, status, initiated_by, initiated_at
        ) VALUES (
          'rec-prov-1', 't', 'provider', 'prov-1', 'Supplier batch contamination alert', 'active', 'adm', '2026-01-01T00:00:00.000Z'
        );",
        identities_fixture_sql()
    ));
    let app = shop.router();
    let manager = login_with_device(&app, "mgr@t.co").await;

    // 1. Receiving from recalled provider automatically marks the pharmacy lot `recalled`
    //    and links it in `pharmacy_recall_lots`.
    let (st, pur_res) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [{
                "productId": "prod-ctrl",
                "unitId": "unit-ea",
                "quantity": 4,
                "costPerUnit": 50.0,
                "lotReceipts": [{ "lotNumber": "REC-LOT-1", "expiresAt": "2029-12-31", "baseQuantity": 4 }]
            }]
        }),
        30,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pur_res}");
    let src_lot_id = pur_res["result"]["data"]["items"][0]["lots"][0]["inventoryLotId"]
        .as_str()
        .unwrap()
        .to_string();

    {
        let db = shop.open_db();
        let status: String = db
            .query_row(
                "SELECT status FROM inventory_lots WHERE id = ?1",
                params![src_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "recalled");

        let link_count: i64 = db
            .query_row(
                "SELECT count(*) FROM pharmacy_recall_lots WHERE tenant_id='t' AND recall_id='rec-prov-1' AND lot_id=?1",
                params![src_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(link_count, 1);
    }

    // 2. Immediate transfer to branch `s2` propagates the recall custody overlay so the
    //    destination lot is also `recalled` with its own `pharmacy_recall_lots` link!
    let (st, tr_res) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s",
            "toSiteId": "s2",
            "defer": false,
            "items": [{
                "productId": "prod-ctrl",
                "quantity": 2,
                "lotAllocations": [{ "lotId": src_lot_id, "quantity": 2 }]
            }]
        }),
        31,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{tr_res}");
    let dest_lot_id = tr_res["result"]["data"]["items"][0]["lots"][0]["destinationLotId"]
        .as_str()
        .unwrap()
        .to_string();

    {
        let db = shop.open_db();
        let dest_status: String = db
            .query_row(
                "SELECT status FROM inventory_lots WHERE id = ?1",
                params![dest_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dest_status, "recalled");

        let dest_link: i64 = db
            .query_row(
                "SELECT count(*) FROM pharmacy_recall_lots WHERE tenant_id='t' AND recall_id='rec-prov-1' AND lot_id=?1",
                params![dest_lot_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dest_link, 1);
    }
}

#[tokio::test]
async fn lot_cost_overflow_sub_epsilon_return_and_audit_rounding_parity() {
    let shop = Shop::new(identities_fixture_sql());
    let app = shop.router();
    let manager = login_with_device(&app, "mgr@t.co").await;
    let admin = login_with_device(&app, "adm@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1. Role guards: cashier cannot create purchases; manager cannot void purchases.
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [{
                "productId": "prod-lot",
                "unitId": "unit-ea",
                "quantity": 1,
                "costPerUnit": 10.0,
                "lotReceipts": [{ "lotNumber": "ROLE-1", "expiresAt": "2029-12-31", "baseQuantity": 1 }]
            }]
        }),
        40,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Carrying-value overflow on lot merge returns 409 CONFLICT LOT_COST_INVALID (not 400).
    {
        let db = shop.open_db();
        db.execute(
            "INSERT INTO inventory_lots (
                id, tenant_id, site_id, product_id, lot_number, expires_at,
                on_hand, unit_cost, carrying_value_cents, valuation_quantity, valuation_version,
                status, received_at, created_at, updated_at
             ) VALUES (
                'lot-huge', 't', 's', 'prod-lot', 'HUGE-LOT', '2029-12-31',
                1, 50000000000000.0, 5000000000000000, 1, 1,
                'active', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
             )",
            [],
        )
        .unwrap();
    }
    let (st, overflow_body) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [{
                "productId": "prod-lot",
                "unitId": "unit-ea",
                "quantity": 1,
                "costPerUnit": 50000000000000.0,
                "lotReceipts": [{ "lotNumber": "HUGE-LOT", "expiresAt": "2029-12-31", "baseQuantity": 1 }]
            }]
        }),
        41,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "expected 409 CONFLICT: {overflow_body}"
    );
    assert_eq!(
        overflow_body["error"]["data"]["errorCode"],
        "LOT_COST_INVALID"
    );

    // 3. Sub-epsilon balance delta on lot-tracked purchase void preserves real lot cents
    //    instead of overwriting with 0.
    let (st, sub_pur) = call_mutation(
        &app,
        &manager,
        "purchases.create",
        &json!({
            "providerId": "prov-1",
            "items": [{
                "productId": "prod-lot",
                "unitId": "unit-ea",
                "quantity": 0.0000005,
                "costPerUnit": 2000000.0,
                "lotReceipts": [{ "lotNumber": "SUB-EPS-1", "expiresAt": "2029-12-31", "baseQuantity": 0.0000005 }]
            }]
        }),
        42,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sub-epsilon purchase failed: {sub_pur}");
    let sub_pur_id = sub_pur["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Manager is forbidden from voiding purchases (admin-only).
    let (st, _) = call_mutation(
        &app,
        &manager,
        "purchases.void",
        &json!({ "id": sub_pur_id, "reason": "Not allowed for manager" }),
        43,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Force site balance to 0.0 (within QUANTITY_EPSILON of 5e-7) so balance delta == 0.0
    {
        let db = shop.open_db();
        db.execute(
            "UPDATE inventory_balances SET on_hand = 0.0
             WHERE tenant_id = 't' AND site_id = 's' AND product_id = 'prod-lot'",
            [],
        )
        .unwrap();
    }
    let (st, void_body) = call_mutation(
        &app,
        &admin,
        "purchases.void",
        &json!({
            "id": sub_pur_id,
            "reason": "Sub-epsilon lot void"
        }),
        44,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sub-epsilon void failed: {void_body}");
    {
        let db = shop.open_db();
        let mov_cents: i64 = db
            .query_row(
                "SELECT inventory_value_delta_cents FROM inventory_movements
                 WHERE tenant_id = 't' AND reference = ?1 AND type = 'return'
                 ORDER BY rowid DESC LIMIT 1",
                params![sub_pur_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mov_cents, -100, "sub-epsilon void must keep -100 lot cents");
    }

    // 4. Fractional transfer audit-log totals round to 3 decimals (matching Fastify).
    {
        let db = shop.open_db();
        db.execute(
            "INSERT INTO products (
                id, tenant_id, name, sku, price, cost, sell_by_fraction,
                tracks_stock, tracks_lots, tracks_serials, is_active, created_at, updated_at
             ) VALUES (
                'prod-frac', 't', 'Bulk Grain', 'FRAC-01', 10, 5, 1,
                1, 0, 0, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
             )",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
             VALUES ('ib-frac', 't', 's', 'prod-frac', 10.0)",
            [],
        )
        .unwrap();
    }
    let (st, tr_create) = call_mutation(
        &app,
        &manager,
        "transfers.create",
        &json!({
            "fromSiteId": "s",
            "toSiteId": "s2",
            "defer": true,
            "items": [{ "productId": "prod-frac", "quantity": 1.2345 }]
        }),
        45,
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "frac transfer create failed: {tr_create}"
    );
    let tr_id = tr_create["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let tr_item_id = tr_create["result"]["data"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, tr_recv) = call_mutation(
        &app,
        &manager,
        "transfers.receive",
        &json!({
            "transferId": tr_id,
            "lines": [{ "itemId": tr_item_id, "receivedQuantity": 1.0004 }]
        }),
        46,
        Some("s2"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "frac transfer receive failed: {tr_recv}"
    );

    {
        let db = shop.open_db();
        let create_after: String = db
            .query_row(
                "SELECT after FROM audit_logs
                 WHERE tenant_id = 't' AND resource_id = ?1 AND action = 'transfer.create'",
                params![tr_id],
                |r| r.get(0),
            )
            .unwrap();
        let create_json: Value = serde_json::from_str(&create_after).unwrap();
        assert_eq!(create_json["totalQuantity"], 1.235);

        let (recv_before, recv_after, recv_meta): (String, String, String) = db
            .query_row(
                "SELECT before, after, metadata FROM audit_logs
                 WHERE tenant_id = 't' AND resource_id = ?1 AND action = 'transfer.receive'",
                params![tr_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let rb: Value = serde_json::from_str(&recv_before).unwrap();
        let ra: Value = serde_json::from_str(&recv_after).unwrap();
        let rm: Value = serde_json::from_str(&recv_meta).unwrap();
        assert_eq!(rb["totalQuantityShipped"], 1.235);
        assert_eq!(ra["totalQuantityReceived"], 1.0);
        assert_eq!(rm["shortageQuantity"], 0.235);
    }
}
