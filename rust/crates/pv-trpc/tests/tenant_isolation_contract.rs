//! Two tenants hold the same records. An admin of one must never read, change or remove what
//! belongs to the other, by list or by id.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use common::seeded_shop;
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup, types::Value as SqlValue};
use serde_json::{Value, json};
use support::{
    PASSWORD, call_mutation, call_query, login_with_device, mock_upstream, server_config,
};

/// `{T}` tenant, `{S}` site, `{P}` prefix of every id and label.
const RECORDS: &str = r#"
INSERT INTO users (id, tenant_id, email, name, password_hash, role)
  VALUES ('{P}adm', '{T}', '{P}adm@t.co', '{P}Admin', '{H}', 'admin');
INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, currency_code)
  VALUES ('{P}med', '{T}', '{P}Medicine', '{P}SKU', 1000, 500, 1, 1, 'COP'),
         ('{P}blister', '{T}', '{P}Blister', '{P}SKU-B', 100, 50, 1, 1, 'COP');
UPDATE products SET embedding = '[1]', embedding_model = '{P}model' WHERE id = '{P}med';
INSERT INTO pharmacy_product_profiles (product_id, tenant_id, active_ingredient, generic_name, concentration,
    dosage_form, presentation, doses_per_pack, sanitary_registration, sanitary_registration_normalized, classification)
  VALUES ('{P}med', '{T}', 'Amoxicilina', 'Amoxicilina', '500 mg', 'Tableta', 'Caja', 30, 'R1', 'R1', 'prescription'),
         ('{P}blister', '{T}', 'Amoxicilina', 'Amoxicilina', '500 mg', 'Tableta', 'Blister', 10, 'R1', 'R1', 'prescription');
INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
    carrying_value_cents, valuation_quantity, status, received_at)
  VALUES ('{P}lot', '{T}', '{S}', '{P}med', '{P}L1', '2099-01-01', 10, 500, 500000, 10, 'active', '2026-01-01T00:00:00.000Z'),
         ('{P}lot-b', '{T}', '{S}', '{P}blister', '{P}L2', '2099-01-01', 10, 50, 50000, 10, 'active', '2026-01-01T00:00:00.000Z');
INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
  VALUES ('{P}bal', '{T}', '{S}', '{P}med', 10), ('{P}bal-b', '{T}', '{S}', '{P}blister', 10);
INSERT INTO customers (id, tenant_id, name) VALUES ('{P}cust', '{T}', '{P}Customer');
INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_float, opening_count_denominations, expected_balance, status)
  VALUES ('{P}cs', '{T}', '{S}', '{P}adm', '{P}Register', 0, '{}', 0, 'open');
INSERT INTO site_transfer_destinations (id, tenant_id, site_id, position, kind, label, account)
  VALUES ('{P}dest', '{T}', '{S}', 0, 'nequi', '{P}Nequi', '3001234567');
INSERT INTO sales (id, tenant_id, sale_number, customer_id, subtotal, total, payment_method, payment_status, status, cash_session_id, created_by, created_at)
  VALUES ('{P}sale', '{T}', '{P}V-1', '{P}cust', 1000, 1000, 'transfer', 'paid', 'completed', '{P}cs', '{P}adm', '2026-12-30T10:00:00.000Z');
INSERT INTO sale_items (id, sale_id, product_id, product_name_snapshot, quantity, unit_price, total)
  VALUES ('{P}item', '{P}sale', '{P}med', '{P}Medicine', 1, 1000, 1000);
INSERT INTO products (id, tenant_id, name, sku, price) VALUES ('{P}plain', '{T}', '{P}Plain', '{P}SKU-P', 1000);
INSERT INTO units (id, tenant_id, name, abbreviation) VALUES ('{P}unit', '{T}', '{P}Unit', '{P}u');
INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base) VALUES ('{P}ux', '{P}plain', '{P}unit', 1, 1000, 1);
INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand) VALUES ('{P}bal-p', '{T}', '{S}', '{P}plain', 10);
INSERT INTO sales (id, tenant_id, sale_number, subtotal, total, payment_method, payment_status, status, cash_session_id, created_by, created_at)
  VALUES ('{P}receipt', '{T}', '{P}V-2', 1000, 1000, 'cash', 'paid', 'completed', '{P}cs', '{P}adm', '2026-12-30T10:00:00.000Z');
INSERT INTO sale_items (id, sale_id, product_id, product_name_snapshot, quantity, unit_price, total)
  VALUES ('{P}receipt-item', '{P}receipt', '{P}plain', '{P}Plain', 1, 1000, 1000);
INSERT INTO sale_item_lots (id, tenant_id, sale_item_id, lot_id, quantity)
  VALUES ('{P}item-lot', '{T}', '{P}item', '{P}lot', 1);
INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, confirmation_status, transfer_destination_id, created_at)
  VALUES ('{P}pay', '{T}', '{P}sale', 'transfer', 1000, 'pending', '{P}dest', '2026-12-30T10:00:00.000Z');
INSERT INTO payment_outbox (id, tenant_id, sale_payment_id, rail_id, kind, status, amount, currency_code, reference, payload, created_at, updated_at)
  VALUES ('{P}po', '{T}', '{P}pay', 'bold', 'charge', 'dead_letter', 1000, 'COP', '{P}ref', '{}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
         ('{P}charge', '{T}', NULL, 'nequi', 'charge', 'submitting', 1000, 'COP', '{P}ref-2', '{"source":"register","siteId":"{S}"}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
         ('{P}qr', '{T}', NULL, 'static_qr', 'presentation', 'presented', 1000, 'COP', '{P}ref-3',
          '{"source":"register","siteId":"s","startedBy":"{P}adm","destination":{"id":"{P}dest","kind":"nequi","label":"{P}Nequi","account":"3001234567"}}',
          '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO payment_reconciliation_proposals (id, tenant_id, rail_id, statement_key, selected_outbox_id, status, evidence, created_at)
  VALUES ('{P}prop', '{T}', 'bold', '{P}key', '{P}po', 'pending',
          '{"statement":{"railId":"bold","reference":"{P}ref","providerTransactionId":"{P}tx","amount":1000,"currencyCode":"COP","status":"settled","settledAt":"2026-12-30T10:00:00.000Z","fee":0},"candidates":[],"recommendedOutboxId":"{P}po","confidence":"high","explanation":"{P}why","aiAuditLogId":null}',
          '2026-12-30T10:00:00.000Z');
INSERT INTO push_subscriptions (id, tenant_id, user_id, endpoint, sealed_keys, language, session_version)
  VALUES ('{P}push', '{T}', '{P}adm', 'https://push.example/{P}device', 'sealed', 'es', 1);
INSERT INTO webhook_subscriptions (id, tenant_id, name, destination_url, event_types, enabled, created_at, updated_at)
  VALUES ('{P}hook', '{T}', '{P}Hook', 'https://example.com/{P}hook', '["sale.completed"]', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO webhook_outbox (id, tenant_id, event_type, payload, status, created_at, updated_at)
  VALUES ('{P}event', '{T}', 'sale.completed', '{"id":"{P}sale"}', 'dead_letter', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO webhook_deliveries (id, tenant_id, outbox_id, subscription_id, status, created_at, updated_at)
  VALUES ('{P}delivery', '{T}', '{P}event', '{P}hook', 'dead_letter', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO sync_outbox (id, tenant_id, status, entity_type, entity_id, operation, payload, created_at, updated_at)
  VALUES ('{P}sync', '{T}', 'dead_letter', 'products', '{P}med', 'update', '{}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO sync_conflicts (id, tenant_id, entity_type, entity_id, local_data, remote_data, status, created_at)
  VALUES ('{P}conflict', '{T}', 'products', '{P}med', '{"name":"{P}a"}', '{"name":"{P}b"}', 'pending', '2026-12-30T10:00:00.000Z');
INSERT INTO site_peripherals (id, tenant_id, site_id, kind, driver, config_json, display_name, is_active, created_at, updated_at)
  VALUES ('{P}printer', '{T}', '{S}', 'printer', 'escpos', '{"channel":"mock","host":"{P}host"}', '{P}Printer', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO hardware_outbox (id, tenant_id, status, kind, payload, created_at, updated_at)
  VALUES ('{P}job', '{T}', 'dead_letter', 'print-receipt', '{}', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO fiscal_cafs (id, tenant_id, tipo_dte, rut_emisor, folio_desde, folio_hasta, current_folio, fecha_autorizacion, raw_xml, status, created_at, updated_at)
  VALUES ('{P}caf', '{T}', '33', '{P}rut', 1, 100, 1, '2026-12-30', '<CAF/>', 'active', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
INSERT INTO external_order_connectors (id, tenant_id, site_id, name, adapter, sealed_secret)
  VALUES ('{P}connector', '{T}', '{S}', '{P}Connector', 'sandbox_v1', 'sealed');
INSERT INTO external_orders (id, tenant_id, site_id, connector_id, external_id, status, sale_id, snapshot, create_hash)
  VALUES ('{P}order', '{T}', '{S}', '{P}connector', '{P}ext', 'received', NULL,
          '{"customerName":"{P}Ana","phone":"3001234567","address":"Calle 10","currencyCode":"COP","quotedTotal":1000,"items":[{"productCode":"{P}SKU-P","quantity":1}]}', 'h'),
         ('{P}cancel', '{T}', '{S}', '{P}connector', '{P}ext-2', 'cancel_requested', '{P}sale', '{"items":[]}', 'h');
INSERT INTO pharmacy_professional_authorizations (id, tenant_id, user_id, site_id, country_code, credential_type, credential_digest, sealed_credential, valid_from, created_by)
  VALUES ('{P}auth', '{T}', '{P}adm', '{S}', 'CO', 'professional_card', '{P}digest', 'sealed', '2026-01-01', '{P}adm');
INSERT INTO pharmacy_prescription_evidence (id, tenant_id, product_id, customer_id, country_code, policy_version, reference_digest, sealed_evidence, authorized_quantity, valid_from, expires_at, created_by)
  VALUES ('{P}evidence', '{T}', '{P}med', '{P}cust', 'CO', 'v1', '{P}digest', 'sealed', 1, '2026-01-01', '2099-01-01', '{P}adm');
INSERT INTO pharmacy_customer_allergies (id, tenant_id, customer_id, active_ingredient, active_ingredient_normalized, created_by)
  VALUES ('{P}allergy', '{T}', '{P}cust', '{P}Penicilina', '{P}penicilina', '{P}adm');
INSERT INTO pharmacy_recalls (id, tenant_id, scope_type, lot_id, reason, initiated_by, initiated_at)
  VALUES ('{P}recall', '{T}', 'lot', '{P}lot', '{P}Reason', '{P}adm', '2026-12-30T10:00:00.000Z');
INSERT INTO pharmacy_recall_lots (recall_id, lot_id, tenant_id, previous_status) VALUES ('{P}recall', '{P}lot', '{T}', 'active');
INSERT INTO pharmacy_fne_authorizations (id, tenant_id, site_id, country_code, resolution_number, issuing_authority, responsible_user_id, valid_from, created_by)
  VALUES ('{P}fne', '{T}', '{S}', 'CO', '{P}RES', '{P}FNE', '{P}adm', '2026-01-01', '{P}adm');
INSERT INTO pharmacy_fne_ledger (id, tenant_id, site_id, product_id, business_date, movement_type, quantity_delta, balance_after, actor_id, occurred_at)
  VALUES ('{P}ledger', '{T}', '{S}', '{P}med', '2026-12-30', 'opening_balance', 10, 10, '{P}adm', '2026-12-30T10:00:00.000Z');
INSERT INTO pharmacy_environmental_logs (id, tenant_id, site_id, business_date, period, zone, temperature_c, min_temp_c, max_temp_c, recorded_by, recorded_at)
  VALUES ('{P}log', '{T}', '{S}', '2026-12-30', 'morning', 'ambient', 20, 15, 30, '{P}adm', '2026-12-30T10:00:00.000Z');
INSERT INTO pharmacy_invima_catalog (id, tenant_id, cum_code, cum_normalized, product_name, active_ingredient, sanitary_registration, sanitary_registration_normalized)
  VALUES ('{P}invima', '{T}', '{P}CUM', '{P}CUM', '{P}Catalog', 'Amoxicilina', 'R1', 'R1');
INSERT INTO inventory_movements (id, tenant_id, product_id, type, quantity, previous_stock, new_stock, created_by)
  VALUES ('{P}mov', '{T}', '{P}med', 'adjustment', 1, 1, 1, '{P}adm');
INSERT INTO pharmacy_lot_fractionations (id, tenant_id, site_id, source_product_id, source_lot_id, target_product_id, target_lot_id, source_quantity, target_quantity, units_per_source,
    source_lot_number, target_lot_number, transferred_value_cents, source_movement_id, target_movement_id, reason, actor_id, occurred_at)
  VALUES ('{P}fraction', '{T}', '{S}', '{P}med', '{P}lot', '{P}blister', '{P}lot-b', 1, 3, 3, '{P}L1', '{P}L2', 1, '{P}mov', '{P}mov', '{P}Reason', '{P}adm', '2026-12-30T10:00:00.000Z');
"#;

const FOREIGN: &str = "foreign-";

fn config_with_two_tenants(dir: &std::path::Path, upstream: String) -> ServerConfig {
    let conn = seeded_shop();
    let settings = r#"{"modules":{"companion":true,"operations-center":true,"events-api":true,"delivery":true,"semantic-search":true},"ai":{"enabled":true,"providerId":"ollama"}}"#;
    conn.execute_batch(&format!(
        "INSERT INTO tenants (id, name, slug, default_currency_code) VALUES ('foreign', 'foreign-Tenant', 'foreign', 'COP');
         INSERT INTO companies (id, tenant_id, name) VALUES ('foreign-co', 'foreign', 'foreign-Company');
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('foreign-s', 'foreign', 'foreign-co', 'foreign-Site');
         UPDATE cash_sessions SET status = 'closed';
         UPDATE tenants SET settings = '{settings}';"
    ))
    .unwrap();
    let hash = security::hash_password_blocking(PASSWORD).unwrap();
    for (tenant, site, prefix) in [("t", "s", "own-"), ("foreign", "foreign-s", FOREIGN)] {
        let sql = RECORDS
            .replace("{T}", tenant)
            .replace("{S}", site)
            .replace("{P}", prefix)
            .replace("{H}", &hash);
        for statement in sql.split(";\n") {
            conn.execute_batch(statement)
                .unwrap_or_else(|e| panic!("{e}: {statement}"));
        }
    }
    let path = dir.join("shop.db");
    let mut file = Connection::open(&path).unwrap();
    Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
    ServerConfig {
        upstream_fastify_url: Some(upstream),
        ..server_config(&path)
    }
}

/// Every row of the other tenant, so any write to it shows.
fn foreign_rows(conn: &Connection) -> Vec<(String, Vec<Vec<SqlValue>>)> {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c
             WHERE m.type = 'table' AND c.name = 'tenant_id' ORDER BY m.name",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| (table, "tenant_id"))
        .chain([("tenants".to_string(), "id")])
        .map(|(table, owner)| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT * FROM \"{table}\" WHERE \"{owner}\" = 'foreign' ORDER BY 1, 2"
                ))
                .unwrap();
            let width = stmt.column_count();
            let rows = stmt
                .query_map([], |r| (0..width).map(|i| r.get(i)).collect())
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (table, rows)
        })
        .collect()
}

#[tokio::test]
async fn reads_never_return_records_of_another_tenant() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_with_two_tenants(dir.path(), mock_upstream().await);
    let app = build_router(AppState::open(config).unwrap());
    let admin = login_with_device(&app, "own-adm@t.co").await;

    // `true` when the caller's own twin of the record must come back.
    let lists = [
        (
            "ownerPush.status",
            json!({ "endpoint": "https://push.example/foreign-device" }),
            false,
        ),
        ("events.listSubscriptions", Value::Null, true),
        ("events.listDeliveries", json!({}), true),
        ("events.peekOutbox", json!({}), true),
        ("sync.listQueue", json!({}), true),
        ("sync.peekOutbox", json!({}), true),
        ("sync.listConflicts", json!({}), true),
        ("sync.pull", json!({}), true),
        ("peripherals.list", json!({ "siteId": "s" }), true),
        ("peripherals.peekHardwareOutbox", json!({}), true),
        (
            "fiscalSettings.getActiveCaf",
            json!({ "countryCode": "CL", "tipoDte": "33" }),
            true,
        ),
        // `semanticSearch` reads no product in Rust; this is what does.
        ("products.embeddingHealth", Value::Null, true),
        ("payments.peekOutbox", json!({}), true),
        ("payments.reconciliation", json!({}), true),
        ("payments.listProposals", json!({}), true),
        ("payments.pendingTransfers", json!({}), true),
        ("payments.transferReconciliation", json!({}), true),
        ("payments.openPresentations", json!({ "siteId": "s" }), true),
        ("externalOrders.connectors", json!({ "siteId": "s" }), true),
        ("externalOrders.list", json!({ "siteId": "s" }), true),
        ("pharmacy.listAuthorizations", json!({}), true),
        ("pharmacy.listEvidence", json!({}), true),
        ("pharmacy.listRecalls", json!({}), true),
        ("pharmacy.listFractionations", json!({}), true),
        ("pharmacy.listEnvironmentalLogs", json!({}), true),
        (
            "pharmacy.getEnvironmentalReport",
            json!({ "fromDate": "2026-12-01", "toDate": "2026-12-31" }),
            true,
        ),
        ("pharmacy.searchInvimaCatalog", json!({}), true),
        ("pharmacy.listFneAuthorizations", json!({}), true),
        (
            "pharmacy.getFneMonthlyReport",
            json!({ "month": "2026-12" }),
            true,
        ),
    ];
    let mut leaks = Vec::new();
    for (path, input, has_own) in &lists {
        let input = (!input.is_null()).then_some(input);
        let (status, body) = call_query(&app, &admin, path, input).await;
        let text = body.to_string();
        assert!(
            status.is_success() && !text.contains("forwarded"),
            "{path}: {text}"
        );
        if text.contains(FOREIGN) || body["result"]["data"]["subscribed"] == true {
            leaks.push(*path);
            continue;
        }
        assert!(
            !has_own || text.contains("own-"),
            "{path} returned nothing: {text}"
        );
    }

    // By id or by site: the caller's own record comes back, the other tenant's never does.
    let by_id = [
        ("peripherals.list", json!({ "siteId": "{S}" })),
        ("peripherals.activeForSite", json!({ "siteId": "{S}" })),
        (
            "peripherals.renderReceiptHtml",
            json!({ "saleId": "{P}receipt", "siteId": "s" }),
        ),
        (
            "peripherals.renderReceiptShare",
            json!({ "saleId": "{P}receipt", "siteId": "s" }),
        ),
        (
            "peripherals.buildReceiptBytes",
            json!({ "saleId": "{P}receipt", "siteId": "s" }),
        ),
        (
            "payments.presentation",
            json!({ "presentationId": "{P}qr" }),
        ),
        (
            "payments.walletChargeStatus",
            json!({ "chargeId": "{P}charge" }),
        ),
        ("externalOrders.connectors", json!({ "siteId": "{S}" })),
        ("externalOrders.list", json!({ "siteId": "{S}" })),
        (
            "externalOrders.get",
            json!({ "siteId": "s", "id": "{P}order" }),
        ),
        (
            "externalOrders.quote",
            json!({ "siteId": "s", "id": "{P}order" }),
        ),
        (
            "pharmacy.genericAlternatives",
            json!({ "productId": "{P}med", "siteId": "s" }),
        ),
        (
            "pharmacy.listCustomerAllergies",
            json!({ "customerId": "{P}cust" }),
        ),
        ("pharmacy.getRecall", json!({ "id": "{P}recall" })),
        ("pharmacy.affectedSales", json!({ "id": "{P}recall" })),
    ];
    for (path, input) in &by_id {
        let fill = |prefix: &str, site: &str| -> Value {
            let raw = input
                .to_string()
                .replace("{P}", prefix)
                .replace("{S}", site);
            serde_json::from_str(&raw).unwrap()
        };
        let (status, own) = call_query(&app, &admin, path, Some(&fill("own-", "s"))).await;
        assert!(
            status.is_success() && !own.to_string().contains("forwarded"),
            "{path} of the caller: {own}"
        );
        let (_, foreign) = call_query(&app, &admin, path, Some(&fill(FOREIGN, "foreign-s"))).await;
        let data = &foreign["result"]["data"];
        let is_empty = data.is_null()
            || data.as_array().is_some_and(Vec::is_empty)
            || data["items"].as_array().is_some_and(Vec::is_empty)
            || data["rows"].as_array().is_some_and(Vec::is_empty);
        if !is_empty {
            leaks.push(*path);
        }
    }
    assert_eq!(leaks, Vec::<&str>::new(), "reads that crossed tenants");
}

#[tokio::test]
async fn writes_by_id_never_touch_records_of_another_tenant() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_with_two_tenants(dir.path(), mock_upstream().await);
    let conn = Connection::open(&config.db_path).unwrap();
    let standalone = build_router(
        AppState::open(ServerConfig {
            upstream_fastify_url: None,
            ..config.clone()
        })
        .unwrap(),
    );
    let app = build_router(AppState::open(config).unwrap());
    let admin = login_with_device(&app, "own-adm@t.co").await;

    let reason = "Revision de inventario";
    let writes = [
        (
            "ownerPush.unsubscribe",
            json!({ "endpoint": "https://push.example/foreign-device" }),
        ),
        (
            "events.disableSubscription",
            json!({ "id": "foreign-hook" }),
        ),
        ("events.revokeSubscription", json!({ "id": "foreign-hook" })),
        (
            "events.retryDelivery",
            json!({ "outboxId": "foreign-event" }),
        ),
        ("sync.removeFromQueue", json!({ "id": "foreign-sync" })),
        ("sync.retry", json!({ "id": "foreign-sync" })),
        (
            "sync.resolve",
            json!({ "id": "foreign-conflict", "resolution": "local_wins" }),
        ),
        (
            "peripherals.register",
            json!({ "siteId": "foreign-s", "kind": "cash_drawer", "driver": "system", "config": {} }),
        ),
        (
            "peripherals.update",
            json!({ "id": "foreign-printer", "displayName": "Mine" }),
        ),
        (
            "peripherals.setActive",
            json!({ "id": "foreign-printer", "isActive": false }),
        ),
        ("peripherals.test", json!({ "id": "foreign-printer" })),
        ("peripherals.remove", json!({ "id": "foreign-printer" })),
        (
            "peripherals.printReceipt",
            json!({ "saleId": "foreign-receipt", "siteId": "s" }),
        ),
        (
            "peripherals.kickCashDrawer",
            json!({ "siteId": "foreign-s" }),
        ),
        (
            "peripherals.buildDrawerKickBytes",
            json!({ "siteId": "foreign-s" }),
        ),
        (
            "peripherals.retryHardwareOutbox",
            json!({ "id": "foreign-job" }),
        ),
        ("fiscalSettings.updateCo", json!({ "enabled": false })),
        ("fiscalSettings.updateCl", json!({ "enabled": false })),
        ("fiscalSettings.updateMx", json!({ "enabled": false })),
        ("payments.retryOutbox", json!({ "outboxId": "foreign-po" })),
        ("payments.markSettled", json!({ "outboxId": "foreign-po" })),
        (
            "payments.reviewProposal",
            json!({ "proposalId": "foreign-prop", "decision": "reject" }),
        ),
        (
            "payments.registerManualDeposit",
            json!({ "siteId": "s", "saleId": "foreign-sale", "salePaymentId": "foreign-pay", "verifiedAmount": 1000 }),
        ),
        (
            "payments.resolveTransferReconciliation",
            json!({ "siteId": "s", "saleId": "foreign-sale", "salePaymentId": "foreign-pay", "resolution": "reject", "note": reason, "idempotencyKey": "k1" }),
        ),
        (
            "payments.startPresentation",
            json!({ "siteId": "s", "destinationId": "foreign-dest", "amount": 1000, "idempotencyKey": "k2" }),
        ),
        (
            "payments.closePresentation",
            json!({ "presentationId": "foreign-qr", "note": reason }),
        ),
        (
            "payments.linkPresentation",
            json!({ "presentationId": "foreign-qr", "siteId": "s", "amount": 1000, "saleId": "own-sale", "salePaymentId": "own-pay" }),
        ),
        (
            "payments.cancelWalletCharge",
            json!({ "chargeId": "foreign-charge" }),
        ),
        (
            "externalOrders.createConnector",
            json!({ "siteId": "foreign-s", "name": "Mine", "adapter": "sandbox_v1", "secret": "A".repeat(43) }),
        ),
        (
            "externalOrders.updateConnector",
            json!({ "siteId": "s", "id": "foreign-connector", "expectedVersion": 1, "enabled": false }),
        ),
        (
            "externalOrders.accept",
            json!({ "siteId": "s", "id": "foreign-order", "expectedVersion": 1, "fingerprint": "0".repeat(64), "confirmedLocalPricing": true }),
        ),
        (
            "externalOrders.reject",
            json!({ "siteId": "s", "id": "foreign-order", "expectedVersion": 1, "reason": reason }),
        ),
        (
            "externalOrders.resolveCancellation",
            json!({ "siteId": "s", "id": "foreign-cancel", "expectedVersion": 1, "reason": reason }),
        ),
        (
            "inventoryLots.receive",
            json!({ "siteId": "s", "productId": "foreign-med", "lotNumber": "L9", "quantity": 1, "unitCost": 1 }),
        ),
        (
            "inventoryLots.receive",
            json!({ "siteId": "foreign-s", "productId": "own-med", "lotNumber": "L9", "quantity": 1, "unitCost": 1 }),
        ),
        (
            "pharmacy.revokeAuthorization",
            json!({ "id": "foreign-auth", "reason": reason }),
        ),
        (
            "pharmacy.approveEvidence",
            json!({ "id": "foreign-evidence" }),
        ),
        (
            "pharmacy.revokeEvidence",
            json!({ "id": "foreign-evidence", "reason": reason }),
        ),
        (
            "pharmacy.addCustomerAllergy",
            json!({ "customerId": "foreign-cust", "activeIngredient": "Ibuprofeno", "severity": "severe" }),
        ),
        (
            "pharmacy.removeCustomerAllergy",
            json!({ "id": "foreign-allergy" }),
        ),
        (
            "pharmacy.createRecall",
            json!({ "scopeType": "lot", "lotId": "foreign-lot", "reason": reason }),
        ),
        (
            "pharmacy.closeRecall",
            json!({ "id": "foreign-recall", "reason": reason }),
        ),
        (
            "pharmacy.transitionLot",
            json!({ "lotId": "foreign-lot", "action": "quarantine", "reason": reason }),
        ),
        (
            "pharmacy.destroyLot",
            json!({ "lotId": "foreign-lot", "quantity": 1, "reason": reason }),
        ),
        (
            "pharmacy.fractionateLot",
            json!({ "sourceLotId": "foreign-lot", "targetProductId": "foreign-blister", "sourceQuantity": 1, "targetQuantity": 3, "reason": reason }),
        ),
        (
            "pharmacy.recordEnvironmentalLog",
            json!({ "siteId": "foreign-s", "period": "afternoon", "zone": "ambient", "temperatureC": 20 }),
        ),
        (
            "pharmacy.revokeFneAuthorization",
            json!({ "id": "foreign-fne", "reason": reason }),
        ),
    ];
    let mut before = foreign_rows(&conn);
    assert!(before.iter().filter(|(_, rows)| !rows.is_empty()).count() > 30);
    let (mut crossed, mut unexpected) = (Vec::new(), Vec::new());
    for (n, (path, input)) in writes.iter().enumerate() {
        // With an upstream, Fastify does this one.
        let app = match *path {
            "fiscalSettings.updateCo" => &standalone,
            _ => &app,
        };
        let operation = format!("{path}-{n}");
        let (status, body) = call_mutation(app, &admin, path, input, Some(&operation)).await;
        // Anything but "not found" would mean the input stopped the call before the lookup.
        let expected = match *path {
            "ownerPush.unsubscribe"
            | "fiscalSettings.updateCo"
            | "fiscalSettings.updateCl"
            | "fiscalSettings.updateMx" => 200,
            _ => 404,
        };
        if status != expected || body.to_string().contains("forwarded") {
            unexpected.push(format!("{path}: {status} {body}"));
        }
        let after = foreign_rows(&conn);
        if after != before {
            crossed.push(*path);
            before = after;
        }
    }
    assert_eq!(crossed, Vec::<&str>::new(), "writes that crossed tenants");
    assert_eq!(unexpected, Vec::<String>::new());
}
