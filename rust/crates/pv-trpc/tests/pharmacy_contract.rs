//! End-to-end HTTP contract tests for all 31 native Rust `pharmacy.*` procedures,
//! covering RBAC, Command Envelope idempotency, AES-256-GCM sealing/tampering,
//! paired-terminal site confinement, recall lineage propagation, FNE ledger,
//! INVIMA CSV import/sync, Res. 1403 environmental reports, allergies, and audit chain.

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
             INSERT OR REPLACE INTO tenant_locale_settings
               (tenant_id, country_code, currency_override, timezone_override, version, updated_at)
             VALUES ('t', 'CO', 'COP', 'America/Bogota', 1, '2026-12-01T00:00:00.000Z');
             {extra_sql}"
        ))
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pharmacy.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
        let db_path = path.to_string_lossy().into_owned();
        let config = ServerConfig {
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
    envelope: Option<(&str, &str)>,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id);
    if let Some(sid) = site_id {
        builder = builder.header("x-site-id", sid);
    }
    if let Some((op_id, idem_key)) = envelope {
        let env_json = json!({
            "operationId": op_id,
            "idempotencyKey": idem_key,
            "clientCreatedAt": Utc::now().to_rfc3339(),
        });
        builder = builder.header("x-puntovivo-envelope", env_json.to_string());
    }
    let req = builder
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

fn uuid_for(n: u32) -> String {
    format!("11111111-2222-4333-8444-{n:012}")
}

fn pharmacy_fixture_sql() -> &'static str {
    "
    INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials, currency_code, is_active)
    VALUES
      ('med-otc', 't', 'Acetaminofen 500mg Caja x 30', 'MED-OTC-1', 15000, 9000, 1, 1, 0, 'COP', 1),
      ('med-otc-gen', 't', 'Acetaminofen Generico 500mg Caja x 30', 'MED-OTC-G', 10000, 6000, 1, 1, 0, 'COP', 1),
      ('med-otc-blis', 't', 'Acetaminofen 500mg Blister x 10', 'MED-OTC-B', 4000, 2500, 1, 1, 0, 'COP', 1),
      ('med-rx', 't', 'Amoxicilina 500mg Caja x 30', 'MED-RX-1', 25000, 15000, 1, 1, 0, 'COP', 1),
      ('med-rx-blis', 't', 'Amoxicilina 500mg Blister x 10', 'MED-RX-B', 9000, 5000, 1, 1, 0, 'COP', 1),
      ('med-ctrl', 't', 'Morfina 10mg Ampolla x 10', 'MED-CTRL-1', 80000, 50000, 1, 1, 0, 'COP', 1);

    INSERT INTO pharmacy_product_profiles (
      product_id, tenant_id, active_ingredient, generic_name, concentration, dosage_form,
      presentation, doses_per_pack, cum_code, manufacturer, sanitary_registration,
      sanitary_registration_normalized, registration_expires_at, classification, requires_cold_chain
    ) VALUES
      ('med-otc', 't', 'Acetaminofen', 'Paracetamol', '500 mg', 'Tableta', 'Caja x 30 tabletas', 30, '19900001-01', 'Lab Marca', 'INVIMA 2024M-0001', 'INVIMA 2024M-0001', '2029-12-31', 'otc', 0),
      ('med-otc-gen', 't', 'Acetaminofen', 'Paracetamol', '500mg', 'Tableta', 'Caja x 30 tabletas', 30, '19900002-01', 'Lab Generico', 'INVIMA 2024M-0002', 'INVIMA 2024M-0002', '2029-12-31', 'otc', 0),
      ('med-otc-blis', 't', 'Acetaminofen', 'Paracetamol', '500 mg', 'Tableta', 'Blister x 10 tabletas', 10, '19900003-01', 'Lab Generico', 'INVIMA 2024M-0003', 'INVIMA 2024M-0003', '2029-12-31', 'otc', 0),
      ('med-rx', 't', 'Amoxicilina Trihidrato', 'Amoxicilina', '500 mg', 'Capsula', 'Caja x 30 capsulas', 30, '19900004-01', 'Lab Bio', 'INVIMA 2024M-0004', 'INVIMA 2024M-0004', '2029-12-31', 'prescription', 0),
      ('med-rx-blis', 't', 'Amoxicilina Trihidrato', 'Amoxicilina', '500 mg', 'Capsula', 'Blister x 10 capsulas', 10, '19900004-02', 'Lab Bio', 'INVIMA 2024M-0004', 'INVIMA 2024M-0004', '2029-12-31', 'prescription', 0),
      ('med-ctrl', 't', 'Morfina Clorhidrato', 'Morfina', '10 mg/mL', 'Solucion inyectable', 'Caja x 10 ampollas', 10, '19900005-01', 'Lab FNE', 'INVIMA 2024M-0005', 'INVIMA 2024M-0005', '2029-12-31', 'controlled', 0);

    INSERT INTO customers (id, tenant_id, name, email, phone, is_active, privacy_status)
    VALUES ('cust-1', 't', 'Paciente Uno', 'pac1@example.com', '3001234567', 1, 'active');

    INSERT INTO inventory_lots (
      id, tenant_id, site_id, product_id, lot_number, expires_at,
      on_hand, unit_cost, carrying_value_cents, valuation_quantity, status, received_at
    ) VALUES
      ('lot-otc-1', 't', 's', 'med-otc', 'L-OTC-01', '2028-06-30', 10, 9000, 9000000, 10, 'active', '2026-01-01T00:00:00.000Z'),
      ('lot-otc-gen', 't', 's', 'med-otc-gen', 'L-GEN-01', '2028-05-30', 20, 6000, 12000000, 20, 'active', '2026-01-01T00:00:00.000Z'),
      ('lot-otc-blis', 't', 's', 'med-otc-blis', 'L-BLIS-01', '2028-04-30', 30, 2500, 7500000, 30, 'active', '2026-01-01T00:00:00.000Z'),
      ('lot-rx-1', 't', 's', 'med-rx', 'L-RX-01', '2028-08-31', 5, 15000, 7500000, 5, 'active', '2026-01-01T00:00:00.000Z'),
      ('lot-ctrl-1', 't', 's', 'med-ctrl', 'L-CTRL-01', '2028-09-30', 8, 50000, 40000000, 8, 'active', '2026-01-01T00:00:00.000Z');

    INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
    VALUES
      ('bal-otc', 't', 's', 'med-otc', 10),
      ('bal-otc-gen', 't', 's', 'med-otc-gen', 20),
      ('bal-otc-blis', 't', 's', 'med-otc-blis', 30),
      ('bal-rx', 't', 's', 'med-rx', 5),
      ('bal-ctrl', 't', 's', 'med-ctrl', 8);
    "
}

#[tokio::test]
async fn pharmacy_full_workflow_all_31_procedures_and_audit_chain() {
    let shop = Shop::new(pharmacy_fixture_sql());
    let app = shop.router();
    let admin = login_with_device(&app, "adm@t.co").await;
    let manager = login_with_device(&app, "mgr@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1. pharmacy.context — cashier forbidden, manager/admin allowed
    let (st, _) = call_query(&app, &cashier, "pharmacy.context", None, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, body) = call_query(&app, &manager, "pharmacy.context", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let ctx_data = &body["result"]["data"];
    assert_eq!(ctx_data["countryCode"], "CO");
    assert_eq!(ctx_data["canApproveEvidence"], false);
    assert_eq!(ctx_data["fneEnabled"], false);
    assert_eq!(ctx_data["hasOperationalData"], true);

    // 2. pharmacy.createAuthorization (admin only) + idempotency replay + duplicate rejection
    let auth_input = json!({
        "userId": "mgr",
        "siteId": "s",
        "countryCode": "co",
        "credentialType": "QF_RETHUS",
        "credential": "RETHUS-998877",
        "validFrom": "2026-01-01",
        "validUntil": "2029-12-31"
    });
    let (st, _) = call_mutation(
        &app,
        &manager,
        "pharmacy.createAuthorization",
        &auth_input,
        Some((&uuid_for(1), "idem-auth-mgr-fail")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, body) = call_mutation(
        &app,
        &admin,
        "pharmacy.createAuthorization",
        &auth_input,
        Some((&uuid_for(2), "idem-auth-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let auth_id = body["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["result"]["data"]["status"], "active");

    // Verify ciphertext in DB (no plaintext) and local_only sync outbox
    {
        let conn = shop.open_db();
        let (sealed, status): (String, String) = conn
            .query_row(
                "SELECT sealed_credential, status FROM pharmacy_professional_authorizations WHERE id = ?1",
                params![auth_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(sealed.starts_with("v2.professional-credential."));
        assert!(!sealed.contains("RETHUS-998877"));
        assert_eq!(status, "active");

        let sync_status: String = conn
            .query_row(
                "SELECT status FROM sync_outbox WHERE entity_type = 'pharmacy_professional_authorizations' AND entity_id = ?1",
                params![auth_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sync_status, "local_only");
    }

    // Idempotency replay
    let (st, replay) = call_mutation(
        &app,
        &admin,
        "pharmacy.createAuthorization",
        &auth_input,
        Some((&uuid_for(3), "idem-auth-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay["result"]["data"]["id"], auth_id);

    // Overlapping duplicate fails PHARMACY_AUTHORIZATION_DUPLICATE
    let (st, dup) = call_mutation(
        &app,
        &admin,
        "pharmacy.createAuthorization",
        &auth_input,
        Some((&uuid_for(4), "idem-auth-dup")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        dup["error"]["data"]["errorCode"],
        "PHARMACY_AUTHORIZATION_DUPLICATE"
    );

    // 3. pharmacy.listAuthorizations
    let (st, body) = call_query(
        &app,
        &manager,
        "pharmacy.listAuthorizations",
        Some(&json!({ "siteId": "s", "activeOnly": true })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["total"], 1);
    assert_eq!(body["result"]["data"]["items"][0]["id"], auth_id);

    // Context now shows manager can approve
    let (st, ctx_body) = call_query(&app, &manager, "pharmacy.context", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ctx_body["result"]["data"]["canApproveEvidence"], true);

    // 4. pharmacy.addCustomerAllergy / listCustomerAllergies / removeCustomerAllergy
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "pharmacy.addCustomerAllergy",
        &json!({
            "customerId": "cust-1",
            "activeIngredient": "Penicilina",
            "severity": "severe",
            "notes": "Anafilaxia previa"
        }),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let allergy_id = body["result"]["data"]["id"].as_str().unwrap().to_string();

    let (st, dup_allergy) = call_mutation(
        &app,
        &cashier,
        "pharmacy.addCustomerAllergy",
        &json!({
            "customerId": "cust-1",
            "activeIngredient": "penicilina",
            "severity": "mild"
        }),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        dup_allergy["error"]["data"]["errorCode"],
        "PHARMACY_ALLERGY_DUPLICATE"
    );

    let (st, list_all) = call_query(
        &app,
        &cashier,
        "pharmacy.listCustomerAllergies",
        Some(&json!({ "customerId": "cust-1" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        list_all["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 5. pharmacy.recordEvidence + listEvidence + approveEvidence
    let (st, bad_ev) = call_mutation(
        &app,
        &cashier,
        "pharmacy.recordEvidence",
        &json!({
            "productId": "med-rx",
            "customerId": "cust-1",
            "reference": "RX-2026-001",
            "authorizedQuantity": 2,
            "validFrom": "2026-01-01",
            "expiresAt": "2029-12-31"
        }),
        Some((&uuid_for(5), "idem-ev-missing-prescriber")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        bad_ev["error"]["data"]["errorCode"],
        "PHARMACY_EVIDENCE_INVALID"
    );

    let (st, ev_body) = call_mutation(
        &app,
        &cashier,
        "pharmacy.recordEvidence",
        &json!({
            "productId": "med-rx",
            "customerId": "cust-1",
            "reference": "RX-2026-001",
            "prescriberName": "Dra. Maria Lopez",
            "prescriberCredential": "RM-54321",
            "authorizedQuantity": 2,
            "validFrom": "2026-01-01",
            "expiresAt": "2029-12-31"
        }),
        Some((&uuid_for(6), "idem-ev-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ev_body}");
    let ev_id = ev_body["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(ev_body["result"]["data"]["status"], "pending");

    // Cashier lacks professional authorization -> FORBIDDEN
    let (st, unauth_app) = call_mutation(
        &app,
        &cashier,
        "pharmacy.approveEvidence",
        &json!({ "id": ev_id }),
        Some((&uuid_for(7), "idem-approve-fail")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(
        unauth_app["error"]["data"]["errorCode"],
        "PHARMACY_AUTHORIZATION_NOT_EFFECTIVE"
    );

    // Manager approves
    let (st, app_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.approveEvidence",
        &json!({ "id": ev_id }),
        Some((&uuid_for(8), "idem-approve-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{app_body}");
    assert_eq!(app_body["result"]["data"]["status"], "approved");

    let (st, ev_list) = call_query(
        &app,
        &manager,
        "pharmacy.listEvidence",
        Some(&json!({ "customerId": "cust-1", "status": "approved" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ev_list}");
    assert_eq!(ev_list["result"]["data"]["total"], 1);
    assert_eq!(
        ev_list["result"]["data"]["items"][0]["policyMismatch"],
        false
    );
    assert!(ev_list["result"]["data"]["items"][0]["approvalErrorCode"].is_null());

    // 6. pharmacy.checkoutRequirements (OTC + Rx + duplicate ingredient + Penicilina family allergy!)
    let (st, req_body) = call_query(
        &app,
        &cashier,
        "pharmacy.checkoutRequirements",
        Some(&json!({
            "customerId": "cust-1",
            "items": [
                { "productId": "med-otc", "quantity": 1, "unitEquivalence": 1 },
                { "productId": "med-otc-gen", "quantity": 1, "unitEquivalence": 1 },
                { "productId": "med-rx", "quantity": 1, "unitEquivalence": 1 }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{req_body}");
    let req_data = &req_body["result"]["data"];
    assert_eq!(req_data["ready"], true);
    assert_eq!(req_data["customerValid"], true);
    let alerts = req_data["safetyAlerts"].as_array().unwrap();
    assert!(
        alerts
            .iter()
            .any(|a| a["kind"] == "duplicate_active_ingredient")
    );
    assert!(alerts.iter().any(|a| {
        a["kind"] == "customer_allergy" && a["match"] == "family" && a["productId"] == "med-rx"
    }));

    // Remove allergy (cashier forbidden, manager ok)
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "pharmacy.removeCustomerAllergy",
        &json!({ "id": allergy_id }),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, rm_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.removeCustomerAllergy",
        &json!({ "id": allergy_id }),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rm_body}");
    assert_eq!(rm_body["result"]["data"]["removed"], true);

    // 7. pharmacy.genericAlternatives (same_presentation + per_dose)
    let (st, alt_body) = call_query(
        &app,
        &cashier,
        "pharmacy.genericAlternatives",
        Some(&json!({ "productId": "med-otc", "priceTier": 1, "limit": 5 })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{alt_body}");
    assert_eq!(alt_body["result"]["data"]["sourcePrice"], 15000.0);
    let alt_items = alt_body["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(alt_items.len(), 2);
    assert!(
        alt_items
            .iter()
            .any(|i| i["productId"] == "med-otc-gen" && i["comparisonMode"] == "same_presentation")
    );
    assert!(
        alt_items
            .iter()
            .any(|i| i["productId"] == "med-otc-blis" && i["comparisonMode"] == "per_dose")
    );

    // 8. pharmacy.revokeEvidence
    let (st, rev_ev) = call_mutation(
        &app,
        &manager,
        "pharmacy.revokeEvidence",
        &json!({ "id": ev_id, "reason": "Formula anulada por medico" }),
        Some((&uuid_for(9), "idem-rev-ev-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rev_ev}");
    assert_eq!(rev_ev["result"]["data"]["status"], "revoked");

    // 9. pharmacy.fractionateLot + listFractionations
    // Dose mismatch rejected
    let (st, bad_frac) = call_mutation(
        &app,
        &manager,
        "pharmacy.fractionateLot",
        &json!({
            "sourceLotId": "lot-rx-1",
            "targetProductId": "med-rx-blis",
            "sourceQuantity": 1,
            "targetQuantity": 2,
            "reason": "Fraccionar caja a blister"
        }),
        Some((&uuid_for(10), "idem-frac-bad")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_frac["error"]["data"]["errorCode"],
        "PHARMACY_FRACTIONATION_DOSES_MISMATCH"
    );

    // Valid fractionation: 1 box (30 doses) -> 3 blisters (10 doses each)
    let (st, frac_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.fractionateLot",
        &json!({
            "sourceLotId": "lot-rx-1",
            "targetProductId": "med-rx-blis",
            "sourceQuantity": 1,
            "targetQuantity": 3,
            "reason": "Fraccionar caja a 3 blisters"
        }),
        Some((&uuid_for(11), "idem-frac-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{frac_body}");
    let target_lot_id = frac_body["result"]["data"]["targetLotId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(frac_body["result"]["data"]["sourceOnHand"], 4.0);
    assert_eq!(frac_body["result"]["data"]["targetOnHand"], 3.0);
    assert_eq!(
        frac_body["result"]["data"]["transferredValueCents"],
        1500000
    );

    let (st, frac_list) = call_query(
        &app,
        &manager,
        "pharmacy.listFractionations",
        Some(&json!({ "siteId": "s" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{frac_list}");
    assert_eq!(frac_list["result"]["data"]["total"], 1);
    assert_eq!(
        frac_list["result"]["data"]["items"][0]["sourceProductSku"],
        "MED-RX-1"
    );

    // 10. pharmacy.createRecall (lot scope -> propagates across fractionation to target_lot_id!)
    // Seed a completed sale against lot-rx-1 to test affectedSales PII masking too.
    {
        let conn = shop.open_db();
        conn.execute_batch(
            "INSERT INTO sales (id, tenant_id, sale_number, created_by, cash_session_id, customer_id, subtotal, tax_amount, discount_amount, total, payment_method, status)
             VALUES ('sale-1', 't', 'S-001', 'u', 'cs', 'cust-1', 25000, 0, 0, 25000, 'cash', 'completed');
             INSERT INTO sale_items (id, sale_id, product_id, product_name_snapshot, quantity, unit_price, tax_rate, total)
             VALUES ('si-1', 'sale-1', 'med-rx', 'Amoxicilina 500mg Caja x 30', 1, 25000, 0, 25000);
             INSERT INTO sale_item_lots (id, tenant_id, sale_item_id, lot_id, quantity, unit_cost, total_cost_cents)
             VALUES ('sil-1', 't', 'si-1', 'lot-rx-1', 1, 15000, 1500000);"
        ).unwrap();
    }

    let (st, rec_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.createRecall",
        &json!({
            "scopeType": "lot",
            "lotId": "lot-rx-1",
            "reason": "Alerta sanitaria INVIMA lote L-RX-01"
        }),
        Some((&uuid_for(12), "idem-recall-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rec_body}");
    let recall_id = rec_body["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Both source lot AND fractionated target lot recalled!
    assert_eq!(rec_body["result"]["data"]["lotCount"], 2);

    let (st, rec_list) = call_query(
        &app,
        &manager,
        "pharmacy.listRecalls",
        Some(&json!({ "status": "active" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec_list["result"]["data"]["total"], 1);

    let (st, rec_detail) = call_query(
        &app,
        &manager,
        "pharmacy.getRecall",
        Some(&json!({ "id": recall_id })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rec_detail}");
    assert_eq!(rec_detail["result"]["data"]["lotsTotal"], 2);

    // A sale from before the product name snapshot still lists.
    shop.open_db()
        .execute("UPDATE sale_items SET product_name_snapshot = NULL", [])
        .unwrap();

    // affectedSales: manager sees masked PII; admin sees full PII
    let (st, aff_mgr) = call_query(
        &app,
        &manager,
        "pharmacy.affectedSales",
        Some(&json!({ "id": recall_id })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{aff_mgr}");
    assert_eq!(aff_mgr["result"]["data"]["total"], 1);
    assert_eq!(
        aff_mgr["result"]["data"]["items"][0]["customerIdentityRestricted"],
        true
    );
    assert!(aff_mgr["result"]["data"]["items"][0]["customerName"].is_null());
    assert!(aff_mgr["result"]["data"]["items"][0]["productName"].is_null());

    let (st, aff_adm) = call_query(
        &app,
        &admin,
        "pharmacy.affectedSales",
        Some(&json!({ "id": recall_id })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        aff_adm["result"]["data"]["items"][0]["customerIdentityRestricted"],
        false
    );
    assert_eq!(
        aff_adm["result"]["data"]["items"][0]["customerName"],
        "Paciente Uno"
    );

    // Cannot release lot while recall is active
    let (st, rel_blocked) = call_mutation(
        &app,
        &manager,
        "pharmacy.transitionLot",
        &json!({ "lotId": target_lot_id, "action": "release", "reason": "Intento prematuro" }),
        Some((&uuid_for(13), "idem-trans-blocked")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        rel_blocked["error"]["data"]["errorCode"],
        "PHARMACY_RECALL_ACTIVE"
    );

    // Close recall, then release target lot
    let (st, close_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.closeRecall",
        &json!({ "id": recall_id, "reason": "Lotes verificados y cerrados" }),
        Some((&uuid_for(14), "idem-close-recall-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{close_body}");
    assert_eq!(close_body["result"]["data"]["lotsRemainBlocked"], true);

    let (st, rel_ok) = call_mutation(
        &app,
        &manager,
        "pharmacy.transitionLot",
        &json!({ "lotId": target_lot_id, "action": "release", "reason": "Liberacion post-cierre" }),
        Some((&uuid_for(15), "idem-trans-release")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rel_ok}");
    assert_eq!(rel_ok["result"]["data"]["previousStatus"], "recalled");
    assert_eq!(rel_ok["result"]["data"]["status"], "active");

    // 11. FNE authorizations + controlled lot destruction + FNE monthly report + revoke FNE
    let (st, fne_body) = call_mutation(
        &app,
        &admin,
        "pharmacy.createFneAuthorization",
        &json!({
            "siteId": "s",
            "countryCode": "CO",
            "resolutionNumber": "RES-FNE-2026-001",
            "issuingAuthority": "Fondo Nacional de Estupefacientes",
            "responsibleUserId": "mgr",
            "validFrom": "2026-01-01",
            "validUntil": "2029-12-31"
        }),
        Some((&uuid_for(16), "idem-fne-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fne_body}");
    let fne_id = fne_body["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, fne_list) = call_query(
        &app,
        &manager,
        "pharmacy.listFneAuthorizations",
        Some(&json!({ "activeOnly": true })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fne_list["result"]["data"]["total"], 1);

    // Destroy 2 units of controlled lot -> writes FNE ledger entry!
    let (st, dest_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.destroyLot",
        &json!({
            "lotId": "lot-ctrl-1",
            "quantity": 2,
            "reason": "Ampollas rotas en bodega"
        }),
        Some((&uuid_for(17), "idem-destroy-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{dest_body}");
    assert_eq!(dest_body["result"]["data"]["onHand"], 6.0);

    let today_month = ctx_data["businessDate"].as_str().unwrap()[..7].to_string();
    let (st, fne_rep) = call_query(
        &app,
        &manager,
        "pharmacy.getFneMonthlyReport",
        Some(&json!({ "month": today_month })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fne_rep}");
    assert_eq!(fne_rep["result"]["data"]["summary"][0]["destructions"], 2.0);
    assert_eq!(
        fne_rep["result"]["data"]["summary"][0]["closingBalance"],
        6.0
    );

    let (st, rev_fne) = call_mutation(
        &app,
        &admin,
        "pharmacy.revokeFneAuthorization",
        &json!({ "id": fne_id, "reason": "Cambio de director tecnico" }),
        Some((&uuid_for(18), "idem-rev-fne-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rev_fne}");
    assert_eq!(rev_fne["result"]["data"]["status"], "revoked");

    // 12. Environmental logs & Res. 1403 report
    let (st, env_err) = call_mutation(
        &app,
        &cashier,
        "pharmacy.recordEnvironmentalLog",
        &json!({
            "period": "morning",
            "zone": "ambient",
            "temperatureC": 33.5,
            "humidityPercent": 55
        }),
        Some((&uuid_for(19), "idem-env-fail")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        env_err["error"]["data"]["errorCode"],
        "PHARMACY_ENVIRONMENTAL_CORRECTIVE_ACTION_REQUIRED"
    );

    let (st, env_ok) = call_mutation(
        &app,
        &cashier,
        "pharmacy.recordEnvironmentalLog",
        &json!({
            "period": "morning",
            "zone": "ambient",
            "temperatureC": 33.5,
            "humidityPercent": 55,
            "correctiveAction": "Se encendio aire acondicionado",
            "instrumentCode": "TERM-01"
        }),
        Some((&uuid_for(20), "idem-env-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{env_ok}");
    assert_eq!(env_ok["result"]["data"]["isOutOfRange"], true);

    let (st, env_fridge) = call_mutation(
        &app,
        &cashier,
        "pharmacy.recordEnvironmentalLog",
        &json!({
            "period": "afternoon",
            "zone": "refrigerator",
            "temperatureC": 4.5
        }),
        Some((&uuid_for(21), "idem-env-2")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{env_fridge}");
    assert_eq!(env_fridge["result"]["data"]["isOutOfRange"], false);

    let (st, env_list) = call_query(
        &app,
        &cashier,
        "pharmacy.listEnvironmentalLogs",
        Some(&json!({ "onlyDeviations": true })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{env_list}");
    assert_eq!(env_list["result"]["data"]["total"], 1);

    let bdate = ctx_data["businessDate"].as_str().unwrap();
    let (st, env_rep) = call_query(
        &app,
        &manager,
        "pharmacy.getEnvironmentalReport",
        Some(&json!({ "fromDate": bdate, "toDate": bdate })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{env_rep}");
    assert_eq!(env_rep["result"]["data"]["totalReadings"], 2);
    assert_eq!(env_rep["result"]["data"]["deviationCount"], 1);
    assert_eq!(env_rep["result"]["data"]["ambient"]["count"], 1);
    assert_eq!(env_rep["result"]["data"]["refrigerator"]["count"], 1);

    // 13. INVIMA catalog import (CSV + rows with syncMatchingProducts) & search
    let csv = "\u{FEFF}Expediente;Consecutivo CUM;Producto;Principio Activo;Concentracion;Forma Farmaceutica;Descripcion Comercial;Titular;Registro Sanitario;Estado Registro;Fecha Vencimiento;Condicion Venta\n\
               19900001;1;=Acetaminofen 500mg;Acetaminofen;500 mg;Tableta;Caja x 30 tabletas;Lab Marca;INVIMA 2024M-0001;Vigente;31/12/2030;Venta Libre\n\
               19900002;1;Acetaminofen Generico;Acetaminofen;500 mg;Tableta;Caja x 30 tabletas;Lab Gen;INVIMA 2024M-0002;Suspendido;2030-12-31;Venta Libre";
    let (st, imp_body) = call_mutation(
        &app,
        &manager,
        "pharmacy.importInvimaCatalog",
        &json!({ "csvText": csv, "syncMatchingProducts": true }),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{imp_body}");
    assert_eq!(imp_body["result"]["data"]["imported"], 2);
    assert_eq!(imp_body["result"]["data"]["inserted"], 2);
    assert_eq!(imp_body["result"]["data"]["linkedProducts"], 2);

    let (st, search_body) = call_query(
        &app,
        &cashier,
        "pharmacy.searchInvimaCatalog",
        Some(&json!({ "search": "19900001", "status": "vigente" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{search_body}");
    assert_eq!(search_body["result"]["data"]["total"], 1);
    assert_eq!(
        search_body["result"]["data"]["items"][0]["productName"],
        "Acetaminofen 500mg"
    );

    // Inactive INVIMA status now blocks med-otc-gen in checkoutRequirements
    let (st, req_inact) = call_query(
        &app,
        &cashier,
        "pharmacy.checkoutRequirements",
        Some(&json!({
            "items": [{ "productId": "med-otc-gen", "quantity": 1, "unitEquivalence": 1 }]
        })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{req_inact}");
    assert_eq!(req_inact["result"]["data"]["ready"], false);
    assert_eq!(
        req_inact["result"]["data"]["requirements"][0]["blockedErrorCode"],
        "PHARMACY_PRODUCT_REGISTRATION_INACTIVE"
    );

    // 14. Revoke professional authorization
    let (st, rev_auth) = call_mutation(
        &app,
        &admin,
        "pharmacy.revokeAuthorization",
        &json!({ "id": auth_id, "reason": "Fin de contrato del quimico" }),
        Some((&uuid_for(22), "idem-rev-auth-1")),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rev_auth}");
    assert_eq!(rev_auth["result"]["data"]["status"], "revoked");

    // 15. Verify entire audit hash chain across all pharmacy mutations!
    let (st, chain_body) = call_query(&app, &admin, "auditLogs.verifyChain", None, None).await;
    assert_eq!(st, StatusCode::OK, "{chain_body}");
    assert_eq!(chain_body["result"]["data"]["valid"], true, "{chain_body}");
    assert!(
        chain_body["result"]["data"]["checkedCount"]
            .as_i64()
            .unwrap()
            >= 14
    );
}

#[tokio::test]
async fn pharmacy_paired_terminal_site_confinement_guards() {
    let extra = format!(
        "{}
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s2', 't', 'co', 'Branch Two', 1);
        INSERT INTO inventory_lots (
          id, tenant_id, site_id, product_id, lot_number, expires_at,
          on_hand, unit_cost, carrying_value_cents, valuation_quantity, status, received_at
        ) VALUES
          ('lot-s2', 't', 's2', 'med-otc', 'L-S2-01', '2028-06-30', 5, 9000, 4500000, 5, 'active', '2026-01-01T00:00:00.000Z');
        ",
        pharmacy_fixture_sql()
    );
    let shop = Shop::new(&extra);
    let app = shop.router();
    let admin = login_with_device(&app, "adm@t.co").await;

    // Pair admin's device to site 's'
    {
        let conn = shop.open_db();
        conn.execute(
            "UPDATE devices SET authority_role = 'hub_client', paired_site_id = 's' WHERE id = ?1",
            params![admin.device_id],
        )
        .unwrap();
    }

    // Attempting to transition a lot belonging to 's2' from terminal paired to 's' fails DEVICE_PAIRED_SITE_MISMATCH
    let (st, body) = call_mutation(
        &app,
        &admin,
        "pharmacy.transitionLot",
        &json!({ "lotId": "lot-s2", "action": "quarantine", "reason": "Cross-site attempt" }),
        Some((&uuid_for(100), "idem-cross-site-1")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );

    // Attempting to destroy 'lot-s2' also fails DEVICE_PAIRED_SITE_MISMATCH
    let (st, body) = call_mutation(
        &app,
        &admin,
        "pharmacy.destroyLot",
        &json!({ "lotId": "lot-s2", "quantity": 1, "reason": "Cross-site destroy" }),
        Some((&uuid_for(101), "idem-cross-site-2")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );

    // Attempting to fractionate 'lot-s2' also fails DEVICE_PAIRED_SITE_MISMATCH
    let (st, body) = call_mutation(
        &app,
        &admin,
        "pharmacy.fractionateLot",
        &json!({
            "sourceLotId": "lot-s2",
            "targetProductId": "med-otc-blis",
            "sourceQuantity": 1,
            "targetQuantity": 3,
            "reason": "Cross-site fractionate"
        }),
        Some((&uuid_for(102), "idem-cross-site-3")),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );
}

#[test]
fn empty_cum_code_falls_back_to_sanitary_registration_for_inactive_check() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, tracks_lots, tracks_serials, currency_code, is_active)
         VALUES ('med-empty-cum', 't', 'Med Empty CUM', 'SKU-ECUM', 5000, 2000, 1, 0, 0, 'COP', 1);
         INSERT INTO pharmacy_product_profiles (product_id, tenant_id, cum_code, sanitary_registration, created_at, updated_at)
         VALUES ('med-empty-cum', 't', '', 'INVIMA 2020M-0001', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO pharmacy_invima_catalog (id, tenant_id, cum_code, cum_normalized, product_name, active_ingredient, sanitary_registration, sanitary_registration_normalized, registration_status, imported_at, updated_at)
         VALUES ('inv-1', 't', '19900001-01', '19900001-01', 'Test', 'Test', 'INVIMA 2020M-0001', 'INVIMA 2020M-0001', 'cancelado', '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let conn = shop.open_db();
    let inactive = pv_db::pharmacy::find_inactive_invima_registration_product_ids(
        &conn,
        "t",
        &[pv_db::pharmacy::InvimaRegistrationLookup {
            product_id: "med-empty-cum",
            cum_code: Some(""),
            sanitary_registration: Some("INVIMA 2020M-0001"),
        }],
    )
    .unwrap();
    assert!(inactive.contains("med-empty-cum"));
}

#[tokio::test]
async fn receiving_a_controlled_lot_records_the_effective_fne_authorization() {
    let shop = Shop::new(pharmacy_fixture_sql());
    let app = shop.router();
    let admin = login_with_device(&app, "adm@t.co").await;
    let receive = async |n: u32| {
        let (st, body) = call_mutation(
            &app,
            &admin,
            "inventoryLots.receive",
            &json!({
                "siteId": "s", "productId": "med-ctrl", "lotNumber": format!("L-CTRL-R{n}"),
                "expiresAt": "2029-01-31", "quantity": 4, "unitCost": 50000
            }),
            Some((&uuid_for(200 + n), &format!("idem-receive-{n}"))),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
    };
    receive(1).await;

    for (n, path, input) in [
        (
            210,
            "pharmacy.createAuthorization",
            json!({
                "userId": "mgr", "siteId": "s", "countryCode": "CO",
                "credentialType": "professional_card", "credential": "RETHUS-112233",
                "validFrom": "2026-01-01", "validUntil": "2029-12-31"
            }),
        ),
        (
            211,
            "pharmacy.createFneAuthorization",
            json!({
                "siteId": "s", "countryCode": "CO", "resolutionNumber": "RES-1",
                "issuingAuthority": "Fondo Nacional de Estupefacientes",
                "responsibleUserId": "mgr", "validFrom": "2026-01-01", "validUntil": "2029-12-31"
            }),
        ),
    ] {
        let (st, body) = call_mutation(
            &app,
            &admin,
            path,
            &input,
            Some((&uuid_for(n), &format!("idem-{n}"))),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{path}: {body}");
    }
    receive(2).await;

    let conn = shop.open_db();
    let authorization: String = conn
        .query_row("SELECT id FROM pharmacy_fne_authorizations", [], |r| {
            r.get(0)
        })
        .unwrap();
    let ledger: Vec<(String, f64, f64, Option<String>)> = conn
        .prepare(
            "SELECT movement_type, quantity_delta, balance_after, fne_authorization_id
             FROM pharmacy_fne_ledger ORDER BY rowid",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        ledger,
        [
            ("opening_balance".to_string(), 8.0, 8.0, None),
            ("receipt".to_string(), 4.0, 12.0, None),
            ("receipt".to_string(), 4.0, 16.0, Some(authorization)),
        ]
    );

    // An unset active flag reads as inactive.
    conn.execute("UPDATE users SET is_active = NULL WHERE id = 'mgr'", [])
        .unwrap();
    let (st, body) = call_query(&app, &admin, "pharmacy.listAuthorizations", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["items"][0]["userIsActive"], false);
}
