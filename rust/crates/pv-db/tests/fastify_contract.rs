//! Rules a native write shares with its Fastify counterpart, on the real schema.

mod common;

use chrono::{Timelike, Utc};
use common::{CASHIER, lookup, reserve, sale_guard, seeded_shop};
use pv_db::DbError;
use pv_db::customer_ledger::add_customer_ledger_adjustment_tx;
use pv_db::customers::{CreateCustomerInput, create_customer_tx};
use pv_db::idempotency::{canonicalize_json, complete_command_in_tx};
use pv_db::inventory_write::round_quantity;
use pv_db::loss_prevention::{LossPreventionError, evaluate_checkout_loss_prevention};
use pv_db::loyalty::{LoyaltySettingsPatch, write_loyalty_settings_tx};
use pv_db::manager_approvals::{
    CheckoutApprovalContext, ManagerApprovalSummary, RequestApprovalArgs,
    request_manager_approval_tx,
};
use pv_db::password_policy::{
    PasswordPolicyPatch, resolve_password_policy, update_password_policy_tx,
};
use pv_db::products::{ProductSearchInput, search_products};
use pv_db::products_write::{
    CreateProductInput, ProductMutationMeta, ProductWriteError, UpdateProductInput,
    create_product_tx, update_product_tx,
};
use pv_db::register_incidents::{
    RegisterIncidentError, ReportRegisterIncidentInput, report_register_incident_tx,
};
use pv_db::sales::is_electronic_invoice_fast_unavailable;
use pv_db::sales_create::{
    CreateSaleError, CreateSaleInput, CreateSaleOutcome, create_retail_sale_tx,
    is_retail_fast_path_eligible, is_retail_fast_path_input,
};
use pv_db::sales_read::resolve_sale_result_ref;
use pv_db::sales_void::{VoidSaleInput, is_void_fast_path_eligible};
use pv_db::setup_readiness::build_setup_readiness;
use rusqlite::{Connection, types::FromSql};
use serde_json::{Value, json};

fn sale_input(extra: Value) -> CreateSaleInput {
    let mut input = json!({
        "items": [{ "productId": "p", "unitId": "un", "quantity": 2, "unitPrice": 1000 }],
    });
    for (key, value) in extra.as_object().unwrap() {
        input[key] = value.clone();
    }
    serde_json::from_value(input).unwrap()
}

fn sell(
    conn: &mut Connection,
    reservation_id: &str,
    extra: Value,
) -> Result<CreateSaleOutcome, CreateSaleError> {
    create_retail_sale_tx(
        conn,
        "t",
        "s",
        "u",
        Some("d"),
        None,
        Some(&sale_guard(reservation_id)),
        &sale_input(extra),
    )
}

fn runs_natively(conn: &Connection, extra: Value) -> bool {
    is_retail_fast_path_eligible(conn, "t", &sale_input(extra)).unwrap()
}

fn read<T: FromSql>(conn: &Connection, sql: &str) -> T {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn sync_payload(conn: &Connection, entity_type: &str) -> Value {
    let payload: String = conn
        .query_row(
            "SELECT payload FROM sync_outbox WHERE entity_type = ?1",
            [entity_type],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&payload).unwrap()
}

#[test]
fn cash_sale_moves_stock_and_drawer_and_keeps_its_command_key() {
    let mut conn = seeded_shop();
    let reservation_id = reserve(&mut conn, "sales.create");
    let sale = sell(
        &mut conn,
        &reservation_id,
        json!({ "amountReceived": 5000 }),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));

    assert_eq!(sale.change, 3000.0);
    let state: (f64, f64, String) = conn
        .query_row(
            "SELECT (SELECT on_hand FROM inventory_balances WHERE id = 'b'),
                    (SELECT expected_balance FROM cash_sessions WHERE id = 'cs'),
                    (SELECT idempotency_key FROM sync_outbox WHERE entity_type = 'sales')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, (8.0, 2500.0, "key-1".to_string()));
}

#[test]
fn a_command_that_lost_its_lease_or_actor_leaves_no_trace() {
    for (change, lost_lease) in [
        ("UPDATE idempotency_keys SET id = 'other'", true),
        ("UPDATE users SET session_version = 2", false),
        ("UPDATE users SET role = 'viewer'", false),
        ("UPDATE devices SET identity_version = 2", false),
    ] {
        let mut conn = seeded_shop();
        let reservation_id = reserve(&mut conn, "sales.create");
        conn.execute_batch(change).unwrap();
        let result = sell(&mut conn, &reservation_id, json!({}));
        assert!(
            match result {
                Err(CreateSaleError::Db(DbError::CommandLeaseLost)) => lost_lease,
                Err(CreateSaleError::Db(DbError::AuthIdentityChanged)) => !lost_lease,
                _ => false,
            },
            "{change}"
        );
        assert_eq!(read::<i64>(&conn, "SELECT COUNT(*) FROM sales"), 0);
        assert_eq!(
            read::<f64>(&conn, "SELECT on_hand FROM inventory_balances"),
            10.0
        );
    }
}

#[test]
fn every_command_completes_through_the_same_lease_check() {
    let mut conn = seeded_shop();
    let reservation_id = reserve(&mut conn, "transfers.create");
    conn.execute_batch("UPDATE idempotency_keys SET id = 'other'")
        .unwrap();
    let tx = conn.transaction().unwrap();
    let result = complete_command_in_tx(
        &tx,
        &lookup("transfers.create"),
        &CASHIER,
        &reservation_id,
        "hash",
        &json!({}),
    );
    assert!(matches!(result, Err(DbError::CommandLeaseLost)));
}

#[test]
fn a_replayed_sale_gets_its_full_response_back() {
    let mut conn = seeded_shop();
    let reservation_id = reserve(&mut conn, "sales.create");
    sell(
        &mut conn,
        &reservation_id,
        json!({ "amountReceived": 5000 }),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let stored: String = read(&conn, "SELECT result_ref FROM idempotency_keys");
    let replayed = resolve_sale_result_ref(&conn, "t", serde_json::from_str(&stored).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(replayed["total"], json!(2000.0));
    assert_eq!(replayed["change"], json!(3000.0));
    assert_eq!(replayed["items"][0]["productId"], "p");
}

#[test]
fn a_base_unit_takes_its_tier_price_from_the_product() {
    let mut conn = seeded_shop();
    conn.execute_batch(
        "UPDATE products SET price2 = 900, price3 = 0;
         UPDATE unit_x_product SET price2 = 800, price3 = 700;
         INSERT INTO customers (id, tenant_id, name, price_tier) VALUES ('c', 't', 'C', 2);",
    )
    .unwrap();
    let at = |price: i64| {
        json!({
            "customerId": "c",
            "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": price }],
        })
    };
    assert!(runs_natively(&conn, at(900)));
    assert!(!runs_natively(&conn, at(800)), "an override needs approval");

    let reservation_id = reserve(&mut conn, "sales.create");
    sell(&mut conn, &reservation_id, at(900)).unwrap_or_else(|e| panic!("{e:?}"));
    let prices: String = read(
        &conn,
        "SELECT CAST(catalog_unit_price1 AS INT) || '/' || CAST(catalog_unit_price2 AS INT)
             || '/' || CAST(catalog_unit_price3 AS INT) FROM sale_items",
    );
    assert_eq!(prices, "1000/900/1000");
}

#[test]
fn an_unknown_payment_status_is_left_to_fastify() {
    let conn = seeded_shop();
    assert!(runs_natively(&conn, json!({ "paymentStatus": "paid" })));
    assert!(!runs_natively(
        &conn,
        json!({ "paymentStatus": "whatever" })
    ));
}

#[test]
fn a_cart_outside_the_schema_bounds_is_left_to_fastify() {
    let items = |count| {
        let item = json!({ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1 });
        json!({ "items": vec![item; count] })
    };
    let payments =
        |count| json!({ "payments": vec![json!({ "method": "cash", "amount": 100 }); count] });
    for (within, outside) in [
        (items(200), items(201)),
        (payments(20), payments(21)),
        (json!({ "priceTier": 3 }), json!({ "priceTier": 7 })),
        (json!({ "priceTier": 1 }), json!({ "priceTier": 0 })),
    ] {
        assert!(is_retail_fast_path_input(&sale_input(within)));
        assert!(!is_retail_fast_path_input(&sale_input(outside)));
    }
}

#[test]
fn a_tax_mix_the_country_cannot_represent_is_left_to_fastify() {
    let conn = seeded_shop();
    let country = |code: &str| {
        conn.execute(
            "INSERT INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', ?1)
             ON CONFLICT (tenant_id) DO UPDATE SET country_code = excluded.country_code",
            [code],
        )
        .unwrap();
    };
    conn.execute_batch(
        "INSERT INTO product_tax_components
           (id, tenant_id, product_id, component_key, tax_kind, tax_rate, position)
         VALUES ('t1', 't', 'p', 'a', 'iva', 16, 0), ('t2', 't', 'p', 'b', 'inc', 8, 1);",
    )
    .unwrap();
    country("MX");
    assert!(!runs_natively(&conn, json!({})));
    country("CO");
    assert!(runs_natively(&conn, json!({})));
    country("MX");
    conn.execute_batch("DELETE FROM product_tax_components WHERE id = 't2'")
        .unwrap();
    assert!(runs_natively(&conn, json!({})));
}

#[test]
fn only_cash_must_be_payable_in_whole_pesos() {
    let cents = |method: &str| json!({ "paymentMethod": method, "amountReceived": 2000.5 });
    for (method, accepted) in [("card", true), ("cash", false)] {
        let mut conn = seeded_shop();
        let reservation_id = reserve(&mut conn, "sales.create");
        assert_eq!(
            sell(&mut conn, &reservation_id, cents(method)).is_ok(),
            accepted,
            "{method}"
        );
    }
}

#[test]
fn a_void_is_left_to_fastify_once_the_kitchen_has_orders() {
    let conn = seeded_shop();
    let void: VoidSaleInput = serde_json::from_value(json!({ "id": "sale" })).unwrap();
    assert!(is_void_fast_path_eligible(&conn, "t", "admin", &void).unwrap());
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO kds_orders (id, tenant_id, site_id, sale_id, sale_number, items_json)
           VALUES ('k', 't', 's', 'other-sale', 'V-1', '[]');",
    )
    .unwrap();
    assert!(!is_void_fast_path_eligible(&conn, "t", "admin", &void).unwrap());
}

#[test]
fn quantities_and_numbers_round_and_print_as_in_js() {
    assert_eq!(round_quantity(0.499_999_999_999_999_94, 0), 0.0);
    assert_eq!(round_quantity(2.5, 0), 3.0);
    assert_eq!(round_quantity(-2.5, 0), -2.0);
    for (value, text) in [
        (0.000_001, "0.000001"),
        (0.000_000_1, "1e-7"),
        (1e20, "100000000000000000000"),
        (1.5e21, "1.5e+21"),
        (-0.0, "0"),
        (12.5, "12.5"),
    ] {
        assert_eq!(canonicalize_json(&json!(value)), text);
    }
}

fn update_product(conn: &mut Connection, extra: Value) -> Result<(), ProductWriteError> {
    let mut input = json!({ "id": "p", "version": 0 });
    for (key, value) in extra.as_object().unwrap() {
        input[key] = value.clone();
    }
    let input: UpdateProductInput = serde_json::from_value(input).unwrap();
    update_product_tx(
        conn,
        None,
        "t",
        "u",
        &ProductMutationMeta::default(),
        &input,
    )
    .map(|_| ())
}

#[test]
fn a_product_edit_syncs_every_column_it_changed() {
    let mut conn = seeded_shop();
    conn.execute_batch("INSERT INTO categories (id, tenant_id, name) VALUES ('cat', 't', 'Cat')")
        .unwrap();
    update_product(
        &mut conn,
        json!({ "name": "New", "categoryId": "cat", "minStock": 4, "imageUrl": null }),
    )
    .unwrap();

    let payload = sync_payload(&conn, "products");
    assert_eq!(payload["categoryId"], "cat");
    assert_eq!(payload["minStock"], json!(4.0));
    assert_eq!(payload["imageUrl"], Value::Null);
    assert!(payload.get("imageUrl").is_some() && payload.get("sku").is_none());
    assert_eq!(payload["tracksStock"], json!(true));
    assert_eq!(payload["unitAssignments"][0]["unitId"], "un");
    assert_eq!(payload["taxComponents"][0]["position"], json!(0));
    let metadata: String = read(&conn, "SELECT metadata FROM audit_logs");
    assert_eq!(metadata, r#"{"name":"New"}"#);
}

#[test]
fn product_input_fastify_rejects_is_rejected_natively() {
    let mut conn = seeded_shop();
    conn.execute_batch(
        "INSERT INTO units (id, tenant_id, name, abbreviation) VALUES ('box', 't', 'Box', 'b');
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base, barcode)
           VALUES ('uy', 'p', 'box', 12, 9000, 0, 'BOX-1');",
    )
    .unwrap();
    assert!(matches!(
        update_product(&mut conn, json!({ "barcode": "BOX-1" })),
        Err(ProductWriteError::Conflict { .. })
    ));
    for input in [
        json!({ "imageUrl": " JavaScript:alert(1)" }),
        json!({ "marginPercent1": -1 }),
    ] {
        assert!(
            matches!(
                update_product(&mut conn, input.clone()),
                Err(ProductWriteError::BadRequest { .. })
            ),
            "{input}"
        );
    }
    let raw_create =
        json!({ "name": "X", "sku": "X", "price": 1, "imageUrl": "javascript:alert(1)" });
    let create: CreateProductInput = serde_json::from_value(raw_create.clone()).unwrap();
    assert!(matches!(
        create_product_tx(
            &mut conn,
            None,
            "t",
            "u",
            None,
            &ProductMutationMeta::default(),
            &create,
            &raw_create
        ),
        Err(ProductWriteError::BadRequest { .. })
    ));
}

#[test]
fn a_new_customer_syncs_what_was_validated() {
    let mut conn = seeded_shop();
    let raw = json!({ "name": "Ana", "email": " Ana@Mail.com ", "extra": 1 });
    let input = CreateCustomerInput {
        name: "Ana".into(),
        email: Some("ana@mail.com".into()),
        phone: None,
        address: None,
        city: None,
        state: None,
        postal_code: None,
        country: None,
        tax_id: None,
        identification_type_id: None,
        person_type_id: None,
        regime_type_id: None,
        client_type_id: None,
        commercial_activity_id: None,
        notes: None,
        credit_limit: None,
        default_credit_term_days: None,
        price_tier: None,
        is_active: true,
    };
    let customer =
        create_customer_tx(&mut conn, "t", &input, &raw).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        sync_payload(&conn, "customers"),
        json!({ "id": customer.id, "name": "Ana", "email": "ana@mail.com", "isActive": true })
    );
}

#[test]
fn ledger_entries_keep_the_timestamp_format_they_are_sorted_by() {
    let mut conn = seeded_shop();
    conn.execute_batch("INSERT INTO customers (id, tenant_id, name) VALUES ('c', 't', 'C')")
        .unwrap();
    add_customer_ledger_adjustment_tx(&mut conn, "t", "u", "c", 1000.0, "note", None)
        .unwrap_or_else(|e| panic!("{e:?}"));
    let sortable: bool = read(
        &conn,
        "SELECT occurred_at = datetime(occurred_at) AND created_at = occurred_at
         FROM customer_ledger_entries",
    );
    assert!(sortable);
}

#[test]
fn the_next_lot_hint_uses_the_calendar_of_the_shop() {
    let conn = seeded_shop();
    // Whichever zone is on a different date than UTC right now.
    let (zone, offset) = if Utc::now().hour() >= 10 {
        ("Pacific/Kiritimati", 14)
    } else {
        ("Etc/GMT+12", -12)
    };
    let today = (Utc::now() + chrono::Duration::hours(offset))
        .format("%Y-%m-%d")
        .to_string();
    conn.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', ?1)",
        [zone],
    )
    .unwrap();
    conn.execute_batch("UPDATE products SET tracks_lots = 1, barcode = 'P-1'")
        .unwrap();
    conn.execute(
        "INSERT INTO inventory_lots (id, tenant_id, site_id, product_id, lot_number, on_hand,
                                     status, expires_at, received_at)
         VALUES ('l', 't', 's', 'p', 'L-1', 5, 'active', ?1, '2026-01-01')",
        [today],
    )
    .unwrap();
    let found = search_products(
        &conn,
        "t",
        Some("cashier"),
        &ProductSearchInput {
            q: "P-1".into(),
            limit: 5,
            category_id: None,
            provider_id: None,
            is_active: None,
            tracks_stock: None,
            pharmacy_only: None,
            site_id: Some("s".into()),
            include_next_lot: true,
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&found[0]).unwrap()["nextLot"]["daysToExpiry"],
        json!(0)
    );
}

#[test]
fn loyalty_adjust_rejects_i64_overflow_without_wrapping() {
    let mut conn = seeded_shop();
    conn.execute(
        "INSERT INTO customers (id, tenant_id, name, created_at, updated_at)
         VALUES ('c1', 't', 'Ana', '2026-01-01', '2026-01-01')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO loyalty_accounts (id, tenant_id, customer_id, points, created_at, updated_at)
         VALUES ('la1', 't', 'c1', -10, '2026-01-01', '2026-01-01')",
        [],
    )
    .unwrap();
    let err =
        pv_db::loyalty::adjust_loyalty_points_tx(&mut conn, "t", "c1", "overflow", i64::MIN, "u")
            .unwrap_err();
    assert!(
        matches!(err, pv_db::loyalty::LoyaltyWriteError::BadRequest { .. }),
        "expected BadRequest on i64::MIN overflow, got {err:?}"
    );
}

#[test]
fn moving_city_into_department_with_same_name_returns_conflict() {
    let mut conn = seeded_shop();
    conn.execute_batch(
        "INSERT INTO countries (id, tenant_id, code, name, is_active, created_at, updated_at)
         VALUES ('co', 't', 'CO', 'Colombia', 1, '2026-01-01', '2026-01-01');
         INSERT INTO departments (id, tenant_id, country_id, code, name, is_active, created_at, updated_at)
         VALUES ('d1', 't', 'co', '05', 'Antioquia', 1, '2026-01-01', '2026-01-01'),
                ('d2', 't', 'co', '11', 'Bogota', 1, '2026-01-01', '2026-01-01');
         INSERT INTO cities (id, tenant_id, department_id, code, name, is_active, created_at, updated_at)
         VALUES ('c1', 't', 'd1', '05001', 'Centro', 1, '2026-01-01', '2026-01-01'),
                ('c2', 't', 'd2', '11001', 'Centro', 1, '2026-01-01', '2026-01-01');",
    )
    .unwrap();
    let err = pv_db::geography::update_city_tx(
        &mut conn,
        "t",
        None,
        &pv_db::geography::UpdateCityInput {
            id: "c1".into(),
            department_id: Some("d2".into()),
            code: None,
            name: None,
            is_active: None,
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, pv_db::geography::GeographyWriteError::Conflict(_)),
        "expected Conflict, got {err:?}"
    );
}

#[test]
fn setup_readiness_vertical_accepts_lowercase_and_rejects_padded_timezone() {
    let conn = seeded_shop();
    conn.execute(
        r#"UPDATE tenants SET settings = '{"businessType":"pharmacy"}' WHERE id = 't'"#,
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', 'america/bogota')",
        [],
    )
    .unwrap();
    let lower = pv_db::setup_readiness::build_vertical_readiness(&conn, "t").unwrap();
    assert!(
        !lower.checks.iter().any(|c| c.id == "businessCalendar"),
        "lowercase IANA timezone should be accepted: {:?}",
        lower.checks
    );

    conn.execute(
        "UPDATE tenant_locale_settings SET timezone_override = ' America/Bogota ' WHERE tenant_id = 't'",
        [],
    )
    .unwrap();
    let padded = pv_db::setup_readiness::build_vertical_readiness(&conn, "t").unwrap();
    assert!(
        padded.checks.iter().any(|c| c.id == "businessCalendar"),
        "padded timezone should be rejected: {:?}",
        padded.checks
    );
}

#[test]
fn register_incidents_latest_today_breaks_same_ms_ties_by_rowid_desc() {
    let conn = seeded_shop();
    let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    conn.execute(
        "INSERT INTO register_incidents (id, tenant_id, site_id, kind, note, status, reported_by, created_at)
         VALUES ('ri-1', 't', 's', 'call_manager', 'first', 'open', 'u', ?1),
                ('ri-2', 't', 's', 'call_manager', 'second', 'open', 'u', ?1)",
        [ts],
    )
    .unwrap();
    let latest = pv_db::register_incidents::get_latest_register_incident_today(&conn, "t", "s")
        .unwrap()
        .expect("latest incident");
    assert_eq!(latest.id, "ri-2");
}

#[test]
fn a_null_dian_flag_falls_through_to_the_camel_case_one() {
    let conn = seeded_shop();
    conn.execute(
        r#"UPDATE tenants SET settings = '{"fiscal_dian_enabled":null,"fiscalDianEnabled":true}' WHERE id = 't'"#,
        [],
    )
    .unwrap();
    let avail = pv_db::receipt_templates::receipt_variable_availability(&conn, "t").unwrap();
    assert_eq!(avail["fiscal"]["cufe"], json!(true));
    assert!(!is_electronic_invoice_fast_unavailable(&conn, "t").unwrap());
    assert!(
        !runs_natively(&conn, json!({})),
        "Fastify issues the invoice"
    );
}

#[test]
fn malformed_tenant_settings_are_never_overwritten() {
    let mut conn = seeded_shop();
    conn.execute("UPDATE tenants SET settings = '{\"fiscal\": {'", [])
        .unwrap();
    let policy = PasswordPolicyPatch {
        min_length: Some(12),
        ..Default::default()
    };
    let loyalty = LoyaltySettingsPatch {
        enabled: Some(true),
        ..Default::default()
    };
    assert!(update_password_policy_tx(&mut conn, None, "t", "u", &policy).is_err());
    assert!(write_loyalty_settings_tx(&mut conn, "t", &loyalty).is_err());
    assert_eq!(
        read::<String>(&conn, "SELECT settings FROM tenants"),
        "{\"fiscal\": {"
    );
    assert!(resolve_password_policy(&conn, "t").is_err());
    assert!(build_setup_readiness(&conn, "t").is_err());
}

#[test]
fn an_unsupported_time_zone_fails_only_the_checks_that_read_the_clock() {
    let mut conn = seeded_shop();
    conn.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', 'Mars/Olympus')",
        [],
    )
    .unwrap();
    assert!(matches!(
        evaluate_checkout_loss_prevention(&conn, "t", "cashier", &[], 0.0, 1, None),
        Err(LossPreventionError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            ..
        })
    ));

    let mut incident = ReportRegisterIncidentInput {
        kind: "no_barcode".to_string(),
        product_id: None,
        reason: None,
        shelf_price: None,
        note: None,
    };
    report_register_incident_tx(&mut conn, "t", "s", "u", &incident)
        .expect("nothing to match, so the business day is not needed");
    incident.note = Some("Caja azul".to_string());
    assert!(report_register_incident_tx(&mut conn, "t", "s", "u", &incident).is_err());
}

#[test]
fn a_fresh_checkout_approval_uses_the_currency_the_sale_will_use() {
    let mut conn = seeded_shop();
    conn.execute_batch(
        "INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('USD', 'Dollar', 'Dólar', '$', 2, 2);
         UPDATE tenants SET default_currency_code = 'USD';
         INSERT INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', 'CO');",
    )
    .unwrap();
    let context: CheckoutApprovalContext = serde_json::from_value(json!({
        "mode": "fresh",
        "saleId": null,
        "customerId": null,
        "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000, "discount": 100 }],
        "paymentMethod": "cash",
        "payments": [],
        "amountReceived": null,
        "discountAmount": 100,
        "total": 900,
        "creditAmount": 0,
        "tipAmount": 0,
        "serviceChargeAmount": 0,
        "currencyCode": "COP"
    }))
    .unwrap();
    let (request, _) = request_manager_approval_tx(
        &mut conn,
        None,
        RequestApprovalArgs {
            tenant_id: "t",
            site_id: "s",
            requester_id: "u",
            requester_role: "cashier",
            device_id: "d",
            idempotency_key: None,
            operation_id: None,
            action: "sale_discount",
            reason: "Cliente frecuente",
            resource_type: "checkout",
            resource_id: None,
            checkout_context: Some(context),
            summary: ManagerApprovalSummary {
                label: "checkout".to_string(),
                amount: None,
                currency_code: None,
            },
        },
    )
    .unwrap();
    assert_eq!(request.summary.currency_code.as_deref(), Some("USD"));
}

#[test]
fn a_numeric_offset_time_zone_still_sells_but_has_no_business_day() {
    let mut conn = seeded_shop();
    conn.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', '-05:00')",
        [],
    )
    .unwrap();
    let checkout = |conn: &Connection| {
        evaluate_checkout_loss_prevention(conn, "t", "cashier", &[], 0.0, 1, None)
    };
    let evaluation = checkout(&conn).expect("Intl accepts the offset, so the sale goes on");
    assert_eq!(evaluation["timeZone"], "-05:00");

    let call = ReportRegisterIncidentInput {
        kind: "call_manager".to_string(),
        product_id: None,
        reason: None,
        shelf_price: None,
        note: None,
    };
    assert!(matches!(
        report_register_incident_tx(&mut conn, "t", "s", "u", &call),
        Err(RegisterIncidentError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            ..
        })
    ));

    conn.execute(
        "UPDATE tenant_locale_settings SET timezone_override = 'CST'",
        [],
    )
    .unwrap();
    checkout(&conn).unwrap();
    report_register_incident_tx(&mut conn, "t", "s", "u", &call).unwrap();
}
