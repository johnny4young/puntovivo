//! HTTP contract tests closing 100% of `externalOrders` (10/10) and
//! `payments` (20/20) — 30 newly ported procedures.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::seeded_shop;
use pv_db::audit::sha256_hex;
use pv_db::external_orders::sign_external_order_envelope;
use pv_db::now_epoch_ms;
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use support::{
    LOCAL, PASSWORD, body_json, call_mutation, call_query, login_with_device, mock_upstream,
    server_config,
};
use tempfile::TempDir;
use tower::ServiceExt;

const TEST_DB_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Shop {
    _dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    fn from_conn(conn: &Connection, encryption_key: Option<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(conn, &mut file).unwrap().step(-1).unwrap();
        let config = ServerConfig {
            encryption_key,
            ..server_config(&path)
        };
        Self { _dir: dir, config }
    }

    fn new_with_key(extra_sql: &str, encryption_key: Option<String>) -> Self {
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
             SET settings = '{\"modules\":{\"delivery\":true,\"operations-center\":true}}'
             WHERE id = 't'",
            [],
        )
        .unwrap();
        conn.execute_batch(extra_sql).unwrap();
        Self::from_conn(&conn, encryption_key)
    }

    fn new(extra_sql: &str) -> Self {
        Self::new_with_key(extra_sql, None)
    }

    fn encrypted_shop(extra_sql: &str) -> Self {
        let base = Self::new(extra_sql);
        let dir = tempfile::tempdir().unwrap();
        let enc_path = dir.path().join("enc.db");
        let src = Connection::open(&base.config.db_path).unwrap();
        let escaped = enc_path.to_string_lossy().replace('\'', "''");
        src.execute_batch(&format!(
            "ATTACH DATABASE '{escaped}' AS encrypted KEY \"x'{TEST_DB_KEY}'\";
             SELECT sqlcipher_export('encrypted');
             DETACH DATABASE encrypted;"
        ))
        .unwrap();
        let mut cfg = base.config.clone();
        cfg.db_path = enc_path.to_string_lossy().into_owned();
        cfg.encryption_key = Some(TEST_DB_KEY.to_string());
        Self {
            _dir: dir,
            config: cfg,
        }
    }

    fn state(&self) -> AppState {
        AppState::open(self.config.clone()).unwrap()
    }

    fn router(&self) -> Router {
        build_router(self.state())
    }

    async fn router_with_upstream(&self) -> Router {
        let config = ServerConfig {
            upstream_fastify_url: Some(mock_upstream().await),
            ..self.config.clone()
        };
        build_router(AppState::open(config).unwrap())
    }
}

async fn call_public_mutation(
    app: &Router,
    path: &str,
    input: &Value,
    peer: &str,
) -> (StatusCode, Value) {
    let req = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    (resp.status(), body_json(resp).await)
}

fn sample_secret(byte: u8) -> String {
    URL_SAFE_NO_PAD.encode([byte; 32])
}

// ===========================================================================
// EXTERNAL ORDERS (10/10)
// ===========================================================================

#[tokio::test]
async fn external_orders_full_lifecycle_connectors_ingress_quote_accept_cancel_reject() {
    let shop = Shop::encrypted_shop(
        "INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status, opened_at)
         VALUES ('cs1', 't', 's', 'mgr', 'Caja 1', 50000, '{}', 50000, 'open', '2026-06-01T08:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tax_rate, tax_kind, currency_code, tracks_stock, is_active)
         VALUES ('p_ext', 't', 'Hamburguesa Clasica', 'BURGER-01', 20000, 10000, 19, 'iva', 'COP', 1, 1);
         INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
         VALUES ('u_ext', 't', 'Unidad', 'und', 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('uxp_ext', 'p_ext', 'u_ext', 1, 20000, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('ib_ext', 't', 's', 'p_ext', 10);",
    );
    let app = shop.router_with_upstream().await;
    let admin = login_with_device(&app, "m@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // Cashier is forbidden from external orders.
    let (st, _) = call_query(
        &app,
        &cashier,
        "externalOrders.list",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 1. externalOrders.connectors (empty, keyAvailable = true)
    let (st, body) = call_query(
        &app,
        &admin,
        "externalOrders.connectors",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "connectors: {body}");
    assert_eq!(body["result"]["data"]["keyAvailable"], true);
    assert_eq!(body["result"]["data"]["rows"].as_array().unwrap().len(), 0);

    // 2. externalOrders.createConnector
    let secret1 = sample_secret(0x41);
    let (st, body) = call_mutation(
        &app,
        &admin,
        "externalOrders.createConnector",
        &json!({
            "siteId": "s",
            "name": "Sandbox Aggregator",
            "adapter": "sandbox_v1",
            "secret": secret1
        }),
        Some("ext-create-conn"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createConnector: {body}");
    let conn_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["result"]["data"]["version"], 1);
    assert!(body["result"]["data"].get("sealedSecret").is_none());

    // 3. externalOrders.updateConnector (rotate key + CAS check)
    let secret2 = sample_secret(0x52);
    let (st, body) = call_mutation(
        &app,
        &admin,
        "externalOrders.updateConnector",
        &json!({
            "siteId": "s",
            "id": conn_id,
            "expectedVersion": 99,
            "enabled": true
        }),
        Some("ext-upd-bad-ver"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_STATE_INVALID"
    );

    let (st, body) = call_mutation(
        &app,
        &admin,
        "externalOrders.updateConnector",
        &json!({
            "siteId": "s",
            "id": conn_id,
            "expectedVersion": 1,
            "enabled": true,
            "secret": secret2
        }),
        Some("ext-upd-rotate"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "updateConnector: {body}");
    assert_eq!(body["result"]["data"]["version"], 2);

    // 4. externalOrders.receive (public endpoint, old secret rejected, new secret accepted)
    let now_ms = now_epoch_ms();
    let order_body = json!({
        "schemaVersion": 1,
        "eventId": "ev-001",
        "orderId": "ext-ord-001",
        "kind": "order.created",
        "order": {
            "customerName": "Ana Gomez",
            "phone": "3001234567",
            "address": "Calle 10 # 20-30",
            "currencyCode": "COP",
            "quotedTotal": 39000,
            "items": [{ "productCode": "BURGER-01", "quantity": 2 }]
        }
    })
    .to_string();
    let bad_sig = sign_external_order_envelope(
        &secret1,
        &conn_id,
        now_ms,
        "nonce_0123456789abcdef",
        &order_body,
    )
    .unwrap();
    let (st, body) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_0123456789abcdef",
            "body": order_body,
            "signature": bad_sig
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_AUTH_INVALID"
    );

    let good_sig = sign_external_order_envelope(
        &secret2,
        &conn_id,
        now_ms,
        "nonce_1123456789abcdef",
        &order_body,
    )
    .unwrap();
    let (st, body) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_1123456789abcdef",
            "body": order_body,
            "signature": good_sig
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "receive: {body}");
    assert_eq!(body["result"]["data"]["status"], "received");
    assert_eq!(body["result"]["data"]["version"], 1);

    // Retry same eventId with fresh nonce -> idempotent acknowledgement
    let retry_sig = sign_external_order_envelope(
        &secret2,
        &conn_id,
        now_ms,
        "nonce_2123456789abcdef",
        &order_body,
    )
    .unwrap();
    let (st, body) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_2123456789abcdef",
            "body": order_body,
            "signature": retry_sig
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["version"], 1);

    // 5. externalOrders.list & externalOrders.get
    let (st, body) = call_query(
        &app,
        &manager,
        "externalOrders.list",
        Some(&json!({ "siteId": "s", "status": "received", "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "list: {body}");
    let rows = body["result"]["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(body["result"]["data"]["hasMore"], false);
    let order_row_id = rows[0]["id"].as_str().unwrap().to_string();

    let (st, body) = call_query(
        &app,
        &manager,
        "externalOrders.get",
        Some(&json!({ "siteId": "s", "id": order_row_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "get: {body}");
    assert_eq!(
        body["result"]["data"]["events"].as_array().unwrap().len(),
        1
    );
    assert!(body["result"]["data"]["sale"].is_null());

    // 6. externalOrders.quote
    let (st, body) = call_query(
        &app,
        &manager,
        "externalOrders.quote",
        Some(&json!({ "siteId": "s", "id": order_row_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "quote: {body}");
    let q = &body["result"]["data"];
    assert_eq!(q["total"], 40000.0);
    assert_eq!(q["quotedTotal"], 39000.0);
    assert_eq!(q["amountDiffers"], true);
    let fingerprint = q["fingerprint"].as_str().unwrap().to_string();

    // 7. externalOrders.accept (mismatched fingerprint -> conflict; valid -> draft sale)
    let (st, body) = call_mutation(
        &app,
        &manager,
        "externalOrders.accept",
        &json!({
            "siteId": "s",
            "id": order_row_id,
            "expectedVersion": 1,
            "fingerprint": "0".repeat(64),
            "confirmedLocalPricing": true
        }),
        Some("ext-accept-bad-fp"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_STATE_INVALID"
    );

    let accept_keys = || -> i64 {
        shop.state()
            .db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT count(*) FROM idempotency_keys WHERE operation_kind = 'externalOrders.accept'",
                    [],
                    |r| r.get(0),
                )
                .map_err(pv_db::DbError::from)
            })
            .unwrap()
    };
    let keys_before = accept_keys();

    // Without an upstream nobody can return or void the sale: the order stays as it was, so the
    // accept below still finds version 1 and the full stock.
    let (st, body) = call_mutation(
        &shop.router(),
        &manager,
        "externalOrders.accept",
        &json!({
            "siteId": "s",
            "id": order_row_id,
            "expectedVersion": 1,
            "fingerprint": fingerprint,
            "confirmedLocalPricing": true
        }),
        Some("ext-accept-standalone"),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_ACCEPT_UNAVAILABLE"
    );
    assert_eq!(accept_keys(), keys_before);

    let (st, body) = call_mutation(
        &app,
        &manager,
        "externalOrders.accept",
        &json!({
            "siteId": "s",
            "id": order_row_id,
            "expectedVersion": 1,
            "fingerprint": fingerprint,
            "confirmedLocalPricing": true
        }),
        Some("ext-accept-ok"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "accept: {body}");
    let sale_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["result"]["data"]["status"], "draft");
    assert_eq!(body["result"]["data"]["change"], 0);
    assert_eq!(body["result"]["data"]["loyaltyPointsEarned"], 0);

    // Draft sale must not carry completed-only snapshots or checkout_completed_at
    type DraftSnapshotCols = (
        Option<i64>,
        Option<i64>,
        Option<f64>,
        Option<f64>,
        Option<String>,
    );
    let (id_ver, pres_ver, cash_recv, cash_chg, completed_at): DraftSnapshotCols = shop
        .state()
        .db
        .with_conn(|conn| {
            conn.query_row(
                "SELECT receipt_identity_snapshot_version, receipt_presentation_snapshot_version,
                        cash_received_snapshot, cash_change_snapshot, checkout_completed_at
                 FROM sales WHERE id = ?1",
                [&sale_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .map_err(pv_db::DbError::from)
        })
        .unwrap();
    assert_eq!(
        id_ver, None,
        "draft sale stamped receipt_identity_snapshot_version"
    );
    assert_eq!(
        pres_ver, None,
        "draft sale stamped receipt_presentation_snapshot_version"
    );
    assert_eq!(cash_recv, None, "draft sale stamped cash_received_snapshot");
    assert_eq!(cash_chg, None, "draft sale stamped cash_change_snapshot");
    assert_eq!(
        completed_at, None,
        "draft sale stamped checkout_completed_at"
    );

    // The same command returns the same sale, also once the upstream is gone.
    for app in [&app, &shop.router()] {
        let (st, replay_body) = call_mutation(
            app,
            &manager,
            "externalOrders.accept",
            &json!({
                "siteId": "s",
                "id": order_row_id,
                "expectedVersion": 1,
                "fingerprint": fingerprint,
                "confirmedLocalPricing": true
            }),
            Some("ext-accept-ok"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "accept replay: {replay_body}");
        assert_eq!(replay_body["result"]["data"]["id"], sale_id);
    }

    // 8. Connector sends order.cancelled -> cancel_requested
    let cancel_body = json!({
        "schemaVersion": 1,
        "eventId": "ev-002",
        "orderId": "ext-ord-001",
        "kind": "order.cancelled",
        "reason": "Customer cancelled"
    })
    .to_string();
    let cancel_sig = sign_external_order_envelope(
        &secret2,
        &conn_id,
        now_ms,
        "nonce_3123456789abcdef",
        &cancel_body,
    )
    .unwrap();
    let (st, body) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_3123456789abcdef",
            "body": cancel_body,
            "signature": cancel_sig
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "receive cancel: {body}");
    assert_eq!(body["result"]["data"]["status"], "cancel_requested");
    assert_eq!(body["result"]["data"]["version"], 3);

    // 9. resolveCancellation fails before sale is reversed, succeeds after sale is cancelled
    let (st, body) = call_mutation(
        &app,
        &manager,
        "externalOrders.resolveCancellation",
        &json!({
            "siteId": "s",
            "id": order_row_id,
            "expectedVersion": 3,
            "reason": "Cancelled at kitchen"
        }),
        Some("ext-resolve-early"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_STATE_INVALID"
    );

    // Mark sale cancelled in DB (simulating discardDraft / void) then resolveCancellation
    {
        let state = shop.state();
        state
            .db
            .with_conn(|conn| -> Result<(), pv_db::DbError> {
                conn.execute(
                    "UPDATE sales SET status = 'cancelled' WHERE id = ?1",
                    [&sale_id],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let (st, body) = call_mutation(
        &app,
        &manager,
        "externalOrders.resolveCancellation",
        &json!({
            "siteId": "s",
            "id": order_row_id,
            "expectedVersion": 3,
            "reason": "Draft discarded and stock restored"
        }),
        Some("ext-resolve-ok"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "resolveCancellation: {body}");
    assert_eq!(body["result"]["data"]["status"], "cancelled");
    assert_eq!(body["result"]["data"]["version"], 4);

    // 10. Second order -> externalOrders.reject
    let order2_body = json!({
        "schemaVersion": 1,
        "eventId": "ev-003",
        "orderId": "ext-ord-002",
        "kind": "order.created",
        "order": {
            "customerName": "Carlos Perez",
            "address": "Av 5 # 1-10",
            "currencyCode": "COP",
            "quotedTotal": 20000,
            "items": [{ "productCode": "BURGER-01", "quantity": 1 }]
        }
    })
    .to_string();
    let sig2 = sign_external_order_envelope(
        &secret2,
        &conn_id,
        now_ms,
        "nonce_4123456789abcdef",
        &order2_body,
    )
    .unwrap();
    let (st, _) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_4123456789abcdef",
            "body": order2_body,
            "signature": sig2
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, list2) = call_query(
        &app,
        &manager,
        "externalOrders.list",
        Some(&json!({ "siteId": "s", "status": "received" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let order2_id = list2["result"]["data"]["rows"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, body) = call_mutation(
        &app,
        &manager,
        "externalOrders.reject",
        &json!({
            "siteId": "s",
            "id": order2_id,
            "expectedVersion": 1,
            "reason": "Kitchen closed"
        }),
        Some("ext-reject-ok"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reject: {body}");
    assert_eq!(body["result"]["data"]["status"], "rejected");
    assert_eq!(body["result"]["data"]["version"], 2);
}

#[tokio::test]
async fn external_orders_receive_rate_limit_and_missing_key_behavior() {
    let shop = Shop::new("");
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // Without encryption key, keyAvailable is false and createConnector fails PRECONDITION_FAILED
    let (st, body) = call_query(
        &app,
        &admin,
        "externalOrders.connectors",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["keyAvailable"], false);

    let (st, body) = call_mutation(
        &app,
        &admin,
        "externalOrders.createConnector",
        &json!({
            "siteId": "s",
            "name": "NoKey",
            "adapter": "sandbox_v1",
            "secret": sample_secret(0x22)
        }),
        Some("ext-nokey"),
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "EXTERNAL_ORDER_KEY_UNAVAILABLE"
    );

    // 60 requests to externalOrders.receive from one IP are allowed (returning UNAUTHORIZED),
    // the 61st is rate-limited with 429 AUTH_RATE_LIMIT_EXCEEDED.
    let payload = json!({
        "connectorId": "missing_conn",
        "timestamp": now_epoch_ms(),
        "nonce": "nonce_rate_limit_test_01",
        "body": "{}",
        "signature": format!("v1={}", "a".repeat(64))
    });
    for i in 0..60 {
        let (st, _) = call_public_mutation(&app, "externalOrders.receive", &payload, LOCAL).await;
        assert_eq!(
            st,
            StatusCode::UNAUTHORIZED,
            "request {i} should pass rate limit"
        );
    }
    let (st, body) = call_public_mutation(&app, "externalOrders.receive", &payload, LOCAL).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "61st request: {body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "AUTH_RATE_LIMIT_EXCEEDED"
    );
}

// ===========================================================================
// PAYMENTS (20/20)
// ===========================================================================

#[tokio::test]
async fn payments_contract_outbox_reconciliation_and_proposals() {
    let stmt_json = json!([
        "wompi",
        "REF-PROP-1",
        "wompi_txn_prop_1",
        50000,
        "COP",
        "settled",
        "2026-06-01T12:00:00.000Z",
        1500
    ]);
    let stmt_key = sha256_hex(&stmt_json.to_string());
    let evidence = json!({
        "statement": {
            "railId": "wompi",
            "reference": "REF-PROP-1",
            "providerTransactionId": "wompi_txn_prop_1",
            "amount": 50000,
            "currencyCode": "COP",
            "status": "settled",
            "settledAt": "2026-06-01T12:00:00.000Z",
            "fee": 1500
        },
        "candidates": [{
            "outboxId": "po_prop",
            "salePaymentId": "sp_card",
            "reference": "REF-PROP-1",
            "providerTransactionId": null,
            "amount": 50000,
            "currencyCode": "COP",
            "kind": "charge",
            "status": "approved",
            "createdAt": "2026-12-30T10:00:00.000Z"
        }],
        "recommendedOutboxId": "po_prop",
        "confidence": "high",
        "explanation": "Exact amount and rail match",
        "aiAuditLogId": "ai_1"
    });

    let extra_sql = format!(
        "INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status, opened_at)
         VALUES ('cs1', 't', 's', 'm', 'Caja 1', 10000, '{{}}', 10000, 'open', '2026-06-01T08:00:00.000Z');
         INSERT INTO sales (id, tenant_id, sale_number, subtotal, tax_amount, discount_amount, total, payment_method, payment_status, status, cash_session_id, created_by)
         VALUES ('sale1', 't', 'FAC-000001', 50000, 0, 0, 50000, 'card', 'paid', 'completed', 'cs1', 'm');
         INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, reference, created_at)
         VALUES ('sp_card', 't', 'sale1', 'card', 50000, 'REF-PROP-1', '2026-12-30T10:00:00.000Z');
         INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, reference, created_at)
         VALUES ('sp_missing', 't', 'sale1', 'card', 12000, 'REF-MISSING', '2026-12-30T10:05:00.000Z');
         INSERT INTO payment_outbox (id, tenant_id, sale_payment_id, rail_id, kind, status, amount, currency_code, reference, payload, attempts, priority, created_at, updated_at)
         VALUES
           ('po_prop', 't', 'sp_card', 'wompi', 'charge', 'approved', 50000, 'COP', 'REF-PROP-1', '{{}}', 1, 0, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
           ('po_fail', 't', NULL, 'bold', 'charge', 'dead_letter', 30000, 'COP', 'REF-ORPHAN', '{{}}', 5, 10, '2026-12-30T11:00:00.000Z', '2026-12-30T11:00:00.000Z');
         INSERT INTO payment_reconciliation_proposals (id, tenant_id, rail_id, statement_key, selected_outbox_id, status, evidence, created_at)
         VALUES ('prop_1', 't', 'wompi', '{stmt_key}', 'po_prop', 'pending', '{}', '2026-12-30T12:00:00.000Z');",
        evidence.to_string().replace('\'', "''")
    );

    let shop = Shop::new(&extra_sql);
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1. payments.getContract
    let (st, _) = call_query(&app, &cashier, "payments.getContract", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, body) = call_query(&app, &manager, "payments.getContract", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["version"], 1);
    assert_eq!(
        body["result"]["data"]["railIds"].as_array().unwrap().len(),
        6
    );
    assert!(body["result"]["data"]["rails"].get("static_qr").is_none());

    // 2. payments.peekOutbox
    let (st, body) = call_query(
        &app,
        &manager,
        "payments.peekOutbox",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = body["result"]["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "po_fail"); // priority 10 > 0

    // 3. payments.methodBreakdown
    let (st, body) = call_query(
        &app,
        &manager,
        "payments.methodBreakdown",
        Some(&json!({ "windowDays": 30 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["windowDays"], 30);
    assert_eq!(
        body["result"]["data"]["entries"].as_array().unwrap().len(),
        2
    );

    // 4. payments.reconciliation
    let (st, body) = call_query(
        &app,
        &manager,
        "payments.reconciliation",
        Some(&json!({ "limit": 50 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reconciliation: {body}");
    let rec = &body["result"]["data"];
    assert_eq!(rec["summary"]["tendersScanned"], 2);
    assert_eq!(rec["summary"]["outboxRows"], 2);
    assert_eq!(rec["summary"]["matched"], 1);
    assert_eq!(rec["summary"]["missingProviderReferences"], 1);
    assert_eq!(rec["summary"]["providerIssues"], 1);
    assert_eq!(rec["byRail"].as_array().unwrap().len(), 6);

    // 5. payments.retryOutbox (dead_letter succeeds; approved fails PAYMENT_OUTBOX_NOT_RETRIABLE)
    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.retryOutbox",
        &json!({ "outboxId": "po_prop" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PAYMENT_OUTBOX_NOT_RETRIABLE"
    );

    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.retryOutbox",
        &json!({ "outboxId": "po_fail" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["status"], "queued");
    assert_eq!(body["result"]["data"]["attempts"], 0);

    // 6. payments.listProposals & payments.reviewProposal
    let (st, body) = call_query(
        &app,
        &manager,
        "payments.listProposals",
        Some(&json!({ "status": "pending" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"].as_array().unwrap().len(), 1);

    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.reviewProposal",
        &json!({ "proposalId": "prop_1", "decision": "approve" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reviewProposal: {body}");
    assert_eq!(body["result"]["data"]["status"], "approved");

    // Idempotent repeat of approve succeeds; conflicting reject fails PAYMENT_PROPOSAL_NOT_PENDING
    let (st, _) = call_mutation(
        &app,
        &admin,
        "payments.reviewProposal",
        &json!({ "proposalId": "prop_1", "decision": "approve" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.reviewProposal",
        &json!({ "proposalId": "prop_1", "decision": "reject" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PAYMENT_PROPOSAL_NOT_PENDING"
    );

    // 7. payments.markSettled (settle po_fail, then idempotent update of providerTransactionId)
    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.markSettled",
        &json!({ "outboxId": "po_fail", "providerTransactionId": "bold_tx_1" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["status"], "settled");
    assert_eq!(body["result"]["data"]["providerTransactionId"], "bold_tx_1");

    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.markSettled",
        &json!({ "outboxId": "po_fail", "providerTransactionId": "bold_tx_2" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["providerTransactionId"], "bold_tx_2");
}

#[tokio::test]
async fn payments_presentations_wallet_charges_and_transfer_reconciliation() {
    let extra_sql = "
        INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status, opened_at)
        VALUES ('cs1', 't', 's', 'm', 'Caja 1', 10000, '{}', 10000, 'open', '2026-06-01T08:00:00.000Z');
        INSERT INTO site_transfer_destinations (id, tenant_id, site_id, position, kind, label, account)
        VALUES ('dest1', 't', 's', 0, 'nequi', 'Nequi Caja', '3001234567');
        INSERT INTO sales (id, tenant_id, sale_number, subtotal, tax_amount, discount_amount, total, payment_method, payment_status, status, cash_session_id, created_by)
        VALUES ('sale_tr', 't', 'FAC-000010', 100000, 0, 0, 100000, 'transfer', 'paid', 'completed', 'cs1', 'm');
        INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, confirmation_status, transfer_destination_id, created_at)
        VALUES ('sp_tr1', 't', 'sale_tr', 'transfer', 100000, 'pending', 'dest1', '2026-12-30T10:00:00.000Z');
        INSERT INTO payment_outbox (id, tenant_id, rail_id, kind, status, amount, currency_code, reference, provider_transaction_id, payload, created_at, updated_at)
        VALUES
          ('wc_ok', 't', 'nequi', 'charge', 'submitting', 25000, 'COP', 'pv-wc1', 'nequi_approve_1', '{\"source\":\"register\",\"siteId\":\"s\"}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
          ('wc_pend', 't', 'nequi', 'charge', 'submitting', 25000, 'COP', 'pv-wc2', 'nequi_pending_2', '{\"source\":\"register\",\"siteId\":\"s\"}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
    ";
    let shop = Shop::new(extra_sql);
    let app = shop.router();
    let manager = login_with_device(&app, "mgr@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1. Wallet charges: startWalletCharge, walletChargeStatus, cancelWalletCharge
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "payments.startWalletCharge",
        &json!({ "siteId": "s", "amount": 25000 }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["mode"], "manual");
    assert_eq!(body["result"]["data"]["providerUnavailable"], false);

    let (st, body) = call_query(
        &app,
        &cashier,
        "payments.walletChargeStatus",
        Some(&json!({ "chargeId": "wc_ok" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["status"], "approved");

    let (st, body) = call_mutation(
        &app,
        &cashier,
        "payments.cancelWalletCharge",
        &json!({ "chargeId": "wc_pend" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["status"], "declined");

    // 2. Presentations: startPresentation, presentation, openPresentations, linkPresentation, closePresentation
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "payments.startPresentation",
        &json!({
            "siteId": "s",
            "destinationId": "dest1",
            "amount": 100000,
            "idempotencyKey": "pres-key-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "startPresentation: {body}");
    let pres1_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["result"]["data"]["status"], "presented");

    // Idempotent replay returns same presentation; different amount conflicts
    let (st, replay) = call_mutation(
        &app,
        &cashier,
        "payments.startPresentation",
        &json!({
            "siteId": "s",
            "destinationId": "dest1",
            "amount": 100000,
            "idempotencyKey": "pres-key-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay["result"]["data"]["id"], pres1_id);

    let (st, _) = call_mutation(
        &app,
        &cashier,
        "payments.startPresentation",
        &json!({
            "siteId": "s",
            "destinationId": "dest1",
            "amount": 90000,
            "idempotencyKey": "pres-key-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, body) = call_query(
        &app,
        &cashier,
        "payments.presentation",
        Some(&json!({ "presentationId": pres1_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["destination"]["label"], "Nequi Caja");

    let (st, body) = call_query(
        &app,
        &cashier,
        "payments.openPresentations",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"].as_array().unwrap().len(), 1);

    let (st, body) = call_mutation(
        &app,
        &cashier,
        "payments.linkPresentation",
        &json!({
            "presentationId": pres1_id,
            "siteId": "s",
            "amount": 100000,
            "saleId": "sale_tr",
            "salePaymentId": "sp_tr1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "linkPresentation: {body}");
    assert_eq!(body["result"]["data"]["status"], "linked");

    // Closing a linked presentation fails with PAYMENT_PRESENTATION_LINKED
    let (st, body) = call_mutation(
        &app,
        &manager,
        "payments.closePresentation",
        &json!({ "presentationId": pres1_id, "note": "Should fail" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "PAYMENT_PRESENTATION_LINKED"
    );

    // Second presentation -> close administratively
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "payments.startPresentation",
        &json!({
            "siteId": "s",
            "destinationId": "dest1",
            "amount": 50000,
            "idempotencyKey": "pres-key-2"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pres2_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    let (st, body) = call_mutation(
        &app,
        &manager,
        "payments.closePresentation",
        &json!({ "presentationId": pres2_id, "note": "Customer paid cash instead" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["status"], "closed_admin");

    // 3. Transfer reconciliation: pendingTransfers, registerManualDeposit, transferReconciliation, resolveTransferReconciliation
    let (st, body) = call_query(
        &app,
        &cashier,
        "payments.pendingTransfers",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let cashier_rows = body["result"]["data"].as_array().unwrap();
    assert_eq!(cashier_rows.len(), 1);
    assert_eq!(cashier_rows[0]["presentationId"], pres1_id);
    assert!(cashier_rows[0].get("deposits").is_none()); // hidden from cashier

    // Partial deposit of 60000 -> needs_reconciliation
    let (st, body) = call_mutation(
        &app,
        &manager,
        "payments.registerManualDeposit",
        &json!({
            "siteId": "s",
            "saleId": "sale_tr",
            "salePaymentId": "sp_tr1",
            "verifiedAmount": 60000,
            "reference": "BANK-001",
            "idempotencyKey": "dep-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "registerManualDeposit: {body}");
    assert_eq!(body["result"]["data"]["appliedAmount"], 60000.0);
    assert_eq!(body["result"]["data"]["surplusAmount"], 0.0);
    assert_eq!(body["result"]["data"]["status"], "needs_reconciliation");

    // transferReconciliation returns counters, presentationCounters, depositMetrics, rows with deposits
    let (st, body) = call_query(
        &app,
        &manager,
        "payments.transferReconciliation",
        Some(&json!({ "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "transferReconciliation: {body}");
    let tr = &body["result"]["data"];
    assert_eq!(tr["counters"]["needs_reconciliation"], 1);
    assert_eq!(tr["presentationCounters"]["unlinked"], 1); // pres2 closed_admin
    assert_eq!(tr["depositMetrics"]["partialOrMultipleDeposits"], 1);
    assert_eq!(tr["rows"][0]["deposits"].as_array().unwrap().len(), 1);

    // Resolve shortfall with accept_shortfall -> manual_confirmed
    let (st, body) = call_mutation(
        &app,
        &manager,
        "payments.resolveTransferReconciliation",
        &json!({
            "siteId": "s",
            "saleId": "sale_tr",
            "salePaymentId": "sp_tr1",
            "resolution": "accept_shortfall",
            "note": "Approved small customer discount difference",
            "idempotencyKey": "res-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "resolveTransferReconciliation: {body}");
    assert_eq!(body["result"]["data"]["status"], "manual_confirmed");
    assert_eq!(body["result"]["data"]["remainingAmount"], 0.0);
    assert_eq!(body["result"]["data"]["replayed"], false);

    // Replay same resolution key -> replayed: true
    let (st, body) = call_mutation(
        &app,
        &manager,
        "payments.resolveTransferReconciliation",
        &json!({
            "siteId": "s",
            "saleId": "sale_tr",
            "salePaymentId": "sp_tr1",
            "resolution": "accept_shortfall",
            "note": "Approved small customer discount difference",
            "idempotencyKey": "res-1"
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["replayed"], true);
}

#[tokio::test]
async fn payments_paired_terminal_site_confinement_blocks_cross_site_outbox_and_business_wide() {
    let extra_sql = "
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s2', 't', 'co', 'Sede 2', 1);
        INSERT INTO payment_outbox (id, tenant_id, rail_id, kind, status, amount, currency_code, reference, payload, created_at, updated_at)
        VALUES
          ('pres_s2', 't', 'static_qr', 'presentation', 'presented', 15000, 'COP', 'k2', '{\"source\":\"register\",\"siteId\":\"s2\",\"destination\":{\"id\":\"d2\",\"label\":\"N\",\"kind\":\"nequi\"}}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
          ('wc_s2', 't', 'nequi', 'charge', 'submitting', 15000, 'COP', 'r2', '{\"source\":\"register\",\"siteId\":\"s2\"}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
    ";
    let shop = Shop::new(extra_sql);
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // Pair admin's device to site 's'
    {
        let state = shop.state();
        state
            .db
            .with_conn(|conn| -> Result<(), pv_db::DbError> {
                conn.execute(
                    "UPDATE devices SET authority_role = 'hub_client', paired_site_id = 's' WHERE id = ?1",
                    [&admin.device_id],
                )?;
                Ok(())
            })
            .unwrap();
    }

    // Cross-site presentation lookup is blocked by siteOfPayment guard
    let (st, body) = call_query(
        &app,
        &admin,
        "payments.presentation",
        Some(&json!({ "presentationId": "pres_s2" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );

    // Cross-site walletChargeStatus is blocked by siteOfPayment guard
    let (st, body) = call_query(
        &app,
        &admin,
        "payments.walletChargeStatus",
        Some(&json!({ "chargeId": "wc_s2" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );

    // Business-wide payments.reconciliation is blocked on multi-site paired terminal
    let (st, body) = call_query(
        &app,
        &admin,
        "payments.reconciliation",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );
}

#[tokio::test]
async fn payments_mark_settled_idempotency_and_external_order_with_lots_goes_upstream() {
    let extra = "
        INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status, opened_at)
        VALUES ('cs-lot', 't', 's', 'm', 'Caja 1', 50000, '{}', 50000, 'open', '2026-06-01T08:00:00.000Z');
        INSERT INTO products (id, tenant_id, name, sku, price, cost, tax_rate, tax_kind, tracks_stock, tracks_lots, tracks_serials, currency_code, is_active)
        VALUES ('p-lot', 't', 'Lot Product', 'SKU-LOT', 10000, 5000, 0, 'iva', 1, 1, 0, 'COP', 1);
        INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
        VALUES ('u-lot', 't', 'Unidad', 'und', 1);
        INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
        VALUES ('uxp-lot', 'p-lot', 'u-lot', 1, 10000, 1);
        INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
        VALUES ('ib-lot', 't', 's', 'p-lot', 10);
        INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost, carrying_value_cents, valuation_quantity, status, received_at)
        VALUES ('lot-1', 't', 's', 'p-lot', 'L-1', '2028-06-30', 10, 5000, 5000000, 10, 'active', '2026-12-30T10:00:00.000Z');
        INSERT INTO payment_outbox (id, tenant_id, rail_id, kind, status, amount, currency_code, reference, payload, created_at, updated_at)
        VALUES ('po-idem', 't', 'nequi', 'charge', 'approved', 12000, 'COP', 'ref-idem', '{\"source\":\"manual\",\"siteId\":\"s\"}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
    ";
    let shop = Shop::encrypted_shop(extra);
    let app = shop.router_with_upstream().await;
    let admin = login_with_device(&app, "m@t.co").await;

    // 1. markSettled idempotency: repeated call writes no second audit row and preserves txn id
    let (st, _) = call_mutation(
        &app,
        &admin,
        "payments.markSettled",
        &json!({ "outboxId": "po-idem", "providerTransactionId": "TXN-1" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = call_mutation(
        &app,
        &admin,
        "payments.markSettled",
        &json!({ "outboxId": "po-idem", "providerTransactionId": "TXN-1" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body_none) = call_mutation(
        &app,
        &admin,
        "payments.markSettled",
        &json!({ "outboxId": "po-idem" }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body_none}");
    assert_eq!(
        body_none["result"]["data"]["providerTransactionId"],
        "TXN-1"
    );

    let audit_count: i64 = shop
        .state()
        .db
        .with_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE resource_id = 'po-idem' AND action = 'payment.mark_settled'",
                [],
                |r| r.get(0),
            )
            .map_err(pv_db::DbError::from)
        })
        .unwrap();
    assert_eq!(audit_count, 1, "expected exactly 1 audit log row");

    // 2. externalOrders.accept forwards a lot-tracked product without mutating stock
    let secret = sample_secret(0x77);
    let (st, conn_res) = call_mutation(
        &app,
        &admin,
        "externalOrders.createConnector",
        &json!({
            "siteId": "s",
            "name": "Lot Sandbox",
            "adapter": "sandbox_v1",
            "secret": secret
        }),
        Some("lot-conn-1"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createConnector: {conn_res}");
    let conn_id = conn_res["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let now_ms = now_epoch_ms();
    let order_body = json!({
        "schemaVersion": 1,
        "eventId": "evt-lot-1",
        "orderId": "ext-lot-1",
        "kind": "order.created",
        "order": {
            "customerName": "Ana",
            "phone": "3001234567",
            "address": "Calle 10 # 20-30",
            "currencyCode": "COP",
            "quotedTotal": 10000,
            "items": [{ "productCode": "SKU-LOT", "quantity": 1 }]
        }
    })
    .to_string();
    let sig = sign_external_order_envelope(
        &secret,
        &conn_id,
        now_ms,
        "nonce_lot_123456789",
        &order_body,
    )
    .unwrap();
    let (st, recv) = call_public_mutation(
        &app,
        "externalOrders.receive",
        &json!({
            "connectorId": conn_id,
            "timestamp": now_ms,
            "nonce": "nonce_lot_123456789",
            "body": order_body,
            "signature": sig
        }),
        LOCAL,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "receive lot: {recv}");
    let (st, list_res) = call_query(
        &app,
        &admin,
        "externalOrders.list",
        Some(&json!({ "siteId": "s", "status": "received", "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "list lot: {list_res}");
    let order_id = list_res["result"]["data"]["rows"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, q) = call_query(
        &app,
        &admin,
        "externalOrders.quote",
        Some(&json!({ "siteId": "s", "id": order_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "quote lot: {q}");
    let fp = q["result"]["data"]["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, acc) = call_mutation(
        &app,
        &admin,
        "externalOrders.accept",
        &json!({
            "siteId": "s",
            "id": order_id,
            "expectedVersion": 1,
            "fingerprint": fp,
            "confirmedLocalPricing": true
        }),
        Some("lot-accept-1"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{acc}");
    assert_eq!(acc["result"]["data"], json!({ "forwarded": true }));
    let on_hand: f64 = shop
        .state()
        .db
        .with_conn(|conn| {
            conn.query_row(
                "SELECT on_hand FROM inventory_balances WHERE id = 'ib-lot'",
                [],
                |r| r.get(0),
            )
            .map_err(pv_db::DbError::from)
        })
        .unwrap();
    assert_eq!(on_hand, 10.0, "inventory_balances must not change here");
}

#[tokio::test]
async fn external_order_quantity_errors_use_the_sale_codes() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, currency_code, sell_by_fraction, fraction_step, fraction_minimum)
         VALUES ('p-whole', 't', 'Caja', 'WHOLE', 1000, 'COP', 0, NULL, NULL),
                ('p-frac', 't', 'Queso', 'FRAC', 1000, 'COP', 1, 0.5, 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
         VALUES ('ux-w', 'p-whole', 'un', 1, 1000, 1), ('ux-f', 'p-frac', 'un', 1, 1000, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('b-w', 't', 's', 'p-whole', 10), ('b-f', 't', 's', 'p-frac', 10);
         INSERT INTO external_order_connectors (id, tenant_id, site_id, name, adapter, sealed_secret)
         VALUES ('con', 't', 's', 'Sandbox', 'sandbox_v1', 'sealed');",
    );
    let app = shop.router();
    let manager = login_with_device(&app, "mgr@t.co").await;
    let conn = Connection::open(&shop.config.db_path).unwrap();
    for (sku, quantity, code, product) in [
        ("WHOLE", 1.5, "SALE_QUANTITY_NOT_WHOLE", "Caja"),
        ("FRAC", 0.5, "SALE_QUANTITY_BELOW_MINIMUM", "Queso"),
        ("FRAC", 1.3, "SALE_QUANTITY_NOT_ALIGNED", "Queso"),
    ] {
        let snapshot = json!({
            "customerName": "Ana", "phone": "3001234567", "address": "Calle 10",
            "currencyCode": "COP", "quotedTotal": 1000,
            "items": [{ "productCode": sku, "quantity": quantity }],
        });
        conn.execute(
            "INSERT INTO external_orders (id, tenant_id, site_id, connector_id, external_id, status, snapshot, create_hash)
             VALUES (?1, 't', 's', 'con', ?1, 'received', ?2, 'h')",
            [code, &snapshot.to_string()],
        )
        .unwrap();
        let (_, body) = call_query(
            &app,
            &manager,
            "externalOrders.quote",
            Some(&json!({ "siteId": "s", "id": code })),
        )
        .await;
        assert_eq!(body["error"]["data"]["errorCode"], code, "{body}");
        assert_eq!(body["error"]["data"]["errorDetails"]["product"], product);
    }
}
