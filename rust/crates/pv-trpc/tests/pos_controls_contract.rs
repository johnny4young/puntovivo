//! HTTP contract tests for POS controls, cash handoffs, sales drafts/returns,
//! restaurant/delivery/reservations, fiscal numbering, serials, retention, and shell namespaces.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "CashierPass1!";
const LOCAL: &str = "127.0.0.1:5000";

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
             VALUES ('m', 't', 'm@t.co', 'M', ?1, 'admin')",
            [hash],
        )
        .unwrap();
        conn.execute_batch(extra_sql).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(&conn, &mut file).unwrap().step(-1).unwrap();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: path.to_string_lossy().into_owned(),
            encryption_key: None,
            is_development: true,
            busy_timeout_ms: 5_000,
            db_pool_size: 1,
            db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
            db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
            jwt_secret: "test-jwt-secret-32-bytes-minimum!".to_string(),
            authority_mode: "device_local".to_string(),
            app_version: "test".to_string(),
            upstream_fastify_url: None,
            cors_origins: vec![],
            force_secure_cookies: false,
            disabled_procedures: HashSet::new(),
            internal_publish_token: None,
            audit_anchor_key: None,
            external_order_key: None,
            audit_state: None,
            exclusive_database: false,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        Self { _dir: dir, config }
    }

    fn router(&self) -> Router {
        build_router(AppState::open(self.config.clone()).unwrap())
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

async fn login(app: &Router, email: &str) -> String {
    let input = json!({ "email": email, "password": PASSWORD });
    let res = send(app, post_mutation("auth.login", &input)).await;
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
async fn paired_terminal_cannot_evaluate_loss_prevention_on_foreign_site_sale() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs2', 't', 's2', 'm', 'R2', 500, 500, '[]');
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, total, currency_code, payment_method)
         VALUES ('sale-s2', 't', 'cs2', 'V-S2-1', 'completed', 'm', 1000, 0, 1000, 'COP', 'cash');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-s1', 't', 'hub_client', 'Till 1', 'u', 'u', 1, 's', '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let mut login_req = post_mutation(
        "auth.login",
        &json!({ "email": "u@t.co", "password": PASSWORD }),
    );
    login_req
        .headers_mut()
        .insert("x-device-id", "dev-s1".parse().unwrap());
    let login_res = send(&app, login_req).await;
    let token = login_res["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    for (path, input) in [
        (
            "lossPrevention.evaluateCheckout",
            json!({
                "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000, "discount": 0 }],
                "discountAmount": 0,
                "saleId": "sale-s2"
            }),
        ),
        (
            "lossPrevention.evaluateShiftAction",
            json!({ "action": "sale_void", "saleId": "sale-s2" }),
        ),
    ] {
        let mut req = signed(&token, get_query(path, Some(&input)));
        req.headers_mut()
            .insert("x-device-id", "dev-s1".parse().unwrap());
        req.headers_mut().insert("x-site-id", "s".parse().unwrap());
        let res = send(&app, req).await;
        assert_eq!(
            res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
            "{path}: {res}"
        );
    }
}

#[tokio::test]
async fn ensure_tenant_site_returns_not_found_and_roles_precede_input_validation() {
    let shop = Shop::new(
        "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
         SELECT 'v', 't', 'v@t.co', 'Viewer', password_hash, 'viewer' FROM users WHERE id = 'u';",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;
    let viewer_token = login(&app, "v@t.co").await;

    // Missing siteId returns NOT_FOUND (matching Fastify ensureTenantSite).
    for (path, input) in [
        (
            "registerIncidents.listOpen",
            json!({ "siteId": "missing-site" }),
        ),
        (
            "lossPrevention.evaluateShiftAction",
            json!({ "action": "cash_drawer_open", "siteId": "missing-site" }),
        ),
        (
            "lossPrevention.listAlerts",
            json!({ "siteId": "missing-site" }),
        ),
    ] {
        let res = send(&app, signed(&admin_token, get_query(path, Some(&input)))).await;
        assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{path}: {res}");
    }

    // Role guards run before input validation (unauthorized role + bad input -> FORBIDDEN).
    for (token, path, input) in [
        (
            &cashier_token,
            "managerApprovals.queue",
            json!({ "limit": 999 }),
        ),
        (
            &cashier_token,
            "registerIncidents.listOpen",
            json!({ "siteId": "" }),
        ),
        (
            &cashier_token,
            "lossPrevention.listAlerts",
            json!({ "siteId": "" }),
        ),
        (
            &viewer_token,
            "lossPrevention.evaluateShiftAction",
            json!({ "action": "bad" }),
        ),
        (
            &viewer_token,
            "setupReadiness.checkout",
            json!({ "siteId": "" }),
        ),
        (
            &viewer_token,
            "setupReadiness.firstSale",
            json!({ "siteId": "" }),
        ),
    ] {
        let res = send(&app, signed(token, get_query(path, Some(&input)))).await;
        assert_eq!(res["error"]["data"]["code"], "FORBIDDEN", "{path}: {res}");
    }

    // evaluateShiftAction checks sale existence before CASH_SESSION_SITE_REQUIRED.
    let res = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "lossPrevention.evaluateShiftAction",
                Some(&json!({ "action": "sale_void", "saleId": "no-such-sale" })),
            ),
        ),
    )
    .await;
    assert_eq!(res["error"]["data"]["errorCode"], "SALE_NOT_FOUND", "{res}");
}

#[tokio::test]
async fn password_policy_and_pin_input_strictness_and_register_incident_tz_fail_closed() {
    let shop = Shop::new(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', 'Mars/Olympus');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // Explicit null on non-nullable optional field must be rejected.
    let bad_policy = send(
        &app,
        signed(
            &admin_token,
            post_mutation("passwordPolicy.update", &json!({ "minLength": null })),
        ),
    )
    .await;
    assert_eq!(
        bad_policy["error"]["data"]["code"], "BAD_REQUEST",
        "{bad_policy}"
    );

    // Explicit null on expirationDays is allowed and clears expiration.
    let ok_policy = send(
        &app,
        signed(
            &admin_token,
            post_mutation("passwordPolicy.update", &json!({ "expirationDays": null })),
        ),
    )
    .await;
    assert!(ok_policy["result"]["data"].is_object(), "{ok_policy}");

    // Whitespace around 6-digit PIN must be rejected.
    let bad_pin = send(
        &app,
        signed(
            &cashier_token,
            post_mutation(
                "managerApprovals.decideWithPin",
                &json!({
                    "requestId": "req-1",
                    "approverId": "m",
                    "pin": " 123456 ",
                    "decision": "approved"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(bad_pin["error"]["data"]["code"], "BAD_REQUEST", "{bad_pin}");

    // Unsupported tenant timezone fails closed with PRECONDITION_FAILED.
    let mut tz_req = signed(
        &cashier_token,
        get_query("registerIncidents.latestToday", None),
    );
    tz_req
        .headers_mut()
        .insert("x-site-id", "s".parse().unwrap());
    let tz_res = send(&app, tz_req).await;
    assert_eq!(
        tz_res["error"]["data"]["errorCode"], "TENANT_TIMEZONE_INVALID",
        "{tz_res}"
    );
}

#[tokio::test]
async fn concurrent_decide_with_pin_never_deadlocks_and_enforces_burst_rate_limit() {
    static PIN_HASH: OnceLock<String> = OnceLock::new();
    let pin_hash = PIN_HASH
        .get_or_init(|| security::hash_password_blocking("puntovivo:staff-pin:v1:654321").unwrap());
    let extra = format!(
        "UPDATE users SET staff_pin_hash = '{pin_hash}' WHERE id = 'm';
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-pin', 't', 'web', 'Till Pin', 'u', 'u', 1, 's', '2026-01-01', '2026-01-01');
         INSERT INTO manager_approval_requests (
            id, tenant_id, site_id, requester_id, action, status, reason,
            resource_type, resource_id, summary, decision_context,
            required_approvals, approval_evidence, requested_at, expires_at,
            created_at, updated_at
         ) VALUES (
            'req-burst', 't', 's', 'u', 'cash_drawer_open', 'pending', 'change',
            'cash_drawer', 's', '{{\"label\":\"Drawer\"}}', NULL, 1, '[]',
            '2026-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z',
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );"
    );
    let shop = Shop::new(&extra);
    let app = shop.router();
    let mut login_req = post_mutation(
        "auth.login",
        &json!({ "email": "u@t.co", "password": PASSWORD }),
    );
    login_req
        .headers_mut()
        .insert("x-device-id", "dev-pin".parse().unwrap());
    let token = send(&app, login_req).await["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Launch 12 concurrent wrong-PIN requests (exceeds MAX_ARGON2_JOBS=4 and
    // staff_pin_target max=5) in a fresh process so cold-start dummy hashing
    // and burst rate limiting are both exercised.
    let attempts = (0..12).map(|idx| {
        let app_c = app.clone();
        let token_c = token.clone();
        tokio::spawn(async move {
            let mut req = signed(
                &token_c,
                post_mutation(
                    "managerApprovals.decideWithPin",
                    &json!({
                        "requestId": "req-burst",
                        "approverId": "m",
                        "pin": format!("{:06}", idx),
                        "decision": "approved"
                    }),
                ),
            );
            req.headers_mut()
                .insert("x-device-id", "dev-pin".parse().unwrap());
            req.headers_mut().insert("x-site-id", "s".parse().unwrap());
            req.headers_mut().insert(
                "x-puntovivo-envelope",
                json!({
                    "operationId": format!("00000000-0000-4000-8000-0000000000{:02}", idx),
                    "idempotencyKey": format!("11111111-1111-4000-8000-0000000000{:02}", idx),
                    "clientCreatedAt": "2026-01-01T00:00:00.000Z"
                })
                .to_string()
                .parse()
                .unwrap(),
            );
            send(&app_c, req).await
        })
    });

    let mut invalid_count = 0usize;
    let mut rate_limited_count = 0usize;
    for res in futures_util::future::join_all(attempts).await {
        let res = res.unwrap();
        match res["error"]["data"]["errorCode"].as_str() {
            Some("MANAGER_APPROVAL_PIN_INVALID") => invalid_count += 1,
            Some("AUTH_RATE_LIMIT_EXCEEDED") => rate_limited_count += 1,
            other => panic!("unexpected errorCode {other:?}: {res}"),
        }
    }
    // The limit is 5, and up to 4 attempts verify concurrently.
    assert!(
        (5..=8).contains(&invalid_count),
        "invalid={invalid_count}, limited={rate_limited_count}"
    );
    assert!(
        rate_limited_count >= 4,
        "burst should trigger rate limit once target hits 5: invalid={invalid_count}, limited={rate_limited_count}"
    );
}

#[tokio::test]
async fn every_customer_catalog_operation_is_served_natively() {
    let shop = Shop::new("");
    let app = shop.router();
    let token = login(&app, "m@t.co").await;

    for (router, label) in [
        ("identificationTypes", "Identification Type"),
        ("personTypes", "Person Type"),
        ("regimeTypes", "Regime Type"),
        ("clientTypes", "Client Type"),
        ("commercialActivities", "Commercial Activity"),
    ] {
        let call = |operation: &str, input: Value| {
            let path = format!("{router}.{operation}");
            let request = if matches!(operation, "create" | "update" | "delete") {
                post_mutation(&path, &input)
            } else {
                get_query(&path, Some(&input))
            };
            send(&app, signed(&token, request))
        };

        let created = call("create", json!({ "code": "ZZ9", "name": "Prueba" })).await;
        let id = created["result"]["data"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{router}: {created}"))
            .to_string();
        let updated = call("update", json!({ "id": id, "name": "Editado" })).await;
        assert_eq!(updated["result"]["data"]["name"], "Editado", "{updated}");
        for operation in ["list", "search"] {
            let found = call(operation, json!({ "search": "ZZ9", "q": "ZZ9" })).await;
            assert_eq!(
                found["result"]["data"]["items"][0]["id"],
                json!(id),
                "{found}"
            );
        }
        let deleted = call("delete", json!({ "id": id })).await;
        assert!(deleted["error"].is_null(), "{deleted}");
        let missing = call("getById", json!({ "id": id })).await;
        assert_eq!(
            missing["error"]["message"],
            format!("{label} not found"),
            "{missing}"
        );
    }
}

/// Signed critical command from the seeded web device `d`.
fn command(token: &str, path: &str, input: &Value, idx: u8) -> Request<Body> {
    let mut request = signed(token, post_mutation(path, input));
    let headers = request.headers_mut();
    headers.insert("x-device-id", "d".parse().unwrap());
    headers.insert("x-site-id", "s".parse().unwrap());
    let envelope = json!({
        "operationId": format!("00000000-0000-4000-8000-0000000000{idx:02}"),
        "idempotencyKey": format!("11111111-1111-4000-8000-0000000000{idx:02}"),
        "clientCreatedAt": "2026-01-01T00:00:00.000Z"
    });
    headers.insert(
        "x-puntovivo-envelope",
        envelope.to_string().parse().unwrap(),
    );
    request
}

async fn login_on_seeded_device(app: &Router) -> String {
    let mut request = post_mutation(
        "auth.login",
        &json!({ "email": "u@t.co", "password": PASSWORD }),
    );
    request
        .headers_mut()
        .insert("x-device-id", "d".parse().unwrap());
    let res = send(app, request).await;
    res["result"]["data"]["token"]
        .as_str()
        .unwrap_or_else(|| panic!("{res}"))
        .to_string()
}

#[tokio::test]
async fn an_approval_request_goes_to_fastify_when_a_phone_expects_the_push() {
    let input = json!({
        "action": "cash_drawer_open",
        "reason": "Cambio de billete",
        "resourceType": "site",
        "resourceId": "s",
        "summary": { "label": "Caja" }
    });
    let subscribe = |user: &str| {
        format!(
            "INSERT INTO push_subscriptions (id, tenant_id, user_id, endpoint, sealed_keys,
                                             language, session_version)
             VALUES ('ps', 't', '{user}', 'https://push.example/1', 'x', 'es', 1);"
        )
    };
    // The requester never receives its own push, so that request stays native.
    for (sql, native) in [
        (String::new(), true),
        (subscribe("u"), true),
        (subscribe("m"), false),
    ] {
        let shop = Shop::new(&sql);
        let app = shop.router();
        let token = login_on_seeded_device(&app).await;
        let res = send(&app, command(&token, "managerApprovals.request", &input, 1)).await;
        if native {
            assert_eq!(res["result"]["data"]["status"], "pending", "{res}");
        } else {
            assert_eq!(
                res["error"]["message"], "No procedure found on path \"managerApprovals.request\"",
                "no upstream is configured here: {res}"
            );
        }
    }
}

#[tokio::test]
async fn a_pin_failure_that_cannot_be_recorded_is_an_internal_error() {
    let shop = Shop::new(
        "INSERT INTO manager_approval_requests (
            id, tenant_id, site_id, requester_id, action, status, reason,
            resource_type, resource_id, summary, decision_context,
            required_approvals, approval_evidence, requested_at, expires_at
         ) VALUES (
            'req', 't', 's', 'u', 'cash_drawer_open', 'pending', 'change',
            'site', 's', '{\"label\":\"Drawer\"}', NULL, 1, '[]',
            '2026-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z'
         );
         CREATE TRIGGER staff_pin_write_fails BEFORE INSERT ON login_attempts
         WHEN NEW.kind LIKE 'staff_pin%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    );
    let app = shop.router();
    let token = login_on_seeded_device(&app).await;
    let input = json!({
        "requestId": "req", "approverId": "m", "pin": "000001", "decision": "approved"
    });
    let res = send(
        &app,
        command(&token, "managerApprovals.decideWithPin", &input, 1),
    )
    .await;
    assert_eq!(
        res["error"]["data"]["code"], "INTERNAL_SERVER_ERROR",
        "{res}"
    );
}

#[tokio::test]
async fn sales_drafts_enforce_roles_paired_site_and_lifecycle_roundtrip() {
    let shop = Shop::new(
        "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
         SELECT 'v', 't', 'v@t.co', 'Viewer', password_hash, 'viewer' FROM users WHERE id = 'u';
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs1', 't', 's', 'u', 'R1', 500, 500, '[]'),
                ('cs2', 't', 's2', 'm', 'R2', 500, 500, '[]');
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, total,
                            currency_code, payment_method)
         VALUES ('draft-1', 't', 'cs1', 'D-001', 'draft', 'u', 'u', 'd', 1000, 0, 1000, 'COP', 'cash'),
                ('sale-s2', 't', 'cs2', 'V-S2-1', 'completed', 'm', NULL, NULL, 1000, 0, 1000, 'COP', 'cash');
         INSERT INTO sale_items (id, sale_id, product_id, quantity, unit_price, total)
         VALUES ('si-1', 'draft-1', 'p', 1, 1000, 1000);
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-paired', 't', 'hub_client', 'Till Paired', 'u', 'u', 1, 's', '2026-01-01', '2026-01-01'),
                ('dev-admin', 't', 'web', 'Admin Desk', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let cashier_token = login_on_seeded_device(&app).await;
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let viewer_token = login(&app, "v@t.co").await;
    let admin_cmd = |path: &str, input: &Value, idx: u8| {
        let mut req = command(&admin_token, path, input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    // Role guards precede input validation.
    let viewer_reprint = send(
        &app,
        signed(
            &viewer_token,
            post_mutation("sales.getForReprint", &json!({ "saleId": "" })),
        ),
    )
    .await;
    assert_eq!(
        viewer_reprint["error"]["data"]["code"], "FORBIDDEN",
        "{viewer_reprint}"
    );
    let cashier_carry = send(
        &app,
        signed(
            &cashier_token,
            post_mutation("sales.carryOver", &json!({ "saleId": "" })),
        ),
    )
    .await;
    assert_eq!(
        cashier_carry["error"]["data"]["code"], "FORBIDDEN",
        "{cashier_carry}"
    );

    // Paired terminal cannot touch a foreign-site sale via any sales draft/reprint procedure.
    let mut paired_login = post_mutation(
        "auth.login",
        &json!({ "email": "u@t.co", "password": PASSWORD }),
    );
    paired_login
        .headers_mut()
        .insert("x-device-id", "dev-paired".parse().unwrap());
    let paired_token = send(&app, paired_login).await["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();
    let mut foreign_preview = signed(
        &paired_token,
        get_query(
            "sales.previewDiscard",
            Some(&json!({ "saleId": "sale-s2" })),
        ),
    );
    foreign_preview
        .headers_mut()
        .insert("x-device-id", "dev-paired".parse().unwrap());
    foreign_preview
        .headers_mut()
        .insert("x-site-id", "s".parse().unwrap());
    let foreign_res = send(&app, foreign_preview).await;
    assert_eq!(
        foreign_res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{foreign_res}"
    );

    // Suspend -> previewDiscard -> resume (and idempotent own-device recovery) roundtrip.
    let suspended = send(
        &app,
        command(
            &cashier_token,
            "sales.suspend",
            &json!({ "saleId": "draft-1", "label": "Cliente Ana" }),
            10,
        ),
    )
    .await;
    assert_eq!(
        suspended["result"]["data"]["suspendedLabel"], "Cliente Ana",
        "{suspended}"
    );

    let preview = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "sales.previewDiscard",
                Some(&json!({ "saleId": "draft-1" })),
            ),
        ),
    )
    .await;
    assert_eq!(preview["result"]["data"]["controlled"], false, "{preview}");
    assert_eq!(
        preview["result"]["data"]["approval"]["required"], false,
        "{preview}"
    );

    // Admin carries over the parked draft on admin's device.
    let carried = send(
        &app,
        admin_cmd("sales.carryOver", &json!({ "saleId": "draft-1" }), 11),
    )
    .await;
    assert_eq!(carried["result"]["data"]["id"], "draft-1", "{carried}");
    assert!(carried["result"]["data"]["carriedOverAt"].is_string());

    // Admin reprints foreign-site completed sale; reprintCount increments to 1 and replays idempotently.
    let reprinted = send(
        &app,
        admin_cmd(
            "sales.getForReprint",
            &json!({ "saleId": "sale-s2", "reason": "customer_request" }),
            12,
        ),
    )
    .await;
    assert_eq!(
        reprinted["result"]["data"]["reprintCount"], 1,
        "{reprinted}"
    );

    let replay_reprint = send(
        &app,
        admin_cmd(
            "sales.getForReprint",
            &json!({ "saleId": "sale-s2", "reason": "customer_request" }),
            12,
        ),
    )
    .await;
    assert_eq!(
        replay_reprint["result"]["data"]["reprintCount"], 1,
        "idempotent replay must not increment reprintCount twice: {replay_reprint}"
    );

    // Resume draft-1 back onto admin device and verify returnableToday returns sale-s2 on site s2.
    let resumed = send(
        &app,
        admin_cmd("sales.resume", &json!({ "saleId": "draft-1" }), 13),
    )
    .await;
    assert!(
        resumed["result"]["data"]["suspendedAt"].is_null(),
        "{resumed}"
    );
    let mut ret_req = signed(&admin_token, get_query("sales.returnableToday", None));
    ret_req
        .headers_mut()
        .insert("x-site-id", "s2".parse().unwrap());
    let ret_today = send(&app, ret_req).await;
    assert_eq!(
        ret_today["result"]["data"][0]["id"], "sale-s2",
        "{ret_today}"
    );
}

#[tokio::test]
async fn sales_discard_and_complete_draft_handle_stock_cash_and_replay() {
    let shop = Shop::new(
        "INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs1', 't', 's', 'u', 'R1', 5000, 5000, '[]');
         UPDATE inventory_balances SET on_hand = 10
         WHERE tenant_id = 't' AND site_id = 's' AND product_id = 'p';
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status)
         VALUES ('draft-disc', 't', 'cs1', 'D-DISC', 'draft', 'u', 'u', 'd', 1000, 0, 0, 1000, 'COP', 'cash', 'pending'),
                ('draft-comp', 't', 'cs1', 'D-COMP', 'draft', 'u', 'u', 'd', 2000, 0, 0, 2000, 'COP', 'cash', 'pending');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, catalog_unit_price1, catalog_unit_price2,
                                 catalog_unit_price3, tax_rate, tax_kind, tax_amount,
                                 cost_at_sale, total, tracks_stock_snapshot)
         VALUES ('si-disc', 'draft-disc', 'p', 'un', 1, 2, 500, 500, 500, 500, 0, 'iva', 0, 200, 1000, 1),
                ('si-comp', 'draft-comp', 'p', 'un', 1, 2, 1000, 1000, 1000, 1000, 0, 'iva', 0, 400, 2000, 1);",
    );
    let app = shop.router();
    let token = login_on_seeded_device(&app).await;

    // Discard draft-disc -> status cancelled, stock goes 10 -> 12, idempotent replay returns same.
    let discarded = send(
        &app,
        command(
            &token,
            "sales.discardDraft",
            &json!({ "saleId": "draft-disc", "reason": "Cliente cancelo" }),
            20,
        ),
    )
    .await;
    assert_eq!(
        discarded["result"]["data"]["status"], "cancelled",
        "{discarded}"
    );
    let discarded_replay = send(
        &app,
        command(
            &token,
            "sales.discardDraft",
            &json!({ "saleId": "draft-disc", "reason": "Cliente cancelo" }),
            20,
        ),
    )
    .await;
    assert_eq!(
        discarded_replay["result"]["data"],
        discarded["result"]["data"]
    );

    // Complete draft-comp with cash 5000 -> change 3000, status completed, idempotent replay identical.
    let completed = send(
        &app,
        command(
            &token,
            "sales.completeDraft",
            &json!({
                "saleId": "draft-comp",
                "paymentMethod": "cash",
                "paymentStatus": "paid",
                "amountReceived": 5000
            }),
            21,
        ),
    )
    .await;
    assert_eq!(
        completed["result"]["data"]["status"], "completed",
        "{completed}"
    );
    assert_eq!(completed["result"]["data"]["change"], 3000.0, "{completed}");
    assert_eq!(
        completed["result"]["data"]["loyaltyPointsEarned"], 0,
        "{completed}"
    );

    let completed_replay = send(
        &app,
        command(
            &token,
            "sales.completeDraft",
            &json!({
                "saleId": "draft-comp",
                "paymentMethod": "cash",
                "paymentStatus": "paid",
                "amountReceived": 5000
            }),
            21,
        ),
    )
    .await;
    assert_eq!(
        completed_replay["result"]["data"]["id"], "draft-comp",
        "{completed_replay}"
    );
    assert_eq!(
        completed_replay["result"]["data"]["change"], 3000.0,
        "{completed_replay}"
    );
}

#[tokio::test]
async fn sales_preview_and_partial_then_full_return_reconcile_totals_and_replay() {
    let shop = Shop::new(
        "INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs1', 't', 's', 'm', 'R1', 50000, 52000, '[]');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01');
         UPDATE inventory_balances SET on_hand = 8
         WHERE tenant_id = 't' AND site_id = 's' AND product_id = 'p';
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status)
         VALUES ('sale-ret', 't', 'cs1', 'V-RET-1', 'completed', 'm', 2000, 0, 0, 2000, 'COP', 'cash', 'paid');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot)
         VALUES ('si-ret', 'sale-ret', 'p', 'un', 1, 2, 1000, 0, 'iva', 0, 400, 2000, 1);
         INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount)
         VALUES ('sp-ret', 't', 'sale-ret', 'cash', 2000);",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let admin_cmd = |path: &str, input: &Value, idx: u8| {
        let mut req = command(&admin_token, path, input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    // Preview partial return of 1 unit -> 1000 COP cash, partially_refunded, no approval needed for admin.
    let mut prev_req = signed(
        &admin_token,
        get_query(
            "sales.previewReturn",
            Some(&json!({
                "id": "sale-ret",
                "items": [{ "saleItemId": "si-ret", "quantity": 1 }]
            })),
        ),
    );
    prev_req
        .headers_mut()
        .insert("x-site-id", "s".parse().unwrap());
    let preview = send(&app, prev_req).await;
    assert_eq!(
        preview["result"]["data"]["refundAmount"], 1000.0,
        "{preview}"
    );
    assert_eq!(
        preview["result"]["data"]["nextReturnState"], "partially_refunded",
        "{preview}"
    );
    assert_eq!(
        preview["result"]["data"]["approval"]["required"], false,
        "{preview}"
    );

    // Execute partial return (1 unit) and verify idempotent replay.
    let partial_input = json!({
        "id": "sale-ret",
        "items": [{ "saleItemId": "si-ret", "quantity": 1 }],
        "reason": "Producto defectuoso"
    });
    let part_res = send(&app, admin_cmd("sales.returnSale", &partial_input, 30)).await;
    assert_eq!(
        part_res["result"]["data"]["returnState"], "partially_refunded",
        "{part_res}"
    );
    assert_eq!(
        part_res["result"]["data"]["returnedAmount"], 1000.0,
        "{part_res}"
    );
    assert_eq!(
        part_res["result"]["data"]["returnableAmount"], 1000.0,
        "{part_res}"
    );

    let part_replay = send(&app, admin_cmd("sales.returnSale", &partial_input, 30)).await;
    assert_eq!(
        part_replay["result"]["data"]["returnedAmount"], 1000.0,
        "idempotent replay must not refund twice: {part_replay}"
    );

    // Execute remaining return (items omitted -> full remaining balance) -> refunded, returnableAmount = 0.
    let full_res = send(
        &app,
        admin_cmd(
            "sales.returnSale",
            &json!({ "id": "sale-ret", "reason": "Resto devuelto" }),
            31,
        ),
    )
    .await;
    assert_eq!(
        full_res["result"]["data"]["returnState"], "refunded",
        "{full_res}"
    );
    assert_eq!(
        full_res["result"]["data"]["returnedAmount"], 2000.0,
        "{full_res}"
    );
    assert_eq!(
        full_res["result"]["data"]["returnableAmount"], 0.0,
        "{full_res}"
    );
}

#[tokio::test]
async fn shell_settings_logos_observability_and_provider_assignments_contract() {
    let shop = Shop::new(
        "INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01');
         INSERT INTO categories (id, tenant_id, name, created_at, updated_at)
         VALUES ('cat1', 't', 'Bebidas', '2026-01-01', '2026-01-01'),
                ('cat2', 't', 'Abarrotes', '2026-01-01', '2026-01-01');
         INSERT INTO providers (id, tenant_id, name, is_active, version, created_at, updated_at)
         VALUES ('prov1', 't', 'Distribuidora Sur', 1, 1, '2026-01-01', '2026-01-01');
         INSERT INTO whats_new_entries (id, tenant_id, version, title, body, published_at, created_at)
         VALUES ('wn-null', NULL, '0.1.0', 'Legacy', 'Must never leak', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cashier_token = login(&app, "u@t.co").await;

    // 1. Public observability.reportWebVital works anonymously (no cookie, no bearer)
    //    and enforces CSRF when a stale refresh cookie is present without a matching CSRF header.
    let anon_vital = send(
        &app,
        post_mutation(
            "observability.reportWebVital",
            &json!({
                "metric": "FCP",
                "value": 120.5,
                "rating": "good",
                "route": "/login",
                "deviceClass": "mid"
            }),
        ),
    )
    .await;
    assert_eq!(
        anon_vital["result"]["data"]["accepted"], true,
        "{anon_vital}"
    );

    let mut csrf_blocked_req = post_mutation(
        "observability.reportWebVital",
        &json!({
            "metric": "FCP",
            "value": 120.5,
            "rating": "good",
            "route": "/login",
            "deviceClass": "mid"
        }),
    );
    csrf_blocked_req
        .headers_mut()
        .insert("cookie", "puntovivo_refresh=expired".parse().unwrap());
    let csrf_blocked = send(&app, csrf_blocked_req).await;
    assert!(
        csrf_blocked["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("CSRF_VALIDATION_FAILED"),
        "{csrf_blocked}"
    );

    // Authenticated tenant starts opted out -> reportWebVital and reportTaskMeasurement return accepted: false.
    let opted_out_vital = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "observability.reportWebVital",
                &json!({
                    "metric": "LCP",
                    "value": 980,
                    "rating": "good",
                    "route": "/sales",
                    "deviceClass": "low"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        opted_out_vital["result"]["data"]["accepted"], false,
        "{opted_out_vital}"
    );

    // 2. Enable telemetryOptIn directly (companies.updateTelemetryOptIn stays on Fastify
    //    so consent revocation clears Fastify's per-process opt-in cache immediately).
    Connection::open(&shop.config.db_path)
        .unwrap()
        .execute(
            "UPDATE tenants
             SET settings = json_set(COALESCE(settings, '{}'), '$.telemetryOptIn', json('true'))
             WHERE id = 't'",
            [],
        )
        .unwrap();

    // Now authenticated web vital + task measurement are accepted and retrievable.
    let auth_vital = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "observability.reportWebVital",
                &json!({
                    "metric": "INP",
                    "value": 42,
                    "rating": "good",
                    "route": "/sales",
                    "deviceClass": "low"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(auth_vital["result"]["data"]["accepted"], true);

    let bad_task = send(
        &app,
        signed(
            &cashier_token,
            post_mutation(
                "observability.reportTaskMeasurement",
                &json!({
                    "task": "complete_sale",
                    "route": "/products",
                    "taskVersion": 1,
                    "outcome": "success",
                    "recoveryOutcome": "not_needed",
                    "deviceClass": "low",
                    "durationMs": 500,
                    "timeToFirstUsableControlMs": 100,
                    "timeToFirstProgressMs": 200,
                    "interactionsToFirstProgress": 1,
                    "interactionCount": 3,
                    "backtrackCount": 0,
                    "validationErrorCount": 0,
                    "recoveryAttemptCount": 0
                }),
            ),
        ),
    )
    .await;
    assert_eq!(bad_task["error"]["data"]["code"], "BAD_REQUEST");

    let ok_task = send(
        &app,
        signed(
            &cashier_token,
            post_mutation(
                "observability.reportTaskMeasurement",
                &json!({
                    "task": "complete_sale",
                    "route": "/sales",
                    "taskVersion": 1,
                    "outcome": "success",
                    "recoveryOutcome": "not_needed",
                    "deviceClass": "low",
                    "durationMs": 500,
                    "timeToFirstUsableControlMs": 100,
                    "timeToFirstProgressMs": 200,
                    "interactionsToFirstProgress": 1,
                    "interactionCount": 3,
                    "backtrackCount": 0,
                    "validationErrorCount": 0,
                    "recoveryAttemptCount": 0
                }),
            ),
        ),
    )
    .await;
    assert_eq!(ok_task["result"]["data"]["accepted"], true, "{ok_task}");

    let recent_vitals = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "observability.recentWebVitals",
                Some(&json!({ "limit": 10 })),
            ),
        ),
    )
    .await;
    assert_eq!(
        recent_vitals["result"]["data"].as_array().unwrap().len(),
        1,
        "only tenant-scoped vital is visible (anonymous row excluded): {recent_vitals}"
    );
    let recent_tasks = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "observability.recentTaskMeasurements",
                Some(&json!({ "limit": 10 })),
            ),
        ),
    )
    .await;
    assert_eq!(
        recent_tasks["result"]["data"].as_array().unwrap().len(),
        1,
        "{recent_tasks}"
    );

    // 3. surfaces.list returns 6 surfaces (pos-desktop always enabled; kds off by default).
    let surfaces = send(&app, signed(&admin_token, get_query("surfaces.list", None))).await;
    let list = surfaces["result"]["data"]["surfaces"].as_array().unwrap();
    assert_eq!(list.len(), 6, "{surfaces}");
    assert_eq!(list[0]["id"], "pos-desktop");
    assert_eq!(list[0]["enabled"], true);

    // 4. whatsNew: publish -> listUnseen excludes NULL tenant rows -> markSeen hides it.
    let published = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "whatsNew.publish",
                &json!({ "version": "2.0.0", "title": "Nuevo POS", "body": "Rapido" }),
            ),
        ),
    )
    .await;
    let entry_id = published["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let unseen_before = send(
        &app,
        signed(&cashier_token, get_query("whatsNew.listUnseen", None)),
    )
    .await;
    let unseen_arr = unseen_before["result"]["data"].as_array().unwrap();
    assert_eq!(
        unseen_arr.len(),
        1,
        "NULL-tenant row must not leak: {unseen_before}"
    );
    assert_eq!(unseen_arr[0]["id"], entry_id);

    let ack = send(
        &app,
        signed(
            &cashier_token,
            post_mutation("whatsNew.markSeen", &json!({ "entryId": entry_id })),
        ),
    )
    .await;
    assert_eq!(ack["result"]["data"]["ok"], true);
    let unseen_after = send(
        &app,
        signed(&cashier_token, get_query("whatsNew.listUnseen", None)),
    )
    .await;
    assert_eq!(unseen_after["result"]["data"].as_array().unwrap().len(), 0);

    // 5. restaurantSettings: gated behind dine-in module -> activate -> get/update works.
    let blocked_rs = send(
        &app,
        signed(&admin_token, get_query("restaurantSettings.get", None)),
    )
    .await;
    assert_eq!(
        blocked_rs["error"]["data"]["errorCode"], "MODULE_NOT_ACTIVATED",
        "{blocked_rs}"
    );
    let mut enable_req = command(
        &admin_token,
        "modules.setActive",
        &json!({ "moduleId": "dine-in", "enabled": true }),
        40,
    );
    enable_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let enable_dine_in = send(&app, enable_req).await;
    assert_eq!(
        enable_dine_in["result"]["data"]["enabled"], true,
        "{enable_dine_in}"
    );

    let rs_get = send(
        &app,
        signed(&admin_token, get_query("restaurantSettings.get", None)),
    )
    .await;
    assert_eq!(rs_get["result"]["data"]["serviceChargeRate"], 0.0);
    assert_eq!(rs_get["result"]["data"]["maxRate"], 30.0);

    let rs_upd = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "restaurantSettings.update",
                &json!({ "serviceChargeRate": 10.5 }),
            ),
        ),
    )
    .await;
    assert_eq!(rs_upd["result"]["data"]["serviceChargeRate"], 10.5);

    // 6. logos: rejects javascript: URL, creates valid logo, propagates update to assigned company,
    //    blocks delete while assigned, deletes after unassign.
    let bad_logo = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "logos.create",
                &json!({ "name": "XSS", "imageUrl": "javascript:alert(1)" }),
            ),
        ),
    )
    .await;
    assert_eq!(bad_logo["error"]["data"]["code"], "BAD_REQUEST");

    let created_logo = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "logos.create",
                &json!({ "name": "Principal", "imageUrl": "https://cdn.example.com/logo.png" }),
            ),
        ),
    )
    .await;
    let logo_id = created_logo["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let set_comp_logo = send(
        &app,
        signed(
            &admin_token,
            post_mutation("companies.setLogo", &json!({ "logoId": logo_id })),
        ),
    )
    .await;
    assert_eq!(set_comp_logo["result"]["data"]["logoId"], logo_id);

    let updated_logo = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "logos.update",
                &json!({ "id": logo_id, "imageUrl": "https://cdn.example.com/logo-v2.png" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        updated_logo["result"]["data"]["imageUrl"],
        "https://cdn.example.com/logo-v2.png"
    );

    let company_now = send(
        &app,
        signed(&admin_token, get_query("companies.getCurrent", None)),
    )
    .await;
    assert_eq!(
        company_now["result"]["data"]["logoUrl"],
        "https://cdn.example.com/logo-v2.png"
    );

    let blocked_del = send(
        &app,
        signed(
            &admin_token,
            post_mutation("logos.delete", &json!({ "id": logo_id })),
        ),
    )
    .await;
    assert_eq!(blocked_del["error"]["data"]["code"], "BAD_REQUEST");

    let _ = send(
        &app,
        signed(
            &admin_token,
            post_mutation("companies.setLogo", &json!({ "logoId": null })),
        ),
    )
    .await;
    let deleted_logo = send(
        &app,
        signed(
            &admin_token,
            post_mutation("logos.delete", &json!({ "id": logo_id })),
        ),
    )
    .await;
    assert_eq!(deleted_logo["result"]["data"]["success"], true);

    // 7. providers category assignments: replace (with dedup) -> list -> replace diff -> clear.
    let rep1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "providers.replaceCategoryAssignments",
                &json!({ "providerId": "prov1", "categoryIds": ["cat1", "cat2", "cat1"] }),
            ),
        ),
    )
    .await;
    assert_eq!(
        rep1["result"]["data"]["categoryIds"],
        json!(["cat1", "cat2"])
    );

    let listed = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "providers.listCategoryAssignments",
                Some(&json!({ "providerId": "prov1" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        listed["result"]["data"]["items"][0]["name"], "Abarrotes",
        "must be ordered by category name ASC: {listed}"
    );
    assert_eq!(
        listed["result"]["data"]["categoryIds"],
        json!(["cat2", "cat1"])
    );

    // Verify audit chain integrity after module toggle.
    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
    // The toggle, after the entry that the first start writes for each business.
    assert_eq!(chain["result"]["data"]["checkedCount"], 2, "{chain}");
}

#[tokio::test]
async fn restaurant_tables_serials_transfer_destinations_and_data_retention_contract() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-paired-s1', 't', 'hub_client', 'Paired S1', 'u', 'u', 1, 's', '2026-01-01', '2026-01-01');
         INSERT INTO products (id, tenant_id, name, sku, price, cost,
                               tracks_stock, tracks_lots, tracks_serials, catalog_type, is_active)
         VALUES ('p-ser', 't', 'Router Pro', 'RTR-1', 150000, 90000, 1, 0, 1, 'standard', 1);
         INSERT INTO sync_outbox (id, tenant_id, status, entity_type, entity_id, operation,
                                  conflict_policy, payload, payload_version, attempts, priority,
                                  created_at, updated_at)
         VALUES ('so-old', 't', 'synced', 'products', 'p', 'update', 'auto_lww', '{}', 4, 0, 0,
                 '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z');",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let paired_cashier_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "u@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-paired-s1".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // 1. restaurantTables gated behind dine-in -> enable dine-in -> CRUD + paired-site guard.
    let blocked_tables = send(
        &app,
        signed(
            &admin_token,
            get_query("restaurantTables.list", Some(&json!({ "siteId": "s" }))),
        ),
    )
    .await;
    assert_eq!(
        blocked_tables["error"]["data"]["errorCode"],
        "MODULE_NOT_ACTIVATED"
    );

    let mut enable_req = command(
        &admin_token,
        "modules.setActive",
        &json!({ "moduleId": "dine-in", "enabled": true }),
        50,
    );
    enable_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let enabled = send(&app, enable_req).await;
    assert_eq!(enabled["result"]["data"]["enabled"], true, "{enabled}");

    let t1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "restaurantTables.create",
                &json!({ "siteId": "s", "name": "Mesa 1", "seatCount": 4, "area": "Terraza" }),
            ),
        ),
    )
    .await;
    let t1_id = t1["result"]["data"]["id"].as_str().unwrap().to_string();
    let t2 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "restaurantTables.create",
                &json!({ "siteId": "s2", "name": "Mesa S2", "seatCount": 2 }),
            ),
        ),
    )
    .await;
    let t2_id = t2["result"]["data"]["id"].as_str().unwrap().to_string();

    // Paired cashier on site 's' cannot read table on site 's2'.
    let mut foreign_table_req = signed(
        &paired_cashier_token,
        get_query("restaurantTables.getById", Some(&json!({ "id": t2_id }))),
    );
    foreign_table_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let foreign_res = send(&app, foreign_table_req).await;
    assert_eq!(
        foreign_res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{foreign_res}"
    );

    // Duplicate active name -> CONFLICT; update + archive idempotent.
    let dup = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "restaurantTables.create",
                &json!({ "siteId": "s", "name": "Mesa 1" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        dup["error"]["data"]["errorCode"],
        "RESTAURANT_TABLE_NAME_DUPLICATE"
    );

    let summary = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "restaurantTables.listSummary",
                Some(&json!({ "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(summary["result"]["data"]["totalItems"], 1, "{summary}");
    assert_eq!(summary["result"]["data"]["items"][0]["state"], "free");

    let arch1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation("restaurantTables.archive", &json!({ "id": t1_id })),
        ),
    )
    .await;
    assert_eq!(arch1["result"]["data"]["isActive"], false);
    let arch2 = send(
        &app,
        signed(
            &admin_token,
            post_mutation("restaurantTables.archive", &json!({ "id": t1_id })),
        ),
    )
    .await;
    assert_eq!(arch2["result"]["data"]["isActive"], false);

    // 2. productSerials: strict ISO date rejection, receive, cashier cost masking, lookup.
    let tracked = send(
        &app,
        signed(
            &admin_token,
            get_query("productSerials.hasTrackedProducts", None),
        ),
    )
    .await;
    assert_eq!(tracked["result"]["data"]["hasTrackedProducts"], true);

    let bad_date = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "productSerials.receive",
                &json!({
                    "siteId": "s",
                    "productId": "p-ser",
                    "serialNumbers": ["sn-001"],
                    "unitCost": 90000,
                    "warrantyExpiresAt": "2026-02-30"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(bad_date["error"]["data"]["code"], "BAD_REQUEST");

    let rec = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "productSerials.receive",
                &json!({
                    "siteId": "s",
                    "productId": "p-ser",
                    "serialNumbers": ["sn-001", "sn-002"],
                    "unitCost": 90000,
                    "warrantyExpiresAt": "2027-12-31"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(rec["result"]["data"]["count"], 2, "{rec}");
    assert_eq!(rec["result"]["data"]["items"][0]["serialNumber"], "SN-001");

    let mut cashier_list_req = signed(
        &paired_cashier_token,
        get_query(
            "productSerials.list",
            Some(&json!({ "siteId": "s", "productId": "p-ser", "sellableOnly": true })),
        ),
    );
    cashier_list_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let cashier_list = send(&app, cashier_list_req).await;
    assert_eq!(
        cashier_list["result"]["data"]["items"][0]["unitCost"],
        Value::Null,
        "cashier must not see serial unitCost: {cashier_list}"
    );

    let lookup = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "productSerials.lookup",
                Some(&json!({ "serialNumber": "sn-001" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        lookup["result"]["data"]["items"][0]["productSku"], "RTR-1",
        "{lookup}"
    );

    // 3. transferDestinations: set, duplicate check, reorder, forCharge, remove.
    let set1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "transferDestinations.set",
                &json!({
                    "siteId": "s",
                    "kind": "nequi",
                    "account": "+57 300 123 4567",
                    "holderName": "Tienda Test"
                }),
            ),
        ),
    )
    .await;
    let d1_id = set1["result"]["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(set1["result"]["data"][0]["account"], "3001234567");

    let set2 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "transferDestinations.set",
                &json!({
                    "siteId": "s",
                    "kind": "bank_account",
                    "account": "1234567890",
                    "bankName": "Bancolombia",
                    "accountType": "savings"
                }),
            ),
        ),
    )
    .await;
    let d2_id = set2["result"]["data"][1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let reordered = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "transferDestinations.reorder",
                &json!({ "siteId": "s", "ids": [d2_id, d1_id] }),
            ),
        ),
    )
    .await;
    assert_eq!(reordered["result"]["data"][0]["id"], d2_id);

    let charge = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "transferDestinations.forCharge",
                Some(&json!({ "siteId": "s", "amount": 25000, "locale": "es" })),
            ),
        ),
    )
    .await;
    assert_eq!(charge["result"]["data"]["autoConfirm"], false, "{charge}");
    assert_eq!(
        charge["result"]["data"]["destinations"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        charge["result"]["data"]["destinations"][0]["qr"]["amountIncluded"],
        true
    );

    let removed = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "transferDestinations.remove",
                &json!({ "siteId": "s", "id": d2_id }),
            ),
        ),
    )
    .await;
    assert_eq!(removed["result"]["data"].as_array().unwrap().len(), 1);
    assert_eq!(removed["result"]["data"][0]["position"], 0);

    // 4. dataRetention: get, preview (sees so-old), update (validates privacy >= op), runNow.
    let bad_ret = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "dataRetention.update",
                &json!({
                    "operationalAuditDays": 500,
                    "privacyAuditDays": 400,
                    "aiAuditDays": 90,
                    "syncedOutboxDays": 14
                }),
            ),
        ),
    )
    .await;
    assert_eq!(bad_ret["error"]["data"]["code"], "BAD_REQUEST");

    let upd_ret = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "dataRetention.update",
                &json!({
                    "operationalAuditDays": 400,
                    "privacyAuditDays": 500,
                    "aiAuditDays": 90,
                    "syncedOutboxDays": 14
                }),
            ),
        ),
    )
    .await;
    assert_eq!(upd_ret["result"]["data"]["policy"]["syncedOutboxDays"], 14);

    let prev_ret = send(
        &app,
        signed(&admin_token, get_query("dataRetention.preview", None)),
    )
    .await;
    assert_eq!(
        prev_ret["result"]["data"]["syncedOutboxRows"]["count"], 1,
        "{prev_ret}"
    );

    let sweep = send(
        &app,
        signed(
            &admin_token,
            post_mutation("dataRetention.runNow", &json!({})),
        ),
    )
    .await;
    assert_eq!(
        sweep["result"]["data"]["deleted"]["syncedOutboxRows"], 1,
        "{sweep}"
    );

    // Audit chain intact across all 4 namespaces!
    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn fiscal_numbering_delivery_orders_and_reservations_contract() {
    let shop = Shop::new(
        "INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01');
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs1', 't', 's', 'm', 'R1', 50000, 52000, '[]');
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status)
         VALUES ('sale-del', 't', 'cs1', 'V-DEL-1', 'completed', 'm', 2000, 0, 0, 2000, 'COP', 'cash', 'paid');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot)
         VALUES ('si-del', 'sale-del', 'p', 'un', 1, 2, 1000, 0, 'iva', 0, 400, 2000, 1);",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let admin_cmd = |path: &str, input: &Value, idx: u8| {
        let mut req = command(&admin_token, path, input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    // Enable dine-in & delivery modules.
    for (idx, module_id) in [(60u8, "dine-in"), (61u8, "delivery")] {
        let res = send(
            &app,
            admin_cmd(
                "modules.setActive",
                &json!({ "moduleId": module_id, "enabled": true }),
                idx,
            ),
        )
        .await;
        assert_eq!(res["result"]["data"]["enabled"], true, "{res}");
    }

    // 1. fiscalNumbering: create active DEE + scheduled DEE -> overlap rejected -> activate -> retire -> remove.
    let fn1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "fiscalNumbering.create",
                &json!({
                    "siteId": "s",
                    "kind": "DEE",
                    "resolutionNumber": "18760000001",
                    "resolutionDate": "2026-01-01",
                    "prefix": "POS",
                    "fromNumber": 1,
                    "toNumber": 500,
                    "validFrom": "2026-01-01",
                    "validUntil": "2027-12-31",
                    "environment": "habilitacion"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(fn1["result"]["data"]["status"], "active", "{fn1}");
    let fn1_id = fn1["result"]["data"]["id"].as_str().unwrap().to_string();

    let fn_overlap = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "fiscalNumbering.create",
                &json!({
                    "siteId": "s",
                    "kind": "DEE",
                    "resolutionNumber": "18760000002",
                    "resolutionDate": "2026-01-01",
                    "prefix": "POS",
                    "fromNumber": 450,
                    "toNumber": 600,
                    "validFrom": "2026-01-01",
                    "validUntil": "2027-12-31",
                    "environment": "habilitacion"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        fn_overlap["error"]["data"]["errorCode"],
        "FISCAL_NUMBERING_RANGE_OVERLAP"
    );

    let fn2 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "fiscalNumbering.create",
                &json!({
                    "siteId": "s",
                    "kind": "DEE",
                    "resolutionNumber": "18760000003",
                    "resolutionDate": "2026-01-01",
                    "prefix": "POS",
                    "fromNumber": 501,
                    "toNumber": 1000,
                    "validFrom": "2026-01-01",
                    "validUntil": "2027-12-31",
                    "environment": "habilitacion"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(fn2["result"]["data"]["status"], "scheduled", "{fn2}");
    let fn2_id = fn2["result"]["data"]["id"].as_str().unwrap().to_string();

    let usage = send(
        &app,
        signed(
            &admin_token,
            get_query("fiscalNumbering.usage", Some(&json!({}))),
        ),
    )
    .await;
    assert_eq!(usage["result"]["data"][0]["hasScheduledSuccessor"], false);

    let act = send(
        &app,
        signed(
            &admin_token,
            post_mutation("fiscalNumbering.activate", &json!({ "id": fn2_id })),
        ),
    )
    .await;
    assert_eq!(act["result"]["data"]["status"], "active", "{act}");

    let ret = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "fiscalNumbering.retire",
                &json!({ "id": fn2_id, "reason": "Reemplazo de prueba" }),
            ),
        ),
    )
    .await;
    assert_eq!(ret["result"]["data"]["status"], "retired", "{ret}");

    let rem = send(
        &app,
        signed(
            &admin_token,
            post_mutation("fiscalNumbering.remove", &json!({ "id": fn1_id })),
        ),
    )
    .await;
    assert_eq!(rem["result"]["data"]["id"], fn1_id);

    // 2. deliveryOrders: saleOptions -> createFromSale (idempotent replay) -> advance -> counts + get.
    let opts = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "deliveryOrders.saleOptions",
                Some(&json!({ "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(opts["result"]["data"][0]["id"], "sale-del", "{opts}");

    let del_in = json!({
        "siteId": "s",
        "saleId": "sale-del",
        "customerName": "Ana Gomez",
        "address": "Calle 10 # 5-20"
    });
    let del1 = send(
        &app,
        admin_cmd("deliveryOrders.createFromSale", &del_in, 62),
    )
    .await;
    assert_eq!(del1["result"]["data"]["status"], "accepted", "{del1}");
    let del_id = del1["result"]["data"]["id"].as_str().unwrap().to_string();
    let del1_replay = send(
        &app,
        admin_cmd("deliveryOrders.createFromSale", &del_in, 62),
    )
    .await;
    assert_eq!(del1_replay["result"]["data"]["id"], del_id);

    let adv1 = send(
        &app,
        admin_cmd(
            "deliveryOrders.advance",
            &json!({
                "siteId": "s",
                "id": del_id,
                "expectedVersion": 1,
                "toStatus": "preparing"
            }),
            63,
        ),
    )
    .await;
    assert_eq!(adv1["result"]["data"]["status"], "preparing", "{adv1}");

    let counts = send(
        &app,
        signed(
            &admin_token,
            get_query("deliveryOrders.counts", Some(&json!({ "siteId": "s" }))),
        ),
    )
    .await;
    assert_eq!(counts["result"]["data"]["preparing"], 1, "{counts}");

    // 3. reservations: create table -> create reservation -> update -> advance(arrived) -> get + list.
    let tbl = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "restaurantTables.create",
                &json!({ "siteId": "s", "name": "Mesa Res", "seatCount": 4 }),
            ),
        ),
    )
    .await;
    let tbl_id = tbl["result"]["data"]["id"].as_str().unwrap().to_string();

    let res_in = json!({
        "siteId": "s",
        "tableId": tbl_id,
        "guestName": "Carlos Perez",
        "partySize": 3,
        "startsAt": "2099-01-01T19:00:00.000Z",
        "endsAt": "2099-01-01T21:00:00.000Z"
    });
    let r1 = send(&app, admin_cmd("reservations.create", &res_in, 64)).await;
    assert_eq!(r1["result"]["data"]["status"], "booked", "{r1}");
    let res_id = r1["result"]["data"]["id"].as_str().unwrap().to_string();

    let r_upd = send(
        &app,
        admin_cmd(
            "reservations.update",
            &json!({
                "siteId": "s",
                "id": res_id,
                "expectedVersion": 1,
                "tableId": tbl_id,
                "guestName": "Carlos Perez",
                "partySize": 4,
                "startsAt": "2099-01-01T19:00:00.000Z",
                "endsAt": "2099-01-01T21:00:00.000Z"
            }),
            65,
        ),
    )
    .await;
    assert_eq!(r_upd["result"]["data"]["version"], 2, "{r_upd}");

    let r_arr = send(
        &app,
        admin_cmd(
            "reservations.advance",
            &json!({
                "siteId": "s",
                "id": res_id,
                "expectedVersion": 2,
                "toStatus": "arrived"
            }),
            66,
        ),
    )
    .await;
    assert_eq!(r_arr["result"]["data"]["status"], "arrived", "{r_arr}");

    let r_detail = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "reservations.get",
                Some(&json!({ "siteId": "s", "id": res_id })),
            ),
        ),
    )
    .await;
    assert_eq!(
        r_detail["result"]["data"]["events"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "{r_detail}"
    );

    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn sales_drafts_returns_valuation_and_handoff_invariants_regression() {
    let shop = Shop::new(
        "UPDATE tenants SET settings = '{\"cashClose\":{\"cashRoundingStep\":25}}' WHERE id = 't';
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-u2', 't', 'web', 'Cashier 2 Till', 'u', 'u', 1, NULL, '2026-01-01', '2026-01-01');
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs-admin', 't', 's', 'm', 'R-ADMIN', 50000, 50000, '[]');
         INSERT INTO products (id, tenant_id, name, sku, price, initial_cost, cost,
                               inventory_value_cents, cogs_value_cents, valuation_quantity, valuation_version)
         VALUES ('p-neg', 't', 'Backorder', 'P-NEG', 1000, 10, 10, -1000, -1000, -1, 1);
         INSERT INTO products (id, tenant_id, name, sku, price, catalog_type)
         VALUES ('p-vp', 't', 'Matrix Parent', 'P-VP', 1000, 'variant_parent');
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
         VALUES ('b-neg', 't', 's', 'p-neg', -1);

         -- 1. Draft with header discount (must fall back to Fastify for sale_discount approval)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-hdr-disc', 't', 'cs', 'V-D1', 'draft', 'u', 'u', 'd',
                 1000, 0, 100, 900, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot, catalog_unit_price1, catalog_unit_price2, catalog_unit_price3)
         VALUES ('si-d1', 'd-hdr-disc', 'p', 'un', 1, 1, 1000, 0, 0, 'iva', 0, 500, 1000, 1, 1000, 1000, 1000);

         -- 2. Draft with line-item discount (must fall back to Fastify)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-line-disc', 't', 'cs', 'V-D2', 'draft', 'u', 'u', 'd',
                 900, 0, 0, 900, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot, catalog_unit_price1, catalog_unit_price2, catalog_unit_price3)
         VALUES ('si-d2', 'd-line-disc', 'p', 'un', 1, 1, 1000, 100, 0, 'iva', 0, 500, 900, 1, 1000, 1000, 1000);

         -- 3. Draft for invalid cashRoundingStep=25 test (subtotal 1013 must stay 1013, not 1025)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-round', 't', 'cs', 'V-D3', 'draft', 'u', 'u', 'd',
                 1013, 0, 0, 1013, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot, catalog_unit_price1, catalog_unit_price2, catalog_unit_price3)
         VALUES ('si-d3', 'd-round', 'p', 'un', 1, 1, 1013, 0, 0, 'iva', 0, 500, 1013, 1, 1013, 1013, 1013);

         -- 4. Draft for split payment with amountReceived > total (must compute change=200)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-split', 't', 'cs', 'V-D4', 'draft', 'u', 'u', 'd',
                 1000, 0, 0, 1000, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot, catalog_unit_price1, catalog_unit_price2, catalog_unit_price3)
         VALUES ('si-d4', 'd-split', 'p', 'un', 1, 1, 1000, 0, 0, 'iva', 0, 500, 1000, 1, 1000, 1000, 1000);

         -- 5. Draft whose product was converted to variant_parent (discardDraft must reject)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-vp', 't', 'cs', 'V-D5', 'draft', 'u', 'u', 'd',
                 1000, 0, 0, 1000, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, discount, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot)
         VALUES ('si-d5', 'd-vp', 'p-vp', 'un', 1, 1, 1000, 0, 0, 'iva', 0, 500, 1000, 1);

         -- 6. Completed sale with backordered product whose frozen cost causes non-zero value at qty=0
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status, sync_version, updated_at)
         VALUES ('sale-neg', 't', 'cs', 'V-NEG', 'completed', 'u',
                 1000, 0, 0, 1000, 'COP', 'cash', 'paid', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 inventory_cost_cents, cogs_cost_cents, total, tracks_stock_snapshot)
         VALUES ('si-neg', 'sale-neg', 'p-neg', 'un', 1, 1, 1000, 0, 'iva', 0, 12, 1200, 1200, 1000, 1);

         -- 7. Completed cash sale for returnSale sync_outbox sessionId assertion
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status, sync_version, updated_at)
         VALUES ('sale-ret', 't', 'cs', 'V-RET', 'completed', 'u',
                 2000, 0, 0, 2000, 'COP', 'cash', 'paid', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot)
         VALUES ('si-ret', 'sale-ret', 'p', 'un', 1, 2, 1000, 0, 'iva', 0, 500, 2000, 1);

         -- 8. Completed legacy partial-payment sale (total 1000, tender 400 -> must fallback before reserve)
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status, sync_version, updated_at)
         VALUES ('sale-partial', 't', 'cs', 'V-PART', 'completed', 'u',
                 1000, 0, 0, 1000, 'COP', 'cash', 'partial', 1, '2026-01-01T00:00:00.000Z');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, tax_rate, tax_kind, tax_amount, cost_at_sale,
                                 total, tracks_stock_snapshot)
         VALUES ('si-part', 'sale-partial', 'p', 'un', 1, 1, 1000, 0, 'iva', 0, 500, 1000, 1);
         INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, created_at)
         VALUES ('sp-part', 't', 'sale-partial', 'cash', 400, '2026-01-01T00:00:00.000Z');

         -- 9. Pending-payment sale on cash session 'cs' so startHandoff emits pending_warning
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status)
         VALUES ('sale-pend', 't', 'cs', 'V-PEND', 'completed', 'u',
                 500, 0, 0, 500, 'COP', 'cash', 'pending');

         -- 10. Restaurant table for suspend_retail_sale_tx in-tx fallback test
         INSERT INTO restaurant_tables (id, tenant_id, site_id, name, is_active, created_at, updated_at)
         VALUES ('tbl-1', 't', 's', 'T1', 1, '2026-01-01', '2026-01-01');
         INSERT INTO sales (id, tenant_id, cash_session_id, table_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status, sync_version, updated_at)
         VALUES ('d-table', 't', 'cs', 'tbl-1', 'V-TBL', 'draft', 'u', 'u', 'd',
                 1000, 0, 0, 1000, 'COP', 'cash', 'pending', 1, '2026-01-01T00:00:00.000Z');",
    );
    let app = shop.router();
    let cashier_token = login_on_seeded_device(&app).await;
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let admin_cmd = |path: &str, input: &Value, idx: u8| {
        let mut req = command(&admin_token, path, input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    // 1 & 2. Discounted drafts MUST delegate to Fastify (not complete in Rust).
    for (idx, sale_id) in [(80u8, "d-hdr-disc"), (81u8, "d-line-disc")] {
        let res = send(
            &app,
            command(
                &cashier_token,
                "sales.completeDraft",
                &json!({ "saleId": sale_id, "paymentMethod": "cash", "amountReceived": 900 }),
                idx,
            ),
        )
        .await;
        assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{res}");
        assert!(
            res["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("No procedure found"),
            "expected Fastify delegation for discounted draft {sale_id}, got: {res}"
        );
    }

    // 3. Invalid cashRoundingStep (25) must be ignored -> total remains 1013 with 0 rounding_adjustment.
    let rounded = send(
        &app,
        command(
            &cashier_token,
            "sales.completeDraft",
            &json!({ "saleId": "d-round", "paymentMethod": "cash", "amountReceived": 1013 }),
            82,
        ),
    )
    .await;
    assert_eq!(rounded["result"]["data"]["total"], 1013.0, "{rounded}");
    assert_eq!(
        rounded["result"]["data"]["roundingAdjustment"], 0.0,
        "{rounded}"
    );

    // 4. Split payments with amountReceived > total must return computed change.
    let split = send(
        &app,
        command(
            &cashier_token,
            "sales.completeDraft",
            &json!({
                "saleId": "d-split",
                "paymentMethod": "cash",
                "amountReceived": 1200,
                "payments": [
                    { "method": "cash", "amount": 500 },
                    { "method": "card", "amount": 500 }
                ]
            }),
            83,
        ),
    )
    .await;
    assert_eq!(split["result"]["data"]["change"], 200.0, "{split}");

    // 5. Discarding a draft whose product became variant_parent must return PRODUCT_VARIANT_PARENT_NOT_SELLABLE.
    let vp_discard = send(
        &app,
        command(
            &cashier_token,
            "sales.discardDraft",
            &json!({ "saleId": "d-vp", "reason": "test" }),
            84,
        ),
    )
    .await;
    assert_eq!(
        vp_discard["error"]["data"]["errorCode"], "PRODUCT_VARIANT_PARENT_NOT_SELLABLE",
        "{vp_discard}"
    );

    // 6. Returning a sale that brings valuation_quantity to 0 with non-zero carrying value must fail with INVENTORY_VALUE_CHANGED.
    let neg_ret = send(
        &app,
        admin_cmd(
            "sales.returnSale",
            &json!({
                "id": "sale-neg",
                "reason": "backorder mismatch",
                "items": [{ "saleItemId": "si-neg", "quantity": 1 }]
            }),
            85,
        ),
    )
    .await;
    assert_eq!(neg_ret["error"]["data"]["code"], "CONFLICT", "{neg_ret}");
    assert_eq!(
        neg_ret["error"]["data"]["errorCode"], "INVENTORY_VALUE_CHANGED",
        "{neg_ret}"
    );

    // 7. Native cash return writes sync_outbox cashMovement with "sessionId" (not "cashSessionId").
    let ok_ret = send(
        &app,
        admin_cmd(
            "sales.returnSale",
            &json!({
                "id": "sale-ret",
                "reason": "customer returned 1",
                "items": [{ "saleItemId": "si-ret", "quantity": 1 }]
            }),
            86,
        ),
    )
    .await;
    assert!(ok_ret["result"]["data"]["returnId"].is_string(), "{ok_ret}");
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        let outbox_json: String = conn
            .query_row(
                "SELECT payload FROM sync_outbox WHERE entity_type = 'sale_returns' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&outbox_json).unwrap();
        assert_eq!(payload["cashMovement"]["sessionId"], "cs", "{payload}");
        assert!(payload["cashMovement"].get("cashSessionId").is_none());
    }

    // 8. Legacy partial-payment return delegates BEFORE reserving idempotency -> 0 operation_errors rows.
    let partial_ret = send(
        &app,
        admin_cmd(
            "sales.returnSale",
            &json!({
                "id": "sale-partial",
                "reason": "partial",
                "items": [{ "saleItemId": "si-part", "quantity": 1 }]
            }),
            87,
        ),
    )
    .await;
    assert_eq!(
        partial_ret["error"]["data"]["code"], "NOT_FOUND",
        "{partial_ret}"
    );
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        let err_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM operation_errors WHERE operation_event_id IN (SELECT id FROM operation_events WHERE operation_id = '00000000-0000-4000-8000-000000000087')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(err_count, 0, "fallback must not pollute operation_errors");
    }

    // 9. Multi-site returnSale preserves SITE_HEADER_REQUIRED and SITE_INVALID instead of CASH_SESSION_SITE_REQUIRED.
    let mut no_site_req = signed(
        &admin_token,
        post_mutation(
            "sales.returnSale",
            &json!({ "id": "sale-ret", "reason": "r" }),
        ),
    );
    no_site_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let no_site_res = send(&app, no_site_req).await;
    assert_eq!(
        no_site_res["error"]["data"]["errorCode"], "SITE_HEADER_REQUIRED",
        "{no_site_res}"
    );
    let mut bad_site_req = signed(
        &admin_token,
        post_mutation(
            "sales.returnSale",
            &json!({ "id": "sale-ret", "reason": "r" }),
        ),
    );
    bad_site_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    bad_site_req
        .headers_mut()
        .insert("x-site-id", "nonexistent-site".parse().unwrap());
    let bad_site_res = send(&app, bad_site_req).await;
    assert_eq!(
        bad_site_res["error"]["data"]["errorCode"], "SITE_INVALID",
        "{bad_site_res}"
    );

    // 10. suspend_retail_sale_tx re-checks eligibility inside BEGIN IMMEDIATE (table_id set -> FallbackRequired).
    {
        let mut conn = Connection::open(&shop.config.db_path).unwrap();
        let guard = pv_db::idempotency::TxIdempotencyGuard {
            device_id: "d",
            identity: pv_db::idempotency::CommandIdentity {
                user_id: "u",
                role: "cashier",
                session_version: 1,
                device_identity_version: 1,
            },
            idempotency_key: "susp-guard-key",
            operation_kind: "sales.suspend",
            reservation_id: "susp-res-id",
            request_hash: "susp-hash",
        };
        let err = pv_db::sales_drafts::suspend_retail_sale_tx(
            &mut conn,
            None,
            "t",
            Some("s"),
            "u",
            "cashier",
            "d-table",
            None,
            "op-susp-table",
            &guard,
        )
        .unwrap_err();
        assert!(
            matches!(err, pv_db::sales_drafts::SalesDraftError::FallbackRequired),
            "expected FallbackRequired for table draft, got: {err:?}"
        );
    }

    // 11. startHandoff & receiveHandoff write operation_events.summary + operation_effects (incl. pending_warning).
    // Close admin's auxiliary session first so admin can receive the handoff cleanly.
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        conn.execute(
            "UPDATE cash_sessions SET status = 'closed', closed_at = '2026-01-01T01:00:00.000Z' WHERE id = 'cs-admin'",
            [],
        )
        .unwrap();
    }
    let start_h = send(
        &app,
        command(
            &cashier_token,
            "cashSessions.startHandoff",
            &json!({ "actualCount": 0, "denominations": [] }),
            88,
        ),
    )
    .await;
    let handoff_id = start_h["result"]["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{start_h}"))
        .to_string();

    let mut recv_req = command(
        &admin_token,
        "cashSessions.receiveHandoff",
        &json!({ "handoffId": handoff_id, "mode": "counted_drawer", "count": 0, "denominations": [] }),
        89,
    );
    recv_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let recv_h = send(&app, recv_req).await;
    assert_eq!(
        recv_h["result"]["data"]["handoff"]["status"], "received",
        "{recv_h}"
    );

    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        let start_summary: Option<String> = conn
            .query_row(
                "SELECT summary FROM operation_events WHERE operation_kind = 'cashSessions.startHandoff' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let summary_val: Value =
            serde_json::from_str(&start_summary.expect("startHandoff summary must be set"))
                .unwrap();
        assert_eq!(summary_val["cashSessionId"], "cs");

        let mut stmt = conn
            .prepare(
                "SELECT oe.kind
                 FROM operation_effects oe
                 INNER JOIN operation_events ev ON ev.id = oe.operation_event_id
                 WHERE ev.operation_kind = ?1",
            )
            .unwrap();
        let start_kinds: Vec<String> = stmt
            .query_map(["cashSessions.startHandoff"], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            start_kinds.contains(&"session_close".to_string()),
            "{start_kinds:?}"
        );
        assert!(
            start_kinds.contains(&"audit_log".to_string()),
            "{start_kinds:?}"
        );
        assert!(
            start_kinds.contains(&"pending_warning".to_string()),
            "{start_kinds:?}"
        );

        let recv_kinds: Vec<String> = stmt
            .query_map(["cashSessions.receiveHandoff"], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            recv_kinds.contains(&"session_open".to_string()),
            "{recv_kinds:?}"
        );
        assert!(
            recv_kinds.contains(&"audit_log".to_string()),
            "{recv_kinds:?}"
        );
    }
}

#[tokio::test]
async fn pos_ops_and_aux_parity_regressions() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name, is_active)
         VALUES ('s-inactive', 't', 'co', 'Closed Site', 0);
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Till', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-u2', 't', 'web', 'Cashier 2 Till', 'u', 'u', 1, NULL, '2026-01-01', '2026-01-01');
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
         VALUES ('cs-admin', 't', 's', 'm', 'R-ADMIN', 50000, 50000, '[]');
         INSERT INTO products (id, tenant_id, name, sku, price, tracks_serials)
         VALUES ('p-ser', 't', 'Phone', 'SER-1', 1000, 1);
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status)
         VALUES ('sale-ext', 't', 'cs', 'V-EXT', 'completed', 'm', 2000, 0, 0, 2000, 'COP', 'cash', 'paid');
         INSERT INTO external_order_connectors (id, tenant_id, site_id, name, adapter, sealed_secret)
         VALUES ('conn-1', 't', 's', 'Sandbox', 'sandbox_v1', 'secret');
         INSERT INTO external_orders (id, tenant_id, site_id, connector_id, external_id, sale_id, status)
         VALUES ('ext-1', 't', 's', 'conn-1', 'R-1', 'sale-ext', 'cancel_requested');
         INSERT INTO whats_new_entries (id, tenant_id, version, title, body, published_at, created_at)
         VALUES ('wn-old', 't', '1.0.0', 'Older', 'old body', datetime('now', '-1 hour'), datetime('now', '-1 hour')),
                ('wn-new', 't', '3.0.0', 'Future', 'new body', datetime('now', '+1 hour'), datetime('now', '+1 hour'));
         INSERT INTO audit_logs (id, tenant_id, actor_id, action, resource_type, resource_id,
                                 content_hash, prev_hash, chain_hash, created_at)
         VALUES ('al-chained-old', 't', 'm', 'sale.create', 'sale', 'sale-ext',
                 'cafebabe', 'genesis', 'deadbeef', '2020-01-01T00:00:00.000Z');
         INSERT INTO sync_outbox (id, tenant_id, entity_type, entity_id, operation, conflict_policy,
                                  payload, payload_version, status, attempts, priority,
                                  created_at, updated_at)
         VALUES ('so-old', 't', 'products', 'p', 'update', 'last_write_wins', '{}', 1, 'synced',
                 0, 0, '2020-01-01T00:00:00.000Z', '2020-01-01T00:00:00.000Z');",
    );
    let app = shop.router();
    let cashier_token = login(&app, "u@t.co").await;
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let admin_cmd = |path: &str, input: &Value, idx: u8| {
        let mut req = command(&admin_token, path, input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    // Enable dine-in & delivery modules.
    for (idx, module_id) in [(90u8, "dine-in"), (91u8, "delivery")] {
        let res = send(
            &app,
            admin_cmd(
                "modules.setActive",
                &json!({ "moduleId": module_id, "enabled": true }),
                idx,
            ),
        )
        .await;
        assert_eq!(res["result"]["data"]["enabled"], true, "{res}");
    }

    // 1. productSerials.{receive,list} must reject deactivated sites with AUTHORITY_SITE_NOT_FOUND + siteId detail.
    let ser_recv = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "productSerials.receive",
                &json!({
                    "siteId": "s-inactive",
                    "productId": "p-ser",
                    "serialNumbers": ["SN-INACT-1"],
                    "unitCost": 500
                }),
            ),
        ),
    )
    .await;
    assert_eq!(ser_recv["error"]["data"]["code"], "NOT_FOUND", "{ser_recv}");
    assert_eq!(
        ser_recv["error"]["data"]["errorCode"], "AUTHORITY_SITE_NOT_FOUND",
        "{ser_recv}"
    );
    assert_eq!(
        ser_recv["error"]["data"]["errorDetails"]["siteId"], "s-inactive",
        "{ser_recv}"
    );

    let ser_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "productSerials.list",
                Some(&json!({ "siteId": "s-inactive", "productId": "p-ser" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        ser_list["error"]["data"]["errorCode"], "AUTHORITY_SITE_NOT_FOUND",
        "{ser_list}"
    );
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        let cnt: i64 = conn
            .query_row("SELECT count(*) FROM product_serials", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cnt, 0);
    }

    // 2. deliveryOrders.createFromSale against non-accepted external_order returns EXTERNAL_ORDER_STATE_INVALID.
    let ext_del = send(
        &app,
        admin_cmd(
            "deliveryOrders.createFromSale",
            &json!({
                "siteId": "s",
                "saleId": "sale-ext",
                "customerName": "Ana",
                "address": "Calle 10"
            }),
            92,
        ),
    )
    .await;
    assert_eq!(ext_del["error"]["data"]["code"], "CONFLICT", "{ext_del}");
    assert_eq!(
        ext_del["error"]["data"]["errorCode"], "EXTERNAL_ORDER_STATE_INVALID",
        "{ext_del}"
    );

    // 3. Missing siteId on deliveryOrders.list and reservations.list returns NOT_FOUND with errorCode null/absent.
    let del_missing = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "deliveryOrders.list",
                Some(&json!({ "siteId": "no-such-site" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        del_missing["error"]["data"]["code"], "NOT_FOUND",
        "{del_missing}"
    );
    assert!(
        del_missing["error"]["data"]["errorCode"].is_null(),
        "{del_missing}"
    );

    let res_missing = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "reservations.list",
                Some(&json!({
                    "siteId": "no-such-site",
                    "from": "2026-01-01T00:00:00.000Z",
                    "to": "2026-01-02T00:00:00.000Z"
                })),
            ),
        ),
    )
    .await;
    assert_eq!(
        res_missing["error"]["data"]["code"], "NOT_FOUND",
        "{res_missing}"
    );
    assert!(
        res_missing["error"]["data"]["errorCode"].is_null(),
        "{res_missing}"
    );

    // 4. providers.{create,update,delete}: role guard runs BEFORE input validation + strict email + UTF-16 len + non-null optionals.
    for (path, body) in [
        ("providers.create", json!({ "name": "" })),
        ("providers.update", json!({ "id": "", "version": -1 })),
        ("providers.delete", json!({ "id": "" })),
    ] {
        let res = send(&app, signed(&cashier_token, post_mutation(path, &body))).await;
        assert_eq!(
            res["error"]["data"]["code"], "FORBIDDEN",
            "{path} must check admin role before input validation: {res}"
        );
    }
    for bad_email in [
        "a@b..c",
        "user@domain.c",
        "bad..local@example.com",
        "<script>@x.y",
    ] {
        let res = send(
            &app,
            signed(
                &admin_token,
                post_mutation(
                    "providers.create",
                    &json!({ "name": "Valid", "email": bad_email }),
                ),
            ),
        )
        .await;
        assert_eq!(
            res["error"]["data"]["code"], "BAD_REQUEST",
            "expected malformed email {bad_email} to fail: {res}"
        );
    }
    let emoji_200 = "😀".repeat(200);
    let emoji_res = send(
        &app,
        signed(
            &admin_token,
            post_mutation("providers.create", &json!({ "name": emoji_200 })),
        ),
    )
    .await;
    assert_eq!(
        emoji_res["error"]["data"]["code"], "BAD_REQUEST",
        "{emoji_res}"
    );

    // 5. Explicit JSON null on non-nullable .optional() fields rejected with BAD_REQUEST.
    for (path, body) in [
        (
            "providers.create",
            json!({ "name": "NullField", "taxId": null }),
        ),
        (
            "transferDestinations.set",
            json!({ "siteId": "s", "id": null, "kind": "nequi", "account": "3001234567" }),
        ),
        ("logos.update", json!({ "id": "l1", "name": null })),
        (
            "restaurantSettings.update",
            json!({ "serviceChargeRate": null }),
        ),
        (
            "restaurantTables.update",
            json!({ "id": "t1", "name": null }),
        ),
    ] {
        let res = send(&app, signed(&admin_token, post_mutation(path, &body))).await;
        assert_eq!(
            res["error"]["data"]["code"], "BAD_REQUEST",
            "{path} must reject explicit null on non-nullable optional field: {res}"
        );
    }

    // 6. whatsNew.publish writes SQLite datetime('now') format so same-day ordering aligns with TS rows.
    let wn_pub = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "whatsNew.publish",
                &json!({ "version": "2.0.0", "title": "Middle", "body": "mid body" }),
            ),
        ),
    )
    .await;
    assert!(wn_pub["result"]["data"]["id"].is_string(), "{wn_pub}");
    let wn_list = send(
        &app,
        signed(&admin_token, get_query("whatsNew.listUnseen", None)),
    )
    .await;
    let items = wn_list["result"]["data"].as_array().unwrap();
    let titles: Vec<&str> = items.iter().map(|v| v["title"].as_str().unwrap()).collect();
    assert_eq!(titles, vec!["Future", "Middle", "Older"], "{wn_list}");
    assert!(
        !items[1]["publishedAt"].as_str().unwrap().contains('T'),
        "publishedAt must match SQLite datetime('now') format: {}",
        items[1]["publishedAt"]
    );

    // 7. dataRetention.runNow fails closed on an untrusted/broken expired audit chain and rolls back all deletes.
    let ret_run = send(
        &app,
        signed(
            &admin_token,
            post_mutation("dataRetention.runNow", &json!({})),
        ),
    )
    .await;
    assert_eq!(
        ret_run["error"]["data"]["code"], "INTERNAL_SERVER_ERROR",
        "{ret_run}"
    );
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        let audit_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM audit_logs WHERE id = 'al-chained-old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let outbox_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM sync_outbox WHERE id = 'so-old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit_cnt, 1);
        assert_eq!(outbox_cnt, 1);
    }

    // 8. restaurantTables.listSummary fails closed with TENANT_TIMEZONE_INVALID on invalid timezone.
    {
        let conn = Connection::open(&shop.config.db_path).unwrap();
        conn.execute(
            "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
             VALUES ('t', 'CO', 'Invalid/Zone')
             ON CONFLICT(tenant_id) DO UPDATE SET timezone_override = 'Invalid/Zone'",
            [],
        )
        .unwrap();
    }
    let bad_tz = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "restaurantTables.listSummary",
                Some(&json!({ "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        bad_tz["error"]["data"]["code"], "PRECONDITION_FAILED",
        "{bad_tz}"
    );
    assert_eq!(
        bad_tz["error"]["data"]["errorCode"], "TENANT_TIMEZONE_INVALID",
        "{bad_tz}"
    );
}

#[tokio::test]
async fn split_cash_sales_hold_the_received_amount_to_the_payable_unit() {
    let shop = Shop::new(
        "INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                            resumed_by, resumed_device_id, subtotal, tax_amount, discount_amount,
                            total, currency_code, payment_method, payment_status)
         VALUES ('draft', 't', 'cs', 'D-1', 'draft', 'u', 'u', 'd', 1000, 0, 0, 1000, 'COP', 'cash', 'pending');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                 unit_price, catalog_unit_price1, catalog_unit_price2,
                                 catalog_unit_price3, tax_rate, tax_kind, tax_amount,
                                 cost_at_sale, total, tracks_stock_snapshot)
         VALUES ('si', 'draft', 'p', 'un', 1, 1, 1000, 1000, 1000, 1000, 0, 'iva', 0, 500, 1000, 1);",
    );
    let app = shop.router();
    let token = login_on_seeded_device(&app).await;
    let paid = |received: f64| {
        json!({
            "paymentMethod": "cash",
            "amountReceived": received,
            "payments": [{ "method": "cash", "amount": 1000 }]
        })
    };
    let item = json!({ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000 });
    for (idx, path, field, value) in [
        (10, "sales.completeDraft", "saleId", json!("draft")),
        (20, "sales.create", "items", json!([item])),
    ] {
        let mut input = paid(1000.5);
        input[field] = value.clone();
        let refused = send(&app, command(&token, path, &input, idx)).await;
        assert_eq!(
            refused["error"]["data"]["errorCode"], "SALE_TENDER_NOT_PAYABLE_UNIT",
            "{path}: {refused}"
        );

        let mut input = paid(1200.0);
        input[field] = value;
        let sold = send(&app, command(&token, path, &input, idx + 1)).await;
        assert_eq!(sold["result"]["data"]["change"], 200.0, "{path}: {sold}");
    }
}

/// Runs each sale command on its own shop with `last_write` added to its transaction, then
/// undoes that write and retries. Yields the shop and both responses.
async fn each_sale_command_with(last_write: &str) -> Vec<(&'static str, Shop, Value, Value)> {
    let mut runs = Vec::new();
    for (path, input) in [
        (
            "sales.returnSale",
            json!({ "id": "sold", "reason": "r", "items": [{ "saleItemId": "si-sold", "quantity": 1 }] }),
        ),
        (
            "sales.completeDraft",
            json!({ "saleId": "draft", "paymentMethod": "cash", "amountReceived": 2000 }),
        ),
        (
            "sales.getForReprint",
            json!({ "saleId": "sold", "reason": "customer_request" }),
        ),
        ("sales.suspend", json!({ "saleId": "draft" })),
        ("sales.resume", json!({ "saleId": "parked" })),
        (
            "sales.create",
            json!({ "items": [{ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000 }] }),
        ),
        ("sales.void", json!({ "id": "sold", "reason": "r" })),
    ] {
        let shop = Shop::new(&format!(
            "UPDATE users SET role = 'admin' WHERE id = 'u';
             UPDATE cash_sessions SET expected_balance = 5000;
             INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, status, created_by,
                                resumed_by, resumed_device_id, suspended_at, suspended_by, subtotal,
                                tax_amount, discount_amount, total, currency_code, payment_method,
                                payment_status)
             VALUES ('sold', 't', 'cs', 'V-1', 'completed', 'u', NULL, NULL, NULL, NULL,
                     2000, 0, 0, 2000, 'COP', 'cash', 'paid'),
                    ('draft', 't', 'cs', 'D-1', 'draft', 'u', 'u', 'd', NULL, NULL,
                     2000, 0, 0, 2000, 'COP', 'cash', 'pending'),
                    ('parked', 't', 'cs', 'D-2', 'draft', 'u', NULL, NULL,
                     '2026-01-01T00:00:00.000Z', 'u', 2000, 0, 0, 2000, 'COP', 'cash', 'pending');
             INSERT INTO sale_items (id, sale_id, product_id, unit_id, unit_equivalence, quantity,
                                     unit_price, catalog_unit_price1, catalog_unit_price2,
                                     catalog_unit_price3, tax_rate, tax_kind, tax_amount,
                                     cost_at_sale, total, tracks_stock_snapshot)
             SELECT 'si-' || id, id, 'p', 'un', 1, 2, 1000, 1000, 1000, 1000, 0, 'iva', 0, 500, 2000, 1
             FROM sales;
             INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount)
             VALUES ('sp', 't', 'sold', 'cash', 2000);
             CREATE TRIGGER last_write AFTER UPDATE OF status ON idempotency_keys
             WHEN NEW.status = 'succeeded' BEGIN {last_write} END;"
        ));
        let app = shop.router();
        let token = login_on_seeded_device(&app).await;
        let first = send(&app, command(&token, path, &input, 1)).await;
        Connection::open(&shop.config.db_path)
            .unwrap()
            .execute_batch(
                "DROP TRIGGER last_write; UPDATE sales SET notes = NULL, carried_over_at = NULL;
                 DELETE FROM sale_payments WHERE id = 'late';",
            )
            .unwrap();
        let retry = send(&app, command(&token, path, &input, 1)).await;
        runs.push((path, shop, first, retry));
    }
    runs
}

fn journal(shop: &Shop) -> (String, i64) {
    Connection::open(&shop.config.db_path)
        .unwrap()
        .query_row(
            "SELECT status, (SELECT COUNT(*) FROM operation_errors) FROM operation_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn a_committed_sale_command_stays_succeeded_when_its_answer_cannot_be_read() {
    let unreadable = "UPDATE sales SET notes = x'00';";
    for (path, shop, first, retry) in each_sale_command_with(unreadable).await {
        assert_eq!(
            first["error"]["data"]["code"], "INTERNAL_SERVER_ERROR",
            "{path}: {first}"
        );
        assert_eq!(journal(&shop), ("succeeded".to_string(), 0), "{path}");
        assert!(retry["result"]["data"]["id"].is_string(), "{path}: {retry}");
    }
}

#[tokio::test]
async fn a_committed_sale_command_answers_from_its_stored_result() {
    // Tracked transfers are now hydrated natively by Rust on every get_sale_record path;
    // only sales.void reads carried_over_at back (so x'00' exercises stored-result replay).
    let with_tracked_transfer = "UPDATE sales SET carried_over_at = x'00';
         INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, confirmation_status)
         SELECT 'late', 't', json_extract(NEW.result_ref, '$.' || (SELECT key FROM json_each(NEW.result_ref)) || '.saleId'),
                'transfer', 1, 'confirmed';";
    for (path, shop, first, retry) in each_sale_command_with(with_tracked_transfer).await {
        if path == "sales.void" {
            assert!(
                first["result"]["data"]["id"].is_string()
                    || first["error"]["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("No procedure found")),
                "{path}: {first}"
            );
        } else {
            assert!(first["result"]["data"]["id"].is_string(), "{path}: {first}");
        }
        assert_eq!(journal(&shop), ("succeeded".to_string(), 0), "{path}");
        assert!(retry["result"]["data"]["id"].is_string(), "{path}: {retry}");
    }
}

#[tokio::test]
async fn employee_shifts_authority_payment_settings_companion_and_customer_privacy_contract() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name, is_active)
         VALUES ('s2', 't', 'co', 'Sucursal 2', 1);
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, is_active, created_at, updated_at)
         VALUES ('dev-admin', 't', 'desktop', 'Admin Desk', 'm', 'm', 1, NULL, 1, '2026-01-01', '2026-01-01'),
                ('dev-hub-client-01', 't', 'hub_client', 'Caja Remota 1', 'm', 'u', 1, NULL, 1, '2026-01-01', '2026-01-01'),
                ('dev-paired-s1', 't', 'hub_client', 'Caja S1', 'm', 'm', 1, 's', 1, '2026-01-01', '2026-01-01');
         INSERT INTO customers (id, tenant_id, name, email, phone, is_active, version, privacy_status, created_at, updated_at)
         VALUES ('cust-unlinked', 't', 'Ana Sin Vinculos', 'ana@example.com', '3001112233', 1, 1, 'active', '2026-01-01', '2026-01-01'),
                ('cust-linked', 't', 'Carlos Con Venta', 'carlos@example.com', '3004445566', NULL, 1, 'active', '2026-01-01', '2026-01-01');
         INSERT INTO sales (id, tenant_id, cash_session_id, customer_id, sale_number, status, created_by,
                            subtotal, tax_amount, discount_amount, total, currency_code,
                            payment_method, payment_status, created_at, updated_at)
         VALUES ('sale-c1', 't', 'cs', 'cust-linked', 'V-C1', 'completed', 'u',
                 15000, 0, 0, 15000, 'COP', 'cash', 'paid', '2026-06-15T15:00:00.000Z', '2026-06-15T15:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price) VALUES ('p-old', 't', 'Arepa', 'ARE-1', 5000);
         INSERT INTO sale_items (id, sale_id, product_id) VALUES ('si-old', 'sale-c1', 'p-old');
         INSERT INTO sale_returns (id, tenant_id, sale_id, created_by) VALUES ('sr-old', 't', 'sale-c1', 'm');
         INSERT INTO sale_return_items (id, tenant_id, sale_return_id, sale_item_id, product_id,
                                        quantity, base_quantity, unit_price, unit_equivalence)
         VALUES ('sri-old', 't', 'sr-old', 'si-old', 'p-old', 1, 1, 5000, 1);
         INSERT INTO delivery_orders (id, tenant_id, site_id, customer_id, customer_name, address,
                                      items_snapshot, accepted_at)
         VALUES ('do-1', 't', 's', 'cust-linked', 'Carlos', 'Calle 1', '[{\"name\":\"Pizza\",\"qty\":2}]', '2026-06-15T10:00:00.000Z'),
                ('do-2', 't', 's', 'cust-linked', 'Carlos', 'Calle 1', '{invalid', '2026-06-15T11:00:00.000Z'),
                ('do-3', 't', 's', 'cust-linked', 'Carlos', 'Calle 1', NULL, '2026-06-15T12:00:00.000Z');",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cashier_token = login(&app, "u@t.co").await;

    // 1. employeeShifts: current -> clockIn -> already clocked in -> clockOut.
    let admin_cmd = |path: &str, input: Value, idx: u8| {
        let mut req = command(&admin_token, path, &input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        req
    };

    let cur0 = send(
        &app,
        signed(&admin_token, get_query("employeeShifts.current", None)),
    )
    .await;
    assert_eq!(cur0["result"]["data"], Value::Null, "{cur0}");

    let ci = send(
        &app,
        admin_cmd("employeeShifts.clockIn", json!({ "siteId": "s" }), 1),
    )
    .await;
    assert_eq!(ci["result"]["data"]["siteId"], "s", "{ci}");
    assert_eq!(ci["result"]["data"]["clockedOutAt"], Value::Null);
    let shift_id = ci["result"]["data"]["id"].as_str().unwrap().to_string();

    let cur1 = send(
        &app,
        signed(&admin_token, get_query("employeeShifts.current", None)),
    )
    .await;
    assert_eq!(cur1["result"]["data"]["id"], shift_id, "{cur1}");
    assert_eq!(cur1["result"]["data"]["activeCashSession"], Value::Null);

    let ci_dup = send(
        &app,
        admin_cmd("employeeShifts.clockIn", json!({ "siteId": "s" }), 2),
    )
    .await;
    assert_eq!(
        ci_dup["error"]["data"]["errorCode"], "EMPLOYEE_SHIFT_ALREADY_CLOCKED_IN",
        "{ci_dup}"
    );

    let co = send(&app, admin_cmd("employeeShifts.clockOut", json!({}), 3)).await;
    assert_eq!(co["result"]["data"]["id"], shift_id, "{co}");
    assert!(co["result"]["data"]["clockedOutAt"].is_string(), "{co}");

    // 2. paymentSettings: admin-only, masking, unknown-field rejection.
    let cashier_ps = send(
        &app,
        signed(&cashier_token, get_query("paymentSettings.getAll", None)),
    )
    .await;
    assert_eq!(cashier_ps["error"]["data"]["code"], "FORBIDDEN");

    let ps_all = send(
        &app,
        signed(&admin_token, get_query("paymentSettings.getAll", None)),
    )
    .await;
    assert_eq!(
        ps_all["result"]["data"]["rails"].as_array().unwrap().len(),
        6,
        "{ps_all}"
    );

    let ps_bad = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "paymentSettings.updateRail",
                &json!({ "railId": "wompi", "credentials": { "unknownKey": "x" } }),
            ),
        ),
    )
    .await;
    assert_eq!(
        ps_bad["error"]["data"]["errorCode"], "PAYMENT_CREDENTIAL_UNKNOWN_FIELD",
        "{ps_bad}"
    );

    let ps_upd = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "paymentSettings.updateRail",
                &json!({
                    "railId": "wompi",
                    "credentials": {
                        "publicKey": "pub_test_123456",
                        "privateKey": "prv_test_abcdef"
                    }
                }),
            ),
        ),
    )
    .await;
    assert_eq!(ps_upd["result"]["data"]["ok"], true, "{ps_upd}");
    assert_eq!(ps_upd["result"]["data"]["rail"]["validation"]["ok"], true);
    assert_eq!(
        ps_upd["result"]["data"]["rail"]["credentials"][0]["value"],
        "••••••••456"
    );

    // 3. authority: enable operations-center + companion -> create/consume/status/revoke.
    let _ = send(
        &app,
        admin_cmd(
            "modules.setActive",
            json!({ "moduleId": "operations-center", "enabled": true }),
            4,
        ),
    )
    .await;
    let _ = send(
        &app,
        admin_cmd(
            "modules.setActive",
            json!({ "moduleId": "companion", "enabled": true }),
            5,
        ),
    )
    .await;

    let created_code = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "authority.createPairingCode",
                &json!({ "siteId": "s", "deviceName": "Caja 1", "expiresInMinutes": 15 }),
            ),
        ),
    )
    .await;
    let code = created_code["result"]["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(code.len(), 9, "{created_code}");

    let claimed = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "authority.consumePairingCode",
                &json!({ "code": code, "deviceId": "dev-hub-client-01" }),
            ),
        ),
    )
    .await;
    assert_eq!(claimed["result"]["data"]["siteId"], "s", "{claimed}");

    let status = send(
        &app,
        signed(&admin_token, get_query("authority.status", None)),
    )
    .await;
    assert!(
        status["result"]["data"]["summary"]["hubClients"]
            .as_i64()
            .unwrap()
            >= 1,
        "{status}"
    );

    let revoked = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "authority.revokeDevice",
                &json!({ "deviceId": "dev-hub-client-01" }),
            ),
        ),
    )
    .await;
    assert_eq!(revoked["result"]["data"]["success"], true, "{revoked}");

    // Revoking an unbound legacy hub_client bumps registeredByUser's sessionVersion -> re-login.
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let paired_admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-paired-s1".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cashier_token = login(&app, "u@t.co").await;

    // 4. companion.snapshot: admin OK, cashier forbidden, paired terminal on multi-site blocked.
    let comp = send(
        &app,
        signed(
            &admin_token,
            get_query("companion.snapshot", Some(&json!({ "date": "2026-06-15" }))),
        ),
    )
    .await;
    assert_eq!(
        comp["result"]["data"]["businessDate"], "2026-06-15",
        "{comp}"
    );
    assert_eq!(comp["result"]["data"]["stats"]["revenue"], 15000.0);
    assert_eq!(comp["result"]["data"]["stats"]["orders"], 1);

    let comp_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query("companion.snapshot", Some(&json!({ "date": "2026-06-15" }))),
        ),
    )
    .await;
    assert_eq!(comp_cashier["error"]["data"]["code"], "FORBIDDEN");

    let comp_signed_year = send(
        &app,
        signed(
            &admin_token,
            get_query("companion.snapshot", Some(&json!({ "date": "+202-06-15" }))),
        ),
    )
    .await;
    assert_eq!(
        comp_signed_year["error"]["data"]["code"], "BAD_REQUEST",
        "{comp_signed_year}"
    );

    let mut paired_req = get_query("companion.snapshot", Some(&json!({ "date": "2026-06-15" })));
    paired_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let comp_paired = send(&app, signed(&paired_admin_token, paired_req)).await;
    assert_eq!(
        comp_paired["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{comp_paired}"
    );

    // 5. customers privacy & delete: export -> preview -> delete linked conflict -> delete unlinked OK.
    let exp = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "customers.exportPersonalData",
                &json!({ "id": "cust-linked" }),
            ),
        ),
    )
    .await;
    assert_eq!(exp["result"]["data"]["schemaVersion"], 5, "{exp}");
    assert_eq!(
        exp["result"]["data"]["records"]["sales"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        exp["result"]["data"]["subject"]["isActive"],
        Value::Null,
        "{exp}"
    );
    let records = &exp["result"]["data"]["records"];
    // Returns older than the snapshots keep them unknown.
    assert_eq!(records["saleReturnItems"][0]["id"], "sri-old", "{exp}");
    assert_eq!(
        records["saleReturnItems"][0]["productNameSnapshot"],
        Value::Null
    );
    // Delivery items are exported as stored, even when they cannot be parsed.
    let items: Vec<&Value> = records["deliveryOrders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|order| &order["itemsSnapshot"])
        .collect();
    assert_eq!(
        items,
        [
            &json!(r#"[{"name":"Pizza","qty":2}]"#),
            &json!("{invalid"),
            &Value::Null
        ]
    );

    let prev = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "customers.previewPersonalDataDisposition",
                Some(&json!({ "id": "cust-linked" })),
            ),
        ),
    )
    .await;
    assert_eq!(prev["result"]["data"]["disposition"], "anonymize", "{prev}");

    let del_linked = send(
        &app,
        signed(
            &admin_token,
            post_mutation("customers.delete", &json!({ "id": "cust-linked" })),
        ),
    )
    .await;
    assert_eq!(
        del_linked["error"]["data"]["code"], "CONFLICT",
        "{del_linked}"
    );

    let del_unlinked = send(
        &app,
        signed(
            &admin_token,
            post_mutation("customers.delete", &json!({ "id": "cust-unlinked" })),
        ),
    )
    .await;
    assert_eq!(
        del_unlinked["result"]["data"]["success"], true,
        "{del_unlinked}"
    );

    // Verify full audit chain integrity.
    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn inventory_lots_and_transformations_contract() {
    let shop = Shop::new(
        "INSERT INTO products (
            id, tenant_id, name, sku, price, cost, initial_cost, tax_rate,
            tracks_stock, tracks_lots, tracks_serials, catalog_type, is_active,
            version, sync_status, sync_version, created_at, updated_at
         ) VALUES
         ('p-lot-in', 't', 'Lomo Entero', 'LOMO-1', 40000, 20000, 20000, 0,
          1, 1, 0, 'standard', 1, 0, 'pending', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
         ('p-lot-out', 't', 'Corte Medallon', 'MED-1', 55000, 0, 0, 0,
          1, 1, 0, 'standard', 1, 0, 'pending', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
         ('p-byprod', 't', 'Recorte', 'REC-1', 12000, 0, 0, 0,
          1, 0, 0, 'standard', 1, 0, 'pending', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
         ('p-untouched', 't', 'Yogurt', 'YOG-1', 8000, 4000, 4000, 0,
          1, 1, 0, 'standard', 1, 0, 'pending', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO devices (
            id, tenant_id, kind, name, registered_by_user_id, active_user_id,
            identity_version, paired_site_id, is_active, created_at, updated_at
         ) VALUES (
            'dev-ops', 't', 'desktop', 'Ops PC', 'm', 'm', 1, NULL, 1,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-ops".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cashier_token = login(&app, "u@t.co").await;
    let admin_cmd = |path: &str, input: Value, idx: u8| {
        let mut req = command(&admin_token, path, &input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-ops".parse().unwrap());
        req
    };

    let exp5 = (chrono::Utc::now() + chrono::Duration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    let exp20 = (chrono::Utc::now() + chrono::Duration::days(20))
        .format("%Y-%m-%d")
        .to_string();

    // 1. Receive lot + blend cost
    let r1 = send(
        &app,
        admin_cmd(
            "inventoryLots.receive",
            json!({
                "siteId": "s",
                "productId": "p-lot-in",
                "lotNumber": "LOT-RAW-1",
                "expiresAt": exp20,
                "quantity": 10,
                "unitCost": 20000
            }),
            1,
        ),
    )
    .await;
    let raw_lot_id = r1["result"]["data"]["lotId"].as_str().unwrap().to_string();
    assert_eq!(r1["result"]["data"]["created"], true, "{r1}");

    let r1b = send(
        &app,
        admin_cmd(
            "inventoryLots.receive",
            json!({
                "siteId": "s",
                "productId": "p-lot-in",
                "lotNumber": "LOT-RAW-1",
                "expiresAt": exp20,
                "quantity": 10,
                "unitCost": 22000
            }),
            2,
        ),
    )
    .await;
    assert_eq!(r1b["result"]["data"]["created"], false, "{r1b}");
    assert_eq!(r1b["result"]["data"]["unitCost"], 21000.0);

    // 2. Receive untouched lot + adjustUntouchedUnitCost + suggestDiscount + activeSuggestions + dismiss
    let ru = send(
        &app,
        admin_cmd(
            "inventoryLots.receive",
            json!({
                "siteId": "s",
                "productId": "p-untouched",
                "lotNumber": "LOT-YOG-1",
                "expiresAt": exp5,
                "quantity": 10,
                "unitCost": 4000
            }),
            3,
        ),
    )
    .await;
    let yog_lot_id = ru["result"]["data"]["lotId"].as_str().unwrap().to_string();
    let val_ver = ru["result"]["data"]["valuationVersion"].as_i64().unwrap();

    let adj = send(
        &app,
        admin_cmd(
            "inventoryLots.adjustUntouchedUnitCost",
            json!({
                "lotId": yog_lot_id,
                "newUnitCost": 4500,
                "expectedVersion": val_ver,
                "reason": "Corrected supplier invoice"
            }),
            4,
        ),
    )
    .await;
    assert_eq!(adj["result"]["data"]["unitCost"], 4500.0, "{adj}");
    assert_eq!(adj["result"]["data"]["deltaCents"], 500000);

    let list_lots = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "inventoryLots.list",
                Some(&json!({ "siteId": "s", "productId": "p-untouched" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        list_lots["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let exp_lots = send(
        &app,
        signed(
            &admin_token,
            get_query("inventoryLots.expiring", Some(&json!({ "withinDays": 30 }))),
        ),
    )
    .await;
    assert_eq!(
        exp_lots["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{exp_lots}"
    );

    let sug = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "inventoryLots.suggestDiscount",
                &json!({ "lotId": yog_lot_id }),
            ),
        ),
    )
    .await;
    assert_eq!(sug["result"]["data"]["discountPct"], 30, "{sug}");
    let sug_id = sug["result"]["data"]["id"].as_str().unwrap().to_string();

    // Cashiers can read activeSuggestions
    let active_sugs = send(
        &app,
        signed(
            &cashier_token,
            get_query("inventoryLots.activeSuggestions", None),
        ),
    )
    .await;
    assert_eq!(
        active_sugs["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let dismissed = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "inventoryLots.dismissSuggestion",
                &json!({ "suggestionId": sug_id }),
            ),
        ),
    )
    .await;
    assert_eq!(dismissed["result"]["data"]["dismissed"], true);

    // 3. inventoryTransformations: createRecipe -> updateRecipe -> listRecipes -> getRecipe -> execute -> list -> getById -> void
    let rec = send(
        &app,
        admin_cmd(
            "inventoryTransformations.createRecipe",
            json!({
                "siteId": "s",
                "name": "Desposte Lomo",
                "kind": "cut",
                "inputs": [{ "productId": "p-lot-in", "baseQuantity": 5 }],
                "outputs": [
                    { "productId": "p-lot-out", "expectedBaseQuantity": 4, "allocationWeight": 80, "role": "primary" },
                    { "productId": "p-byprod", "expectedBaseQuantity": 0.5, "allocationWeight": 20, "role": "byproduct" }
                ]
            }),
            5,
        ),
    )
    .await;
    let rec_id = rec["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(rec["result"]["data"]["version"], 0, "{rec}");

    let rec_upd = send(
        &app,
        admin_cmd(
            "inventoryTransformations.updateRecipe",
            json!({
                "id": rec_id,
                "version": 0,
                "siteId": "s",
                "name": "Desposte Lomo v2",
                "kind": "cut",
                "inputs": [{ "productId": "p-lot-in", "baseQuantity": 5 }],
                "outputs": [
                    { "productId": "p-lot-out", "expectedBaseQuantity": 4, "allocationWeight": 80, "role": "primary" },
                    { "productId": "p-byprod", "expectedBaseQuantity": 0.5, "allocationWeight": 20, "role": "byproduct" }
                ]
            }),
            6,
        ),
    )
    .await;
    assert_eq!(rec_upd["result"]["data"]["version"], 1, "{rec_upd}");
    let rec_in_id = rec_upd["result"]["data"]["inputs"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let rec_out0_id = rec_upd["result"]["data"]["outputs"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let rec_out1_id = rec_upd["result"]["data"]["outputs"][1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let exec = send(
        &app,
        admin_cmd(
            "inventoryTransformations.execute",
            json!({
                "recipeId": rec_id,
                "siteId": "s",
                "inputs": [{
                    "recipeInputId": rec_in_id,
                    "baseQuantity": 5,
                    "lotAllocations": [{ "lotId": raw_lot_id, "baseQuantity": 5 }]
                }],
                "outputs": [
                    { "recipeOutputId": rec_out0_id, "baseQuantity": 4, "lot": { "lotNumber": "LOT-MED-1", "expiresAt": exp20 } },
                    { "recipeOutputId": rec_out1_id, "baseQuantity": 0.5 }
                ],
                "waste": [{
                    "recipeInputId": rec_in_id,
                    "lotId": raw_lot_id,
                    "baseQuantity": 0.5,
                    "reason": "Trimming waste"
                }]
            }),
            7,
        ),
    )
    .await;
    assert_eq!(exec["result"]["data"]["status"], "completed", "{exec}");
    assert_eq!(exec["result"]["data"]["totalInputCost"], 105000.0);
    let tx_id = exec["result"]["data"]["id"].as_str().unwrap().to_string();

    let tx_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "inventoryTransformations.list",
                Some(&json!({ "page": 1, "perPage": 20 })),
            ),
        ),
    )
    .await;
    assert_eq!(tx_list["result"]["data"]["totalItems"], 1);

    let voided = send(
        &app,
        admin_cmd(
            "inventoryTransformations.void",
            json!({ "id": tx_id, "reason": "Operator mistyped output weight" }),
            8,
        ),
    )
    .await;
    assert_eq!(voided["result"]["data"]["status"], "voided", "{voided}");

    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn lot_expiry_rule_is_shared_by_search_radar_and_promotions() {
    // A row written before the schema required an offset is read as UTC everywhere.
    let legacy_expiry = (chrono::Utc::now() + chrono::Duration::days(5))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let shop = Shop::new(&format!(
        "UPDATE tenants SET settings = '{{\"discount\":{{\"expiryTiers\":[]}}}}' WHERE id = 't';
         INSERT INTO products (
            id, tenant_id, name, sku, price, cost, initial_cost, tax_rate,
            tracks_stock, tracks_lots, tracks_serials, catalog_type, is_active,
            version, sync_status, sync_version, created_at, updated_at
         ) VALUES
         ('p-legacy', 't', 'Kumis', 'KUM-1', 8000, 4000, 4000, 0,
          1, 1, 0, 'standard', 1, 0, 'pending', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO inventory_lots (
            id, tenant_id, site_id, product_id, lot_number, expires_at, on_hand, unit_cost,
            status, received_at, created_at, updated_at
         ) VALUES
         ('lot-legacy', 't', 's', 'p-legacy', 'LOT-KUM', '{legacy_expiry}', 4, 4000, 'active',
          '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');"
    ));
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;

    let found = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "products.search",
                Some(&json!({ "q": "Kumis", "siteId": "s", "includeNextLot": true })),
            ),
        ),
    )
    .await;
    let hint = &found["result"]["data"]["items"][0]["nextLot"];
    assert_eq!(hint["lotNumber"], "LOT-KUM", "{found}");
    assert_eq!(hint["daysToExpiry"], 5, "{found}");
    // An empty tier list falls back to the default 30-day window.
    assert_eq!(hint["nearExpiry"], true, "{found}");

    let suggestion = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "inventoryLots.suggestDiscount",
                &json!({ "lotId": "lot-legacy" }),
            ),
        ),
    )
    .await;
    let suggestion_id = suggestion["result"]["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{suggestion}"));
    let activated = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "promotions.activateExpirySuggestion",
                &json!({ "suggestionId": suggestion_id }),
            ),
        ),
    )
    .await;
    assert_eq!(
        activated["result"]["data"]["status"], "active",
        "{activated}"
    );
}

#[tokio::test]
async fn operations_center_and_alerts_contract() {
    let shop = Shop::new(
        "INSERT INTO webhook_subscriptions (
            id, tenant_id, name, destination_url, event_types, enabled, created_at, updated_at
         ) VALUES (
            'sub-ops-1', 't', 'Ops Alert Hook', 'https://hooks.example.com/ops',
            '[\"operational_alert.opened\",\"operational_alert.acknowledged\"]', 1,
            '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z'
         );
         INSERT INTO operational_alerts (
            id, tenant_id, area, severity, status, sequence, count,
            first_observed_at, last_observed_at, created_at, updated_at
         ) VALUES (
            'alert-1', 't', 'fiscal', 'danger', 'open', 1, 2,
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z',
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z'
         );
         INSERT INTO operational_alert_deliveries (
            id, tenant_id, alert_id, subscription_id, transition, alert_sequence,
            status, payload, payload_version, attempts, last_error, response_status,
            priority, created_at, updated_at
         ) VALUES (
            'del-dlq-1', 't', 'alert-1', 'sub-ops-1', 'opened', 1,
            'dead_letter', '{\"alertId\":\"alert-1\"}', 1, 3,
            '{\"errorCode\":\"HTTP_502\"}', 502, 200,
            '2026-06-15T10:01:00.000Z', '2026-06-15T10:06:00.000Z'
         );",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // 1. needsAttention + role gating
    let na = send(
        &app,
        signed(&admin_token, get_query("operations.needsAttention", None)),
    )
    .await;
    assert_eq!(na["result"]["data"]["totalCount"], 0, "{na}");

    let na_cashier = send(
        &app,
        signed(&cashier_token, get_query("operations.needsAttention", None)),
    )
    .await;
    assert_eq!(na_cashier["error"]["data"]["code"], "FORBIDDEN");

    // 2. today + dayCurve + morningRecap
    let today = send(
        &app,
        signed(&admin_token, get_query("operations.today", None)),
    )
    .await;
    assert!(
        today["result"]["data"]["businessDate"].is_string(),
        "{today}"
    );
    assert!(today["result"]["data"]["hourly"].is_array());
    assert!(today["result"]["data"]["receivablesSummary"].is_object());

    let curve = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "operations.dayCurve",
                Some(&json!({ "date": "2026-06-15" })),
            ),
        ),
    )
    .await;
    assert_eq!(curve["result"]["data"]["date"], "2026-06-15", "{curve}");
    assert_eq!(
        curve["result"]["data"]["hourly"].as_array().unwrap().len(),
        24
    );

    let recap = send(
        &app,
        signed(&admin_token, get_query("operations.morningRecap", None)),
    )
    .await;
    assert!(recap["result"]["data"]["date"].is_string(), "{recap}");
    assert!(recap["result"]["data"]["yesterday"]["hourly"].is_array());

    // 3. alertsOverview -> acknowledgeAlert (fresh + deduped) -> retryAlertDelivery
    let ov = send(
        &app,
        signed(&admin_token, get_query("operations.alertsOverview", None)),
    )
    .await;
    assert_eq!(ov["result"]["data"]["provisioned"], true, "{ov}");
    assert_eq!(ov["result"]["data"]["alerts"].as_array().unwrap().len(), 1);
    assert_eq!(
        ov["result"]["data"]["deliveries"][0]["lastErrorCode"],
        "HTTP_502"
    );

    let ack1 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.acknowledgeAlert",
                &json!({ "alertId": "alert-1" }),
            ),
        ),
    )
    .await;
    assert_eq!(ack1["result"]["data"]["status"], "acknowledged", "{ack1}");
    assert_eq!(ack1["result"]["data"]["deduped"], false);

    let ack2 = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.acknowledgeAlert",
                &json!({ "alertId": "alert-1" }),
            ),
        ),
    )
    .await;
    assert_eq!(ack2["result"]["data"]["deduped"], true, "{ack2}");

    let retry = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.retryAlertDelivery",
                &json!({ "deliveryId": "del-dlq-1" }),
            ),
        ),
    )
    .await;
    assert_eq!(retry["result"]["data"]["status"], "queued", "{retry}");

    // Retrying a non-dead_letter delivery returns CONFLICT
    let retry_again = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.retryAlertDelivery",
                &json!({ "deliveryId": "del-dlq-1" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        retry_again["error"]["data"]["code"], "CONFLICT",
        "{retry_again}"
    );

    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn review_regressions_parity_security_and_isolation() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name, is_active)
         VALUES ('s2', 't', 'co', 'Sucursal Norte', 1);
         INSERT INTO tenants (id, name, slug, created_at, updated_at)
         VALUES ('t2', 'Other Shop', 'other-shop', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO operational_alerts (
            id, tenant_id, area, severity, status, sequence, count,
            first_observed_at, last_observed_at, created_at, updated_at
         ) VALUES (
            't2-alert', 't2', 'fiscal', 'danger', 'open', 1, 1,
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z',
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z'
         ), (
            't-alert-resolved', 't', 'fiscal', 'warning', 'resolved', 1, 1,
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z',
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:05:00.000Z'
         );
         INSERT INTO products (
            id, tenant_id, name, sku, price, cost, initial_cost, tax_rate,
            tracks_stock, tracks_lots, tracks_serials, catalog_type, is_active,
            version, sync_status, sync_version, created_at, updated_at
         ) VALUES (
            'p-lot-rev', 't', 'Leche Entera', 'LEC-REV', 5000, 3000, 3000, 0,
            1, 1, 0, 'standard', 1, 0, 'pending', 0,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO devices (
            id, tenant_id, kind, name, registered_by_user_id, active_user_id,
            identity_version, paired_site_id, is_active, created_at, updated_at
         ) VALUES
            ('dev-admin-rev', 't', 'desktop', 'Admin Desk', 'm', 'm', 1, NULL, 1, '2026-01-01', '2026-01-01'),
            ('dev-paired-s1', 't', 'hub_client', 'Caja S1', 'm', 'm', 1, 's', 1, '2026-01-01', '2026-01-01');
         INSERT INTO manager_approval_requests (
            id, tenant_id, site_id, requester_id, action, status, reason,
            resource_type, resource_id, summary, decision_context,
            required_approvals, approval_evidence, requested_at, expires_at,
            created_at, updated_at
         ) VALUES (
            'mar-s2-1', 't', 's2', 'u', 'cash_drawer_open', 'pending', 'change',
            'cash_drawer', 's2', '{\"label\":\"Drawer\"}', NULL, 1, '[]',
            '2026-06-15T10:00:00.000Z', '2099-01-01T00:00:00.000Z',
            '2026-06-15T10:00:00.000Z', '2026-06-15T10:00:00.000Z'
         );
         INSERT INTO customers (
            id, tenant_id, name, email, phone, is_active, privacy_status, version, created_at, updated_at
         ) VALUES (
            'cust-allergy-1', 't', 'Ana Alergia', 'ana@t.co', '3001112222', 1, 'active', 0,
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO pharmacy_customer_allergies (
            id, tenant_id, customer_id, active_ingredient, active_ingredient_normalized,
            severity, created_by, created_at, updated_at
         ) VALUES (
            'alg-1', 't', 'cust-allergy-1', 'Penicilina', 'penicilina',
            'severe', 'm', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );
         INSERT INTO inventory_transformation_recipes (id, tenant_id, site_id, name, kind, created_by)
         VALUES ('rec-s2', 't', 's2', 'Corte Norte', 'cut', 'm');
         INSERT INTO audit_logs (
            id, tenant_id, actor_id, action, resource_type, resource_id,
            before, after, metadata, created_at
         ) VALUES (
            'al-unchained-alg', 't', 'm', 'pharmacy.allergy.create',
            'pharmacy_customer_allergy', 'alg-1',
            NULL, '{\"activeIngredient\":\"Penicilina\"}', NULL, '2026-01-01T00:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-admin-rev".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cashier_token = login(&app, "u@t.co").await;
    let admin_cmd = |path: &str, input: Value, idx: u8| {
        let mut req = command(&admin_token, path, &input, idx);
        req.headers_mut()
            .insert("x-device-id", "dev-admin-rev".parse().unwrap());
        req
    };
    let _ = send(
        &app,
        admin_cmd(
            "modules.setActive",
            json!({ "moduleId": "operations-center", "enabled": true }),
            1,
        ),
    )
    .await;
    let _ = send(
        &app,
        admin_cmd(
            "modules.setActive",
            json!({ "moduleId": "companion", "enabled": true }),
            2,
        ),
    )
    .await;

    // 1. Role guards run BEFORE input validation on inventoryLots.{list,expiring} and
    //    inventoryTransformations.{listRecipes,list}.
    let lots_list_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query("inventoryLots.list", Some(&json!({}))),
        ),
    )
    .await;
    assert_eq!(
        lots_list_cashier["error"]["data"]["code"], "FORBIDDEN",
        "{lots_list_cashier}"
    );

    let lots_exp_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "inventoryLots.expiring",
                Some(&json!({ "withinDays": 9999 })),
            ),
        ),
    )
    .await;
    assert_eq!(
        lots_exp_cashier["error"]["data"]["code"], "FORBIDDEN",
        "{lots_exp_cashier}"
    );

    let tr_rec_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "inventoryTransformations.listRecipes",
                Some(&json!({ "limit": 999 })),
            ),
        ),
    )
    .await;
    assert_eq!(
        tr_rec_cashier["error"]["data"]["code"], "FORBIDDEN",
        "{tr_rec_cashier}"
    );

    let tr_list_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query("inventoryTransformations.list", Some(&json!({ "page": 0 }))),
        ),
    )
    .await;
    assert_eq!(
        tr_list_cashier["error"]["data"]["code"], "FORBIDDEN",
        "{tr_list_cashier}"
    );

    // 1b. Unknown input keys are ignored, as in the plain `z.object` schemas.
    for (path, input) in [
        (
            "inventoryLots.list",
            json!({ "siteId": "s", "productId": "p-lot-rev", "ignored": 1 }),
        ),
        ("inventoryLots.expiring", json!({ "ignored": 1 })),
        ("inventoryTransformations.list", json!({ "ignored": 1 })),
        (
            "operations.dayCurve",
            json!({ "date": "2026-06-15", "ignored": 1 }),
        ),
        (
            "companion.snapshot",
            json!({ "date": "2026-06-15", "ignored": 1 }),
        ),
    ] {
        let res = send(&app, signed(&admin_token, get_query(path, Some(&input)))).await;
        assert!(res["result"]["data"].is_object(), "{path}: {res}");
    }

    // 2. inventoryTransformations.list accepts perPage up to 200 (parity with paginationInput).
    let tr_list_150 = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "inventoryTransformations.list",
                Some(&json!({ "page": 1, "perPage": 150 })),
            ),
        ),
    )
    .await;
    assert_eq!(
        tr_list_150["result"]["data"]["perPage"], 150,
        "{tr_list_150}"
    );

    // 3. inventoryLots.receive trims expiresAt and rejects space-separated RFC3339 timestamps.
    let bad_space_exp = send(
        &app,
        admin_cmd(
            "inventoryLots.receive",
            json!({
                "siteId": "s",
                "productId": "p-lot-rev",
                "lotNumber": "LOT-SPACE",
                "expiresAt": "2026-12-31 10:00:00Z",
                "quantity": 2,
                "unitCost": 3000
            }),
            3,
        ),
    )
    .await;
    assert_eq!(
        bad_space_exp["error"]["data"]["code"], "BAD_REQUEST",
        "{bad_space_exp}"
    );
    assert!(
        bad_space_exp["error"]["data"]["zodError"]["fieldErrors"]["expiresAt"].is_array(),
        "{bad_space_exp}"
    );

    let trimmed_exp = send(
        &app,
        admin_cmd(
            "inventoryLots.receive",
            json!({
                "siteId": "s",
                "productId": "p-lot-rev",
                "lotNumber": "LOT-TRIM",
                "expiresAt": " 2027-12-31 ",
                "quantity": 2,
                "unitCost": 3000
            }),
            4,
        ),
    )
    .await;
    assert_eq!(
        trimmed_exp["result"]["data"]["expiresAt"], "2027-12-31",
        "{trimmed_exp}"
    );

    // 3b. inventoryTransformations: createRecipe -> listRecipes (batched) -> getRecipe + duplicate name.
    let rec_created = send(
        &app,
        admin_cmd(
            "inventoryTransformations.createRecipe",
            json!({
                "name": "Corte Batched",
                "kind": "cut",
                "siteId": "s",
                "ignored": true,
                "inputs": [{ "productId": "p-lot-rev", "baseQuantity": 1, "ignored": true }],
                "outputs": [{ "productId": "p-lot-rev", "expectedBaseQuantity": 1, "allocationWeight": 1, "role": "primary" }]
            }),
            5,
        ),
    )
    .await;
    let rec_id = rec_created["result"]["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{rec_created}"))
        .to_string();

    let rec_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "inventoryTransformations.listRecipes",
                Some(&json!({ "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        rec_list["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{rec_list}"
    );
    assert_eq!(
        rec_list["result"]["data"]["items"][0]["inputs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let rec_get = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "inventoryTransformations.getRecipe",
                Some(&json!({ "id": rec_id })),
            ),
        ),
    )
    .await;
    assert_eq!(
        rec_get["result"]["data"]["name"], "Corte Batched",
        "{rec_get}"
    );

    let rec_dup = send(
        &app,
        admin_cmd(
            "inventoryTransformations.createRecipe",
            json!({
                "name": "Corte Batched",
                "kind": "cut",
                "siteId": "s",
                "inputs": [{ "productId": "p-lot-rev", "baseQuantity": 1 }],
                "outputs": [{ "productId": "p-lot-rev", "expectedBaseQuantity": 1, "allocationWeight": 1, "role": "primary" }]
            }),
            6,
        ),
    )
    .await;
    assert_eq!(
        rec_dup["error"]["data"]["errorCode"], "TRANSFORMATION_RECIPE_NAME_DUPLICATE",
        "{rec_dup}"
    );

    // 4. Paired-terminal record-site confinement trims padded record IDs before DB lookup.
    let paired_admin_token = {
        let mut req = post_mutation(
            "auth.login",
            &json!({ "email": "m@t.co", "password": PASSWORD }),
        );
        req.headers_mut()
            .insert("x-device-id", "dev-paired-s1".parse().unwrap());
        send(&app, req).await["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let mut padded_req = post_mutation(
        "managerApprovals.cancel",
        &json!({ "requestId": " mar-s2-1 " }),
    );
    padded_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    padded_req
        .headers_mut()
        .insert("x-site-id", "s".parse().unwrap());
    let padded_cancel = send(&app, signed(&paired_admin_token, padded_req)).await;
    assert_eq!(
        padded_cancel["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{padded_cancel}"
    );

    let mut foreign_recipe = command(
        &paired_admin_token,
        "inventoryTransformations.updateRecipe",
        &json!({
            "id": "rec-s2",
            "version": 0,
            "name": "Corte Tomado",
            "kind": "cut",
            "siteId": "s",
            "inputs": [{ "productId": "p-lot-rev", "baseQuantity": 1 }],
            "outputs": [{ "productId": "p-lot-rev", "expectedBaseQuantity": 1, "allocationWeight": 1, "role": "primary" }]
        }),
        20,
    );
    foreign_recipe
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let foreign_recipe = send(&app, foreign_recipe).await;
    assert_eq!(
        foreign_recipe["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{foreign_recipe}"
    );

    // 4b. Paired-terminal multi-site rejection on operations.morningRecap and
    //     cross-tenant site rejection on authority.createPairingCode & employeeShifts.clockIn.
    let mut paired_recap_req = get_query("operations.morningRecap", None);
    paired_recap_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    paired_recap_req
        .headers_mut()
        .insert("x-site-id", "s".parse().unwrap());
    let paired_recap = send(&app, signed(&paired_admin_token, paired_recap_req)).await;
    assert_eq!(
        paired_recap["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{paired_recap}"
    );

    let cross_site_code = send(
        &app,
        signed(
            &admin_token,
            post_mutation("authority.createPairingCode", &json!({ "siteId": "t2-s" })),
        ),
    )
    .await;
    assert_eq!(
        cross_site_code["error"]["data"]["errorCode"], "AUTHORITY_SITE_NOT_FOUND",
        "{cross_site_code}"
    );

    let cross_site_shift = send(
        &app,
        admin_cmd("employeeShifts.clockIn", json!({ "siteId": "t2-s" }), 7),
    )
    .await;
    assert_eq!(
        cross_site_shift["error"]["data"]["code"], "NOT_FOUND",
        "{cross_site_shift}"
    );

    // 5. authority.consumePairingCode persists status = 'expired' on expired code.
    let created_code = send(
        &app,
        signed(
            &admin_token,
            post_mutation("authority.createPairingCode", &json!({ "siteId": "s" })),
        ),
    )
    .await;
    let code_id = created_code["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let code_raw = created_code["result"]["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();
    let direct = Connection::open(&shop.config.db_path).unwrap();
    direct
        .execute(
            "UPDATE device_pairing_codes SET expires_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
            [&code_id],
        )
        .unwrap();
    let expired_claim = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "authority.consumePairingCode",
                &json!({ "code": code_raw, "deviceId": "dev-paired-s1" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        expired_claim["error"]["data"]["errorCode"], "AUTHORITY_PAIRING_CODE_EXPIRED",
        "{expired_claim}"
    );
    let persisted_status: String = direct
        .query_row(
            "SELECT status FROM device_pairing_codes WHERE id = ?1",
            [&code_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(persisted_status, "expired");

    // 6. customers.disposePersonalData redacts unchained allergy audit rows matched by resource_id.
    let disposed = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "customers.disposePersonalData",
                &json!({
                    "id": "cust-allergy-1",
                    "version": 0,
                    "confirmation": "Ana Alergia"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        disposed["result"]["data"]["disposition"], "deleted",
        "{disposed}"
    );
    let (after_val, redacted_at): (Option<String>, Option<String>) = direct
        .query_row(
            "SELECT after, redacted_at FROM audit_logs WHERE id = 'al-unchained-alg'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        after_val.is_none(),
        "unchained allergy audit row must be scrubbed"
    );
    assert!(redacted_at.is_some(), "redacted_at must be populated");

    // 7. Cross-tenant isolation & resolved alert conflict on operations.acknowledgeAlert.
    let cross_ack = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.acknowledgeAlert",
                &json!({ "alertId": "t2-alert" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        cross_ack["error"]["data"]["code"], "NOT_FOUND",
        "{cross_ack}"
    );

    let resolved_ack = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "operations.acknowledgeAlert",
                &json!({ "alertId": "t-alert-resolved" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        resolved_ack["error"]["data"]["code"], "CONFLICT",
        "{resolved_ack}"
    );

    // 8. operations.morningRecap emits DAY_CLOSE_SIGNOFF_INTEGRITY_FAILED on corrupted signoff.
    let recap_date = send(
        &app,
        signed(&admin_token, get_query("operations.morningRecap", None)),
    )
    .await["result"]["data"]["date"]
        .as_str()
        .unwrap()
        .to_string();
    direct
        .execute(
            "INSERT INTO day_close_signoffs (
                id, tenant_id, business_date, schema_version, time_zone, currency_code,
                signed_by_user_id, signed_by_name, signed_at, report_hash, report_snapshot
             ) VALUES (
                'dcs-bad-1', 't', ?1, 1, 'America/Bogota', 'COP', 'm', 'Manager',
                '2026-06-15T23:59:00.000Z', 'tampered-hash', '{}'
             )",
            [&recap_date],
        )
        .unwrap();
    let bad_recap = send(
        &app,
        signed(&admin_token, get_query("operations.morningRecap", None)),
    )
    .await;
    assert_eq!(
        bad_recap["error"]["data"]["errorCode"], "DAY_CLOSE_SIGNOFF_INTEGRITY_FAILED",
        "{bad_recap}"
    );

    // 9. Lowercase / ICU timezone works in operations.today & companion.snapshot; invalid fails closed.
    direct
        .execute(
            "INSERT OR REPLACE INTO tenant_locale_settings (
                tenant_id, country_code, timezone_override, version, updated_at
             ) VALUES ('t', 'CO', 'america/bogota', 1, '2026-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
    let lower_today = send(
        &app,
        signed(&admin_token, get_query("operations.today", None)),
    )
    .await;
    assert!(
        lower_today["result"]["data"]["businessDate"].is_string(),
        "{lower_today}"
    );

    direct
        .execute(
            "UPDATE tenant_locale_settings SET timezone_override = 'Mars/Olympus' WHERE tenant_id = 't'",
            [],
        )
        .unwrap();
    let bad_tz_comp = send(
        &app,
        signed(
            &admin_token,
            get_query("companion.snapshot", Some(&json!({ "date": "2026-06-15" }))),
        ),
    )
    .await;
    assert_eq!(
        bad_tz_comp["error"]["data"]["errorCode"], "TENANT_TIMEZONE_INVALID",
        "{bad_tz_comp}"
    );
}

#[tokio::test]
async fn auth_recovery_staff_switch_and_device_registration_contract() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // 1. registerDevice: web registration -> idempotent update -> cashier refused hub_client binding without pairing code.
    let reg_web = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "auth.registerDevice",
                &json!({ "kind": "web", "name": "Caja Principal", "siteId": "s" }),
            ),
        ),
    )
    .await;
    let admin_dev_id = reg_web["result"]["data"]["deviceId"]
        .as_str()
        .expect("deviceId")
        .to_string();
    let reg_idem = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "auth.registerDevice",
                &json!({ "kind": "web", "name": "Caja Principal 2", "deviceId": admin_dev_id }),
            ),
        ),
    )
    .await;
    assert_eq!(
        reg_idem["result"]["data"]["deviceId"], admin_dev_id,
        "{reg_idem}"
    );

    let refused_hub = send(
        &app,
        signed(
            &cashier_token,
            post_mutation(
                "auth.registerDevice",
                &json!({ "kind": "hub_client", "name": "Caja Satelite", "siteId": "s" }),
            ),
        ),
    )
    .await;
    assert_eq!(
        refused_hub["error"]["data"]["errorCode"], "DEVICE_SITE_AUTHORIZATION_REQUIRED",
        "{refused_hub}"
    );

    // Enable operations-center so admin can create a pairing code, then cashier pairs via registerDevice.
    let mut enable_ops = command(
        &admin_token,
        "modules.setActive",
        &json!({ "moduleId": "operations-center", "enabled": true }),
        81,
    );
    enable_ops
        .headers_mut()
        .insert("x-device-id", admin_dev_id.parse().unwrap());
    let enabled = send(&app, enable_ops).await;
    assert_eq!(enabled["result"]["data"]["enabled"], true, "{enabled}");

    let pcode_res = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "authority.createPairingCode",
                &json!({ "siteId": "s", "deviceName": "Caja Satelite" }),
            ),
        ),
    )
    .await;
    let pcode = pcode_res["result"]["data"]["code"]
        .as_str()
        .expect("pairing code")
        .to_string();
    let paired_reg = send(
        &app,
        signed(
            &cashier_token,
            post_mutation(
                "auth.registerDevice",
                &json!({
                    "kind": "hub_client",
                    "name": "Caja Satelite",
                    "pairingCode": pcode,
                }),
            ),
        ),
    )
    .await;
    assert!(
        paired_reg["result"]["data"]["deviceId"].is_string(),
        "{paired_reg}"
    );

    // 2. Staff PIN enrollment + switchStaff (with active resumed draft parked atomically).
    let mut set_pin_req = command(
        &admin_token,
        "users.setStaffPin",
        &json!({ "id": "u", "pin": "123456" }),
        83,
    );
    set_pin_req
        .headers_mut()
        .insert("x-device-id", admin_dev_id.parse().unwrap());
    let set_pin = send(&app, set_pin_req).await;
    assert_eq!(set_pin["result"]["data"]["hasPin"], true, "{set_pin}");

    let direct = rusqlite::Connection::open(&shop.config.db_path).unwrap();
    direct
        .execute(
            "INSERT INTO sales (
                id, tenant_id, created_by, sale_number, status,
                subtotal, tax_amount, discount_amount, total, currency_code,
                payment_method, resumed_by, resumed_device_id,
                created_at, updated_at
             ) VALUES (
                'draft-switch-1', 't', 'm', 'DRF-SW-1', 'draft',
                1000, 0, 0, 1000, 'COP', 'cash', 'm', ?1,
                '2026-06-15T10:00:00.000Z', '2026-06-15T10:00:00.000Z'
             )",
            [&admin_dev_id],
        )
        .unwrap();

    let mut switch_req = signed(
        &admin_token,
        post_mutation(
            "auth.switchStaff",
            &json!({ "targetUserId": "u", "pin": "123456" }),
        ),
    );
    switch_req
        .headers_mut()
        .insert("x-device-id", admin_dev_id.parse().unwrap());
    let switched = send(&app, switch_req).await;
    assert_eq!(switched["result"]["data"]["user"]["id"], "u", "{switched}");
    assert!(
        switched["result"]["data"]["sessionExpiresAt"].is_string(),
        "{switched}"
    );
    let parked_at: Option<String> = direct
        .query_row(
            "SELECT suspended_at FROM sales WHERE id = 'draft-switch-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        parked_at.is_some(),
        "switchStaff must park active resumed draft"
    );

    // 3. Recovery codes: status -> generate -> confirm -> policy -> recoverWithCode -> login with new password.
    let status0 = send(
        &app,
        signed(&admin_token, get_query("auth.recoveryCodeStatus", None)),
    )
    .await;
    assert_eq!(status0["result"]["data"]["configured"], false, "{status0}");
    assert_eq!(status0["result"]["data"]["allowOsAuth"], false);

    let generated = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "auth.generateRecoveryCode",
                &json!({ "currentPassword": PASSWORD }),
            ),
        ),
    )
    .await;
    let codes = generated["result"]["data"]["codes"]
        .as_array()
        .expect("codes array");
    assert_eq!(codes.len(), 5, "{generated}");
    let first_code = codes[0].as_str().unwrap().to_string();

    let confirmed = send(
        &app,
        signed(
            &admin_token,
            post_mutation("auth.confirmRecoveryCodes", &json!({})),
        ),
    )
    .await;
    assert_eq!(
        confirmed["result"]["data"]["confirmed"], true,
        "{confirmed}"
    );
    assert_eq!(confirmed["result"]["data"]["remainingCount"], 5);

    let pol_on = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "auth.updateAccountRecoveryPolicy",
                &json!({ "allowOsAuth": true, "currentPassword": PASSWORD }),
            ),
        ),
    )
    .await;
    assert_eq!(pol_on["result"]["data"]["allowOsAuth"], true, "{pol_on}");

    let recovered = send(
        &app,
        post_mutation(
            "auth.recoverWithCode",
            &json!({
                "email": "m@t.co",
                "recoveryCode": first_code,
                "newPassword": "new-recovered-password-123",
            }),
        ),
    )
    .await;
    assert_eq!(recovered["result"]["data"]["success"], true, "{recovered}");
    assert_eq!(recovered["result"]["data"]["remainingCount"], 4);

    // Log back in with recovered password and test changePassword (criticalCommand) + acknowledgeEmergencyRecovery.
    let new_admin_token = {
        let res = send(
            &app,
            post_mutation(
                "auth.login",
                &json!({ "email": "m@t.co", "password": "new-recovered-password-123" }),
            ),
        )
        .await;
        res["result"]["data"]["token"]
            .as_str()
            .expect("re-login token")
            .to_string()
    };

    // Register a fresh device for the admin so changePassword has an active device bound to admin.
    let admin_dev_2 = send(
        &app,
        signed(
            &new_admin_token,
            post_mutation(
                "auth.registerDevice",
                &json!({ "kind": "web", "name": "Admin Browser 2" }),
            ),
        ),
    )
    .await["result"]["data"]["deviceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Seed an emergency notice and acknowledge it.
    let notice_ts = "2026-06-15T12:00:00.000Z";
    direct
        .execute(
            "UPDATE user_password_metadata SET emergency_recovery_notice_at = ?1 WHERE user_id = 'm'",
            [notice_ts],
        )
        .unwrap();
    let status_with_notice = send(
        &app,
        signed(&new_admin_token, get_query("auth.recoveryCodeStatus", None)),
    )
    .await;
    assert_eq!(
        status_with_notice["result"]["data"]["emergencyRecoveryNotices"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{status_with_notice}"
    );
    let acked = send(
        &app,
        signed(
            &new_admin_token,
            post_mutation(
                "auth.acknowledgeEmergencyRecovery",
                &json!({ "notices": [{ "recoveredUserId": "m", "at": notice_ts }] }),
            ),
        ),
    )
    .await;
    assert_eq!(acked["result"]["data"]["acknowledged"], true, "{acked}");
    let status_after_ack = send(
        &app,
        signed(&new_admin_token, get_query("auth.recoveryCodeStatus", None)),
    )
    .await;
    assert_eq!(
        status_after_ack["result"]["data"]["emergencyRecoveryNotices"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "{status_after_ack}"
    );

    // Change password via criticalCommandProcedure.
    let mut chpwd_req = command(
        &new_admin_token,
        "auth.changePassword",
        &json!({
            "currentPassword": "new-recovered-password-123",
            "newPassword": "final-password-456",
        }),
        82,
    );
    chpwd_req
        .headers_mut()
        .insert("x-device-id", admin_dev_2.parse().unwrap());
    let changed = send(&app, chpwd_req).await;
    assert_eq!(changed["result"]["data"]["success"], true, "{changed}");

    // Old token must now fail, new password must login, and audit chain must remain valid.
    let old_me = send(&app, signed(&new_admin_token, get_query("auth.me", None))).await;
    assert_eq!(old_me["error"]["data"]["code"], "UNAUTHORIZED", "{old_me}");

    let final_token = {
        let res = send(
            &app,
            post_mutation(
                "auth.login",
                &json!({ "email": "m@t.co", "password": "final-password-456" }),
            ),
        )
        .await;
        res["result"]["data"]["token"]
            .as_str()
            .expect("final token")
            .to_string()
    };
    let chain = send(
        &app,
        signed(&final_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn products_variants_bundles_and_purchase_documents_contract() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-paired-s1', 't', 'hub_client', 'Paired S1', 'm', 'm', 1, 's', '2026-01-01', '2026-01-01');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
         VALUES ('p-shirt', 't', 'Camisa', 'CAM-1', 50000, 20000, 1, 1),
                ('p-combo', 't', 'Combo Desayuno', 'CMB-1', 15000, 0, 0, 1),
                ('p-comp1', 't', 'Cafe', 'CAF-1', 5000, 2000, 1, 1),
                ('p-comp2', 't', 'Pan', 'PAN-1', 3000, 1000, 1, 1);
         INSERT INTO providers (id, tenant_id, name) VALUES ('prov1', 't', 'Proveedor Uno');
         INSERT INTO purchases (id, tenant_id, purchase_number, provider_id, site_id, status,
                                subtotal, total, created_by, created_at, updated_at)
         VALUES ('pur-s1', 't', 'CMP-1', 'prov1', 's', 'completed', 10000, 10000, 'm', '2026-06-15', '2026-06-15'),
                ('pur-s2', 't', 'CMP-2', 'prov1', 's2', 'completed', 10000, 10000, 'm', '2026-06-15', '2026-06-15');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // 1. createVariantMatrix + getVariantMatrix (and cashier cost masking).
    let created = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "products.createVariantMatrix",
                &json!({
                    "parentProductId": "p-shirt",
                    "axes": [
                        { "name": "Talla", "values": ["M", "L"] },
                        { "name": "Color", "values": ["Rojo", "Azul"] }
                    ]
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        created["result"]["data"]["variants"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "{created}"
    );
    assert_eq!(
        created["result"]["data"]["variants"][0]["sku"],
        "CAM-1-M-ROJO"
    );

    let matrix_admin = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "products.getVariantMatrix",
                Some(&json!({ "parentProductId": "p-shirt" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        matrix_admin["result"]["data"]["variants"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "{matrix_admin}"
    );
    assert_eq!(
        matrix_admin["result"]["data"]["variants"][0]["cost"],
        20000.0
    );

    let matrix_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "products.getVariantMatrix",
                Some(&json!({ "parentProductId": "p-shirt" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        matrix_cashier["result"]["data"]["variants"][0]["cost"],
        Value::Null,
        "cashier must have cost masked: {matrix_cashier}"
    );

    // 2. setBundleComponents + getBundleComponents (and cashier cost masking).
    let set_bundle = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "products.setBundleComponents",
                &json!({
                    "productId": "p-combo",
                    "components": [
                        { "componentProductId": "p-comp1", "quantity": 1 },
                        { "componentProductId": "p-comp2", "quantity": 2 }
                    ]
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        set_bundle["result"]["data"].as_array().unwrap().len(),
        2,
        "{set_bundle}"
    );
    assert_eq!(set_bundle["result"]["data"][0]["componentName"], "Cafe");
    assert_eq!(set_bundle["result"]["data"][0]["unitCost"], 2000.0);

    let bundle_cashier = send(
        &app,
        signed(
            &cashier_token,
            get_query(
                "products.getBundleComponents",
                Some(&json!({ "productId": "p-combo" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        bundle_cashier["result"]["data"][0]["unitCost"],
        Value::Null,
        "{bundle_cashier}"
    );

    // 3. purchases.{setDocument,attachDocument,getDocument} + paired-site record guard + integrity check.
    let set_doc = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "purchases.setDocument",
                &json!({
                    "purchaseId": "pur-s1",
                    "documentType": "invoice",
                    "documentNumber": "FAC-001"
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        set_doc["result"]["data"]["documentNumber"], "FAC-001",
        "{set_doc}"
    );

    // Valid minimal PDF header base64 ("%PDF-1.7\ntest")
    let pdf_b64 = "JVBERi0xLjcKdGVzdA==";
    let attached = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "purchases.attachDocument",
                &json!({
                    "purchaseId": "pur-s1",
                    "fileName": "factura.pdf",
                    "mimeType": "application/pdf",
                    "documentBase64": format!("data:application/pdf;base64,{pdf_b64}")
                }),
            ),
        ),
    )
    .await;
    assert_eq!(attached["result"]["data"]["sizeBytes"], 13, "{attached}");

    // Duplicate attach -> CONFLICT.
    let dup_attach = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "purchases.attachDocument",
                &json!({
                    "purchaseId": "pur-s1",
                    "mimeType": "application/pdf",
                    "documentBase64": pdf_b64
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        dup_attach["error"]["data"]["code"], "CONFLICT",
        "{dup_attach}"
    );

    let fetched = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "purchases.getDocument",
                Some(&json!({ "purchaseId": "pur-s1" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        fetched["result"]["data"]["documentBase64"], pdf_b64,
        "{fetched}"
    );
    assert_eq!(fetched["result"]["data"]["fileName"], "factura.pdf");

    // Paired terminal on site 's' cannot access purchase document on site 's2'.
    let mut paired_req = signed(
        &admin_token,
        get_query(
            "purchases.getDocument",
            Some(&json!({ "purchaseId": "pur-s2" })),
        ),
    );
    paired_req
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let paired_res = send(&app, paired_req).await;
    assert_eq!(
        paired_res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{paired_res}"
    );

    // Audit chain stays valid across variant matrix, bundle, and purchase doc mutations.
    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn employee_shifts_schedule_breaks_and_attendance_contract() {
    let shop = Shop::new(
        "UPDATE cash_sessions SET status = 'closed', closed_at = '2026-01-01T00:00:00.000Z' WHERE id = 'cs';
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Web', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-cashier', 't', 'web', 'Cashier Web', 'u', 'u', 1, NULL, '2026-01-01', '2026-01-01');
         INSERT INTO employment_contracts (
            id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            time_zone, currency_code, pay_basis, pay_amount, costing_hourly_rate,
            version, created_by_user_id, updated_by_user_id, created_at, updated_at
         ) VALUES (
            'ec-u-1', 't', 'u', 's', 'Cashier', '2026-01-01', NULL,
            'America/Bogota', 'COP', 'hourly', 10000, NULL,
            1, 'm', 'm', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // 1. Breaks lifecycle: clockIn -> breaks.start -> breaks.current -> clockOut blocked -> breaks.end -> clockOut.
    let mut clock_in_req = command(
        &cashier_token,
        "employeeShifts.clockIn",
        &json!({ "siteId": "s" }),
        90,
    );
    clock_in_req
        .headers_mut()
        .insert("x-device-id", "dev-cashier".parse().unwrap());
    let shift = send(&app, clock_in_req).await;
    let shift_id = shift["result"]["data"]["id"]
        .as_str()
        .expect("shift id")
        .to_string();

    let mut brk_start_req = command(
        &cashier_token,
        "employeeShifts.breaks.start",
        &json!({}),
        91,
    );
    brk_start_req
        .headers_mut()
        .insert("x-device-id", "dev-cashier".parse().unwrap());
    let brk = send(&app, brk_start_req).await;
    assert!(brk["result"]["data"]["id"].is_string(), "{brk}");

    let brk_cur = send(
        &app,
        signed(
            &cashier_token,
            get_query("employeeShifts.breaks.current", None),
        ),
    )
    .await;
    assert_eq!(brk_cur["result"]["data"]["id"], brk["result"]["data"]["id"]);

    let mut brk_end_req = command(&cashier_token, "employeeShifts.breaks.end", &json!({}), 92);
    brk_end_req
        .headers_mut()
        .insert("x-device-id", "dev-cashier".parse().unwrap());
    let brk_ended = send(&app, brk_end_req).await;
    assert!(
        brk_ended["result"]["data"]["endedAt"].is_string(),
        "{brk_ended}"
    );

    let mut clock_out_req = command(&cashier_token, "employeeShifts.clockOut", &json!({}), 93);
    clock_out_req
        .headers_mut()
        .insert("x-device-id", "dev-cashier".parse().unwrap());
    let closed_shift = send(&app, clock_out_req).await;
    assert!(
        closed_shift["result"]["data"]["clockedOutAt"].is_string(),
        "{closed_shift}"
    );

    // 2. Schedule context + create + list + update + cancel (past shift for reconciliation, future shift for cancel).
    let ctx_res = send(
        &app,
        signed(
            &admin_token,
            get_query("employeeShifts.schedule.context", None),
        ),
    )
    .await;
    assert!(
        ctx_res["result"]["data"]["employees"]
            .as_array()
            .unwrap()
            .len()
            >= 2,
        "{ctx_res}"
    );

    let mut create_s1 = command(
        &admin_token,
        "employeeShifts.schedule.create",
        &json!({
            "userId": "u",
            "siteId": "s",
            "startDate": "2026-06-15",
            "startTime": "08:00",
            "endDate": "2026-06-15",
            "endTime": "16:00",
            "notes": "Morning shift"
        }),
        94,
    );
    create_s1
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let sched1 = send(&app, create_s1).await;
    let sched1_id = sched1["result"]["data"]["id"]
        .as_str()
        .expect("sched1 id")
        .to_string();

    let mut upd_s1 = command(
        &admin_token,
        "employeeShifts.schedule.update",
        &json!({
            "id": sched1_id,
            "version": 1,
            "userId": "u",
            "siteId": "s",
            "startDate": "2026-06-15",
            "startTime": "08:00",
            "endDate": "2026-06-15",
            "endTime": "17:00",
            "notes": "Extended shift"
        }),
        95,
    );
    upd_s1
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let sched1_v2 = send(&app, upd_s1).await;
    assert_eq!(sched1_v2["result"]["data"]["version"], 2, "{sched1_v2}");

    let listed_sched = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.schedule.list",
                Some(&json!({ "fromDate": "2026-06-14", "toDate": "2026-06-20" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        listed_sched["result"]["data"].as_array().unwrap().len(),
        1,
        "{listed_sched}"
    );

    // 3. Attendance correction on closed shift -> moves shift onto 2026-06-15 08:00..18:00 (10h -> 1h OT).
    let mut corr_req = command(
        &admin_token,
        "employeeShifts.attendance.corrections.create",
        &json!({
            "employeeShiftId": shift_id,
            "expectedVersion": 0,
            "startDate": "2026-06-15",
            "startTime": "08:00",
            "endDate": "2026-06-15",
            "endTime": "18:00",
            "breaks": [{
                "startDate": "2026-06-15",
                "startTime": "12:00",
                "endDate": "2026-06-15",
                "endTime": "12:30"
            }],
            "reason": "Corrected timestamps to match store log"
        }),
        96,
    );
    corr_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let corr = send(&app, corr_req).await;
    assert_eq!(corr["result"]["data"]["version"], 1, "{corr}");

    let corr_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.corrections.list",
                Some(&json!({ "employeeShiftId": shift_id })),
            ),
        ),
    )
    .await;
    assert_eq!(corr_list["result"]["data"].as_array().unwrap().len(), 1);

    // 4. Attendance list, export, and operational costs.
    let att_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.list",
                Some(&json!({ "fromDate": "2026-06-15", "toDate": "2026-06-16" })),
            ),
        ),
    )
    .await;
    assert_eq!(att_list["result"]["data"]["total"], 1, "{att_list}");
    assert_eq!(
        att_list["result"]["data"]["rows"][0]["workedSeconds"],
        9 * 3600 + 1800
    );

    let att_export = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.export",
                Some(&json!({ "fromDate": "2026-06-15", "toDate": "2026-06-16" })),
            ),
        ),
    )
    .await;
    assert_eq!(att_export["result"]["data"]["total"], 1);
    assert!(att_export["result"]["data"].get("page").is_none());

    let costs = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.costs",
                Some(&json!({ "fromDate": "2026-06-15", "toDate": "2026-06-16" })),
            ),
        ),
    )
    .await;
    assert_eq!(costs["result"]["data"]["totals"][0]["currencyCode"], "COP");
    assert_eq!(
        costs["result"]["data"]["totals"][0]["amount"], 95000.0,
        "{costs}"
    );

    // 5. Plan-vs-actual list, candidates, and record reconciliation.
    let pa_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.planActual.list",
                Some(&json!({ "fromDate": "2026-06-15", "toDate": "2026-06-16" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        pa_list["result"]["data"]["items"].as_array().unwrap().len(),
        1,
        "{pa_list}"
    );

    let candidates = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "employeeShifts.attendance.planActual.candidates",
                Some(&json!({ "scheduledShiftId": sched1_id })),
            ),
        ),
    )
    .await;
    assert_eq!(
        candidates["result"]["data"].as_array().unwrap().len(),
        1,
        "{candidates}"
    );

    let mut rec_req = command(
        &admin_token,
        "employeeShifts.attendance.planActual.record",
        &json!({
            "scheduledShiftId": sched1_id,
            "scheduledShiftVersion": 2,
            "expectedVersion": 0,
            "outcome": "attended",
            "employeeShiftId": shift_id,
            "reason": "Matched employee shift to planned schedule"
        }),
        97,
    );
    rec_req
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let rec = send(&app, rec_req).await;
    assert_eq!(rec["result"]["data"]["outcome"], "attended", "{rec}");
    assert_eq!(rec["result"]["data"]["version"], 1);

    // Reconciled schedule is frozen and cannot be cancelled.
    let mut cancel_frozen = command(
        &admin_token,
        "employeeShifts.schedule.cancel",
        &json!({ "id": sched1_id, "version": 2 }),
        98,
    );
    cancel_frozen
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let frozen_res = send(&app, cancel_frozen).await;
    assert_eq!(
        frozen_res["error"]["data"]["errorCode"], "SCHEDULE_SHIFT_RECONCILED",
        "{frozen_res}"
    );

    // Create & cancel a separate un-reconciled schedule.
    let mut create_s2 = command(
        &admin_token,
        "employeeShifts.schedule.create",
        &json!({
            "userId": "u",
            "siteId": "s",
            "startDate": "2026-06-18",
            "startTime": "09:00",
            "endDate": "2026-06-18",
            "endTime": "17:00"
        }),
        99,
    );
    create_s2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let sched2_id = send(&app, create_s2).await["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut cancel_s2 = command(
        &admin_token,
        "employeeShifts.schedule.cancel",
        &json!({ "id": sched2_id, "version": 1 }),
        10,
    );
    cancel_s2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let cancelled = send(&app, cancel_s2).await;
    assert_eq!(
        cancelled["result"]["data"]["status"], "cancelled",
        "{cancelled}"
    );

    // Verify audit chain stays valid across all shift/break/schedule/attendance/reconciliation writes.
    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn workforce_contracts_time_off_and_availability_contract() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO users (id, email, name, password_hash, role, tenant_id, is_active, session_version)
         SELECT 'mgr', 'mgr@t.co', 'Manager', password_hash, 'manager', 't', 1, 1 FROM users WHERE id = 'm';
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Web', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-mgr', 't', 'web', 'Mgr Web', 'mgr', 'mgr', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-paired-s1', 't', 'hub_client', 'Paired S1', 'm', 'm', 1, 's', '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let mgr_token = login(&app, "mgr@t.co").await;

    // 1. Employment contracts: context -> create (admin only) -> get -> list -> assignments (manager hides pay & admins) -> replace -> end -> void -> events.
    let ctx_res = send(
        &app,
        signed(&admin_token, get_query("workforce.contracts.context", None)),
    )
    .await;
    assert_eq!(
        ctx_res["result"]["data"]["currencyCode"], "COP",
        "{ctx_res}"
    );

    let mgr_ctx = send(
        &app,
        signed(&mgr_token, get_query("workforce.contracts.context", None)),
    )
    .await;
    assert_eq!(mgr_ctx["error"]["data"]["code"], "FORBIDDEN", "{mgr_ctx}");

    let mut create_c1 = command(
        &admin_token,
        "workforce.contracts.create",
        &json!({
            "terms": {
                "userId": "u",
                "siteId": "s",
                "position": "Cashier",
                "effectiveFrom": "2026-01-01",
                "effectiveUntil": null,
                "currencyCode": "COP",
                "pay": { "basis": "hourly", "amount": 12000 }
            },
            "reason": "Initial hiring terms for main store cashier"
        }),
        1,
    );
    create_c1
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let c1 = send(&app, create_c1).await;
    let c1_id = c1["result"]["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("contract id: {c1}"))
        .to_string();
    assert_eq!(c1["result"]["data"]["version"], 1, "{c1}");

    // Currency mismatch is rejected with EMPLOYMENT_CONTRACT_CURRENCY_MISMATCH.
    let mut bad_cur = command(
        &admin_token,
        "workforce.contracts.create",
        &json!({
            "terms": {
                "userId": "mgr",
                "siteId": "s",
                "position": "Manager",
                "effectiveFrom": "2026-01-01",
                "effectiveUntil": null,
                "currencyCode": "USD",
                "pay": { "basis": "monthly", "amount": 1000, "costingHourlyRate": 10 }
            },
            "reason": "Mismatched currency test contract reason"
        }),
        2,
    );
    bad_cur
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let bad_cur_res = send(&app, bad_cur).await;
    assert_eq!(
        bad_cur_res["error"]["data"]["errorCode"], "EMPLOYMENT_CONTRACT_CURRENCY_MISMATCH",
        "{bad_cur_res}"
    );

    // Manager-safe assignments list omits pay fields and hides admin contracts.
    let assign_res = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.assignments",
                Some(&json!({ "onDate": "2026-03-01" })),
            ),
        ),
    )
    .await;
    let assign_items = assign_res["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(assign_items.len(), 1, "{assign_res}");
    assert!(assign_items[0].get("payAmount").is_none(), "{assign_res}");

    // Admin get + list + replace + end + void + events.
    let got_c1 = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.contracts.get",
                Some(&json!({ "id": c1_id, "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(got_c1["result"]["data"]["payBasis"], "hourly", "{got_c1}");

    let mut replace_c1 = command(
        &admin_token,
        "workforce.contracts.replace",
        &json!({
            "id": c1_id,
            "siteId": "s",
            "expectedVersion": 1,
            "reason": "Annual compensation adjustment to monthly salary",
            "terms": {
                "userId": "u",
                "siteId": "s",
                "position": "Lead Cashier",
                "effectiveFrom": "2026-06-01",
                "effectiveUntil": null,
                "currencyCode": "COP",
                "pay": { "basis": "monthly", "amount": 2000000, "costingHourlyRate": 11000 }
            }
        }),
        3,
    );
    replace_c1
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let c2 = send(&app, replace_c1).await;
    let c2_id = c2["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(c2_id, c1_id, "{c2}");

    let mut end_c2 = command(
        &admin_token,
        "workforce.contracts.end",
        &json!({
            "id": c2_id,
            "siteId": "s",
            "expectedVersion": 1,
            "effectiveUntil": "2026-12-31",
            "reason": "Scheduled end of fixed term employment period"
        }),
        4,
    );
    end_c2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let c2_ended = send(&app, end_c2).await;
    assert_eq!(c2_ended["result"]["data"]["version"], 2, "{c2_ended}");

    let mut void_c2 = command(
        &admin_token,
        "workforce.contracts.void",
        &json!({
            "id": c2_id,
            "siteId": "s",
            "expectedVersion": 2,
            "reason": "Voiding superseded draft entry after review"
        }),
        5,
    );
    void_c2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let c2_voided = send(&app, void_c2).await;
    assert_eq!(c2_voided["result"]["data"]["version"], 3, "{c2_voided}");

    let c2_events = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.contracts.events",
                Some(&json!({ "id": c2_id, "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        c2_events["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "{c2_events}"
    );

    let contracts_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.contracts.list",
                Some(&json!({ "includeVoided": true })),
            ),
        ),
    )
    .await;
    assert_eq!(
        contracts_list["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{contracts_list}"
    );

    // 2. Time-off: employees -> create -> overlap rejected -> self-approval rejected -> approve -> cancel -> events.
    let to_emps = send(
        &app,
        signed(&mgr_token, get_query("workforce.timeOff.employees", None)),
    )
    .await;
    let emp_ids: Vec<&str> = to_emps["result"]["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(
        emp_ids.contains(&"u") && !emp_ids.contains(&"m"),
        "{to_emps}"
    );

    let mut create_to = command(
        &mgr_token,
        "workforce.timeOff.create",
        &json!({
            "userId": "mgr",
            "siteId": "s",
            "kind": "vacation",
            "fromDate": "2026-07-01",
            "untilDate": "2026-07-05",
            "reason": "Scheduled family vacation request for July"
        }),
        6,
    );
    create_to
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let to1 = send(&app, create_to).await;
    let to1_id = to1["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(to1["result"]["data"]["status"], "pending", "{to1}");

    // Self-approval is blocked with TIME_OFF_SELF_APPROVAL.
    let mut self_approve = command(
        &mgr_token,
        "workforce.timeOff.advance",
        &json!({
            "id": to1_id,
            "siteId": "s",
            "expectedVersion": 1,
            "status": "approved",
            "reason": "Attempting self approval should be blocked"
        }),
        7,
    );
    self_approve
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let self_res = send(&app, self_approve).await;
    assert_eq!(
        self_res["error"]["data"]["errorCode"], "TIME_OFF_SELF_APPROVAL",
        "{self_res}"
    );

    // Admin approves, then cancels.
    let mut approve_to = command(
        &admin_token,
        "workforce.timeOff.advance",
        &json!({
            "id": to1_id,
            "siteId": "s",
            "expectedVersion": 1,
            "status": "approved",
            "reason": "Approved vacation with store coverage ready"
        }),
        8,
    );
    approve_to
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let to1_app = send(&app, approve_to).await;
    assert_eq!(to1_app["result"]["data"]["status"], "approved", "{to1_app}");

    let to1_get = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.timeOff.get",
                Some(&json!({ "id": to1_id, "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        to1_get["result"]["data"]["approvedByUserId"], "m",
        "{to1_get}"
    );

    let to_list = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.timeOff.list",
                Some(&json!({ "fromDate": "2026-07-01", "untilDate": "2026-07-10" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        to_list["result"]["data"]["items"].as_array().unwrap().len(),
        1,
        "{to_list}"
    );

    let to_events = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "workforce.timeOff.events",
                Some(&json!({ "id": to1_id, "siteId": "s" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        to_events["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{to_events}"
    );

    // 3. Availability: employees -> create -> get -> list -> replace (split) -> void -> events.
    let av_emps = send(
        &app,
        signed(
            &admin_token,
            get_query("workforce.availability.employees", None),
        ),
    )
    .await;
    assert!(
        av_emps["result"]["data"]["items"].as_array().unwrap().len() >= 2,
        "{av_emps}"
    );

    let mut create_av = command(
        &mgr_token,
        "workforce.availability.create",
        &json!({
            "userId": "u",
            "fromDate": "2026-08-01",
            "untilDate": null,
            "slots": [
                { "weekday": 1, "startMinute": 480, "endMinute": 1080 },
                { "weekday": 2, "startMinute": 480, "endMinute": 1080 }
            ],
            "reason": "Standard weekday daytime availability policy"
        }),
        9,
    );
    create_av
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let av1 = send(&app, create_av).await;
    let av1_id = av1["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(av1["result"]["data"]["status"], "active", "{av1}");

    let av1_get = send(
        &app,
        signed(
            &mgr_token,
            get_query("workforce.availability.get", Some(&json!({ "id": av1_id }))),
        ),
    )
    .await;
    assert_eq!(
        av1_get["result"]["data"]["slots"].as_array().unwrap().len(),
        2,
        "{av1_get}"
    );

    let mut rep_av = command(
        &mgr_token,
        "workforce.availability.replace",
        &json!({
            "id": av1_id,
            "expectedVersion": 1,
            "fromDate": "2026-09-01",
            "slots": [
                { "weekday": 1, "startMinute": 540, "endMinute": 1020 }
            ],
            "reason": "Updated semester schedule starting September"
        }),
        10,
    );
    rep_av
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let av2 = send(&app, rep_av).await;
    let av2_id = av2["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(av2["result"]["data"]["previous"]["id"], av1_id, "{av2}");
    assert_eq!(av2["result"]["data"]["previous"]["version"], 2, "{av2}");

    let mut void_av = command(
        &mgr_token,
        "workforce.availability.void",
        &json!({
            "id": av2_id,
            "expectedVersion": 1,
            "reason": "Voiding temporary semester availability window"
        }),
        11,
    );
    void_av
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let av2_voided = send(&app, void_av).await;
    assert_eq!(
        av2_voided["result"]["data"]["status"], "voided",
        "{av2_voided}"
    );

    let av_list = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.availability.list",
                Some(&json!({ "includeVoided": true })),
            ),
        ),
    )
    .await;
    assert_eq!(
        av_list["result"]["data"]["items"].as_array().unwrap().len(),
        2,
        "{av_list}"
    );

    let av2_events = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.availability.events",
                Some(&json!({ "id": av2_id })),
            ),
        ),
    )
    .await;
    assert_eq!(
        av2_events["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{av2_events}"
    );

    // Paired terminal on site 's' is blocked from creating contract for site 's2'.
    let mut paired_bad = command(
        &admin_token,
        "workforce.contracts.create",
        &json!({
            "terms": {
                "userId": "mgr",
                "siteId": "s2",
                "position": "Manager",
                "effectiveFrom": "2026-01-01",
                "effectiveUntil": null,
                "currencyCode": "COP",
                "pay": { "basis": "hourly", "amount": 15000 }
            },
            "reason": "Cross-site contract from paired terminal"
        }),
        12,
    );
    paired_bad
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let paired_res = send(&app, paired_bad).await;
    assert_eq!(
        paired_res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{paired_res}"
    );

    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn workforce_shift_swaps_and_schedule_plans_contract() {
    use chrono::Datelike;

    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't', 'co', 'Site 2');
         INSERT INTO users (id, email, name, password_hash, role, tenant_id, is_active, session_version)
         SELECT 'c2', 'c2@t.co', 'Cashier Two', password_hash, 'cashier', 't', 1, 1 FROM users WHERE id = 'u';
         INSERT INTO users (id, email, name, password_hash, role, tenant_id, is_active, session_version)
         SELECT 'mgr', 'mgr@t.co', 'Manager', password_hash, 'manager', 't', 1, 1 FROM users WHERE id = 'm';
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, paired_site_id, created_at, updated_at)
         VALUES ('dev-admin', 't', 'web', 'Admin Web', 'm', 'm', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-mgr', 't', 'web', 'Mgr Web', 'mgr', 'mgr', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-u', 't', 'web', 'Cashier 1 Web', 'u', 'u', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-c2', 't', 'web', 'Cashier 2 Web', 'c2', 'c2', 1, NULL, '2026-01-01', '2026-01-01'),
                ('dev-paired-s1', 't', 'hub_client', 'Paired S1', 'm', 'm', 1, 's', '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let mgr_token = login(&app, "mgr@t.co").await;
    let u_token = login(&app, "u@t.co").await;
    let c2_token = login(&app, "c2@t.co").await;

    let today = chrono::Utc::now().date_naive();
    let mut monday = today + chrono::Duration::days(14);
    while monday.weekday().number_from_monday() != 1 {
        monday += chrono::Duration::days(1);
    }
    let anchor = monday.format("%Y-%m-%d").to_string();
    let from_date = anchor.clone();
    let until_date = (monday + chrono::Duration::days(7))
        .format("%Y-%m-%d")
        .to_string();

    // 1. Schedule plans: employees -> create -> get -> list -> regenerate -> publish -> discard separate draft.
    let plan_emps = send(
        &app,
        signed(
            &mgr_token,
            get_query("workforce.schedulePlans.employees", None),
        ),
    )
    .await;
    assert!(
        plan_emps["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len()
            >= 2,
        "{plan_emps}"
    );

    let mut create_p1 = command(
        &mgr_token,
        "workforce.schedulePlans.create",
        &json!({
            "title": "Weekly Plan A",
            "recurrence": {
                "siteId": "s",
                "fromDate": from_date,
                "untilDate": until_date,
                "anchorWeekStart": anchor,
                "rules": [
                    {
                        "id": "rule-u",
                        "userId": "u",
                        "weekdays": [1],
                        "intervalWeeks": 1,
                        "startTime": "08:00",
                        "endTime": "16:00",
                        "endDayOffset": 0,
                        "notes": "Morning shift"
                    },
                    {
                        "id": "rule-c2",
                        "userId": "c2",
                        "weekdays": [2],
                        "intervalWeeks": 1,
                        "startTime": "08:00",
                        "endTime": "16:00",
                        "endDayOffset": 0,
                        "notes": null
                    }
                ]
            }
        }),
        21,
    );
    create_p1
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let p1 = send(&app, create_p1).await;
    let p1_id = p1["result"]["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("plan id: {p1}"))
        .to_string();
    assert_eq!(p1["result"]["data"]["occurrenceCount"], 2, "{p1}");

    let p1_display = send(
        &app,
        signed(
            &mgr_token,
            get_query("workforce.schedulePlans.get", Some(&json!({ "id": p1_id }))),
        ),
    )
    .await;
    assert_eq!(
        p1_display["result"]["data"]["display"]["site"]["id"], "s",
        "{p1_display}"
    );
    assert_eq!(
        p1_display["result"]["data"]["occurrences"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{p1_display}"
    );

    let mut regen_p1 = command(
        &mgr_token,
        "workforce.schedulePlans.regenerate",
        &json!({
            "id": p1_id,
            "expectedVersion": 1,
            "title": "Weekly Plan A v2",
            "reason": "Adjusting shift start time after review",
            "recurrence": {
                "siteId": "s",
                "fromDate": from_date,
                "untilDate": until_date,
                "anchorWeekStart": anchor,
                "rules": [
                    {
                        "id": "rule-u",
                        "userId": "u",
                        "weekdays": [1],
                        "intervalWeeks": 1,
                        "startTime": "09:00",
                        "endTime": "17:00",
                        "endDayOffset": 0,
                        "notes": "Updated morning"
                    },
                    {
                        "id": "rule-c2",
                        "userId": "c2",
                        "weekdays": [2],
                        "intervalWeeks": 1,
                        "startTime": "09:00",
                        "endTime": "17:00",
                        "endDayOffset": 0,
                        "notes": null
                    }
                ]
            }
        }),
        22,
    );
    regen_p1
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let p1_v2 = send(&app, regen_p1).await;
    assert_eq!(p1_v2["result"]["data"]["version"], 2, "{p1_v2}");

    let mut pub_p1 = command(
        &mgr_token,
        "workforce.schedulePlans.publish",
        &json!({ "id": p1_id, "expectedVersion": 2 }),
        23,
    );
    pub_p1
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let p1_pub = send(&app, pub_p1).await;
    assert_eq!(p1_pub["result"]["data"]["status"], "published", "{p1_pub}");

    // Paired terminal on site 's' cannot read a schedule plan belonging to site 's2'.
    let mut create_p2 = command(
        &admin_token,
        "workforce.schedulePlans.create",
        &json!({
            "title": "Site 2 Plan",
            "recurrence": {
                "siteId": "s2",
                "fromDate": from_date,
                "untilDate": until_date,
                "anchorWeekStart": anchor,
                "rules": [
                    {
                        "id": "rule-s2",
                        "userId": "u",
                        "weekdays": [4],
                        "intervalWeeks": 1,
                        "startTime": "09:00",
                        "endTime": "17:00",
                        "endDayOffset": 0,
                        "notes": null
                    }
                ]
            }
        }),
        24,
    );
    create_p2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let p2_id = send(&app, create_p2).await["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut paired_plan_get = signed(
        &admin_token,
        get_query("workforce.schedulePlans.get", Some(&json!({ "id": p2_id }))),
    );
    paired_plan_get
        .headers_mut()
        .insert("x-device-id", "dev-paired-s1".parse().unwrap());
    let paired_plan_res = send(&app, paired_plan_get).await;
    assert_eq!(
        paired_plan_res["error"]["data"]["errorCode"], "DEVICE_PAIRED_SITE_MISMATCH",
        "{paired_plan_res}"
    );

    let mut disc_p2 = command(
        &admin_token,
        "workforce.schedulePlans.discard",
        &json!({
            "id": p2_id,
            "expectedVersion": 1,
            "reason": "Site two schedule no longer needed this week"
        }),
        25,
    );
    disc_p2
        .headers_mut()
        .insert("x-device-id", "dev-admin".parse().unwrap());
    let p2_disc = send(&app, disc_p2).await;
    assert_eq!(
        p2_disc["result"]["data"]["status"], "discarded",
        "{p2_disc}"
    );

    let plans_s1 = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.schedulePlans.list",
                Some(&json!({ "siteId": "s", "status": "published" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        plans_s1["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{plans_s1}"
    );

    // 2. Shift swaps using the two published shifts from p1:
    let my_shifts = send(
        &app,
        signed(&u_token, get_query("workforce.shiftSwaps.myShifts", None)),
    )
    .await;
    let u_shifts = my_shifts["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(u_shifts.len(), 1, "{my_shifts}");
    let offered_id = u_shifts[0]["id"].as_str().unwrap().to_string();
    let offered_ver = u_shifts[0]["version"].as_i64().unwrap();

    let cands = send(
        &app,
        signed(
            &u_token,
            get_query(
                "workforce.shiftSwaps.candidates",
                Some(&json!({ "offeredShiftId": offered_id, "offeredVersion": offered_ver })),
            ),
        ),
    )
    .await;
    let cand_items = cands["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(cand_items.len(), 1, "{cands}");
    let req_id = cand_items[0]["id"].as_str().unwrap().to_string();
    let req_ver = cand_items[0]["version"].as_i64().unwrap();

    let mut create_sw = command(
        &u_token,
        "workforce.shiftSwaps.create",
        &json!({
            "offeredShiftId": offered_id,
            "requestedShiftId": req_id,
            "offeredVersion": offered_ver,
            "requestedVersion": req_ver,
            "reason": "Need Monday off for personal appointment"
        }),
        26,
    );
    create_sw
        .headers_mut()
        .insert("x-device-id", "dev-u".parse().unwrap());
    let sw1 = send(&app, create_sw).await;
    let sw1_id = sw1["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(sw1["result"]["data"]["status"], "requested", "{sw1}");

    let c2_mine = send(
        &app,
        signed(&c2_token, get_query("workforce.shiftSwaps.mine", None)),
    )
    .await;
    assert_eq!(
        c2_mine["result"]["data"]["items"].as_array().unwrap().len(),
        1,
        "{c2_mine}"
    );
    assert!(
        c2_mine["result"]["data"]["items"][0]["offered"]
            .get("fingerprint")
            .is_none(),
        "{c2_mine}"
    );

    let mut accept_sw = command(
        &c2_token,
        "workforce.shiftSwaps.respond",
        &json!({ "id": sw1_id, "expectedVersion": 1, "status": "accepted" }),
        27,
    );
    accept_sw
        .headers_mut()
        .insert("x-device-id", "dev-c2".parse().unwrap());
    let sw1_acc = send(&app, accept_sw).await;
    assert_eq!(sw1_acc["result"]["data"]["status"], "accepted", "{sw1_acc}");

    let inbox = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.shiftSwaps.managerInbox",
                Some(&json!({ "status": "accepted" })),
            ),
        ),
    )
    .await;
    assert_eq!(
        inbox["result"]["data"]["items"].as_array().unwrap().len(),
        1,
        "{inbox}"
    );

    let mut approve_sw = command(
        &mgr_token,
        "workforce.shiftSwaps.decide",
        &json!({ "id": sw1_id, "expectedVersion": 2, "status": "approved" }),
        28,
    );
    approve_sw
        .headers_mut()
        .insert("x-device-id", "dev-mgr".parse().unwrap());
    let sw1_app = send(&app, approve_sw).await;
    assert_eq!(sw1_app["result"]["data"]["status"], "approved", "{sw1_app}");

    let sw_events = send(
        &app,
        signed(
            &mgr_token,
            get_query(
                "workforce.shiftSwaps.events",
                Some(&json!({ "id": sw1_id })),
            ),
        ),
    )
    .await;
    assert_eq!(
        sw_events["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "{sw_events}"
    );

    let u_after = send(
        &app,
        signed(&u_token, get_query("workforce.shiftSwaps.myShifts", None)),
    )
    .await;
    let u_after_items = u_after["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(u_after_items.len(), 1, "{u_after}");
    assert_ne!(u_after_items[0]["id"], offered_id, "{u_after}");

    let chain = send(
        &app,
        signed(&admin_token, get_query("auditLogs.verifyChain", None)),
    )
    .await;
    assert_eq!(chain["result"]["data"]["valid"], true, "{chain}");
}

#[tokio::test]
async fn pr887_review_regression_contract() {
    let shop = Shop::new(
        "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
         VALUES ('mgr', 't', 'mgr@t.co', 'Manager',
                 (SELECT password_hash FROM users WHERE id = 'm'), 'manager');
         INSERT INTO products (id, tenant_id, name, sku, barcode, price, cost, tracks_stock, is_active)
         VALUES ('p-shirt', 't', 'Camisa', 'CAM-1', '7701234567897', 50000, 20000, 1, 1),
                ('p-combo', 't', 'Combo', 'CMB-1', NULL, 15000, 0, 0, 1),
                ('p-comp1', 't', 'Cafe', 'CAF-1', NULL, 5000, 2000, 1, 1);
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, created_at, updated_at)
         VALUES ('dev-u', 't', 'web', 'Cashier Web', 'u', 'u', 1, '2026-01-01', '2026-01-01'),
                ('dev-m', 't', 'web', 'Admin Web', 'm', 'm', 1, '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let admin_token = login(&app, "m@t.co").await;
    let mgr_token = login(&app, "mgr@t.co").await;
    let cashier_token = login(&app, "u@t.co").await;

    // 1. auth.switchStaff rate-limit errorDetails omits internal composite key.
    let mut set_pin_req = command(
        &admin_token,
        "users.setStaffPin",
        &json!({ "id": "u", "pin": "482913" }),
        1,
    );
    set_pin_req
        .headers_mut()
        .insert("x-device-id", "dev-m".parse().unwrap());
    let set_pin = send(&app, set_pin_req).await;
    assert!(set_pin.get("result").is_some(), "{set_pin}");
    for _ in 0..5 {
        let mut bad = signed(
            &admin_token,
            post_mutation(
                "auth.switchStaff",
                &json!({ "targetUserId": "u", "pin": "000000" }),
            ),
        );
        bad.headers_mut()
            .insert("x-device-id", "dev-m".parse().unwrap());
        let resp = send(&app, bad).await;
        assert_eq!(
            resp["error"]["data"]["errorCode"], "AUTH_STAFF_PIN_INVALID",
            "{resp}"
        );
    }
    let mut throttled = signed(
        &admin_token,
        post_mutation(
            "auth.switchStaff",
            &json!({ "targetUserId": "u", "pin": "482913" }),
        ),
    );
    throttled
        .headers_mut()
        .insert("x-device-id", "dev-m".parse().unwrap());
    let throttled_resp = send(&app, throttled).await;
    assert_eq!(
        throttled_resp["error"]["data"]["errorCode"], "AUTH_RATE_LIMIT_EXCEEDED",
        "{throttled_resp}"
    );
    assert!(
        throttled_resp["error"]["data"]["errorDetails"]
            .get("key")
            .is_none(),
        "must not leak internal key: {throttled_resp}"
    );

    // 2. auth.recoverWithCode concurrent burst enforces the 5-attempt cap atomically.
    let mut handles = Vec::new();
    for _ in 0..6 {
        let router = app.clone();
        handles.push(tokio::spawn(async move {
            send(
                &router,
                post_mutation(
                    "auth.recoverWithCode",
                    &json!({
                        "email": "burst@t.co",
                        "recoveryCode": "AAAA-BBBB-CCCC-DDDD-EEEE",
                        "newPassword": "NewPassword123!"
                    }),
                ),
            )
            .await
        }));
    }
    let mut rate_limited = 0usize;
    for h in handles {
        let resp = h.await.unwrap();
        if resp["error"]["data"]["errorCode"] == "AUTH_RATE_LIMIT_EXCEEDED" {
            rate_limited += 1;
        }
    }
    assert_eq!(
        rate_limited, 1,
        "exactly 1 of 6 concurrent recovery attempts must be rate limited"
    );

    // 3. createVariantMatrix preserves parent barcode in sync_outbox; getVariantMatrix omits siteStock.
    let created = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "products.createVariantMatrix",
                &json!({
                    "parentProductId": "p-shirt",
                    "axes": [{ "name": "Talla", "values": ["M"] }]
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        created["result"]["data"]["variants"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{created}"
    );
    let db = Connection::open(shop.config.db_path.clone()).unwrap();
    let parent_payload: String = db
        .query_row(
            "SELECT payload FROM sync_outbox
             WHERE entity_type = 'products' AND entity_id = 'p-shirt' AND operation = 'update'
             ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let parent_json: Value = serde_json::from_str(&parent_payload).unwrap();
    assert_eq!(parent_json["barcode"], "7701234567897", "{parent_json}");
    let variant_id = created["result"]["data"]["variants"][0]["id"]
        .as_str()
        .unwrap();
    let variant_payload: String = db
        .query_row(
            "SELECT payload FROM sync_outbox
             WHERE entity_type = 'products' AND entity_id = ?1 AND operation = 'create'
             ORDER BY rowid DESC LIMIT 1",
            [variant_id],
            |r| r.get(0),
        )
        .unwrap();
    let variant_json: Value = serde_json::from_str(&variant_payload).unwrap();
    assert!(variant_json["barcode"].is_null(), "{variant_json}");

    let matrix = send(
        &app,
        signed(
            &admin_token,
            get_query(
                "products.getVariantMatrix",
                Some(&json!({ "parentProductId": "p-shirt" })),
            ),
        ),
    )
    .await;
    assert!(
        matrix["result"]["data"]["parent"]
            .get("siteStock")
            .is_none(),
        "getVariantMatrix parent must omit siteStock: {matrix}"
    );

    // 4. setBundleComponents rejects tiny positive quantities that round to 0.
    let tiny_bundle = send(
        &app,
        signed(
            &admin_token,
            post_mutation(
                "products.setBundleComponents",
                &json!({
                    "productId": "p-combo",
                    "components": [{ "componentProductId": "p-comp1", "quantity": 1e-7 }]
                }),
            ),
        ),
    )
    .await;
    assert_eq!(
        tiny_bundle["error"]["data"]["code"], "BAD_REQUEST",
        "{tiny_bundle}"
    );

    // 5. Invalid calendar date returns domain errorCode SCHEDULE_WINDOW_INVALID.
    let mut bad_date = command(
        &admin_token,
        "employeeShifts.schedule.create",
        &json!({
            "userId": "u",
            "siteId": "s",
            "startDate": "2026-02-30",
            "startTime": "08:00",
            "endDate": "2026-02-30",
            "endTime": "12:00"
        }),
        2,
    );
    bad_date
        .headers_mut()
        .insert("x-device-id", "dev-m".parse().unwrap());
    let bad_date_resp = send(&app, bad_date).await;
    assert_eq!(
        bad_date_resp["error"]["data"]["errorCode"], "SCHEDULE_WINDOW_INVALID",
        "{bad_date_resp}"
    );

    // 6. Role guards execute before input validation on attendance.costs.
    let costs_forbidden = send(
        &app,
        signed(
            &mgr_token,
            get_query("employeeShifts.attendance.costs", Some(&json!({}))),
        ),
    )
    .await;
    assert_eq!(
        costs_forbidden["error"]["data"]["code"], "FORBIDDEN",
        "{costs_forbidden}"
    );

    // 7. clockOut / breaks.start / breaks.end reject omitted input body.
    for (idx, path) in [
        "employeeShifts.clockOut",
        "employeeShifts.breaks.start",
        "employeeShifts.breaks.end",
    ]
    .iter()
    .enumerate()
    {
        let req = Request::post(format!("/api/trpc/{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {cashier_token}"))
            .header("x-device-id", "dev-u")
            .header(
                "x-puntovivo-envelope",
                json!({
                    "operationId": format!("00000000-0000-4000-8000-00000000010{idx}"),
                    "idempotencyKey": format!("11111111-1111-4000-8000-00000000010{idx}"),
                    "clientCreatedAt": "2026-06-15T12:00:00.000Z"
                })
                .to_string(),
            )
            .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
            .body(Body::empty())
            .unwrap();
        let resp = send(&app, req).await;
        assert_eq!(
            resp["error"]["data"]["code"], "BAD_REQUEST",
            "{path} must reject omitted input: {resp}"
        );
    }

    // 8. workforce.contracts.create rejects sub-epsilon money values with BAD_REQUEST.
    let mut bad_money = command(
        &admin_token,
        "workforce.contracts.create",
        &json!({
            "terms": {
                "userId": "u",
                "siteId": "s",
                "contractType": "fixed_term",
                "startsOn": "2026-06-01",
                "endsOn": "2026-12-31",
                "weeklyMinutes": 2400,
                "pay": { "basis": "hourly", "amount": 1e-16 }
            }
        }),
        3,
    );
    bad_money
        .headers_mut()
        .insert("x-device-id", "dev-m".parse().unwrap());
    let bad_money_resp = send(&app, bad_money).await;
    assert_eq!(
        bad_money_resp["error"]["data"]["code"], "BAD_REQUEST",
        "{bad_money_resp}"
    );

    // 9. Non-UTC cursors are rejected with BAD_REQUEST across attendance & workforce reads.
    let offset_ts = "2026-06-01T10:00:00-05:00";
    for (path, input) in [
        (
            "employeeShifts.attendance.planActual.list",
            json!({
                "fromDate": "2026-06-01",
                "toDate": "2026-06-02",
                "cursor": { "startsAt": offset_ts, "id": "abc" }
            }),
        ),
        (
            "workforce.timeOff.list",
            json!({ "cursor": { "createdAt": offset_ts, "id": "abc" } }),
        ),
        (
            "workforce.availability.list",
            json!({ "cursor": { "createdAt": offset_ts, "id": "abc" } }),
        ),
        (
            "workforce.shiftSwaps.mine",
            json!({ "cursor": { "createdAt": offset_ts, "id": "abc" } }),
        ),
        (
            "workforce.schedulePlans.list",
            json!({ "cursor": { "createdAt": offset_ts, "id": "abc" } }),
        ),
    ] {
        let resp = send(&app, signed(&admin_token, get_query(path, Some(&input)))).await;
        assert_eq!(
            resp["error"]["data"]["code"], "BAD_REQUEST",
            "{path} must reject non-UTC cursor: {resp}"
        );
    }

    // 10. Invalid tenant timezone returns PRECONDITION_FAILED (TENANT_TIMEZONE_INVALID), not 500.
    db.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', 'Mars/Olympus')
         ON CONFLICT(tenant_id) DO UPDATE SET timezone_override = 'Mars/Olympus'",
        [],
    )
    .unwrap();
    let mut bad_tz = command(
        &admin_token,
        "employeeShifts.schedule.create",
        &json!({
            "userId": "u",
            "siteId": "s",
            "startDate": "2026-06-15",
            "startTime": "08:00",
            "endDate": "2026-06-15",
            "endTime": "12:00"
        }),
        4,
    );
    bad_tz
        .headers_mut()
        .insert("x-device-id", "dev-m".parse().unwrap());
    let bad_tz_resp = send(&app, bad_tz).await;
    assert_eq!(
        bad_tz_resp["error"]["data"]["code"], "PRECONDITION_FAILED",
        "{bad_tz_resp}"
    );
    assert_eq!(
        bad_tz_resp["error"]["data"]["errorCode"], "TENANT_TIMEZONE_INVALID",
        "{bad_tz_resp}"
    );
}

#[tokio::test]
async fn a_switch_staff_failure_counts_both_buckets_or_surfaces_the_error() {
    let shop = Shop::new(
        "CREATE TRIGGER target_bucket_fails BEFORE INSERT ON login_attempts
         WHEN NEW.kind = 'staff_pin_target'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    );
    let app = shop.router();
    let token = login(&app, "m@t.co").await;
    let input = json!({ "targetUserId": "u", "pin": "000001" });
    let res = send(
        &app,
        signed(&token, post_mutation("auth.switchStaff", &input)),
    )
    .await;
    assert_eq!(
        res["error"]["data"]["code"], "INTERNAL_SERVER_ERROR",
        "{res}"
    );
    let counted: i64 = Connection::open(&shop.config.db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM login_attempts WHERE kind LIKE 'staff_pin%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(counted, 0, "the actor bucket must roll back too");
}

#[tokio::test]
async fn the_operation_journal_never_stores_rejected_input_values() {
    let shop = Shop::new(
        "INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, created_at, updated_at)
         VALUES ('dev-m', 't', 'web', 'Admin Web', 'm', 'm', 1, '2026-01-01', '2026-01-01');",
    );
    let app = shop.router();
    let token = login(&app, "m@t.co").await;
    let password = json!({ "currentPassword": 84736251, "newPassword": "new-password-123" });
    let contract = json!({
        "terms": {
            "userId": "u", "siteId": "s", "position": "Cashier",
            "effectiveFrom": "2026-01-01", "effectiveUntil": null, "currencyCode": "COP",
            "pay": { "basis": "hourly", "amount": "84736251" }
        },
        "reason": "Initial hiring terms for the cashier"
    });
    for (idx, path, input) in [
        (1, "auth.changePassword", password),
        (2, "workforce.contracts.create", contract),
    ] {
        let mut request = command(&token, path, &input, idx);
        request
            .headers_mut()
            .insert("x-device-id", "dev-m".parse().unwrap());
        let res = send(&app, request).await;
        assert_eq!(res["error"]["data"]["code"], "BAD_REQUEST", "{path}: {res}");
    }
    let conn = Connection::open(&shop.config.db_path).unwrap();
    let messages: Vec<String> = conn
        .prepare("SELECT message FROM operation_errors")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(
        messages.iter().all(|m| !m.contains("84736251")),
        "{messages:?}"
    );
}

#[tokio::test]
async fn ported_workforce_catalog_and_purchase_records_are_isolated_per_tenant() {
    use chrono::Datelike;

    let shop = Shop::new(
        "INSERT INTO tenants (id, name, slug) VALUES ('t2', 'T2', 't2');
         INSERT INTO companies (id, tenant_id, name) VALUES ('co2', 't2', 'C2');
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('x-site', 't2', 'co2', 'X');
         INSERT INTO users (id, email, name, password_hash, role, tenant_id)
         SELECT 'x', 'x@t2.co', 'X', password_hash, 'admin', 't2' FROM users WHERE id = 'm';
         INSERT INTO users (id, email, name, password_hash, role, tenant_id)
         SELECT 'c2', 'c2@t.co', 'Cashier Two', password_hash, 'cashier', 't' FROM users WHERE id = 'm';
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, created_at, updated_at)
         VALUES ('dev-x', 't2', 'web', 'X Web', 'x', 'x', 1, '2026-01-01', '2026-01-01'),
                ('dev-m', 't', 'web', 'Admin Web', 'm', 'm', 1, '2026-01-01', '2026-01-01');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
         VALUES ('p-shirt', 't', 'Camisa', 'CAM-1', 50000, 20000, 1, 1),
                ('p-combo', 't', 'Combo', 'CMB-1', 15000, 0, 0, 1),
                ('p-comp1', 't', 'Cafe', 'CAF-1', 5000, 2000, 1, 1),
                ('x-combo', 't2', 'Combo X', 'CMB-X', 15000, 0, 0, 1);
         INSERT INTO providers (id, tenant_id, name) VALUES ('prov1', 't', 'Proveedor');
         INSERT INTO purchases (id, tenant_id, purchase_number, provider_id, site_id, status,
                                subtotal, total, created_by, created_at, updated_at)
         VALUES ('pur-1', 't', 'CMP-1', 'prov1', 's', 'completed', 10000, 10000, 'm',
                 '2026-06-15', '2026-06-15');",
    );
    let app = shop.router();
    let owner = login(&app, "m@t.co").await;
    let cashier = login_on_seeded_device(&app).await;
    let foreign = login(&app, "x@t2.co").await;
    let mutate = |token: &str, device: &str, idx: u8, path: &str, input: &Value| {
        let mut request = command(token, path, input, idx);
        let headers = request.headers_mut();
        headers.insert("x-device-id", device.parse().unwrap());
        headers.remove("x-site-id");
        let app = app.clone();
        async move { send(&app, request).await }
    };
    let id_of = |res: Value| -> String {
        res["result"]["data"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{res}"))
            .to_string()
    };

    let mut monday = chrono::Utc::now().date_naive() + chrono::Duration::days(14);
    while monday.weekday() != chrono::Weekday::Mon {
        monday += chrono::Duration::days(1);
    }
    let week = |offset: i64| (monday + chrono::Duration::days(offset)).to_string();
    let rule = |id: &str, user: &str, weekday: i64| {
        json!({
            "id": id, "userId": user, "weekdays": [weekday], "intervalWeeks": 1,
            "startTime": "08:00", "endTime": "16:00", "endDayOffset": 0, "notes": null
        })
    };
    let plan = |title: &str| {
        json!({
            "title": title,
            "recurrence": {
                "siteId": "s", "fromDate": week(0), "untilDate": week(7),
                "anchorWeekStart": week(0), "rules": [rule("r1", "u", 1), rule("r2", "c2", 2)]
            }
        })
    };
    let terms = |user: &str, site: &str| {
        json!({
            "userId": user, "siteId": site, "position": "Cashier",
            "effectiveFrom": "2026-01-01", "effectiveUntil": null, "currencyCode": "COP",
            "pay": { "basis": "hourly", "amount": 12000 }
        })
    };
    let reason = "Seeded record for the isolation check";
    let slots = json!([{ "weekday": 3, "startMinute": 480, "endMinute": 1080 }]);

    let contract_input = json!({ "terms": terms("u", "s"), "reason": reason });
    let contract = id_of(
        mutate(
            &owner,
            "dev-m",
            1,
            "workforce.contracts.create",
            &contract_input,
        )
        .await,
    );
    let time_off_input = json!({
        "userId": "u", "siteId": "s", "kind": "vacation",
        "fromDate": "2026-07-01", "untilDate": "2026-07-05", "reason": reason
    });
    let time_off = id_of(
        mutate(
            &owner,
            "dev-m",
            2,
            "workforce.timeOff.create",
            &time_off_input,
        )
        .await,
    );
    let availability_input = json!({
        "userId": "m", "fromDate": "2026-08-01", "untilDate": null,
        "slots": slots, "reason": reason
    });
    let availability = id_of(
        mutate(
            &owner,
            "dev-m",
            3,
            "workforce.availability.create",
            &availability_input,
        )
        .await,
    );
    let published = id_of(
        mutate(
            &owner,
            "dev-m",
            4,
            "workforce.schedulePlans.create",
            &plan("Published"),
        )
        .await,
    );
    let publish_input = json!({ "id": published, "expectedVersion": 1 });
    let res = mutate(
        &owner,
        "dev-m",
        5,
        "workforce.schedulePlans.publish",
        &publish_input,
    )
    .await;
    assert_eq!(res["result"]["data"]["status"], "published", "{res}");
    let draft = id_of(
        mutate(
            &owner,
            "dev-m",
            6,
            "workforce.schedulePlans.create",
            &plan("Draft"),
        )
        .await,
    );
    let mine = get_query("workforce.shiftSwaps.myShifts", None);
    let mine = send(&app, signed(&cashier, mine)).await;
    let offered = mine["result"]["data"]["items"][0]["id"].clone();
    let candidates_input = json!({ "offeredShiftId": offered, "offeredVersion": 1 });
    let candidates = get_query("workforce.shiftSwaps.candidates", Some(&candidates_input));
    let candidates = send(&app, signed(&cashier, candidates)).await;
    let swap_input = json!({
        "offeredShiftId": offered, "offeredVersion": 1,
        "requestedShiftId": candidates["result"]["data"]["items"][0]["id"],
        "requestedVersion": 1, "reason": reason
    });
    let swap = id_of(mutate(&cashier, "d", 7, "workforce.shiftSwaps.create", &swap_input).await);

    let bundle = json!({
        "productId": "p-combo",
        "components": [{ "componentProductId": "p-comp1", "quantity": 1 }]
    });
    let matrix = json!({
        "parentProductId": "p-shirt", "axes": [{ "name": "Talla", "values": ["M", "L"] }]
    });
    let document = json!({
        "purchaseId": "pur-1", "mimeType": "application/pdf",
        "documentBase64": "JVBERi0xLjcKdGVzdA=="
    });
    for (path, input) in [
        ("products.setBundleComponents", &bundle),
        ("products.createVariantMatrix", &matrix),
        ("purchases.attachDocument", &document),
    ] {
        let res = send(&app, signed(&owner, post_mutation(path, input))).await;
        assert!(res.get("result").is_some(), "{path}: {res}");
    }

    // The foreign admin names its own site, so only the record lookup can refuse the id.
    for (path, input) in [
        (
            "workforce.contracts.get",
            json!({ "id": contract, "siteId": "SITE" }),
        ),
        (
            "workforce.contracts.events",
            json!({ "id": contract, "siteId": "SITE" }),
        ),
        (
            "workforce.timeOff.get",
            json!({ "id": time_off, "siteId": "SITE" }),
        ),
        (
            "workforce.timeOff.events",
            json!({ "id": time_off, "siteId": "SITE" }),
        ),
        ("workforce.availability.get", json!({ "id": availability })),
        (
            "workforce.availability.events",
            json!({ "id": availability }),
        ),
        ("workforce.schedulePlans.get", json!({ "id": draft })),
        ("workforce.shiftSwaps.events", json!({ "id": swap })),
        (
            "products.getVariantMatrix",
            json!({ "parentProductId": "p-shirt" }),
        ),
        ("purchases.getDocument", json!({ "purchaseId": "pur-1" })),
    ] {
        for (token, site) in [(&owner, "s"), (&foreign, "x-site")] {
            let mut input = input.clone();
            if input.get("siteId").is_some() {
                input["siteId"] = json!(site);
            }
            let res = send(&app, signed(token, get_query(path, Some(&input)))).await;
            if site == "s" {
                assert!(
                    res["result"]["data"].is_object() || res["result"]["data"].is_array(),
                    "{path}: {res}"
                );
            } else {
                assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{path}: {res}");
            }
        }
    }

    for (path, input) in [
        ("workforce.contracts.list", json!({})),
        ("workforce.assignments", json!({})),
        ("workforce.timeOff.list", json!({})),
        ("workforce.availability.list", json!({})),
        (
            "workforce.shiftSwaps.managerInbox",
            json!({ "status": "requested" }),
        ),
    ] {
        for (token, empty) in [(&owner, false), (&foreign, true)] {
            let res = send(&app, signed(token, get_query(path, Some(&input)))).await;
            let items = res["result"]["data"]["items"]
                .as_array()
                .unwrap_or_else(|| panic!("{path}: {res}"));
            assert_eq!(items.is_empty(), empty, "{path}: {res}");
        }
    }

    let at =
        |id: &str| json!({ "id": id, "siteId": "x-site", "expectedVersion": 1, "reason": reason });
    let with = |mut base: Value, extra: Value| {
        for (key, value) in extra.as_object().unwrap() {
            base[key] = value.clone();
        }
        base
    };
    for (idx, (path, input)) in (20u8..).zip([
        (
            "workforce.contracts.replace",
            with(at(&contract), json!({ "terms": terms("x", "x-site") })),
        ),
        (
            "workforce.contracts.end",
            with(at(&contract), json!({ "effectiveUntil": "2026-12-31" })),
        ),
        ("workforce.contracts.void", at(&contract)),
        (
            "workforce.timeOff.advance",
            with(at(&time_off), json!({ "status": "rejected" })),
        ),
        (
            "workforce.availability.replace",
            json!({
                "id": availability, "expectedVersion": 1, "fromDate": "2026-09-01",
                "slots": slots, "reason": reason
            }),
        ),
        (
            "workforce.availability.void",
            json!({ "id": availability, "expectedVersion": 1, "reason": reason }),
        ),
        (
            "workforce.schedulePlans.publish",
            json!({ "id": draft, "expectedVersion": 1 }),
        ),
        (
            "workforce.schedulePlans.discard",
            json!({ "id": draft, "expectedVersion": 1, "reason": reason }),
        ),
        (
            "workforce.shiftSwaps.respond",
            json!({ "id": swap, "expectedVersion": 1, "status": "accepted" }),
        ),
        (
            "workforce.shiftSwaps.decide",
            json!({ "id": swap, "expectedVersion": 1, "status": "rejected", "reason": reason }),
        ),
        (
            "employeeShifts.schedule.cancel",
            json!({ "id": offered, "version": 1 }),
        ),
    ]) {
        let res = mutate(&foreign, "dev-x", idx, path, &input).await;
        assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{path}: {res}");
    }
    for (path, input) in [
        ("products.setBundleComponents", &bundle),
        ("products.createVariantMatrix", &matrix),
        ("purchases.attachDocument", &document),
        (
            "purchases.setDocument",
            &json!({ "purchaseId": "pur-1", "documentType": "invoice", "documentNumber": "F-1" }),
        ),
    ] {
        let res = send(&app, signed(&foreign, post_mutation(path, input))).await;
        assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{path}: {res}");
    }

    let plans = json!({ "siteId": "s" });
    let request = |token: &str| {
        signed(
            token,
            get_query("workforce.schedulePlans.list", Some(&plans)),
        )
    };
    let res = send(&app, request(&owner)).await;
    assert!(res["result"]["data"]["items"][0].is_object(), "{res}");
    let res = send(&app, request(&foreign)).await;
    assert_eq!(res["error"]["data"]["code"], "NOT_FOUND", "{res}");

    // Fastify answers an unknown bundle with an empty list, not NOT_FOUND.
    let combo = json!({ "productId": "p-combo" });
    for (token, rows) in [(&owner, 1), (&foreign, 0)] {
        let request = get_query("products.getBundleComponents", Some(&combo));
        let res = send(&app, signed(token, request)).await;
        assert_eq!(
            res["result"]["data"].as_array().map(Vec::len),
            Some(rows),
            "{res}"
        );
    }

    // A bundle of its own cannot pull in a component of the other tenant.
    let borrowed = json!({
        "productId": "x-combo",
        "components": [{ "componentProductId": "p-comp1", "quantity": 1 }]
    });
    let request = post_mutation("products.setBundleComponents", &borrowed);
    let res = send(&app, signed(&foreign, request)).await;
    assert!(res.get("error").is_some(), "{res}");
}

#[tokio::test]
async fn tills_on_one_ipv6_network_keep_their_own_registration_limit() {
    let shop = Shop::new("");
    let app = shop.router();
    let token = login(&app, "m@t.co").await;
    for network in ["2001:db8:7:1", "fd00:7:7:1"] {
        for till in 1..=2 {
            for attempt in 0..=10 {
                let input = json!({ "kind": "web", "name": "Caja" });
                let mut request = signed(&token, post_mutation("auth.registerDevice", &input));
                let peer: SocketAddr = format!("[{network}::{till}]:5000").parse().unwrap();
                request.extensions_mut().insert(ConnectInfo(peer));
                let res = send(&app, request).await;
                let limited = res["error"]["data"]["errorCode"] == "AUTH_RATE_LIMIT_EXCEEDED";
                assert_eq!(limited, attempt == 10, "{peer} attempt {attempt}: {res}");
            }
        }
    }
}
