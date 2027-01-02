//! End-to-end HTTP contract tests proving native Rust parity (zero Fastify fallback) for
//! `auditLogs`, `dataRetention`, `customers` privacy, and `tenantLocale`.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_db::audit::{
    AuditAnchorKey, WriteAuditLogArgs, canonical_audit_payload, sha256_hex, write_audit_log_in_tx,
};
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, TransactionBehavior, backup::Backup, params};
use serde_json::{Value, json};
use support::{LOCAL, PASSWORD, server_config};
use tempfile::TempDir;
use tower::ServiceExt;

const ANCHOR_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Shop {
    _dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    fn new(extra_sql: &str) -> Self {
        Self::with_setup(extra_sql, |_| {})
    }

    fn with_setup<F>(extra_sql: &str, setup: F) -> Self
    where
        F: FnOnce(&mut Connection),
    {
        static HASH: OnceLock<String> = OnceLock::new();
        let hash = HASH.get_or_init(|| security::hash_password_blocking(PASSWORD).unwrap());
        let mut conn = seeded_shop();
        conn.execute("UPDATE users SET password_hash = ?1", [hash])
            .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('m', 't', 'm@t.co', 'Admin M', ?1, 'admin')",
            [hash],
        )
        .unwrap();
        if !extra_sql.is_empty() {
            conn.execute_batch(extra_sql).unwrap();
        }
        setup(&mut conn);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();

        // Deliberately configure an unreachable upstream Fastify URL so any accidental
        // `FallbackToFastify` fails loudly instead of silently proxying.
        let config = ServerConfig {
            upstream_fastify_url: Some("http://127.0.0.1:1".to_string()),
            audit_anchor_key: Some(ANCHOR_SECRET.to_string()),
            ..server_config(&path)
        };
        Self { _dir: dir, config }
    }

    fn router(&self) -> Router {
        build_router(AppState::open(self.config.clone()).unwrap())
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.config.db_path).unwrap()
    }
}

fn post_mutation(path: &str, input: &Value) -> Request<Body> {
    Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap()
}

fn get_query(path: &str, input: Option<&Value>) -> Request<Body> {
    let uri = match input {
        Some(v) => {
            let encoded: String =
                url::form_urlencoded::byte_serialize(v.to_string().as_bytes()).collect();
            format!("/api/trpc/{path}?input={encoded}")
        }
        None => format!("/api/trpc/{path}"),
    };
    Request::get(uri)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap()
}

async fn json_body(response: Response<Body>) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&bytes)))
}

async fn send(app: &Router, request: Request<Body>) -> Value {
    json_body(app.clone().oneshot(request).await.unwrap()).await
}

async fn login_admin(app: &Router) -> String {
    let res = send(
        app,
        post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        ),
    )
    .await;
    res["result"]["data"]["token"]
        .as_str()
        .unwrap_or_else(|| panic!("{res}"))
        .to_string()
}

fn signed(token: &str, mut request: Request<Body>) -> Request<Body> {
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

#[tokio::test]
async fn audit_logs_list_validates_canonical_enums_natively() {
    let key = AuditAnchorKey::from_source(ANCHOR_SECRET);
    let shop = Shop::with_setup("", |conn| {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        write_audit_log_in_tx(
            &tx,
            Some(&key),
            &WriteAuditLogArgs {
                tenant_id: "t",
                actor_id: "m",
                action: "sale.changeTable",
                resource_type: "sale",
                resource_id: "sale-1",
                before: Some(&json!({"tableId": "tbl-1"})),
                after: Some(&json!({"tableId": "tbl-2"})),
                metadata: None,
                operation_id: None,
                id: None,
                created_at: Some("2026-10-01T10:00:00.000Z"),
            },
        )
        .unwrap();
        write_audit_log_in_tx(
            &tx,
            Some(&key),
            &WriteAuditLogArgs {
                tenant_id: "t",
                actor_id: "m",
                action: "ai.anomaly.detected",
                resource_type: "cashier",
                resource_id: "u",
                before: None,
                after: None,
                metadata: Some(&json!({"kind": "voidRate"})),
                operation_id: None,
                id: None,
                created_at: Some("2026-10-02T10:00:00.000Z"),
            },
        )
        .unwrap();
        tx.commit().unwrap();
    });

    let app = shop.router();
    let token = login_admin(&app).await;

    // Mixed-case canonical action succeeds natively even when proxy is configured.
    let by_action = send(
        &app,
        signed(
            &token,
            get_query(
                "auditLogs.list",
                Some(&json!({ "action": "sale.changeTable" })),
            ),
        ),
    )
    .await;
    let items = by_action["result"]["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{by_action}"));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["action"], "sale.changeTable");
    assert_eq!(items[0]["resourceId"], "sale-1");

    // Legacy canonical resourceType ("cashier") succeeds natively.
    let by_resource = send(
        &app,
        signed(
            &token,
            get_query(
                "auditLogs.list",
                Some(&json!({ "resourceType": "cashier" })),
            ),
        ),
    )
    .await;
    let res_items = by_resource["result"]["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{by_resource}"));
    assert_eq!(res_items.len(), 1);
    assert_eq!(res_items[0]["action"], "ai.anomaly.detected");

    // Unknown action is rejected with Zod-compatible BAD_REQUEST.
    let bad_action = send(
        &app,
        signed(
            &token,
            get_query("auditLogs.list", Some(&json!({ "action": "sale.made_up" }))),
        ),
    )
    .await;
    assert_eq!(bad_action["error"]["data"]["code"], "BAD_REQUEST");
    assert!(
        bad_action["error"]["data"]["zodError"]["fieldErrors"]["action"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "expected action field error: {bad_action}"
    );

    // Unknown resourceType is rejected with Zod-compatible BAD_REQUEST.
    let bad_rt = send(
        &app,
        signed(
            &token,
            get_query(
                "auditLogs.list",
                Some(&json!({ "resourceType": "bogus_entity" })),
            ),
        ),
    )
    .await;
    assert_eq!(bad_rt["error"]["data"]["code"], "BAD_REQUEST");
    assert!(
        bad_rt["error"]["data"]["zodError"]["fieldErrors"]["resourceType"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "expected resourceType field error: {bad_rt}"
    );
}

#[tokio::test]
async fn data_retention_run_now_redacts_expired_chained_audits_and_passes_verify_chain() {
    let key = AuditAnchorKey::from_source(ANCHOR_SECRET);
    let shop = Shop::with_setup(
        "INSERT INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, created_at
         ) VALUES (
            'legacy-op-1', 't', 'm', 'sale.void', 'sale', 'old-sale-0',
            '{\"status\":\"completed\"}', NULL, NULL, '2020-01-01T00:00:00.000Z'
         );
         INSERT INTO ai_audit_log (
            id, tenant_id, user_id, feature, provider_id, model_id,
            input_tokens, output_tokens, cost_usd, duration_ms, created_at
         ) VALUES (
            'ai-old-1', 't', 'm', 'copilot', 'openai', 'gpt-4o',
            100, 50, 0.001, 250, '2020-01-01T00:00:00.000Z'
         );
         INSERT INTO sync_outbox (
            id, tenant_id, entity_type, entity_id, operation, payload, status, created_at, updated_at
         ) VALUES (
            'outbox-old-1', 't', 'products', 'p', 'update', '{\"id\":\"p\"}', 'synced',
            '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z'
         );",
        |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "sale.void",
                    resource_type: "sale",
                    resource_id: "old-sale-1",
                    before: Some(&json!({"status": "completed", "total": 1000})),
                    after: Some(&json!({"status": "voided"})),
                    metadata: Some(&json!({"reason": "expired operational row"})),
                    operation_id: None,
                    id: Some("chained-op-old"),
                    created_at: Some("2020-02-01T00:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "customer.personal_data.export",
                    resource_type: "customer",
                    resource_id: "cust-old",
                    before: None,
                    after: None,
                    metadata: Some(&json!({"schemaVersion": 5})),
                    operation_id: None,
                    id: Some("chained-priv-old"),
                    created_at: Some("2020-02-02T00:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "cash_session.open",
                    resource_type: "cash_session",
                    resource_id: "cs-fresh",
                    before: None,
                    after: Some(&json!({"status": "open"})),
                    metadata: None,
                    operation_id: None,
                    id: Some("chained-op-fresh"),
                    created_at: Some("2026-12-30T00:00:00.000Z"),
                },
            )
            .unwrap();
            tx.commit().unwrap();
        },
    );

    let app = shop.router();
    let token = login_admin(&app).await;

    let policy_res = send(
        &app,
        signed(
            &token,
            post_mutation(
                "dataRetention.update",
                &json!({
                    "operationalAuditDays": 365,
                    "privacyAuditDays": 365,
                    "aiAuditDays": 30,
                    "syncedOutboxDays": 7
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        policy_res["result"]["data"]["policy"]["operationalAuditDays"],
        365
    );

    let preview = send(
        &app,
        signed(&token, get_query("dataRetention.preview", None)),
    )
    .await;
    assert_eq!(
        preview["result"]["data"]["operationalAuditLogs"]["count"],
        2
    );
    assert_eq!(preview["result"]["data"]["privacyAuditLogs"]["count"], 1);
    assert_eq!(preview["result"]["data"]["aiAuditLogs"]["count"], 1);
    assert_eq!(preview["result"]["data"]["syncedOutboxRows"]["count"], 1);
    assert_eq!(preview["result"]["data"]["total"], 5);

    let sweep = send(
        &app,
        signed(&token, post_mutation("dataRetention.runNow", &json!({}))),
    )
    .await;
    assert_eq!(
        sweep["result"]["data"]["deleted"]["operationalAuditLogs"], 2,
        "unexpected sweep response: {sweep}"
    );
    assert_eq!(sweep["result"]["data"]["deleted"]["privacyAuditLogs"], 1);
    assert_eq!(sweep["result"]["data"]["deleted"]["aiAuditLogs"], 1);
    assert_eq!(sweep["result"]["data"]["deleted"]["syncedOutboxRows"], 1);
    assert_eq!(sweep["result"]["data"]["deleted"]["total"], 5);

    // Verify chain passes with HMAC anchor intact after redaction + sweep audit append.
    let verified = send(
        &app,
        signed(&token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");
    assert_eq!(verified["result"]["data"]["anchored"], true, "{verified}");
    // 3 initial chained rows + dataRetention.update + dataRetention.runNow = 5
    assert_eq!(verified["result"]["data"]["checkedCount"], 5, "{verified}");
    assert_eq!(
        verified["result"]["data"]["unchainedCount"], 0,
        "{verified}"
    );

    // Confirm scrubbed payloads on expired chained rows & preservation of fresh row.
    let conn = shop.open_db();
    for redacted_id in ["chained-op-old", "chained-priv-old"] {
        let (before, after, meta, redacted_at): (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT before, after, metadata, redacted_at FROM audit_logs WHERE id = ?1",
                params![redacted_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert!(before.is_none());
        assert!(after.is_none());
        assert!(meta.is_none());
        assert!(redacted_at.is_some());
    }
    let fresh_after: Option<String> = conn
        .query_row(
            "SELECT after FROM audit_logs WHERE id = 'chained-op-fresh'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(fresh_after.is_some());

    // Second preview must not re-count already-redacted chained rows.
    let preview_after = send(
        &app,
        signed(&token, get_query("dataRetention.preview", None)),
    )
    .await;
    assert_eq!(preview_after["result"]["data"]["total"], 0);
}

#[tokio::test]
async fn customer_privacy_export_anonymize_and_delete_handle_chained_audits_and_promotions_natively()
 {
    let key = AuditAnchorKey::from_source(ANCHOR_SECRET);
    let shop = Shop::with_setup(
        "INSERT INTO customers (id, tenant_id, name, email, phone, address, version, sync_version, privacy_status)
         VALUES
           ('cust-linked', 't', 'María José', 'maria@example.com', '3001112222', 'Calle 1', 1, 1, 'active'),
           ('cust-other', 't', 'Otro Cliente', 'otro@example.com', NULL, NULL, 1, 1, 'active'),
           ('cust-unlinked', 't', 'Carlos Ruiz', 'carlos@example.com', NULL, NULL, 1, 1, 'active');

         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs-priv', 't', 's', 'm', 'R1', 0, 0, '[]');

         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, customer_id,
                            customer_name_snapshot, status, created_by, subtotal, tax_amount,
                            total, currency_code, payment_method)
         VALUES ('sale-priv', 't', 'cs-priv', 'V-PRIV-1', 'cust-linked', 'María José',
                 'completed', 'm', 1000, 0, 1000, 'COP', 'cash');

         INSERT INTO sale_items (id, sale_id, product_id, quantity, unit_price, total, currency_code)
         VALUES ('si-priv', 'sale-priv', 'p', 1, 1000, 1000, 'COP');

         INSERT INTO promotions (
            id, tenant_id, name, status, rule_kind, discount_pct, customer_id,
            min_quantity, priority, combinable, source, version, created_by, updated_by
         ) VALUES
           ('promo-excl-linked', 't', 'VIP María José', 'active', 'percentage', 10, 'cust-linked',
            1, 0, 0, 'manual', 1, 'm', 'm'),
           ('promo-reassigned', 't', 'Plan María José', 'active', 'percentage', 5, 'cust-other',
            1, 0, 0, 'manual', 2, 'm', 'm'),
           ('promo-excl-unlinked', 't', 'Descuento Carlos Ruiz', 'active', 'percentage', 15, 'cust-unlinked',
            1, 0, 0, 'manual', 1, 'm', 'm');

         INSERT INTO sale_item_promotions (
            id, tenant_id, sale_item_id, promotion_id, promotion_version, name_snapshot,
            discount_pct, discount_amount, priority, combinable, position, source
         ) VALUES (
            'sip-priv', 't', 'si-priv', 'promo-excl-linked', 1, 'VIP María José',
            10, 100, 0, 0, 0, 'manual'
         );

         INSERT INTO delivery_orders (
            id, tenant_id, site_id, customer_id, customer_name, customer_phone,
            address, status, total_amount
         ) VALUES (
            'del-priv', 't', 's', 'cust-linked', 'María José', '3001112222',
            'Calle 1', 'delivered', 1000
         );

         INSERT INTO pharmacy_customer_allergies (
            id, tenant_id, customer_id, active_ingredient, active_ingredient_normalized,
            severity, created_by
         ) VALUES (
            'allergy-1', 't', 'cust-linked', 'Penicilina', 'penicilina', 'severe', 'm'
         );",
        |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "customer.credit_limit.update",
                    resource_type: "customer",
                    resource_id: "cust-linked",
                    before: Some(&json!({"creditLimit": 0})),
                    after: Some(&json!({"creditLimit": 50000})),
                    metadata: Some(&json!({"customerName": "María José"})),
                    operation_id: None,
                    id: Some("audit-cust-linked"),
                    created_at: Some("2026-10-01T00:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "pharmacy.customer_allergy.create",
                    resource_type: "pharmacy_customer_allergy",
                    resource_id: "allergy-1",
                    before: None,
                    after: Some(&json!({"customerId": "cust-linked", "activeIngredient": "Penicilina"})),
                    metadata: None,
                    operation_id: None,
                    id: Some("audit-allergy-linked"),
                    created_at: Some("2026-10-01T01:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "promotion.create",
                    resource_type: "promotion",
                    resource_id: "promo-excl-linked",
                    before: None,
                    after: Some(&json!({"customerId": "cust-linked", "name": "VIP María José"})),
                    metadata: None,
                    operation_id: None,
                    id: Some("audit-promo-excl"),
                    created_at: Some("2026-10-01T02:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "promotion.update",
                    resource_type: "promotion",
                    resource_id: "promo-reassigned",
                    before: Some(&json!({"customerId": "cust-linked", "name": "Plan María José"})),
                    after: Some(&json!({"customerId": "cust-other", "name": "Plan María José"})),
                    metadata: None,
                    operation_id: None,
                    id: Some("audit-promo-reassigned"),
                    created_at: Some("2026-10-01T03:00:00.000Z"),
                },
            )
            .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "customer.credit_limit.update",
                    resource_type: "customer",
                    resource_id: "cust-unlinked",
                    before: Some(&json!({"creditLimit": 0})),
                    after: Some(&json!({"creditLimit": 10000})),
                    metadata: Some(&json!({"customerName": "Carlos Ruiz"})),
                    operation_id: None,
                    id: Some("audit-cust-unlinked"),
                    created_at: Some("2026-10-01T04:00:00.000Z"),
                },
            )
            .unwrap();
            tx.commit().unwrap();
        },
    );

    let app = shop.router();
    let token = login_admin(&app).await;

    // 1. Export personal data for linked customer.
    let exported = send(
        &app,
        signed(
            &token,
            post_mutation(
                "customers.exportPersonalData",
                &json!({ "id": "cust-linked" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        exported["result"]["data"]["subject"]["name"], "María José",
        "{exported}"
    );
    assert_eq!(
        exported["result"]["data"]["records"]["pharmacyCustomerAllergies"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 2. Preview disposition.
    let preview = send(
        &app,
        signed(
            &token,
            get_query(
                "customers.previewPersonalDataDisposition",
                Some(&json!({ "id": "cust-linked" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        preview["result"]["data"]["disposition"], "anonymize",
        "{preview}"
    );
    assert_eq!(preview["result"]["data"]["exclusivePromotionsCount"], 1);

    // 3. Dispose (anonymize) linked customer with chained audits + exclusive & reassigned promotions.
    let disposed = send(
        &app,
        signed(
            &token,
            post_mutation(
                "customers.disposePersonalData",
                &json!({
                    "id": "cust-linked",
                    "version": 1,
                    "confirmation": "María José"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(disposed["result"]["data"]["success"], true, "{disposed}");
    assert_eq!(disposed["result"]["data"]["disposition"], "anonymized");

    // Verify scrubbed DB artifacts for linked customer.
    {
        let conn = shop.open_db();
        let (name, privacy_status): (String, String) = conn
            .query_row(
                "SELECT name, privacy_status FROM customers WHERE id = 'cust-linked'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(name, "—");
        assert_eq!(privacy_status, "anonymized");

        let (promo_name, promo_status, promo_cust): (String, String, Option<String>) = conn
            .query_row(
                "SELECT name, status, customer_id FROM promotions WHERE id = 'promo-excl-linked'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(promo_name, "—");
        assert_eq!(promo_status, "archived");
        assert!(promo_cust.is_none());

        let reassigned_name: String = conn
            .query_row(
                "SELECT name FROM promotions WHERE id = 'promo-reassigned'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reassigned_name, "Plan —");

        let sip_name: String = conn
            .query_row(
                "SELECT name_snapshot FROM sale_item_promotions WHERE id = 'sip-priv'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sip_name, "VIP —");

        let (del_name, del_phone, del_addr): (String, Option<String>, String) = conn
            .query_row(
                "SELECT customer_name, customer_phone, address FROM delivery_orders WHERE id = 'del-priv'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(del_name, "—");
        assert!(del_phone.is_none());
        assert_eq!(del_addr, "—");

        let allergy_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pharmacy_customer_allergies WHERE customer_id = 'cust-linked'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(allergy_count, 0);

        for redacted_id in [
            "audit-cust-linked",
            "audit-allergy-linked",
            "audit-promo-excl",
            "audit-promo-reassigned",
        ] {
            let (before, after, meta, redacted_at): (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = conn
                .query_row(
                    "SELECT before, after, metadata, redacted_at FROM audit_logs WHERE id = ?1",
                    params![redacted_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert!(before.is_none(), "{redacted_id}");
            assert!(after.is_none(), "{redacted_id}");
            assert!(meta.is_none(), "{redacted_id}");
            assert!(redacted_at.is_some(), "{redacted_id}");
        }
    }

    // 4. Delete unlinked customer with chained audit + exclusive promotion.
    let deleted = send(
        &app,
        signed(
            &token,
            post_mutation("customers.delete", &json!({ "id": "cust-unlinked" })),
        ),
    )
    .await;
    assert_eq!(deleted["result"]["data"]["success"], true, "{deleted}");
    assert_eq!(deleted["result"]["data"]["id"], "cust-unlinked");

    // 5. Audit chain must still verify as valid & HMAC-anchored across all rewrites!
    let verified = send(
        &app,
        signed(&token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");
    assert_eq!(verified["result"]["data"]["anchored"], true, "{verified}");
}

#[tokio::test]
async fn tenant_locale_update_canonicalizes_iana_aliases_natively() {
    let shop = Shop::new("");
    let app = shop.router();
    let token = login_admin(&app).await;

    for (raw_tz, expected_canonical) in [
        ("America/Argentina/Buenos_Aires", "America/Buenos_Aires"),
        ("America/Buenos_Aires", "America/Buenos_Aires"),
        ("america/bogota", "America/Bogota"),
        ("Asia/Kolkata", "Asia/Calcutta"),
        ("Europe/Kyiv", "Europe/Kiev"),
        ("America/Indiana/Indianapolis", "America/Indianapolis"),
        ("US/Eastern", "America/New_York"),
        ("Etc/UTC", "UTC"),
        ("Mexico/General", "America/Mexico_City"),
    ] {
        let updated = send(
            &app,
            signed(
                &token,
                post_mutation(
                    "tenantLocale.update",
                    &json!({
                        "countryCode": "CO",
                        "timezoneOverride": raw_tz
                    }),
                ),
            ),
        )
        .await;
        assert_eq!(
            updated["result"]["data"]["timezoneOverride"], expected_canonical,
            "raw_tz={raw_tz}, response={updated}"
        );
        assert_eq!(updated["result"]["data"]["timezone"], expected_canonical);
    }

    // Bare numeric offsets and invalid zones are rejected with TENANT_TIMEZONE_INVALID.
    for invalid_tz in ["+05:00", "-05:00", "Mars/Olympus"] {
        let bad = send(
            &app,
            signed(
                &token,
                post_mutation(
                    "tenantLocale.update",
                    &json!({
                        "countryCode": "CO",
                        "timezoneOverride": invalid_tz
                    }),
                ),
            ),
        )
        .await;
        assert_eq!(bad["error"]["data"]["code"], "BAD_REQUEST", "{bad}");
        assert_eq!(
            bad["error"]["data"]["errorCode"], "TENANT_TIMEZONE_INVALID",
            "{bad}"
        );
    }
}

#[tokio::test]
async fn non_admin_gets_forbidden_before_input_validation_on_audit_and_locale() {
    let shop = Shop::new("");
    let app = shop.router();
    let res = send(
        &app,
        post_mutation(
            "auth.login",
            &json!({ "email": "u@t.co", "password": PASSWORD }),
        ),
    )
    .await;
    let cashier_token = res["result"]["data"]["token"]
        .as_str()
        .unwrap_or_else(|| panic!("{res}"))
        .to_string();

    let audit_list = send(
        &app,
        signed(
            &cashier_token,
            get_query("auditLogs.list", Some(&json!({ "action": "bogus" }))),
        ),
    )
    .await;
    assert_eq!(
        audit_list["error"]["data"]["code"], "FORBIDDEN",
        "auditLogs.list should check admin role before input validation: {audit_list}"
    );

    let audit_summary = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "auditLogs.sensitiveSummary",
                Some(&json!({ "createdAfter": "not-a-date" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        audit_summary["error"]["data"]["code"], "FORBIDDEN",
        "auditLogs.sensitiveSummary should check admin role before input validation: {audit_summary}"
    );

    let locale_upd = send(
        &app,
        signed(
            &cashier_token,
            post_mutation("tenantLocale.update", &json!({ "countryCode": "X" })),
        ),
    )
    .await;
    assert_eq!(
        locale_upd["error"]["data"]["code"], "FORBIDDEN",
        "tenantLocale.update should check admin role before input validation: {locale_upd}"
    );
}

#[tokio::test]
async fn customer_privacy_disposition_preserves_emitted_fiscal_documents_and_forces_anonymize() {
    let shop = Shop::new(
        "INSERT OR IGNORE INTO fiscal_identification_types (
             country_code, code, abbr, name_es, name_en
         ) VALUES ('CO', '13', 'CC', 'Cédula', 'National ID');
         INSERT INTO customers (id, tenant_id, name, tax_id, email, phone, is_active, version, created_at, updated_at)
         VALUES ('cust-fisc', 't', 'Maria Fiscal', '900888777', 'maria@fisc.co', '+573001112233', 1, 1, '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z');
         INSERT INTO sales (
             id, tenant_id, sale_number, customer_id, customer_name_snapshot, customer_tax_id_snapshot,
             currency_code, subtotal, tax_amount, discount_amount, total,
             payment_method, payment_status, status, cash_session_id, created_by, created_at, updated_at
         ) VALUES (
             'sale-cf-1', 't', 'V-CF-1', 'cust-fisc', 'Maria Fiscal', '900888777',
             'COP', 10000, 0, 0, 10000, 'cash', 'paid', 'completed', 'cs', 'm',
             '2025-05-01T10:00:00.000Z', '2025-05-01T10:00:00.000Z'
         );
         INSERT INTO fiscal_numbering_resolutions (
             id, tenant_id, site_id, kind, resolution_number, prefix,
             from_number, to_number, current_number, valid_from, valid_until,
             is_active, created_at, updated_at
         ) VALUES (
             'res-cf-1', 't', 's', 'DEE', '18764000001111', 'POS',
             1, 5000, 1, '2025-01-01T05:00:00.000Z', '2027-01-01T04:59:59.000Z',
             1, '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z'
         );
         INSERT INTO fiscal_documents (
             id, tenant_id, resolution_id, source, source_id, kind, consecutive, document_number,
             cufe, status, provider_id, buyer_country_code, buyer_tax_id_type_code,
             buyer_tax_id, buyer_name, currency_code, locale_code, total_amount,
             emitted_by_user_id, emitted_at, updated_at
         ) VALUES (
             'fdoc-cf-1', 't', 'res-cf-1', 'sale', 'sale-cf-1', 'DEE', 1, 'POS1',
             'cufe-cf-1', 'accepted', 'mock-co', 'CO', '13',
             '900888777', 'Maria Fiscal', 'COP', 'es-CO', 10000,
             'm', '2025-05-01T10:00:00.000Z', '2025-05-01T10:00:00.000Z'
         );",
    );
    let app = shop.router();
    let token = login_admin(&app).await;

    let preview = send(
        &app,
        signed(
            &token,
            get_query(
                "customers.previewPersonalDataDisposition",
                Some(&json!({ "id": "cust-fisc" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        preview["result"]["data"]["disposition"], "anonymize",
        "{preview}"
    );

    let disposed = send(
        &app,
        signed(
            &token,
            post_mutation(
                "customers.disposePersonalData",
                &json!({ "id": "cust-fisc", "version": 1, "confirmation": "Maria Fiscal" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        disposed["result"]["data"]["disposition"], "anonymized",
        "{disposed}"
    );

    let conn = shop.open_db();
    let (buyer_name, buyer_tax_id): (String, String) = conn
        .query_row(
            "SELECT buyer_name, buyer_tax_id FROM fiscal_documents WHERE id = 'fdoc-cf-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(buyer_name, "Maria Fiscal");
    assert_eq!(buyer_tax_id, "900888777");
}

#[tokio::test]
async fn repeating_decimal_in_one_audit_row_blocks_neither_verification_nor_redaction() {
    let key = AuditAnchorKey::from_source(ANCHOR_SECRET);
    let shop = Shop::with_setup(
        "INSERT INTO customers (id, tenant_id, name, version, sync_version, privacy_status)
         VALUES ('c-dispose', 't', 'Carlos Ruiz', 1, 1, 'active'),
                ('c-delete', 't', 'Ana Gil', 1, 1, 'active');",
        |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            for (action, resource_type, resource_id, metadata, created_at) in [
                (
                    "customer.credit_limit.update",
                    "customer",
                    "c-dispose",
                    json!({ "customerName": "Carlos Ruiz" }),
                    "2026-09-01T00:00:00.000Z",
                ),
                (
                    "customer.credit_limit.update",
                    "customer",
                    "c-delete",
                    json!({ "customerName": "Ana Gil" }),
                    "2026-09-02T00:00:00.000Z",
                ),
                (
                    "sale.void",
                    "sale",
                    "old-sale",
                    json!({ "reason": "expired" }),
                    "2020-01-01T00:00:00.000Z",
                ),
                (
                    "ai.anomaly.detected",
                    "user",
                    "m",
                    json!({ "kind": "void_rate", "observed": 1.0 / 11.0 }),
                    "2026-10-01T00:00:00.000Z",
                ),
            ] {
                write_audit_log_in_tx(
                    &tx,
                    Some(&key),
                    &WriteAuditLogArgs {
                        tenant_id: "t",
                        actor_id: "m",
                        action,
                        resource_type,
                        resource_id,
                        before: None,
                        after: None,
                        metadata: Some(&metadata),
                        operation_id: None,
                        id: None,
                        created_at: Some(created_at),
                    },
                )
                .unwrap();
            }
            tx.commit().unwrap();
        },
    );
    let app = shop.router();
    let token = login_admin(&app).await;
    let verify = || signed(&token, get_query("auditLogs.verifyChain", None));

    let verified = send(&app, verify()).await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");

    for (procedure, input) in [
        ("dataRetention.runNow", Value::Null),
        (
            "customers.disposePersonalData",
            json!({ "id": "c-dispose", "version": 1, "confirmation": "Carlos Ruiz" }),
        ),
        ("customers.delete", json!({ "id": "c-delete" })),
    ] {
        let body = send(&app, signed(&token, post_mutation(procedure, &input))).await;
        assert!(body["result"]["data"].is_object(), "{procedure}: {body}");
    }

    let redacted: i64 = shop
        .open_db()
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE redacted_at IS NOT NULL AND metadata IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(redacted, 3);
    let verified = send(&app, verify()).await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");
}

/// Replaces `HALF` in the newest chained audit row with the half emoji Node can store.
fn store_cut_emoji(conn: &Connection, key: &AuditAnchorKey, id: &str, before: &Value) {
    let raw = |text: String| text.replace("HALF", "\\ud83d");
    let (action, resource_id, created_at, prev_hash): (String, String, String, String) = conn
        .query_row(
            "SELECT action, resource_id, created_at, prev_hash FROM audit_logs WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let content_hash = sha256_hex(&raw(canonical_audit_payload(
        id,
        "t",
        "m",
        &action,
        "promotion",
        &resource_id,
        Some(before),
        None,
        None,
        None,
        &created_at,
    )));
    let chain_hash = sha256_hex(&format!("{prev_hash}\n{content_hash}"));
    conn.execute(
        "UPDATE audit_logs SET before = ?1, content_hash = ?2, chain_hash = ?3 WHERE id = ?4",
        params![raw(before.to_string()), content_hash, chain_hash, id],
    )
    .unwrap();
    let counter: i64 = conn
        .query_row("SELECT anchor_counter FROM audit_chain_heads", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "UPDATE audit_chain_heads SET head_hash = ?1, head_mac = ?2",
        params![chain_hash, key.compute_head_mac("t", &chain_hash, counter)],
    )
    .unwrap();
}

#[tokio::test]
async fn disposal_redacts_copies_that_hold_half_an_emoji() {
    let key = AuditAnchorKey::from_source(ANCHOR_SECRET);
    let shop = Shop::with_setup(
        r#"INSERT INTO customers (id, tenant_id, name, version, sync_version, privacy_status)
           VALUES ('c-cut', 't', 'Carlos Ruiz', 1, 1, 'active'),
                  ('c-new', 't', 'Otro Cliente', 1, 1, 'active');
           INSERT INTO promotions (
              id, tenant_id, name, status, rule_kind, discount_pct, customer_id,
              min_quantity, priority, combinable, source, version, created_by, updated_by
           ) VALUES ('promo-cut', 't', 'Plan Nombre Previo', 'active', 'percentage', 5, 'c-new',
              1, 0, 0, 'manual', 2, 'm', 'm');
           INSERT INTO audit_logs (
              id, tenant_id, actor_id, action, resource_type, resource_id, metadata, created_at
           ) VALUES ('former-name', 't', 'm', 'customer.credit_limit.update', 'customer', 'c-cut',
              '{"customerName":"Nombre Previo","note":"\ud83d"}', '2026-01-01T00:00:00.000Z');
           INSERT INTO sync_conflicts (
              id, tenant_id, entity_type, entity_id, local_data, remote_data, status, created_at
           ) VALUES ('conflict-cut', 't', 'promotions', 'promo-cut',
              '{"customerId":"c-cut","name":"Plan Carlos Ruiz \ud83d"}', '{}', 'pending',
              '2026-01-01T00:00:00.000Z');
           INSERT INTO sync_outbox (
              id, tenant_id, entity_type, entity_id, operation, payload, status, created_at, updated_at
           ) VALUES ('outbox-cut', 't', 'promotions', 'promo-cut', 'update',
              '{"customerId":"c-cut","name":"Plan Carlos Ruiz \ud83d"}', 'synced',
              '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');"#,
        |conn| {
            let before = json!({ "customerId": "c-cut", "name": "Plan Carlos Ruiz HALF" });
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            write_audit_log_in_tx(
                &tx,
                Some(&key),
                &WriteAuditLogArgs {
                    tenant_id: "t",
                    actor_id: "m",
                    action: "promotion.update",
                    resource_type: "promotion",
                    resource_id: "promo-cut",
                    before: Some(&before),
                    after: None,
                    metadata: None,
                    operation_id: None,
                    id: Some("snapshot-cut"),
                    created_at: Some("2026-02-01T00:00:00.000Z"),
                },
            )
            .unwrap();
            store_cut_emoji(&tx, &key, "snapshot-cut", &before);
            tx.commit().unwrap();
        },
    );
    let app = shop.router();
    let token = login_admin(&app).await;
    let verify = || signed(&token, get_query("auditLogs.verifyChain", None));
    let verified = send(&app, verify()).await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");

    let body = send(
        &app,
        signed(
            &token,
            post_mutation(
                "customers.disposePersonalData",
                &json!({ "id": "c-cut", "version": 1, "confirmation": "Carlos Ruiz" }),
            ),
        ),
    )
    .await;
    assert_eq!(body["result"]["data"]["success"], true, "{body}");

    let conn = shop.open_db();
    for (copy, sql) in [
        (
            "audit log",
            "SELECT group_concat(COALESCE(before, '') || COALESCE(after, '') || COALESCE(metadata, ''))
             FROM audit_logs WHERE resource_type = 'promotion'",
        ),
        ("promotion", "SELECT name FROM promotions"),
        ("outbox", "SELECT group_concat(payload) FROM sync_outbox"),
        (
            "conflict",
            "SELECT local_data || COALESCE(remote_data, '') FROM sync_conflicts",
        ),
    ] {
        let text: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        let personal = ["Carlos Ruiz", "Nombre Previo", r#""customerId":"c-cut""#];
        assert!(!personal.iter().any(|p| text.contains(p)), "{copy}: {text}");
    }
    let verified = send(&app, verify()).await;
    assert_eq!(verified["result"]["data"]["valid"], true, "{verified}");
}

#[tokio::test]
async fn disposal_fails_when_a_copy_cannot_be_read() {
    let shop = Shop::new(
        r#"INSERT INTO customers (id, tenant_id, name, version, sync_version, privacy_status)
           VALUES ('c-bad', 't', 'Carlos Ruiz', 1, 1, 'active');
           INSERT INTO sync_outbox (
              id, tenant_id, entity_type, entity_id, operation, payload, status, created_at, updated_at
           ) VALUES ('outbox-bad', 't', 'customers', 'c-bad', 'update', '{"name":"Nombre Previo"',
              'synced', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');"#,
    );
    let app = shop.router();
    let token = login_admin(&app).await;
    let input = json!({ "id": "c-bad", "version": 1, "confirmation": "Carlos Ruiz" });
    let request = post_mutation("customers.disposePersonalData", &input);
    let body = send(&app, signed(&token, request)).await;
    assert_eq!(body["error"]["data"]["httpStatus"], 500, "{body}");
    let name: String = shop
        .open_db()
        .query_row("SELECT name FROM customers WHERE id = 'c-bad'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(name, "Carlos Ruiz");
}
