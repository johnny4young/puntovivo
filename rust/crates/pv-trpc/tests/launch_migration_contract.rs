//! End-to-end HTTP contract tests for all 12 `launchMigration.*` procedures:
//! products, customers, providers, customer balances, opening cash, and fiscal profiles,
//! plus RBAC, demo/real safety boundaries, strict schemas, audit rollbacks, and tenant isolation.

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
use support::{AuthSession, LOCAL, PASSWORD, call_mutation, login_with_device, server_config};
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
             VALUES ('admin-u', 't', 'admin@t.co', 'Admin User', ?1, 'admin')",
            [hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('mgr-u', 't', 'mgr@t.co', 'Manager User', ?1, 'manager')",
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

async fn mutate(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: &Value,
) -> (StatusCode, Value) {
    call_mutation(app, session, path, input, None).await
}

#[tokio::test]
async fn products_preview_and_import_covers_tiers_catalogs_lots_services_stock_and_dedupe() {
    let shop = Shop::new(
        "
        INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
        VALUES ('u-kg', 't', 'Kilogramo', 'KG', 1),
               ('u-und', 't', 'Unidad', 'UND', 1);
        INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active)
        VALUES ('vr-19', 't', 'IVA 19%', 19, 'iva', 1);
        INSERT INTO products (
            id, tenant_id, name, sku, barcode, price, cost, initial_cost,
            currency_code, min_stock, is_active, sync_status, sync_version
        ) VALUES (
            'p-exist', 't', 'Existing Item', 'EXIST-SKU', '7700000123008',
            10, 4, 4, 'COP', 0, 1, 'pending', 1
        );
        INSERT INTO tenants (id, name, slug, default_currency_code, is_active)
        VALUES ('t-foreign', 'Foreign Tenant', 'foreign-t', 'COP', 1);
        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, initial_cost,
            currency_code, min_stock, is_active, sync_status, sync_version
        ) VALUES (
            'p-foreign', 't-foreign', 'Foreign Only', 'FOREIGN-SAFE',
            10, 5, 5, 'COP', 0, 1, 'pending', 1
        );
        ",
    );
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;

    let preview_input = json!({
        "dataMode": "real",
        "sourceName": "inventario-monica.xlsx",
        "decimalFormat": "comma",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "name": "Piña en almíbar",
                    "sku": "MONICA-A",
                    "unit": "kg",
                    "cost": "2.100",
                    "price": "3.000",
                    "price2": "2.800",
                    "price3": "2.650,50",
                    "stock": "4",
                    "minStock": "1",
                    "taxName": "IVA 19%",
                    "taxRate": "19",
                    "barcode": "7700000123992"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "name": "Servicio instalación",
                    "sku": "SVC-1",
                    "price": "45.000",
                    "stock": "0",
                    "tracksStock": "No"
                }
            },
            {
                "rowNumber": 4,
                "values": {
                    "name": "Medicina con lote",
                    "sku": "LOT-1",
                    "price": "12.000",
                    "stock": "0",
                    "tracksLots": "sí"
                }
            },
            {
                "rowNumber": 5,
                "values": {
                    "name": "Foreign safe SKU",
                    "sku": "FOREIGN-SAFE",
                    "price": "1.000"
                }
            },
            {
                "rowNumber": 6,
                "values": {
                    "name": "Dup file SKU",
                    "sku": "monica-a"
                }
            },
            {
                "rowNumber": 7,
                "values": {
                    "name": "Dup existing SKU & barcode",
                    "sku": " exist-sku ",
                    "barcode": "7700000123008"
                }
            },
            {
                "rowNumber": 8,
                "values": {
                    "name": "Invalid lot stock + bad gs1 + unknown unit + mismatch tax",
                    "sku": "BAD-1",
                    "unit": "pallet",
                    "taxName": "IVA 19%",
                    "taxRate": "5",
                    "stock": "2",
                    "tracksLots": "yes",
                    "barcode": "7700000123009"
                }
            },
            {
                "rowNumber": 9,
                "values": {
                    "name": "Invalid stocked service",
                    "sku": "BAD-SVC",
                    "stock": "3",
                    "tracksStock": "false",
                    "tracksLots": "yes"
                }
            }
        ]
    });

    let (status, preview_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewProducts",
        &preview_input,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview failed: {preview_body}");
    let preview = &preview_body["result"]["data"];
    assert_eq!(
        preview["summary"],
        json!({ "total": 8, "ready": 4, "duplicates": 2, "invalid": 2 })
    );
    assert_eq!(preview["rows"][0]["status"], "ready");
    assert_eq!(preview["rows"][0]["normalized"]["price"], 3000);
    assert_eq!(preview["rows"][0]["normalized"]["price2"], 2800);
    assert_eq!(preview["rows"][0]["normalized"]["price3"], 2650.5);
    assert_eq!(preview["rows"][0]["normalized"]["unitId"], "u-kg");
    assert_eq!(preview["rows"][0]["normalized"]["vatRateId"], "vr-19");
    assert_eq!(preview["rows"][1]["normalized"]["tracksStock"], false);
    assert_eq!(preview["rows"][2]["normalized"]["tracksLots"], true);
    assert_eq!(preview["rows"][3]["status"], "ready");
    assert_eq!(
        preview["rows"][4]["issues"],
        json!([{ "code": "duplicate_file_sku", "field": "sku" }])
    );
    assert_eq!(
        preview["rows"][5]["issues"],
        json!([
            { "code": "duplicate_existing_sku", "field": "sku" },
            { "code": "duplicate_existing_barcode", "field": "barcode" }
        ])
    );

    let bad_issues = preview["rows"][6]["issues"].as_array().unwrap();
    for expected in [
        json!({ "code": "invalid_check_digit", "field": "barcode" }),
        json!({ "code": "unit_not_found", "field": "unit" }),
        json!({ "code": "ambiguous_tax", "field": "taxName" }),
        json!({ "code": "lot_tracking_requires_zero_stock", "field": "stock" }),
    ] {
        assert!(
            bad_issues.contains(&expected),
            "missing {expected} in {bad_issues:?}"
        );
    }
    let bad_svc_issues = preview["rows"][7]["issues"].as_array().unwrap();
    assert!(
        bad_svc_issues
            .contains(&json!({ "code": "service_requires_zero_stock", "field": "stock" }))
    );
    assert!(
        bad_svc_issues
            .contains(&json!({ "code": "service_tracking_conflict", "field": "tracksLots" }))
    );

    let preview_hash = preview["previewHash"].as_str().unwrap().to_string();

    // Stale hash must be rejected
    let mut bad_hash_input = preview_input.clone();
    bad_hash_input["confirmedRealData"] = json!(true);
    bad_hash_input["previewHash"] = json!("0".repeat(64));
    let (stale_status, _) = mutate(
        &app,
        &admin,
        "launchMigration.importProducts",
        &bad_hash_input,
    )
    .await;
    assert_eq!(stale_status, StatusCode::BAD_REQUEST);

    // Commit with matching hash
    let mut commit_input = preview_input.clone();
    commit_input["confirmedRealData"] = json!(true);
    commit_input["previewHash"] = json!(preview_hash);
    let (commit_status, commit_body) = mutate(
        &app,
        &admin,
        "launchMigration.importProducts",
        &commit_input,
    )
    .await;
    assert_eq!(
        commit_status,
        StatusCode::OK,
        "commit failed: {commit_body}"
    );
    let report = &commit_body["result"]["data"];
    assert_eq!(
        report["summary"],
        json!({
            "total": 8,
            "imported": 4,
            "stockInitialized": 1,
            "skipped": 2,
            "invalid": 2,
            "failed": 0,
            "warnings": 0
        })
    );
    let monica_id = report["importedRows"][0]["productId"].as_str().unwrap();
    let svc_id = report["importedRows"][1]["productId"].as_str().unwrap();
    let lot_id = report["importedRows"][2]["productId"].as_str().unwrap();

    // Verify DB persistence: price tiers, base unit, opening balance, service no balance, lot flag, audit
    let db = shop.open_db();
    let (p1, p2, p3, inv_cents, val_qty): (f64, f64, f64, i64, f64) = db
        .query_row(
            "SELECT price, price2, price3, inventory_value_cents, valuation_quantity
             FROM products WHERE id = ?1 AND tenant_id = 't'",
            [monica_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (p1, p2, p3, inv_cents, val_qty),
        (3000.0, 2800.0, 2650.5, 840_000, 4.0)
    );

    let (up1, up2, up3): (f64, f64, f64) = db
        .query_row(
            "SELECT price, price2, price3 FROM unit_x_product WHERE product_id = ?1 AND is_base = 1",
            [monica_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((up1, up2, up3), (3000.0, 2800.0, 2650.5));

    let on_hand: f64 = db
        .query_row(
            "SELECT on_hand FROM inventory_balances WHERE product_id = ?1 AND tenant_id = 't'",
            [monica_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(on_hand, 4.0);

    let svc_balances: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM inventory_balances WHERE product_id = ?1",
            [svc_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(svc_balances, 0);

    let tracks_lots: i64 = db
        .query_row(
            "SELECT tracks_lots FROM products WHERE id = ?1",
            [lot_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tracks_lots, 1);

    let import_id = report["importId"].as_str().unwrap();
    let audit_meta: String = db
        .query_row(
            "SELECT metadata FROM audit_logs WHERE tenant_id = 't' AND action = 'data_import.products' AND resource_id = ?1",
            [import_id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(audit_meta.contains("\"sourceFormat\":\"xlsx\""));
    assert!(!audit_meta.contains("inventario-monica.xlsx"));
    assert!(!audit_meta.contains("Piña"));

    // Retry is idempotent: previously imported rows now classify as duplicates
    let (_, retry_preview) = mutate(
        &app,
        &admin,
        "launchMigration.previewProducts",
        &preview_input,
    )
    .await;
    assert_eq!(retry_preview["result"]["data"]["summary"]["ready"], 0);
    assert_eq!(retry_preview["result"]["data"]["summary"]["duplicates"], 6);
}

#[tokio::test]
async fn customers_providers_and_customer_balances_preview_and_import_end_to_end() {
    let shop = Shop::new(
        "
        INSERT INTO countries (id, tenant_id, code, name, is_active) VALUES ('co-1', 't', 'CO', 'Colombia', 1);
        INSERT INTO departments (id, tenant_id, country_id, code, name, is_active) VALUES ('dep-1', 't', 'co-1', 'ANT', 'Antioquia', 1);
        INSERT INTO cities (id, tenant_id, department_id, code, name, is_active) VALUES ('city-med', 't', 'dep-1', 'MED-05', 'Medellín', 1);
        INSERT INTO tenants (id, name, slug, default_currency_code, is_active)
        VALUES ('t-foreign', 'Foreign', 'foreign-p', 'COP', 1);
        INSERT INTO customers (id, tenant_id, name, tax_id, email, credit_limit, is_active, privacy_status)
        VALUES ('c-foreign', 't-foreign', 'Foreign Cust', 'TAX-CUST-1', 'cust1@example.com', 0, 1, 'active');
        INSERT INTO providers (id, tenant_id, name, tax_id, email, is_active)
        VALUES ('pr-foreign', 't-foreign', 'Proveedor Uno', 'TAX-PR-1', 'pr1@example.com', 1);
        ",
    );
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;

    // 1. Customers preview + import
    let cust_input = json!({
        "dataMode": "real",
        "sourceName": "clientes.csv",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "name": "Cliente Uno",
                    "taxId": "TAX-CUST-1",
                    "email": "CUST1@EXAMPLE.COM",
                    "phone": "+57 300 000 0000",
                    "city": "Bogotá"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "name": "Dup Tax",
                    "taxId": " tax-cust-1 "
                }
            },
            {
                "rowNumber": 4,
                "values": {
                    "name": "",
                    "email": "broken-email"
                }
            }
        ]
    });
    let (st, cust_prev_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewCustomers",
        &cust_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cust_prev_body}");
    let cust_prev = &cust_prev_body["result"]["data"];
    assert_eq!(
        cust_prev["summary"],
        json!({ "total": 3, "ready": 1, "duplicates": 1, "invalid": 1 })
    );
    assert_eq!(
        cust_prev["rows"][0]["normalized"]["email"],
        "cust1@example.com"
    );

    let mut cust_commit = cust_input.clone();
    cust_commit["confirmedRealData"] = json!(true);
    cust_commit["previewHash"] = cust_prev["previewHash"].clone();
    let (st, cust_res_body) = mutate(
        &app,
        &admin,
        "launchMigration.importCustomers",
        &cust_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cust_res_body}");
    let cust_res = &cust_res_body["result"]["data"];
    assert_eq!(cust_res["summary"]["imported"], 1);
    let created_customer_id = cust_res["importedRows"][0]["recordId"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Providers preview + import
    let prov_input = json!({
        "dataMode": "real",
        "sourceName": "proveedores.tsv",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "name": "Proveedor Uno",
                    "taxId": "TAX-PR-1",
                    "email": "PR1@EXAMPLE.COM",
                    "contactName": "Contacto",
                    "cityCode": "med-05"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "name": "Ciudad desconocida",
                    "cityCode": "NO-CITY"
                }
            }
        ]
    });
    let (st, prov_prev_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewProviders",
        &prov_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prov_prev_body}");
    let prov_prev = &prov_prev_body["result"]["data"];
    assert_eq!(
        prov_prev["summary"],
        json!({ "total": 2, "ready": 1, "duplicates": 0, "invalid": 1 })
    );
    assert_eq!(prov_prev["rows"][0]["normalized"]["cityId"], "city-med");
    assert_eq!(
        prov_prev["rows"][1]["issues"],
        json!([{ "code": "city_not_found", "field": "cityCode" }])
    );

    let mut prov_commit = prov_input.clone();
    prov_commit["confirmedRealData"] = json!(true);
    prov_commit["previewHash"] = prov_prev["previewHash"].clone();
    let (st, prov_res_body) = mutate(
        &app,
        &admin,
        "launchMigration.importProviders",
        &prov_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prov_res_body}");
    assert_eq!(prov_res_body["result"]["data"]["summary"]["imported"], 1);

    // 3. Customer Opening Balances preview + import + idempotent retry
    let bal_input = json!({
        "dataMode": "real",
        "decimalFormat": "comma",
        "sourceName": "cartera.csv",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "taxId": " tax-cust-1 ",
                    "openingBalance": "5.432,10",
                    "note": "Legacy receivable"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "email": "CUST1@EXAMPLE.COM",
                    "openingBalance": "100"
                }
            },
            {
                "rowNumber": 4,
                "values": {
                    "taxId": "UNKNOWN-999",
                    "openingBalance": "100"
                }
            },
            {
                "rowNumber": 5,
                "values": {
                    "taxId": "TAX-CUST-1",
                    "openingBalance": "0"
                }
            }
        ]
    });
    let (st, bal_prev_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewCustomerBalances",
        &bal_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{bal_prev_body}");
    let bal_prev = &bal_prev_body["result"]["data"];
    assert_eq!(
        bal_prev["summary"],
        json!({ "total": 4, "ready": 1, "duplicates": 1, "invalid": 2 })
    );
    assert_eq!(
        bal_prev["rows"][0]["normalized"]["customerId"],
        created_customer_id
    );
    assert_eq!(bal_prev["rows"][0]["normalized"]["openingBalance"], 5432.1);
    assert_eq!(
        bal_prev["rows"][1]["issues"],
        json!([{ "code": "duplicate_file_customer", "field": "email" }])
    );

    let mut bal_commit = bal_input.clone();
    bal_commit["confirmedRealData"] = json!(true);
    bal_commit["previewHash"] = bal_prev["previewHash"].clone();
    let (st, bal_res_body) = mutate(
        &app,
        &admin,
        "launchMigration.importCustomerBalances",
        &bal_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{bal_res_body}");
    let bal_res = &bal_res_body["result"]["data"];
    assert_eq!(bal_res["summary"]["imported"], 1);
    let bal_import_id = bal_res["importId"].as_str().unwrap();

    let db = shop.open_db();
    let (kind, amount, note): (String, f64, String) = db
        .query_row(
            "SELECT kind, amount, note FROM customer_ledger_entries
             WHERE tenant_id = 't' AND customer_id = ?1",
            [&created_customer_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(kind, "adjustment");
    assert_eq!(amount, 5432.1);
    assert_eq!(
        note,
        format!("Opening balance import {bal_import_id} — Legacy receivable")
    );

    // Retry classifies existing balance as duplicate
    let (_, bal_retry_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewCustomerBalances",
        &bal_input,
    )
    .await;
    assert_eq!(
        bal_retry_prev["result"]["data"]["rows"][0]["issues"],
        json!([{ "code": "duplicate_existing_balance", "field": "openingBalance" }])
    );
}

#[tokio::test]
async fn opening_cash_preview_import_unicode_active_guard_and_audit_rollback() {
    let shop = Shop::new(
        "
        UPDATE sites SET name = 'Opening Cash Migración ÁGUILA' WHERE id = 's';
        INSERT INTO denomination_templates (
            id, tenant_id, site_id, register_name, label, opening_float, denominations, sort_order, is_active
        ) VALUES
            ('dt-default', 't', 's', 'Main register', 'Main register', 0, '[]', 0, 1),
            ('dt-est', 't', 's', 'CAJA ÑANDÚ', 'CAJA ÑANDÚ', 30, '[{\"value\":10,\"count\":3}]', 1, 1);
        INSERT INTO cash_sessions (
            id, tenant_id, site_id, cashier_id, register_name, opening_float,
            opening_count_denominations, expected_balance, status
        ) VALUES (
            'cs-active', 't', 's', 'admin-u', 'Active register', 20,
            '[{\"value\":20,\"count\":1}]', 20, 'open'
        );
        ",
    );
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;

    let preview_input = json!({
        "dataMode": "real",
        "decimalFormat": "comma",
        "sourceName": "bases-caja.csv",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "siteName": " opening cash migración águila ",
                    "registerName": "Launch Front",
                    "openingFloat": "1.200,50",
                    "denominations": "500,00:2;100,00:2|0,50x1"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "siteName": "Opening Cash Migración ÁGUILA",
                    "registerName": "Main register",
                    "openingFloat": "100",
                    "denominations": "50*2"
                }
            },
            {
                "rowNumber": 4,
                "values": {
                    "siteName": "Opening Cash Migración ÁGUILA",
                    "registerName": "caja ñandú",
                    "openingFloat": "30",
                    "denominations": "10:3"
                }
            },
            {
                "rowNumber": 5,
                "values": {
                    "siteName": "Opening Cash Migración ÁGUILA",
                    "registerName": "Active register",
                    "openingFloat": "20",
                    "denominations": "20:1"
                }
            },
            {
                "rowNumber": 6,
                "values": {
                    "siteName": "Opening Cash Migración ÁGUILA",
                    "registerName": "Mismatch",
                    "openingFloat": "100",
                    "denominations": "20:2"
                }
            }
        ]
    });

    let (st, prev_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewOpeningCash",
        &preview_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prev_body}");
    let prev = &prev_body["result"]["data"];
    assert_eq!(
        prev["summary"],
        json!({ "total": 5, "ready": 2, "duplicates": 1, "invalid": 2 })
    );
    assert_eq!(prev["rows"][0]["normalized"]["openingFloat"], 1200.5);
    assert_eq!(
        prev["rows"][1]["normalized"]["operation"],
        "replace_default"
    );
    assert_eq!(
        prev["rows"][2]["issues"],
        json!([{ "code": "duplicate_existing_register", "field": "registerName" }])
    );
    assert_eq!(
        prev["rows"][3]["issues"],
        json!([{ "code": "active_register", "field": "registerName" }])
    );
    assert_eq!(
        prev["rows"][4]["issues"],
        json!([{ "code": "denomination_total_mismatch", "field": "denominations" }])
    );

    let mut commit_input = preview_input.clone();
    commit_input["confirmedRealData"] = json!(true);
    commit_input["previewHash"] = prev["previewHash"].clone();
    let (st, res_body) = mutate(
        &app,
        &admin,
        "launchMigration.importOpeningCash",
        &commit_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{res_body}");
    let report = &res_body["result"]["data"];
    assert_eq!(
        report["summary"],
        json!({ "total": 5, "imported": 2, "skipped": 1, "invalid": 2, "failed": 0, "warnings": 0 })
    );
    assert_eq!(report["invalidRows"].as_array().unwrap().len(), 2);

    // Atomic rollback if audit write fails
    let db = shop.open_db();
    db.execute_batch(
        "CREATE TRIGGER fail_opening_cash_audit
         BEFORE INSERT ON audit_logs
         WHEN NEW.action = 'data_import.opening_cash'
         BEGIN
           SELECT RAISE(ABORT, 'forced opening cash audit failure');
         END;",
    )
    .unwrap();
    let rollback_input = json!({
        "dataMode": "real",
        "sourceName": "rollback.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "siteName": "Opening Cash Migración ÁGUILA",
                "registerName": "Must Rollback",
                "openingFloat": "60",
                "denominations": "20:3"
            }
        }]
    });
    let (_, rb_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewOpeningCash",
        &rollback_input,
    )
    .await;
    let mut rb_commit = rollback_input.clone();
    rb_commit["confirmedRealData"] = json!(true);
    rb_commit["previewHash"] = rb_prev["result"]["data"]["previewHash"].clone();
    let (rb_st, _) = mutate(
        &app,
        &admin,
        "launchMigration.importOpeningCash",
        &rb_commit,
    )
    .await;
    assert_eq!(rb_st, StatusCode::INTERNAL_SERVER_ERROR);
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM denomination_templates WHERE register_name = 'Must Rollback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn fiscal_profiles_preview_and_import_covers_co_numbering_mx_cl_and_rollback() {
    let shop = Shop::new(
        "
        UPDATE tenants SET settings = '{\"unrelated\":{\"preserved\":true}}' WHERE id = 't';
        INSERT OR REPLACE INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', 'CO');
        ",
    );
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;

    // 1. CO preview: valid row with DEE numbering (midnight ISO dates), wrong DV check digit, MX mismatch
    let co_input = json!({
        "dataMode": "real",
        "sourceName": "fiscal-co.xlsx",
        "rows": [
            {
                "rowNumber": 2,
                "values": {
                    "countryCode": "CO",
                    "taxIdentifier": "900.123.456-8",
                    "environment": "habilitación",
                    "resolutionNumber": "18764000001234",
                    "resolutionDate": "2026-10-01T00:00:00.000Z",
                    "numberingPrefix": "sett",
                    "rangeFrom": "1",
                    "rangeTo": "5000",
                    "validFrom": "2026-10-01T00:00:00.000Z",
                    "validUntil": "2027-09-30T00:00:00.000Z"
                }
            },
            {
                "rowNumber": 3,
                "values": {
                    "countryCode": "CO",
                    "taxIdentifier": "900123456-7",
                    "environment": "habilitacion"
                }
            },
            {
                "rowNumber": 4,
                "values": {
                    "countryCode": "MX",
                    "taxIdentifier": "XEXX010101000",
                    "economicActivityCode": "601",
                    "issueLocation": "01000"
                }
            }
        ]
    });
    let (st, co_prev_body) = mutate(
        &app,
        &admin,
        "launchMigration.previewFiscalProfiles",
        &co_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{co_prev_body}");
    let co_prev = &co_prev_body["result"]["data"];
    assert_eq!(co_prev["activationRequired"], true);
    assert_eq!(co_prev["tenantCountryCode"], "CO");
    assert_eq!(
        co_prev["summary"],
        json!({ "total": 3, "ready": 1, "duplicates": 0, "invalid": 2 })
    );
    assert_eq!(
        co_prev["rows"][0]["normalized"]["taxIdentifier"],
        "900123456-8"
    );
    assert_eq!(
        co_prev["rows"][0]["normalized"]["numbering"]["prefix"],
        "SETT"
    );
    assert_eq!(
        co_prev["rows"][0]["normalized"]["numbering"]["validFrom"],
        "2026-10-01T05:00:00.000Z"
    );
    assert_eq!(
        co_prev["rows"][0]["normalized"]["numbering"]["validUntil"],
        "2027-10-01T04:59:59.999Z"
    );
    let dv_issues = co_prev["rows"][1]["issues"].as_array().unwrap();
    assert!(dv_issues.contains(&json!({
        "code": "invalid_check_digit",
        "field": "taxIdentifier",
        "expectedDigit": 8
    })));
    assert_eq!(
        co_prev["rows"][2]["issues"],
        json!([{ "code": "tenant_country_mismatch", "field": "countryCode" }])
    );

    let mut co_commit = co_input.clone();
    co_commit["confirmedRealData"] = json!(true);
    co_commit["previewHash"] = co_prev["previewHash"].clone();
    let (st, co_res_body) = mutate(
        &app,
        &admin,
        "launchMigration.importFiscalProfiles",
        &co_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{co_res_body}");
    assert_eq!(co_res_body["result"]["data"]["activationRequired"], true);
    assert_eq!(co_res_body["result"]["data"]["summary"]["imported"], 1);

    let db = shop.open_db();
    let settings_raw: String = db
        .query_row("SELECT settings FROM tenants WHERE id = 't'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let settings: Value = serde_json::from_str(&settings_raw).unwrap();
    assert_eq!(settings["unrelated"]["preserved"], true);
    assert_eq!(settings["fiscal_dian_enabled"], false);
    assert_eq!(settings["fiscal"]["co"]["nit"], "900123456-8");
    assert!(!settings_raw.contains("18764000001234"));

    let (kind, prefix, to_num): (String, String, i64) = db
        .query_row(
            "SELECT kind, prefix, to_number FROM fiscal_numbering_resolutions
             WHERE tenant_id = 't' AND resolution_number = '18764000001234'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (kind.as_str(), prefix.as_str(), to_num),
        ("DEE", "SETT", 5000)
    );

    // 2. MX & CL imports
    db.execute_batch(
        "UPDATE tenants SET settings = '{}' WHERE id = 't';
         UPDATE tenant_locale_settings SET country_code = 'MX' WHERE tenant_id = 't';",
    )
    .unwrap();
    let mx_input = json!({
        "dataMode": "real",
        "sourceName": "mx.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "countryCode": "mx",
                "taxIdentifier": "xexx010101000",
                "economicActivityCode": "601",
                "issueLocation": "01000",
                "environment": "producción"
            }
        }]
    });
    let (_, mx_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewFiscalProfiles",
        &mx_input,
    )
    .await;
    let mut mx_commit = mx_input.clone();
    mx_commit["confirmedRealData"] = json!(true);
    mx_commit["previewHash"] = mx_prev["result"]["data"]["previewHash"].clone();
    let (st, mx_res) = mutate(
        &app,
        &admin,
        "launchMigration.importFiscalProfiles",
        &mx_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{mx_res}");
    assert_eq!(mx_res["result"]["data"]["summary"]["imported"], 1);

    db.execute_batch(
        "UPDATE tenants SET settings = '{}' WHERE id = 't';
         UPDATE tenant_locale_settings SET country_code = 'CL' WHERE tenant_id = 't';",
    )
    .unwrap();
    let cl_input = json!({
        "dataMode": "real",
        "sourceName": "cl.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "countryCode": "CL",
                "taxIdentifier": "55.555.555-5",
                "economicActivityCode": "4711",
                "issueLocation": "Av. Libertador 123",
                "administrativeAreaCode": "13101",
                "environment": "certificación"
            }
        }]
    });
    let (_, cl_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewFiscalProfiles",
        &cl_input,
    )
    .await;
    let mut cl_commit = cl_input.clone();
    cl_commit["confirmedRealData"] = json!(true);
    cl_commit["previewHash"] = cl_prev["result"]["data"]["previewHash"].clone();
    let (st, cl_res) = mutate(
        &app,
        &admin,
        "launchMigration.importFiscalProfiles",
        &cl_commit,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{cl_res}");
    assert_eq!(cl_res["result"]["data"]["summary"]["imported"], 1);

    // 3. Audit rollback on fiscal profile import
    db.execute_batch(
        "UPDATE tenants SET settings = '{\"keep\":true}' WHERE id = 't';
         CREATE TRIGGER fail_fiscal_audit
         BEFORE INSERT ON audit_logs
         WHEN NEW.action = 'data_import.fiscal_profile'
         BEGIN
           SELECT RAISE(ABORT, 'forced fiscal audit failure');
         END;",
    )
    .unwrap();
    let (_, rb_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewFiscalProfiles",
        &cl_input,
    )
    .await;
    let mut rb_commit = cl_input.clone();
    rb_commit["confirmedRealData"] = json!(true);
    rb_commit["previewHash"] = rb_prev["result"]["data"]["previewHash"].clone();
    let (rb_st, _) = mutate(
        &app,
        &admin,
        "launchMigration.importFiscalProfiles",
        &rb_commit,
    )
    .await;
    assert_eq!(rb_st, StatusCode::INTERNAL_SERVER_ERROR);
    let after_rb: String = db
        .query_row("SELECT settings FROM tenants WHERE id = 't'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(after_rb, "{\"keep\":true}");
}

#[tokio::test]
async fn rbac_demo_boundary_and_strict_schema_guards_apply_to_all_procedures() {
    let shop = Shop::new("");
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;

    let sample_products = json!({
        "dataMode": "demo",
        "sourceName": "sample.csv",
        "rows": [{ "rowNumber": 2, "values": { "name": "Demo", "sku": "DEMO-1" } }]
    });

    // Manager is rejected with 403 FORBIDDEN on all preview procedures
    for (proc, payload) in [
        ("launchMigration.previewProducts", sample_products.clone()),
        (
            "launchMigration.previewCustomers",
            json!({ "dataMode": "demo", "sourceName": "c.csv", "rows": [{ "rowNumber": 2, "values": { "name": "A" } }] }),
        ),
        (
            "launchMigration.previewProviders",
            json!({ "dataMode": "demo", "sourceName": "p.csv", "rows": [{ "rowNumber": 2, "values": { "name": "A" } }] }),
        ),
        (
            "launchMigration.previewCustomerBalances",
            json!({ "dataMode": "demo", "sourceName": "b.csv", "rows": [{ "rowNumber": 2, "values": { "taxId": "1", "openingBalance": "10" } }] }),
        ),
        (
            "launchMigration.previewOpeningCash",
            json!({ "dataMode": "demo", "sourceName": "o.csv", "rows": [{ "rowNumber": 2, "values": { "siteName": "Main", "registerName": "R", "openingFloat": "0" } }] }),
        ),
        (
            "launchMigration.previewFiscalProfiles",
            json!({ "dataMode": "demo", "sourceName": "f.csv", "rows": [{ "rowNumber": 2, "values": { "countryCode": "CO", "taxIdentifier": "900123456-8" } }] }),
        ),
    ] {
        let (st, _) = mutate(&app, &manager, proc, &payload).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "expected 403 for manager on {proc}"
        );
    }

    // Unauthenticated call returns 401
    let req = Request::post("/api/trpc/launchMigration.previewProducts")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(sample_products.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Demo commit is rejected with 400
    let (st, _) = mutate(
        &app,
        &admin,
        "launchMigration.importProducts",
        &json!({
            "dataMode": "demo",
            "confirmedRealData": true,
            "sourceName": "sample.csv",
            "previewHash": "a".repeat(64),
            "rows": [{ "rowNumber": 2, "values": { "name": "Demo", "sku": "DEMO-1" } }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Strict unknown field rejected with 400
    let (st, _) = mutate(
        &app,
        &admin,
        "launchMigration.previewProducts",
        &json!({
            "dataMode": "demo",
            "sourceName": "sample.csv",
            "unexpected": true,
            "rows": [{ "rowNumber": 2, "values": { "name": "Demo", "sku": "DEMO-1" } }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Duplicate rowNumber rejected with 400
    let (st, _) = mutate(
        &app,
        &admin,
        "launchMigration.previewProducts",
        &json!({
            "dataMode": "demo",
            "sourceName": "sample.csv",
            "rows": [
                { "rowNumber": 2, "values": { "name": "A", "sku": "A" } },
                { "rowNumber": 2, "values": { "name": "B", "sku": "B" } }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Verify no demo data was written
    let db = shop.open_db();
    let demo_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM products WHERE sku = 'DEMO-1'",
            params![],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(demo_count, 0);
}

#[tokio::test]
async fn launch_migration_review_regressions_and_isolation() {
    let shop = Shop::new(
        "
        INSERT OR REPLACE INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', 'CO');
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s-norte', 't', 'co', 'Sede Norte', 1);
        INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active)
        VALUES ('vr-19', 't', 'IVA 19%', 19, 'iva', 1);
        INSERT INTO tenants (id, name, slug, default_currency_code, is_active)
        VALUES ('t-nounit', 'No Unit Co', 'no-unit-co', 'COP', 1);
        INSERT INTO companies (id, tenant_id, name) VALUES ('co-nu', 't-nounit', 'No Unit');
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s-nu', 't-nounit', 'co-nu', 'Main NU', 1);
        ",
    );
    let app = shop.app();
    let admin = login_with_device(&app, "admin@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;

    // 1. Savepoint atomicity in importFiscalProfiles: if UPDATE tenants fails after DEE
    // numbering range insert, the row fails without leaving an orphaned resolution.
    {
        let db = shop.open_db();
        db.execute_batch(
            "CREATE TRIGGER fail_tenant_update BEFORE UPDATE ON tenants
             BEGIN SELECT RAISE(ABORT, 'forced_tenant_update_fail'); END;",
        )
        .unwrap();
    }
    let co_input = json!({
        "dataMode": "real",
        "sourceName": "co.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "countryCode": "CO",
                "taxIdentifier": "900123456-8",
                "environment": "habilitacion",
                "siteName": "Sede Norte",
                "resolutionNumber": "18764000099999",
                "resolutionDate": "2026-01-01T00:00:00.000Z",
                "numberingPrefix": "ATOM",
                "rangeFrom": "1",
                "rangeTo": "500",
                "validFrom": "2026-01-01T00:00:00.000Z",
                "validUntil": "2027-12-31T00:00:00.000Z"
            }
        }]
    });
    let (st, co_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewFiscalProfiles",
        &co_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview failed: {co_prev}");
    let co_hash = co_prev["result"]["data"]["previewHash"].as_str().unwrap();
    let (st, co_res) = mutate(
        &app,
        &admin,
        "launchMigration.importFiscalProfiles",
        &json!({
            "dataMode": "real",
            "confirmedRealData": true,
            "sourceName": "co.csv",
            "previewHash": co_hash,
            "rows": co_input["rows"],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "importFiscalProfiles failed: {co_res}");
    assert_eq!(co_res["result"]["data"]["summary"]["failed"], 1);
    assert_eq!(co_res["result"]["data"]["summary"]["imported"], 0);
    {
        let db = shop.open_db();
        let orphaned: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM fiscal_numbering_resolutions WHERE resolution_number = '18764000099999'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            orphaned, 0,
            "numbering resolution must be rolled back with row savepoint"
        );
        db.execute_batch("DROP TRIGGER fail_tenant_update;")
            .unwrap();
    }

    // 2. Sync outbox parity: imported products include taxComponents; imported customers carry device_id.
    let prod_input = json!({
        "dataMode": "real",
        "sourceName": "prod.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "name": "Cafe Tostado",
                "sku": "SYNC-CAFE-1",
                "unit": "Unidad",
                "price": "15000",
                "cost": "9000",
                "stock": "5",
                "taxName": "IVA 19%",
                "taxRate": "19"
            }
        }]
    });
    let (st, p_prev) = mutate(&app, &admin, "launchMigration.previewProducts", &prod_input).await;
    assert_eq!(st, StatusCode::OK);
    let p_hash = p_prev["result"]["data"]["previewHash"].as_str().unwrap();
    // Multi-site without x-site-id: product still imports, stockInitialized = 0 with stock_failed warning.
    let (st, p_imp) = mutate(
        &app,
        &admin,
        "launchMigration.importProducts",
        &json!({
            "dataMode": "real",
            "confirmedRealData": true,
            "sourceName": "prod.csv",
            "previewHash": p_hash,
            "rows": prod_input["rows"],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "importProducts failed: {p_imp}");
    assert_eq!(p_imp["result"]["data"]["summary"]["imported"], 1);
    assert_eq!(p_imp["result"]["data"]["summary"]["stockInitialized"], 0);
    assert_eq!(
        p_imp["result"]["data"]["importedRows"][0]["issues"][0]["code"],
        "stock_failed"
    );

    // Multi-site WITH x-site-id initializes stock on selected site.
    let prod_site_input = json!({
        "dataMode": "real",
        "sourceName": "prod2.csv",
        "rows": [{
            "rowNumber": 2,
            "values": {
                "name": "Cafe Molido",
                "sku": "SYNC-CAFE-2",
                "unit": "Unidad",
                "price": "16000",
                "cost": "9500",
                "stock": "7",
                "taxName": "IVA 19%",
                "taxRate": "19"
            }
        }]
    });
    let (st, p2_prev) = call_mutation(
        &app,
        &admin,
        "launchMigration.previewProducts",
        &prod_site_input,
        Some("s-norte"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let p2_hash = p2_prev["result"]["data"]["previewHash"].as_str().unwrap();
    let (st, p2_imp) = call_mutation(
        &app,
        &admin,
        "launchMigration.importProducts",
        &json!({
            "dataMode": "real",
            "confirmedRealData": true,
            "sourceName": "prod2.csv",
            "previewHash": p2_hash,
            "rows": prod_site_input["rows"],
        }),
        Some("s-norte"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "importProducts with site failed: {p2_imp}"
    );
    assert_eq!(p2_imp["result"]["data"]["summary"]["stockInitialized"], 1);

    let cust_input = json!({
        "dataMode": "real",
        "sourceName": "cust.csv",
        "rows": [{
            "rowNumber": 2,
            "values": { "name": "Cliente Sync", "taxId": "1020304050" }
        }]
    });
    let (st, c_prev) = mutate(
        &app,
        &admin,
        "launchMigration.previewCustomers",
        &cust_input,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let c_hash = c_prev["result"]["data"]["previewHash"].as_str().unwrap();
    let (st, c_imp) = mutate(
        &app,
        &admin,
        "launchMigration.importCustomers",
        &json!({
            "dataMode": "real",
            "confirmedRealData": true,
            "sourceName": "cust.csv",
            "previewHash": c_hash,
            "rows": cust_input["rows"],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "importCustomers failed: {c_imp}");

    {
        let db = shop.open_db();
        let prod_tax_comps: String = db
            .query_row(
                "SELECT json_extract(payload, '$.taxComponents') FROM sync_outbox
                 WHERE tenant_id = 't' AND entity_type = 'products' AND operation = 'create'
                 ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let comps: Value = serde_json::from_str(&prod_tax_comps).unwrap();
        assert_eq!(comps.as_array().unwrap().len(), 1);
        assert_eq!(comps[0]["vatRateId"], "vr-19");

        let cust_dev: Option<String> = db
            .query_row(
                "SELECT device_id FROM sync_outbox
                 WHERE tenant_id = 't' AND entity_type = 'customers' ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cust_dev.as_deref(), Some(admin.device_id.as_str()));
    }

    // 3. DB failure creating default unit returns 500 INTERNAL_SERVER_ERROR (not 400 with Debug text).
    {
        let db = shop.open_db();
        let admin_hash: String = db
            .query_row(
                "SELECT password_hash FROM users WHERE email = 'admin@t.co' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('admin-nu', 't-nounit', 'admin@nu.co', 'NU Admin', ?1, 'admin')",
            [admin_hash],
        )
        .unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_units_insert BEFORE INSERT ON units
             BEGIN SELECT RAISE(ABORT, 'forced_unit_db_failure'); END;",
        )
        .unwrap();
    }
    let nu_admin = login_with_device(&app, "admin@nu.co").await;
    let nu_prod = json!({
        "dataMode": "real",
        "sourceName": "nu.csv",
        "rows": [{ "rowNumber": 2, "values": { "name": "Item", "sku": "NU-1", "price": "1000" } }]
    });
    let (st, nu_prev) = mutate(&app, &nu_admin, "launchMigration.previewProducts", &nu_prod).await;
    assert_eq!(st, StatusCode::OK);
    let nu_hash = nu_prev["result"]["data"]["previewHash"].as_str().unwrap();
    let (st, nu_err) = mutate(
        &app,
        &nu_admin,
        "launchMigration.importProducts",
        &json!({
            "dataMode": "real",
            "confirmedRealData": true,
            "sourceName": "nu.csv",
            "previewHash": nu_hash,
            "rows": nu_prod["rows"],
        }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "expected 500, got: {nu_err}"
    );
    assert!(
        !nu_err["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("SqliteFailure"),
        "must not leak raw Debug error: {nu_err}"
    );
    shop.open_db()
        .execute_batch("DROP TRIGGER fail_units_insert;")
        .unwrap();

    // 4. Manager RBAC denied across all 6 import* procedures too.
    for proc in [
        "launchMigration.importProducts",
        "launchMigration.importCustomers",
        "launchMigration.importProviders",
        "launchMigration.importCustomerBalances",
        "launchMigration.importOpeningCash",
        "launchMigration.importFiscalProfiles",
    ] {
        let (st, _) = mutate(
            &app,
            &manager,
            proc,
            &json!({
                "dataMode": "real",
                "confirmedRealData": true,
                "sourceName": "x.csv",
                "previewHash": "a".repeat(64),
                "rows": [{ "rowNumber": 2, "values": {} }]
            }),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "expected 403 for manager on {proc}"
        );
    }
}

/// Two terminals import the same file at once: the second must see the first one's rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_party_imports_do_not_duplicate_rows() {
    let mut shop = Shop::new("");
    shop.config.db_pool_size = 2;
    let app = shop.app();
    let admin = std::sync::Arc::new(login_with_device(&app, "admin@t.co").await);
    let rows: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "rowNumber": i + 2,
                "values": { "name": format!("Party {i}"), "taxId": format!("TX-{i}") }
            })
        })
        .collect();

    for (preview_path, import_path, table) in [
        (
            "launchMigration.previewCustomers",
            "launchMigration.importCustomers",
            "customers",
        ),
        (
            "launchMigration.previewProviders",
            "launchMigration.importProviders",
            "providers",
        ),
    ] {
        let mut input = json!({ "dataMode": "real", "sourceName": "party.csv", "rows": rows });
        let (status, preview) = mutate(&app, &admin, preview_path, &input).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        input["confirmedRealData"] = json!(true);
        input["previewHash"] = preview["result"]["data"]["previewHash"].clone();

        let start = || {
            let (app, admin, input) = (app.clone(), admin.clone(), input.clone());
            tokio::spawn(async move { mutate(&app, &admin, import_path, &input).await })
        };
        let (first, second) = (start(), start());
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        let count = |key: &str| {
            [&first, &second]
                .iter()
                .map(|(status, body)| {
                    assert_eq!(*status, StatusCode::OK, "{body}");
                    body["result"]["data"]["summary"][key].as_i64().unwrap()
                })
                .collect::<Vec<_>>()
        };
        let (mut imported, mut skipped) = (count("imported"), count("skipped"));
        imported.sort_unstable();
        skipped.sort_unstable();
        assert_eq!(imported, [0, 100], "{table}");
        assert_eq!(skipped, [0, 100], "{table}");

        let stored: i64 = shop
            .open_db()
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE tax_id LIKE 'TX-%'"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, 100, "{table}");
    }
}
