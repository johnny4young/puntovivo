//! HTTP contract tests for `sales.getById` and `peripherals.*` with fiscal documents and transfer
//! deposits, running natively with `proxy = None`.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::sync::OnceLock;

use axum::Router;
use axum::http::StatusCode;
use common::seeded_shop;
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::json;
use support::{PASSWORD, call_query, login_with_device, server_config};
use tempfile::TempDir;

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

    fn app(&self) -> Router {
        let state = AppState::open(self.config.clone()).unwrap();
        build_router(state)
    }
}

#[tokio::test]
async fn sales_get_by_id_and_peripherals_hydrate_fiscal_documents_and_transfer_deposits() {
    let extra_sql = r#"
        INSERT OR IGNORE INTO fiscal_identification_types (
            country_code, code, abbr, name_es, name_en
        ) VALUES ('CO', '13', 'CC', 'Cédula', 'National ID');

        INSERT INTO receipt_templates (
            id, tenant_id, kind, name, paper_width, layout, is_default, is_active,
            created_by, created_at, updated_at
        ) VALUES (
            'tpl-fiscal-1', 't', 'fiscal_dee', 'Fiscal Default', '80mm',
            '{"paperWidth":"80mm","blocks":[{"type":"text","value":"{{sale.saleNumber}}"}]}',
            1, 1, 'admin', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO fiscal_numbering_resolutions (
            id, tenant_id, site_id, kind, resolution_number, prefix,
            from_number, to_number, current_number, valid_from, valid_until,
            is_active, created_at, updated_at
        ) VALUES (
            'res-1', 't', 's', 'DEE', '18764000001234', 'POS',
            1, 5000, 12, '2026-01-01T05:00:00.000Z', '2027-01-01T04:59:59.000Z',
            1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO sales (
            id, tenant_id, sale_number, currency_code, subtotal, tax_amount, discount_amount,
            total, payment_method, payment_status, status, cash_session_id, created_by, created_at, updated_at
        ) VALUES (
            'sale-fisc-trf', 't', 'V-9001', 'COP', 100000, 0, 0,
            100000, 'transfer', 'pending', 'completed', 'cs', 'admin',
            '2026-05-01T15:00:00.000Z', '2026-05-01T15:00:00.000Z'
        );

        INSERT INTO sale_items (
            id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
            quantity, unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale, total
        ) VALUES (
            'si-1', 'sale-fisc-trf', 'p', 'Cafe Especial', 'CAF-01',
            1, 100000, 0, 0, 'iva', 0, 50000, 100000
        );

        INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, reference,
            confirmation_status, created_at
        ) VALUES (
            'sp-trf-1', 't', 'sale-fisc-trf', 'transfer', 100000, 'NEQ-001',
            'needs_reconciliation', '2026-05-01T15:00:00.000Z'
        );

        INSERT INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            after, created_at
        ) VALUES (
            'aud-dep-1', 't', 'admin', 'sale_payment.transfer_manual_confirmed', 'sale', 'sale-fisc-trf',
            '{"salePaymentId":"sp-trf-1","saleId":"sale-fisc-trf","verifiedAmount":60000,"appliedAmount":60000,"surplusAmount":0,"reference":"NEQ-DEP-1"}',
            '2026-05-01T15:05:00.000Z'
        );

        INSERT INTO fiscal_documents (
            id, tenant_id, resolution_id, source, source_id, kind,
            consecutive, document_number, cufe, status, provider_id,
            buyer_country_code, buyer_tax_id_type_code, buyer_tax_id, buyer_name,
            currency_code, locale_code, total_amount, emitted_by_user_id,
            emitted_at, updated_at
        ) VALUES (
            'fdoc-1', 't', 'res-1', 'sale', 'sale-fisc-trf', 'DEE',
            12, 'POS12', 'cufe-mock-00012', 'accepted', 'mock-co',
            'CO', '13', '222222222222', 'Consumidor Final',
            'COP', 'es-CO', 100000, 'admin',
            '2026-05-01T15:01:00.000Z', '2026-05-01T15:01:00.000Z'
        );

        INSERT INTO fiscal_outbox (
            id, tenant_id, fiscal_document_id, kind, cufe, status,
            payload, created_at, updated_at
        ) VALUES (
            'fout-1', 't', 'fdoc-1', 'emit', 'cufe-mock-00012', 'accepted',
            '{"adapterInput":{"issueDate":"2026-05-01","creditDueDate":"2026-06-01","resolution":{"documentNumber":"POS12"}}}',
            '2026-05-01T15:01:00.000Z', '2026-05-01T15:01:00.000Z'
        );
    "#;

    let shop = Shop::new(extra_sql);
    let app = shop.app();
    let sess = login_with_device(&app, "admin@t.co").await;

    // 1. sales.getById natively hydrates fiscalDocuments and transfer appliedAmount/surplusAmount
    let (status, body) = call_query(
        &app,
        &sess,
        "sales.getById",
        Some(&json!({ "id": "sale-fisc-trf" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "getById failed: {body}");
    let sale = &body["result"]["data"];
    assert_eq!(sale["id"], "sale-fisc-trf");

    let payments = sale["payments"].as_array().unwrap();
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0]["appliedAmount"], 60000.0);
    assert_eq!(payments[0]["surplusAmount"], 0.0);

    let fdocs = sale["fiscalDocuments"].as_array().unwrap();
    assert_eq!(fdocs.len(), 1);
    assert_eq!(fdocs[0]["id"], "fdoc-1");
    assert_eq!(fdocs[0]["documentNumber"], "POS12");
    assert_eq!(fdocs[0]["maturity"], "mock");
    assert_eq!(fdocs[0]["countryCode"], "CO");
    assert_eq!(fdocs[0]["creditDueDate"], "2026-06-01");
    assert_eq!(
        fdocs[0]["resolution"],
        "18764000001234 | POS 1-5000 | 2026-01-01 - 2026-12-31"
    );
    assert!(fdocs[0]["ordinaryDocumentNumber"].is_null());
    assert!(fdocs[0]["qrPayload"].is_null());

    // 2. peripherals.renderReceiptHtml succeeds natively on fiscal + transfer sale
    let (r_status, r_body) = call_query(
        &app,
        &sess,
        "peripherals.renderReceiptHtml",
        Some(&json!({ "saleId": "sale-fisc-trf", "siteId": "s" })),
    )
    .await;
    assert_eq!(
        r_status,
        StatusCode::OK,
        "renderReceiptHtml failed: {r_body}"
    );
    assert_eq!(
        r_body["result"]["data"]["status"], "ready",
        "renderReceiptHtml: {r_body}"
    );
    let html = r_body["result"]["data"]["html"].as_str().unwrap();
    assert!(
        html.contains("POS12"),
        "receipt HTML should render fiscal document number"
    );
    assert!(
        html.contains("18764000001234"),
        "receipt HTML should render resolution"
    );

    // 3. peripherals.renderReceiptShare succeeds natively on fiscal + transfer sale
    let (s_status, s_body) = call_query(
        &app,
        &sess,
        "peripherals.renderReceiptShare",
        Some(&json!({ "saleId": "sale-fisc-trf", "siteId": "s" })),
    )
    .await;
    assert_eq!(
        s_status,
        StatusCode::OK,
        "renderReceiptShare failed: {s_body}"
    );
    assert_eq!(
        s_body["result"]["data"]["status"], "ready",
        "renderReceiptShare: {s_body}"
    );
    let share_text = s_body["result"]["data"]["text"].as_str().unwrap();
    assert!(
        share_text.contains("POS12"),
        "share text should render fiscal doc number"
    );
}

#[tokio::test]
async fn fiscal_receipt_renders_frozen_fiscal_snapshot_after_sale_and_customer_edits() {
    let extra_sql = r#"
        INSERT OR IGNORE INTO fiscal_identification_types (
            country_code, code, abbr, name_es, name_en
        ) VALUES ('CO', '13', 'CC', 'Cédula', 'National ID');

        INSERT INTO receipt_templates (
            id, tenant_id, kind, name, paper_width, layout, is_default, is_active,
            created_by, created_at, updated_at
        ) VALUES (
            'tpl-fiscal-snap', 't', 'fiscal_dee', 'Fiscal Snapshot', '80mm',
            '{"paperWidth":"80mm","blocks":[{"type":"text","value":"{{sale.customer}} {{sale.customerTaxId}}"},{"type":"itemsTable","columns":["name","qty","total"]},{"type":"totalsBlock","show":["subtotal","tax","grandTotal"]}]}',
            1, 1, 'admin', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO customers (
            id, tenant_id, name, tax_id, created_at, updated_at
        ) VALUES (
            'cust-snap', 't', 'Cliente Mutado', '999999999',
            '2026-01-01T00:00:00.000Z', '2026-05-02T00:00:00.000Z'
        );

        INSERT INTO fiscal_numbering_resolutions (
            id, tenant_id, site_id, kind, resolution_number, prefix,
            from_number, to_number, current_number, valid_from, valid_until,
            is_active, created_at, updated_at
        ) VALUES (
            'res-snap', 't', 's', 'DEE', '18764000009999', 'FSP',
            1, 5000, 7, '2026-01-01T05:00:00.000Z', '2027-01-01T04:59:59.000Z',
            1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );

        INSERT INTO sales (
            id, tenant_id, sale_number, customer_id, customer_name_snapshot,
            currency_code, subtotal, tax_amount, discount_amount,
            total, rounding_adjustment, payment_method, payment_status, status,
            cash_session_id, created_by, created_at, updated_at
        ) VALUES (
            'sale-snap', 't', 'V-9050', 'cust-snap', 'Cliente Mutado',
            'COP', 999999, 0, 0,
            999999, 0.25, 'cash', 'paid', 'completed',
            'cs', 'admin', '2026-05-01T15:00:00.000Z', '2026-05-02T15:00:00.000Z'
        );

        INSERT INTO sale_items (
            id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
            quantity, unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale, total
        ) VALUES (
            'si-snap', 'sale-snap', 'p', 'Producto Mutado', 'MUT-1',
            1, 999999, 0, 0, 'iva', 0, 1000, 999999
        );

        INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, created_at
        ) VALUES (
            'sp-snap', 't', 'sale-snap', 'cash', 100000, '2026-05-01T15:00:00.000Z'
        );

        INSERT INTO fiscal_documents (
            id, tenant_id, resolution_id, source, source_id, kind,
            consecutive, document_number, cufe, status, provider_id,
            buyer_country_code, buyer_tax_id_type_code, buyer_tax_id, buyer_name,
            subtotal, tax_amount, discount_amount, total_amount,
            currency_code, locale_code, emitted_by_user_id,
            emitted_at, updated_at
        ) VALUES (
            'fdoc-snap', 't', 'res-snap', 'sale', 'sale-snap', 'DEE',
            7, 'FSP7', 'cufe-frozen-007', 'accepted', 'mock-co',
            'CO', '13', '900111222', 'Comprador Congelado',
            84033.61, 15966.39, 0, 100000.0,
            'COP', 'es-CO', 'admin',
            '2026-05-01T15:01:00.000Z', '2026-05-01T15:01:00.000Z'
        );

        INSERT INTO fiscal_document_items (
            id, fiscal_document_id, line_number, product_id, product_name, product_sku,
            unit_measure_code, quantity, unit_price, discount_amount,
            tax_rate, tax_amount, tax_category_code, line_total
        ) VALUES (
            'fdi-snap', 'fdoc-snap', 1, 'p', 'Item Fiscal Congelado', 'FISC-01',
            'EA', 1, 100000, 0,
            19, 15966.39, '01', 100000
        );

        INSERT INTO fiscal_document_item_tax_components (
            id, tenant_id, fiscal_document_item_id, component_key,
            tax_kind, tax_category_code, tax_rate, taxable_amount, tax_amount,
            position, created_at
        ) VALUES (
            'fditc-snap', 't', 'fdi-snap', 'iva:19',
            'iva', '01', 19, 84033.61, 15966.39,
            0, '2026-05-01T15:01:00.000Z'
        );
    "#;

    let shop = Shop::new(extra_sql);
    let app = shop.app();
    let sess = login_with_device(&app, "admin@t.co").await;

    let (status, body) = call_query(
        &app,
        &sess,
        "peripherals.renderReceiptShare",
        Some(&json!({ "saleId": "sale-snap", "siteId": "s" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "renderReceiptShare: {body}");
    assert_eq!(body["result"]["data"]["status"], "ready");
    let text = body["result"]["data"]["text"].as_str().unwrap();
    let html = body["result"]["data"]["html"].as_str().unwrap();
    assert!(
        text.contains("Comprador Congelado") && html.contains("Comprador Congelado"),
        "expected frozen fiscal buyerName in receipt:\n{text}"
    );
    assert!(
        text.contains("900111222"),
        "expected frozen fiscal buyerTaxId in receipt:\n{text}"
    );
    assert!(
        text.contains("Item Fiscal Congelado") && html.contains("Item Fiscal Congelado"),
        "expected frozen fiscal item name in receipt:\n{text}"
    );
    assert!(
        !text.contains("Cliente Mutado") && !text.contains("Producto Mutado"),
        "mutated sale/customer fields leaked into fiscal receipt:\n{text}"
    );
}
