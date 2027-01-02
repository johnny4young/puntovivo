//! HTTP contract tests for restaurant modifiers, KDS kitchen board & configuration,
//! restaurant dining-room services, and table transfer / draft split flows.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use support::mock_upstream;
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
        conn.execute(
            "UPDATE tenants
             SET settings = '{\"modules\":{\"dine-in\":true,\"kds\":true,\"quotations\":true}}'
             WHERE id = 't'",
            [],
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

struct AuthSession {
    token: String,
    cookie: String,
    csrf: String,
    device_id: String,
}

async fn body_json(resp: Response<Body>) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn extract_cookies(resp: &Response<Body>) -> (String, String) {
    let mut pairs = Vec::new();
    let mut csrf = String::new();
    for val in resp.headers().get_all(header::SET_COOKIE) {
        if let Ok(s) = val.to_str()
            && let Some(first) = s.split(';').next()
        {
            pairs.push(first.to_string());
            if let Some(rest) = first.strip_prefix("puntovivo_csrf=") {
                csrf = rest.to_string();
            }
        }
    }
    (pairs.join("; "), csrf)
}

async fn login_with_device(app: &Router, email: &str) -> AuthSession {
    let login_req = Request::post("/api/trpc/auth.login")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "email": email, "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    let login_resp = app.clone().oneshot(login_req).await.unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let (cookie, csrf) = extract_cookies(&login_resp);
    let login_json = body_json(login_resp).await;
    let token = login_json["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    let reg_req = Request::post("/api/trpc/auth.registerDevice")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "kind": "web", "name": "Test POS" }).to_string(),
        ))
        .unwrap();
    let reg_resp = app.clone().oneshot(reg_req).await.unwrap();
    assert_eq!(reg_resp.status(), StatusCode::OK);
    let reg_json = body_json(reg_resp).await;
    let device_id = reg_json["result"]["data"]["deviceId"]
        .as_str()
        .unwrap()
        .to_string();

    AuthSession {
        token,
        cookie,
        csrf,
        device_id,
    }
}

async fn call_query(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: &Value,
) -> (StatusCode, Value) {
    let encoded: String =
        url::form_urlencoded::byte_serialize(input.to_string().as_bytes()).collect();
    let req = Request::get(format!("/api/trpc/{path}?input={encoded}"))
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-site-id", "s")
        .header("x-device-id", &session.device_id)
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
    idem_label: &str,
) -> (StatusCode, Value) {
    let mut h1: u64 = 0xcbf29ce484222325;
    for b in idem_label.as_bytes() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
    }
    let op_id = format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (h1 >> 32) as u32,
        ((h1 >> 16) & 0xffff) as u16,
        (h1 & 0x0fff) as u16,
        ((h1 >> 4) & 0x0fff) as u16,
        h1 & 0x0000_ffff_ffff_ffff,
    );
    let h2 = h1.rotate_left(17) ^ 0x9e3779b97f4a7c15;
    let idem_key = format!(
        "{:08x}-{:04x}-4{:03x}-9{:03x}-{:012x}",
        (h2 >> 32) as u32,
        ((h2 >> 16) & 0xffff) as u16,
        (h2 & 0x0fff) as u16,
        ((h2 >> 4) & 0x0fff) as u16,
        h2 & 0x0000_ffff_ffff_ffff,
    );
    let envelope = json!({
        "operationId": op_id,
        "idempotencyKey": idem_key,
        "clientCreatedAt": "2026-12-30T12:00:00.000Z",
    });
    let req = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-site-id", "s")
        .header("x-device-id", &session.device_id)
        .header("x-puntovivo-envelope", envelope.to_string())
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

#[tokio::test]
async fn restaurant_modifiers_full_lifecycle_bom_groups_and_rbac() {
    let shop = Shop::new(
        "INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, catalog_type, is_active)
         VALUES
           ('p-burger', 't', 'Hamburguesa Clásica', 'BUR-1', 25000, 9000, 1, 'standard', 1),
           ('p-cheese', 't', 'Queso Cheddar', 'ING-CH', 3000, 1200, 1, 'standard', 1),
           ('p-parent', 't', 'Bebida Padre', 'BEB-P', 5000, 2000, 1, 'variant_parent', 1);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // Cashier cannot save modifiers.
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Extra Queso",
            "unitPriceDelta": 3500,
            "maxQuantity": 3,
            "requiresManager": false,
            "isActive": true,
        }),
        "mod-cashier-deny",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin creates modifier with BOM recipe ingredient.
    let (st, saved_cheese) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Extra Queso",
            "unitPriceDelta": 3500,
            "maxQuantity": 3,
            "requiresManager": false,
            "isActive": true,
            "bomComponents": [{ "componentProductId": "p-cheese", "quantity": 1.5 }],
        }),
        "mod-save-cheese",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "save cheese: {saved_cheese}");
    let cheese_id = saved_cheese["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(saved_cheese["result"]["data"]["version"], 1);

    // Duplicate active name (case-insensitive) is rejected with CONFLICT.
    let (st, dup) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "extra queso",
            "unitPriceDelta": 4000,
            "maxQuantity": 2,
            "requiresManager": false,
            "isActive": true,
        }),
        "mod-save-dup",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        dup["error"]["data"]["errorCode"],
        "RESTAURANT_MODIFIER_NAME_DUPLICATE"
    );

    // Admin sees unitCost on getBomComponents; cashier sees unitCost = null.
    let (st, admin_bom) = call_query(
        &app,
        &admin,
        "restaurantModifiers.getBomComponents",
        &json!({ "siteId": "s", "catalogId": cheese_id }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(admin_bom["result"]["data"][0]["unitCost"], 1200.0);

    let (st, cashier_bom) = call_query(
        &app,
        &cashier,
        "restaurantModifiers.getBomComponents",
        &json!({ "siteId": "s", "catalogId": cheese_id }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cashier_bom["result"]["data"][0]["unitCost"].is_null());

    // Create a second modifier for term choice ("Término Medio").
    let (st, saved_term) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Término Medio",
            "unitPriceDelta": 0,
            "maxQuantity": 1,
            "requiresManager": false,
            "isActive": true,
        }),
        "mod-save-term",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let term_id = saved_term["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Variant parent cannot receive a modifier group.
    let (st, vp_err) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.saveGroup",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Término",
            "kind": "choice",
            "selection": "single",
            "minSelections": 1,
            "maxSelections": 1,
            "isActive": true,
            "catalogIds": [term_id],
            "productIds": ["p-parent"],
        }),
        "grp-vp-deny",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        vp_err["error"]["data"]["errorCode"],
        "RESTAURANT_MODIFIER_GROUP_PRODUCT_UNAVAILABLE"
    );

    // Save two groups assigned to p-burger: 'extra' first, 'choice' second -> sheet order puts choice before extra.
    let (st, grp_extra) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.saveGroup",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Adiciones",
            "kind": "extra",
            "selection": "multiple",
            "minSelections": 0,
            "maxSelections": 1,
            "isActive": true,
            "catalogIds": [cheese_id],
            "productIds": ["p-burger"],
        }),
        "grp-extra",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "grp_extra: {grp_extra}");

    let (st, grp_choice) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.saveGroup",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Término de cocción",
            "kind": "choice",
            "selection": "single",
            "minSelections": 1,
            "maxSelections": 1,
            "isActive": true,
            "catalogIds": [term_id],
            "productIds": ["p-burger"],
        }),
        "grp-choice",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "grp_choice: {grp_choice}");

    // List modifiers + groups + productGroups sheet ordering.
    let (st, list_res) = call_query(
        &app,
        &cashier,
        "restaurantModifiers.list",
        &json!({ "siteId": "s", "search": "queso" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        list_res["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (st, pg_res) = call_query(
        &app,
        &cashier,
        "restaurantModifiers.productGroups",
        &json!({ "siteId": "s", "productId": "p-burger" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pg_items = pg_res["result"]["data"].as_array().unwrap();
    assert_eq!(pg_items.len(), 2);
    assert_eq!(pg_items[0]["kind"], "choice");
    assert_eq!(pg_items[1]["kind"], "extra");
    assert_eq!(pg_items[0]["minSelections"], 1);

    // Archive the only option in grp_choice -> productGroups clamps effective minSelections to 0!
    let (st, archived) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "id": term_id,
            "expectedVersion": 1,
            "name": "Término Medio",
            "unitPriceDelta": 0,
            "maxQuantity": 1,
            "requiresManager": false,
            "isActive": false,
        }),
        "mod-archive-term",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "archive: {archived}");

    let (st, pg_after) = call_query(
        &app,
        &cashier,
        "restaurantModifiers.productGroups",
        &json!({ "siteId": "s", "productId": "p-burger" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pg_after["result"]["data"][0]["minSelections"], 0);
    assert_eq!(
        pg_after["result"]["data"][0]["options"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Groups editor view shows archived option for admin, while cashier cannot see archived groups.
    let (st, grp_list) = call_query(
        &app,
        &admin,
        "restaurantModifiers.groups",
        &json!({ "siteId": "s", "includeArchived": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(grp_list["result"]["data"].as_array().unwrap().len(), 2);

    let (st, cashier_grp_list) = call_query(
        &app,
        &cashier,
        "restaurantModifiers.groups",
        &json!({ "siteId": "s", "includeArchived": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        cashier_grp_list["result"]["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["isActive"] == true),
        "cashier must not see archived groups: {cashier_grp_list}"
    );
}

#[tokio::test]
async fn kds_configuration_routing_and_ticket_transitions() {
    let shop = Shop::new(
        "INSERT INTO categories (id, tenant_id, name) VALUES ('cat-grill', 't', 'Parrilla');
         INSERT INTO products (id, tenant_id, name, sku, price, category_id)
           VALUES ('p-steak', 't', 'Churrasco 300g', 'PAR-1', 42000, 'cat-grill');
         INSERT INTO restaurant_tables (id, tenant_id, site_id, name, is_active, created_at, updated_at)
           VALUES ('tbl-1', 't', 's', 'Mesa 1', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO sales (id, tenant_id, sale_number, cash_session_id, created_by, subtotal, total, status, table_id)
           VALUES ('sale-k1', 't', 'V-0001', 'cs', 'u', 42000, 42000, 'draft', 'tbl-1');
         INSERT INTO kds_orders (
           id, tenant_id, site_id, sale_id, table_id, table_label, sale_number,
           station, station_name, dispatch_key, snapshot_version, version, items_json, status
         ) VALUES (
           'kds-legacy-1', 't', 's', 'sale-k1', 'tbl-1', 'Mesa 1', 'V-0001',
           'grill', 'Parrilla', 'legacy', 1, 1,
           '[{\"saleItemId\":\"si-1\",\"productId\":\"p-steak\",\"productName\":\"Churrasco 300g\",\"quantity\":1,\"notes\":\"Término medio\"}]',
           'pending'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1) TCP printer SSRF policy blocks loopback, public IP, cloud metadata, IPv6 loopback, and unspecified host.
    for blocked_host in ["127.0.0.1", "8.8.8.8", "169.254.169.254", "::1", "0.0.0.0"] {
        let (st, _) = call_mutation(
            &app,
            &admin,
            "kds.saveStation",
            &json!({
                "siteId": "s",
                "code": "grill",
                "name": "Parrilla",
                "isActive": true,
                "position": 1,
                "expectedVersion": 0,
                "printerConfig": { "mode": "tcp", "host": blocked_host, "port": 9100 },
            }),
            &format!("kds-bad-tcp-{blocked_host}"),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "host {blocked_host} should be rejected"
        );
    }

    // 2) Valid private LAN TCP station succeeds.
    let (st, st_row) = call_mutation(
        &app,
        &admin,
        "kds.saveStation",
        &json!({
            "siteId": "s",
            "code": "grill",
            "name": "Parrilla",
            "isActive": true,
            "position": 1,
            "expectedVersion": 0,
            "printerConfig": { "mode": "tcp", "host": "192.168.1.50", "port": 9100, "copies": 2 },
        }),
        "kds-save-grill",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saveStation: {st_row}");
    let grill_id = st_row["result"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(st_row["result"]["data"]["version"], 1);
    assert_eq!(st_row["result"]["data"]["printerConfig"]["copies"], 2);

    let (st, stations) =
        call_query(&app, &cashier, "kds.stations", &json!({ "siteId": "s" })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stations["result"]["data"].as_array().unwrap().len(), 1);

    // 3) Save routing rule -> list routingTargets -> station deactivation blocked while in use -> remove rule.
    let (st, rule_row) = call_mutation(
        &app,
        &admin,
        "kds.saveRoutingRule",
        &json!({
            "siteId": "s",
            "targetKind": "product",
            "targetId": "p-steak",
            "expectedRuleId": null,
            "expectedVersion": 0,
            "route": "station",
            "stationId": grill_id,
        }),
        "kds-save-rule",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saveRoutingRule: {rule_row}");
    let rule_id = rule_row["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, targets) = call_query(
        &app,
        &admin,
        "kds.routingTargets",
        &json!({ "siteId": "s", "targetKind": "product", "configuredOnly": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        targets["result"]["data"]["items"].as_array().unwrap().len(),
        1
    );
    assert_eq!(targets["result"]["data"]["items"][0]["rule"]["id"], rule_id);

    let (st, in_use) = call_mutation(
        &app,
        &admin,
        "kds.saveStation",
        &json!({
            "siteId": "s",
            "code": "grill",
            "name": "Parrilla",
            "isActive": false,
            "position": 1,
            "expectedVersion": 1,
        }),
        "kds-disable-in-use",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(in_use["error"]["data"]["errorCode"], "KDS_STATION_IN_USE");

    let (st, rem) = call_mutation(
        &app,
        &admin,
        "kds.removeRoutingRule",
        &json!({
            "siteId": "s",
            "targetKind": "product",
            "targetId": "p-steak",
            "expectedRuleId": rule_id,
            "expectedVersion": 1,
        }),
        "kds-remove-rule",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "removeRoutingRule: {rem}");
    assert_eq!(rem["result"]["data"]["removed"], true);

    // 4) Board list reads legacy ticket -> resend adopts legacy v1 -> v2 -> transitionLine -> markReady -> recall.
    let (st, board) = call_query(&app, &cashier, "kds.list", &json!({ "siteId": "s" })).await;
    assert_eq!(st, StatusCode::OK, "kds.list: {board}");
    assert_eq!(
        board["result"]["data"]["items"].as_array().unwrap().len(),
        1
    );
    assert_eq!(board["result"]["data"]["items"][0]["integrity"], "valid");

    let (st, resent) = call_mutation(
        &app,
        &cashier,
        "kds.resend",
        &json!({ "id": "kds-legacy-1", "expectedVersion": 1 }),
        "kds-resend",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "kds.resend: {resent}");
    assert_eq!(resent["result"]["data"]["version"], 2);
    let line_id = resent["result"]["data"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, prep) = call_mutation(
        &app,
        &cashier,
        "kds.transitionLine",
        &json!({
            "orderId": "kds-legacy-1",
            "lineId": line_id,
            "expectedVersion": 1,
            "status": "preparing",
        }),
        "kds-line-prep",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "transitionLine: {prep}");
    assert_eq!(prep["result"]["data"]["version"], 3);
    assert_eq!(prep["result"]["data"]["items"][0]["status"], "preparing");

    let (st, ready) = call_mutation(
        &app,
        &cashier,
        "kds.markReady",
        &json!({ "id": "kds-legacy-1", "expectedVersion": 3 }),
        "kds-ready",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "markReady: {ready}");
    assert_eq!(ready["result"]["data"]["status"], "ready");
    assert_eq!(ready["result"]["data"]["version"], 4);

    let (st, recalled) = call_mutation(
        &app,
        &cashier,
        "kds.recall",
        &json!({ "id": "kds-legacy-1", "expectedVersion": 4 }),
        "kds-recall",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "recall: {recalled}");
    assert_eq!(recalled["result"]["data"]["status"], "pending");
    assert_eq!(recalled["result"]["data"]["version"], 5);
}

#[tokio::test]
async fn restaurant_services_table_state_markers_and_precheck() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES
             ('tbl-a', 't', 's', 'Mesa Terraza 1', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-null-seats', 't', 's', 'Mesa Sin Cupo', NULL, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
           VALUES ('p-pasta', 't', 'Pasta Alfredo', 'PAS-1', 35000, 12000, 1, 1);
         INSERT INTO sales (id, tenant_id, sale_number, cash_session_id, created_by, subtotal, tax_amount, discount_amount, service_charge_amount, total, status, table_id, suspended_at, currency_code)
           VALUES ('sale-r1', 't', 'V-0010', 'cs', 'u', 38500, 0, 0, 0, 38500, 'draft', 'tbl-a', '2026-12-30T12:00:00.000Z', 'COP');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, quantity, unit_price, total, product_name_snapshot, restaurant_modifier_amount)
           VALUES ('si-r1', 'sale-r1', 'p-pasta', 'un', 1, 38500, 38500, 'Pasta Alfredo', 3500);
         INSERT INTO restaurant_services (id, tenant_id, site_id, table_id, status, guest_count, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('svc-1', 't', 's', 'tbl-a', 'open', 2, 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_diners (id, tenant_id, service_id, label, seat_number, is_active, created_at, updated_at)
           VALUES ('din-1', 't', 'svc-1', 'Silla 1', 1, 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_checks (id, tenant_id, service_id, sale_id, label, status, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('chk-1', 't', 'svc-1', 'sale-r1', 'Cuenta Principal', 'open', 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_courses (id, tenant_id, check_id, course_key, name, position, created_at)
           VALUES ('crs-1', 't', 'chk-1', 'main', 'Fuertes', 1, '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_rounds (id, tenant_id, check_id, sequence, label, status, submitted_by, submitted_at, created_at)
           VALUES ('rnd-1', 't', 'chk-1', 1, 'Ronda 1', 'submitted', 'u', '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_check_lines (id, tenant_id, check_id, sale_item_id, round_id, course_id, diner_id, created_at)
           VALUES ('cl-1', 't', 'chk-1', 'si-r1', 'rnd-1', 'crs-1', 'din-1', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_line_modifiers (id, tenant_id, check_line_id, name, quantity, unit_price_delta, position, group_kind, created_at)
           VALUES ('lm-1', 't', 'cl-1', 'Extra Parmesano', 1, 3500, 0, 'extra', '2026-12-30T12:00:00.000Z');",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;

    // 1) getTableState returns full coherent projection (and handles nullable seat_count).
    let (st, null_ts) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-null-seats" }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "getTableState null seat_count: {null_ts}"
    );
    assert!(null_ts["result"]["data"]["table"]["seatCount"].is_null());
    assert!(null_ts["result"]["data"]["service"].is_null());

    let (st, ts) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-a" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "getTableState: {ts}");
    assert_eq!(ts["result"]["data"]["service"]["id"], "svc-1");
    assert_eq!(
        ts["result"]["data"]["checks"][0]["lines"][0]["productName"],
        "Pasta Alfredo"
    );
    assert_eq!(
        ts["result"]["data"]["checks"][0]["lines"][0]["modifiers"][0]["name"],
        "Extra Parmesano"
    );

    // 2) setPendingRound sets and clears waiter unsent-plates marker.
    let (st, p1) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.setPendingRound",
        &json!({ "tableId": "tbl-a", "itemCount": 3 }),
        "rs-pending-3",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "setPendingRound: {p1}");
    assert_eq!(p1["result"]["data"]["pending"], true);

    let (st, p0) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.setPendingRound",
        &json!({ "tableId": "tbl-a", "itemCount": 0 }),
        "rs-pending-0",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p0["result"]["data"]["pending"], false);

    // 3) getPrecheck computes 10% voluntary tip (Ley 1935 de 2018) and ESC/POS lines.
    let (st, pre) = call_query(
        &app,
        &cashier,
        "restaurantServices.getPrecheck",
        &json!({ "tableId": "tbl-a", "tipPercent": 10 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "getPrecheck: {pre}");
    assert_eq!(pre["result"]["data"]["isFiscalDocument"], false);
    assert_eq!(pre["result"]["data"]["baseTotal"], 38500.0);
    assert_eq!(pre["result"]["data"]["suggestedTipAmount"], 3850.0);
    assert_eq!(pre["result"]["data"]["totalWithTip"], 42350.0);
    assert!(
        pre["result"]["data"]["voluntaryTipNoticeEs"]
            .as_str()
            .unwrap()
            .contains("Ley 1935 de 2018")
    );

    // 4) printPrecheck marks billRequestedAt and returns printedVia = browser when no ESC/POS printer is configured.
    let (st, printed) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.printPrecheck",
        &json!({ "tableId": "tbl-a", "tipPercent": 10, "markBillRequested": true }),
        "rs-print-precheck",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "printPrecheck: {printed}");
    assert_eq!(printed["result"]["data"]["printedVia"], "browser");

    // 5) setBillRequested(false) clears billRequestedAt, and setBillRequested(true) re-sets it.
    let (st, cleared) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.setBillRequested",
        &json!({ "tableId": "tbl-a", "requested": false }),
        "rs-bill-clear",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bill clear: {cleared}");
    assert!(cleared["result"]["data"]["billRequestedAt"].is_null());

    let (st, marked) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.setBillRequested",
        &json!({ "tableId": "tbl-a", "requested": true }),
        "rs-bill-set",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bill set: {marked}");
    assert!(marked["result"]["data"]["billRequestedAt"].is_string());
}

#[tokio::test]
async fn sales_change_table_moves_service_relocates_kds_and_enforces_invariants() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES
             ('tbl-src', 't', 's', 'Mesa 1', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-dst', 't', 's', 'Mesa VIP 5', 6, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-tiny', 't', 's', 'Barra 2', 2, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-held', 't', 's', 'Mesa Reservada', 6, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO restaurant_reservations (id, tenant_id, site_id, table_id, guest_name, party_size, starts_at, ends_at, status, arrived_at, version, created_at, updated_at)
           VALUES ('res-held', 't', 's', 'tbl-held', 'Familia Perez', 4, '2026-12-30T11:00:00.000Z', '2026-12-30T14:00:00.000Z', 'arrived', '2026-12-30T11:05:00.000Z', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
           VALUES ('p-steak', 't', 'Churrasco 300g', 'STK-1', 48000, 18000, 1, 1);
         INSERT INTO sales (id, tenant_id, sale_number, cash_session_id, created_by, subtotal, tax_amount, discount_amount, service_charge_amount, total, status, table_id, suspended_at, suspended_by, suspended_label, currency_code)
           VALUES ('sale-mv1', 't', 'V-0042', 'cs', 'u', 48000, 0, 0, 0, 48000, 'draft', 'tbl-src', '2026-12-30T12:00:00.000Z', 'u', 'Mesa 1', 'COP');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, quantity, unit_price, total, product_name_snapshot)
           VALUES ('si-mv1', 'sale-mv1', 'p-steak', 'un', 1, 48000, 48000, 'Churrasco 300g');
         INSERT INTO restaurant_services (id, tenant_id, site_id, table_id, status, guest_count, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('svc-mv1', 't', 's', 'tbl-src', 'open', 4, 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_checks (id, tenant_id, service_id, sale_id, label, status, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('chk-mv1', 't', 'svc-mv1', 'sale-mv1', 'Mesa 1', 'open', 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_check_lines (id, tenant_id, check_id, sale_item_id, created_at)
           VALUES ('cl-mv1', 't', 'chk-mv1', 'si-mv1', '2026-12-30T12:00:00.000Z');
         INSERT INTO kds_orders (id, tenant_id, site_id, sale_id, table_id, table_label, sale_number, station, station_name, dispatch_key, snapshot_version, version, items_json, status, created_at, updated_at)
           VALUES ('kds-mv1', 't', 's', 'sale-mv1', 'tbl-src', 'Mesa 1', 'V-0042', 'main', 'Cocina', 'dk-mv1', 2, 1, '[{\"saleItemId\":\"si-mv1\",\"productId\":\"p-steak\",\"productName\":\"Churrasco 300g\",\"quantity\":1,\"unitLabel\":null,\"notes\":null,\"roundId\":null,\"roundLabel\":null,\"courseKey\":null,\"dinerLabel\":null,\"modifiers\":[]}]', 'pending', '2026-12-30T12:01:00.000Z', '2026-12-30T12:01:00.000Z');
         INSERT INTO kds_order_lines (id, tenant_id, order_id, source_sale_item_id, product_id, product_name, quantity, modifiers, current_sale_id, current_table_id, current_table_label, status, version, created_at, updated_at)
           VALUES ('kl-mv1', 't', 'kds-mv1', 'si-mv1', 'p-steak', 'Churrasco 300g', 1, '[]', 'sale-mv1', 'tbl-src', 'Mesa 1', 'pending', 1, '2026-12-30T12:01:00.000Z', '2026-12-30T12:01:00.000Z');",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;
    let admin = login_with_device(&app, "m@t.co").await;

    // 1) Cashier cannot move tables (manager/admin only).
    let (st, forb) = call_mutation(
        &app,
        &cashier,
        "sales.changeTable",
        &json!({ "saleId": "sale-mv1", "tableId": "tbl-dst" }),
        "ct-cashier-forbid",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "cashier forbidden: {forb}");

    // 2) Normalized restaurant check cannot be detached (tableId: null).
    let (st, detach) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-mv1", "tableId": null }),
        "ct-detach-fail",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "detach rejected: {detach}");
    assert_eq!(
        detach["error"]["data"]["errorCode"],
        "RESTAURANT_SERVICE_TABLE_REQUIRED"
    );

    // 3) Target table with arrived reservation hold is rejected.
    let (st, held) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-mv1", "tableId": "tbl-held" }),
        "ct-held-fail",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "held rejected: {held}");
    assert_eq!(held["error"]["data"]["errorCode"], "RESERVATION_TABLE_HELD");

    // 4) Target table with insufficient seat_count for guest_count=4 is rejected.
    let (st, cap) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-mv1", "tableId": "tbl-tiny" }),
        "ct-cap-fail",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "capacity rejected: {cap}");
    assert_eq!(
        cap["error"]["data"]["errorCode"],
        "RESTAURANT_SERVICE_CAPACITY_EXCEEDED"
    );

    // 5) Valid move updates sale, restaurant_services, and relocates KDS line + event.
    let (st, moved) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-mv1", "tableId": "tbl-dst" }),
        "ct-move-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "changeTable ok: {moved}");
    assert_eq!(moved["result"]["data"]["tableId"], "tbl-dst");
    assert_eq!(moved["result"]["data"]["suspendedLabel"], "Mesa VIP 5");

    // Verify source table is now empty and destination table owns the service.
    let (st, src_state) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-src" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(src_state["result"]["data"]["service"].is_null());

    let (st, dst_state) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-dst" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dst_state["result"]["data"]["service"]["id"], "svc-mv1");
    assert_eq!(dst_state["result"]["data"]["service"]["version"], 2);

    // Verify KDS board reflects the relocated table label and incremented version.
    let (st, board) = call_query(&app, &cashier, "kds.list", &json!({ "siteId": "s" })).await;
    assert_eq!(st, StatusCode::OK, "kds.list after move: {board}");
    assert_eq!(board["result"]["data"]["items"][0]["version"], 2);
    assert_eq!(
        board["result"]["data"]["items"][0]["items"][0]["currentTableId"],
        "tbl-dst"
    );
    assert_eq!(
        board["result"]["data"]["items"][0]["items"][0]["currentTableLabel"],
        "Mesa VIP 5"
    );
}

#[tokio::test]
async fn restaurant_split_draft_equal_shared_line_and_regroup_preserve_money_and_kds() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES ('tbl-sp', 't', 's', 'Mesa Salon 3', 6, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
           VALUES
             ('p-nachos', 't', 'Nachos Compartidos', 'NAC-1', 30000, 10000, 1, 1),
             ('p-taco', 't', 'Tacos al Pastor', 'TAC-1', 25000, 8000, 1, 1),
             ('p-jugo', 't', 'Jugo Natural', 'JUG-1', 10000, 3000, 1, 1);
         INSERT INTO sales (id, tenant_id, sale_number, cash_session_id, created_by, subtotal, tax_amount, discount_amount, service_charge_amount, total, payment_method, status, table_id, suspended_at, suspended_by, suspended_label, currency_code)
           VALUES ('sale-sp1', 't', 'V-000100', 'cs', 'u', 65000, 0, 0, 0, 65000, 'cash', 'draft', 'tbl-sp', '2026-12-30T12:00:00.000Z', 'u', 'Mesa Salon 3', 'COP');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, quantity, unit_price, total, tax_amount, product_name_snapshot)
           VALUES
             ('si-nachos', 'sale-sp1', 'p-nachos', 'un', 1, 30000, 30000, 0, 'Nachos Compartidos'),
             ('si-taco', 'sale-sp1', 'p-taco', 'un', 1, 25000, 25000, 0, 'Tacos al Pastor'),
             ('si-jugo', 'sale-sp1', 'p-jugo', 'un', 1, 10000, 10000, 0, 'Jugo Natural');
         INSERT INTO restaurant_services (id, tenant_id, site_id, table_id, status, guest_count, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('svc-sp1', 't', 's', 'tbl-sp', 'open', 3, 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_diners (id, tenant_id, service_id, label, seat_number, is_active, created_at, updated_at)
           VALUES
             ('din-1', 't', 'svc-sp1', 'Ana', 1, 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z'),
             ('din-2', 't', 'svc-sp1', 'Luis', 2, 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_checks (id, tenant_id, service_id, sale_id, label, status, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('chk-sp1', 't', 'svc-sp1', 'sale-sp1', 'Mesa Salon 3', 'open', 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_rounds (id, tenant_id, check_id, sequence, label, status, submitted_by, submitted_at, created_at)
           VALUES ('rnd-sp1', 't', 'chk-sp1', 1, 'Ronda 1', 'submitted', 'u', '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_check_lines (id, tenant_id, check_id, sale_item_id, round_id, diner_id, created_at)
           VALUES
             ('cl-nachos', 't', 'chk-sp1', 'si-nachos', 'rnd-sp1', NULL, '2026-12-30T12:00:00.000Z'),
             ('cl-taco', 't', 'chk-sp1', 'si-taco', 'rnd-sp1', 'din-1', '2026-12-30T12:00:00.000Z'),
             ('cl-jugo', 't', 'chk-sp1', 'si-jugo', 'rnd-sp1', 'din-2', '2026-12-30T12:00:00.000Z');",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;
    let admin = login_with_device(&app, "m@t.co").await;

    // 1) sales.splitDraft moves si-jugo onto a second check (manager/admin only; cashier forbidden).
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "sales.splitDraft",
        &json!({
            "sourceSaleId": "sale-sp1",
            "saleItemIds": ["si-jugo"],
            "tableId": null,
        }),
        "sp-cashier-forbid",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, sd) = call_mutation(
        &app,
        &admin,
        "sales.splitDraft",
        &json!({
            "sourceSaleId": "sale-sp1",
            "saleItemIds": ["si-jugo"],
            "tableId": null,
            "label": "Cuenta Jugo",
        }),
        "sp-draft-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "splitDraft: {sd}");
    assert_eq!(sd["result"]["data"]["source"]["total"], 55000.0);
    assert_eq!(sd["result"]["data"]["created"]["total"], 10000.0);
    assert_eq!(sd["result"]["data"]["created"]["tableId"], "tbl-sp");

    // Read current table state to get open check versions.
    let (st, ts) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-sp" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let checks_arr = ts["result"]["data"]["checks"].as_array().unwrap();
    assert_eq!(checks_arr.len(), 2);
    let chk1_id = checks_arr[0]["id"].as_str().unwrap().to_string();
    let chk1_ver = checks_arr[0]["version"].as_i64().unwrap();
    let chk2_id = checks_arr[1]["id"].as_str().unwrap().to_string();
    let chk2_ver = checks_arr[1]["version"].as_i64().unwrap();

    // 2) restaurantServices.splitSharedLine (available to cashier) splits Nachos (30,000) across both checks.
    let (st, sh) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.splitSharedLine",
        &json!({
            "tableId": "tbl-sp",
            "checks": [
                { "checkId": chk1_id, "version": chk1_ver },
                { "checkId": chk2_id, "version": chk2_ver },
            ],
            "saleItemId": "si-nachos",
            "targetCheckIds": [chk1_id, chk2_id],
        }),
        "sp-shared-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "splitSharedLine: {sh}");
    let sh_checks = sh["result"]["data"]["checks"].as_array().unwrap();
    let sh_sum: f64 = sh_checks.iter().map(|c| c["total"].as_f64().unwrap()).sum();
    assert_eq!(sh_sum, 65000.0);

    // 3) restaurantServices.regroupChecks (manager/admin only) merges everything back into chk1, cancelling chk2.
    let (st, ts2) = call_query(
        &app,
        &admin,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-sp" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let c2_arr = ts2["result"]["data"]["checks"].as_array().unwrap();
    let views: Vec<Value> = c2_arr
        .iter()
        .map(|c| json!({ "checkId": c["id"], "version": c["version"] }))
        .collect();
    let all_item_ids: Vec<String> = c2_arr
        .iter()
        .flat_map(|c| {
            c["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["saleItemId"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect();

    let (st, rg) = call_mutation(
        &app,
        &admin,
        "restaurantServices.regroupChecks",
        &json!({
            "tableId": "tbl-sp",
            "checks": views,
            "plan": {
                "kind": "accounts",
                "accounts": [
                    { "checkId": chk1_id, "saleItemIds": all_item_ids },
                ],
            },
        }),
        "sp-regroup-merge",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "regroupChecks: {rg}");
    assert_eq!(rg["result"]["data"]["checks"].as_array().unwrap().len(), 1);
    assert_eq!(rg["result"]["data"]["checks"][0]["total"], 65000.0);
    assert_eq!(
        rg["result"]["data"]["cancelledCheckIds"]
            .as_array()
            .unwrap(),
        &[json!(chk2_id)]
    );

    // 4) restaurantServices.splitEqual (available to cashier) splits the single 65,000 check into 3 equal COP checks (exact conservation!).
    let (st, ts3) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-sp" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let merged_ver = ts3["result"]["data"]["checks"][0]["version"]
        .as_i64()
        .unwrap();
    let (st, eq_res) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.splitEqual",
        &json!({
            "tableId": "tbl-sp",
            "checkId": chk1_id,
            "expectedCheckVersion": merged_ver,
            "parts": 3,
        }),
        "sp-equal-3",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "splitEqual: {eq_res}");
    let eq_checks = eq_res["result"]["data"]["checks"].as_array().unwrap();
    assert_eq!(eq_checks.len(), 3);
    let eq_sum: f64 = eq_checks.iter().map(|c| c["total"].as_f64().unwrap()).sum();
    assert_eq!(eq_sum, 65000.0);
    // Whole-peso COP conservation (no fractional pesos!).
    for c in eq_checks {
        let tot = c["total"].as_f64().unwrap();
        assert_eq!(
            tot.fract(),
            0.0,
            "COP split check must be whole peso: {tot}"
        );
    }

    // Fastify links only the regroup entry to its operation.
    let linked: String = Connection::open(&shop.config.db_path)
        .unwrap()
        .query_row(
            "SELECT group_concat(action) FROM audit_logs
             WHERE operation_id IS NOT NULL
               AND (action LIKE 'restaurant%' OR action = 'sale.splitDraft')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, "restaurant.checks.regrouped");
}

#[tokio::test]
async fn restaurant_open_check_add_round_modifier_bom_kds_and_reservation_seating() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES ('tbl-op', 't', 's', 'Mesa Patio 7', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO restaurant_reservations (id, tenant_id, site_id, table_id, guest_name, party_size, starts_at, ends_at, status, arrived_at, version, created_at, updated_at)
           VALUES ('res-arr-1', 't', 's', 'tbl-op', 'Familia Gomez', 2, '2026-12-30T11:00:00.000Z', '2026-12-30T14:00:00.000Z', 'arrived', '2026-12-30T11:05:00.000Z', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
           VALUES
             ('p-burger', 't', 'Hamburguesa Clasica', 'BRG-1', 28000, 10000, 1, 1),
             ('p-cheese', 't', 'Queso Cheddar Insumo', 'ING-CH', 4000, 1500, 1, 1),
             ('p-soda', 't', 'Limonada Natural', 'LIM-1', 8000, 2000, 1, 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES
             ('uxp-brg', 'p-burger', 'un', 1, 28000, 1),
             ('uxp-ch', 'p-cheese', 'un', 1, 4000, 1),
             ('uxp-lim', 'p-soda', 'un', 1, 8000, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand, reserved, sync_status, sync_version, created_at, updated_at)
           VALUES
             ('ib-brg', 't', 's', 'p-burger', 10, 0, 'synced', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('ib-ch', 't', 's', 'p-cheese', 10, 0, 'synced', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('ib-lim', 't', 's', 'p-soda', 10, 0, 'synced', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    let (st, mod_saved) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s",
            "name": "Extra Queso",
            "unitPriceDelta": 3000,
            "maxQuantity": 2,
            "requiresManager": false,
            "isActive": true,
            "expectedVersion": 0,
            "bomComponents": [
                { "componentProductId": "p-cheese", "quantity": 0.5 },
            ],
        }),
        "oc-save-mod",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "save modifier: {mod_saved}");
    let mod_id = mod_saved["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, stale_mod) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.openCheck",
        &json!({
            "tableId": "tbl-op",
            "guestCount": 2,
            "reservation": { "id": "res-arr-1", "expectedVersion": 1 },
            "diners": [
                { "clientId": "seat-1", "seatNumber": 1 },
                { "clientId": "seat-2", "seatNumber": 2 },
            ],
            "items": [{
                "productId": "p-burger",
                "unitId": "un",
                "quantity": 1,
                "unitPrice": 28000,
                "dinerClientId": "seat-1",
                "courseKey": "main",
                "modifiers": [{
                    "catalogId": mod_id,
                    "catalogVersion": 99,
                    "name": "Extra Queso",
                    "quantity": 1,
                    "unitPriceDelta": 3000,
                }],
            }],
        }),
        "oc-stale-mod",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "stale mod rejected: {stale_mod}");
    assert_eq!(
        stale_mod["error"]["data"]["errorCode"],
        "RESTAURANT_MODIFIER_CHANGED"
    );

    let (st, opened) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.openCheck",
        &json!({
            "tableId": "tbl-op",
            "guestCount": 2,
            "checkLabel": "Mesa Gomez",
            "reservation": { "id": "res-arr-1", "expectedVersion": 1 },
            "diners": [
                { "clientId": "seat-1", "seatNumber": 1, "label": "Carlos" },
                { "clientId": "seat-2", "seatNumber": 2, "label": "Maria" },
            ],
            "items": [{
                "productId": "p-burger",
                "unitId": "un",
                "quantity": 1,
                "unitPrice": 28000,
                "dinerClientId": "seat-1",
                "courseKey": "main",
                "modifiers": [{
                    "catalogId": mod_id,
                    "catalogVersion": 1,
                    "name": "Extra Queso",
                    "quantity": 1,
                    "unitPriceDelta": 3000,
                }],
            }],
        }),
        "oc-open-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "openCheck ok: {opened}");
    assert_eq!(opened["result"]["data"]["total"], 31000.0);
    assert_eq!(opened["result"]["data"]["tableId"], "tbl-op");

    let (st, ts) = call_query(
        &app,
        &cashier,
        "restaurantServices.getTableState",
        &json!({ "tableId": "tbl-op" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ts["result"]["data"]["reservation"].is_null());
    let check_id = ts["result"]["data"]["checks"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ts["result"]["data"]["checks"][0]["rounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (st, kds1) = call_query(&app, &cashier, "kds.list", &json!({ "siteId": "s" })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(kds1["result"]["data"]["items"].as_array().unwrap().len(), 1);

    let (st, r2) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.addRound",
        &json!({
            "tableId": "tbl-op",
            "checkId": check_id,
            "expectedCheckVersion": 1,
            "roundLabel": "Bebidas",
            "diners": [{ "clientId": "seat-2", "seatNumber": 2 }],
            "items": [{
                "productId": "p-soda",
                "unitId": "un",
                "quantity": 2,
                "unitPrice": 8000,
                "dinerClientId": "seat-2",
                "courseKey": "drink",
                "modifiers": [],
            }],
        }),
        "oc-add-round-2",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "addRound ok: {r2}");
    assert_eq!(r2["result"]["data"]["roundSequence"], 2);
    assert_eq!(r2["result"]["data"]["checkVersion"], 2);
    assert_eq!(r2["result"]["data"]["total"], 47000.0);

    let (st, kds2) = call_query(&app, &cashier, "kds.list", &json!({ "siteId": "s" })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(kds2["result"]["data"]["items"].as_array().unwrap().len(), 2);

    let verify_conn = Connection::open(&shop.config.db_path).unwrap();
    let cheese_on_hand: f64 = verify_conn
        .query_row(
            "SELECT on_hand FROM inventory_balances WHERE tenant_id = 't' AND site_id = 's' AND product_id = 'p-cheese'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let res_status: String = verify_conn
        .query_row(
            "SELECT status FROM restaurant_reservations WHERE id = 'res-arr-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cheese_on_hand, 9.5);
    let cheese_note: String = verify_conn
        .query_row(
            "SELECT notes FROM inventory_movements WHERE product_id = 'p-cheese'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        cheese_note,
        "Modifier Extra Queso (Hamburguesa Clasica) · Sale V-000001 · S"
    );
    assert_eq!(res_status, "seated");

    // The parked draft matches the row, audit entry and sync payload Fastify writes.
    let (label, receipt_version): (String, Option<i64>) = verify_conn
        .query_row(
            "SELECT suspended_label, receipt_identity_snapshot_version FROM sales",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(label, "Mesa Patio 7");
    assert_eq!(receipt_version, None);
    let audits_with_operation: i64 = verify_conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs
             WHERE action IN ('sale.park', 'restaurant_check.round_added')
               AND operation_id IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audits_with_operation, 0);
    let created_payload: String = verify_conn
        .query_row(
            "SELECT payload FROM sync_outbox WHERE entity_type = 'sales' AND operation = 'create'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let created_payload: Value = serde_json::from_str(&created_payload).unwrap();
    assert_eq!(created_payload["paymentStatus"], "pending");
    assert!(created_payload["cashSessionId"].is_string());
}

#[tokio::test]
async fn restaurant_orders_leave_tax_overrides_and_invalid_input_to_fastify() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES ('tbl-tax', 't', 's', 'Mesa 1', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tax_rate, tax_kind, tracks_stock, is_active)
           VALUES ('p-inc', 't', 'Almuerzo', 'ALM-1', 10800, 4000, 8, 'inc', 0, 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('uxp-inc', 'p-inc', 'un', 1, 10800, 1);",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;
    let conn = Connection::open(&shop.config.db_path).unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    let reservations = "SELECT COUNT(*) FROM idempotency_keys";
    let sales = "SELECT COUNT(*) FROM sales";
    let item = |tax_rate: Value| {
        json!({
            "productId": "p-inc", "unitId": "un", "quantity": 1,
            "unitPrice": 10800, "taxRate": tax_rate,
        })
    };
    let order = |label: &str, tax_rate: Value| {
        json!({
            "tableId": "tbl-tax", "guestCount": 2, "checkLabel": label,
            "items": [item(tax_rate)],
        })
    };
    let open = "restaurantServices.openCheck";
    let reserved = count(reservations);
    let (st_rate, body_rate) =
        call_mutation(&app, &cashier, open, &order("A", json!(0)), "rate override").await;
    assert_eq!(
        st_rate,
        StatusCode::BAD_REQUEST,
        "rate override: {body_rate}"
    );
    assert_eq!(
        body_rate["error"]["data"]["errorCode"],
        json!("TAX_RATE_KIND_INVALID")
    );
    assert_eq!(count(sales), 0, "rate override");

    let (st_lbl, body_lbl) = call_mutation(
        &app,
        &cashier,
        open,
        &order(&"a".repeat(81), json!(8)),
        "label over 80 characters",
    )
    .await;
    assert_eq!(st_lbl, StatusCode::BAD_REQUEST, "label over 80: {body_lbl}");
    assert_eq!(
        count(reservations),
        reserved + 1,
        "label over 80 should not reserve idempotency"
    );
    assert_eq!(count(sales), 0, "label over 80");

    // The web client always sends the catalog rate; accents count as one character each.
    let input = order(&"\u{f3}".repeat(80), json!(8));
    let (st, opened) = call_mutation(&app, &cashier, open, &input, "catalog rate").await;
    assert_eq!(st, StatusCode::OK, "catalog rate: {opened}");
    assert_eq!(opened["result"]["data"]["taxAmount"], 800.0);

    let check_id: String = conn
        .query_row("SELECT id FROM restaurant_checks", [], |r| r.get(0))
        .unwrap();
    let round = |tax_rate: Value| {
        json!({
            "tableId": "tbl-tax", "checkId": check_id, "expectedCheckVersion": 1,
            "items": [item(tax_rate)],
        })
    };
    let add = "restaurantServices.addRound";
    let (st, body) = call_mutation(&app, &cashier, add, &round(json!(0)), "round rate").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "round rate: {body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("TAX_RATE_KIND_INVALID")
    );

    // Mexico cannot represent INC, so Rust rejects the line natively.
    conn.execute(
        "INSERT INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', 'MX')",
        [],
    )
    .unwrap();
    let (st, body) = call_mutation(&app, &cashier, add, &round(json!(8)), "round mx").await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "round mx: {body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        json!("TAX_COMPONENTS_UNREPRESENTABLE")
    );
    assert_eq!(count("SELECT COUNT(*) FROM sale_items"), 1);
}

#[tokio::test]
async fn ensure_tenant_site_returns_404_site_not_found_across_kds_and_modifiers() {
    let shop = Shop::new(
        "INSERT INTO tenants (id, name, slug, settings, default_currency_code)
           VALUES ('t2', 'Otro Tenant', 't2', '{\"modules\":{\"dine-in\":true,\"kds\":true}}', 'COP');
         INSERT INTO companies (id, tenant_id, name) VALUES ('co2', 't2', 'C2');
         INSERT INTO sites (id, tenant_id, company_id, name, is_active)
           VALUES
             ('s-inactive', 't', 'co', 'Sede Cerrada', 0),
             ('s-other', 't2', 'co2', 'Sede Ajena', 1);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;
    let cashier = login_with_device(&app, "u@t.co").await;

    for bad_site in ["s-missing", "s-other"] {
        // restaurantModifiers.* queries
        for (path, input) in [
            ("restaurantModifiers.list", json!({ "siteId": bad_site })),
            ("restaurantModifiers.groups", json!({ "siteId": bad_site })),
            (
                "restaurantModifiers.productGroups",
                json!({ "siteId": bad_site, "productId": "p-any" }),
            ),
            (
                "restaurantModifiers.getBomComponents",
                json!({ "siteId": bad_site, "catalogId": "c-any" }),
            ),
            ("kds.list", json!({ "siteId": bad_site })),
            ("kds.stations", json!({ "siteId": bad_site })),
            (
                "kds.routingTargets",
                json!({ "siteId": bad_site, "targetKind": "product" }),
            ),
        ] {
            let (st, body) = call_query(&app, &admin, path, &input).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{path} ({bad_site}): {body}");
            assert_eq!(body["error"]["message"], "Site not found", "{path}");
            assert!(
                body["error"]["data"]["errorCode"].is_null(),
                "{path} should not leak domain errorCode: {body}"
            );
        }

        // restaurantModifiers.* and kds.* mutations
        for (idx, (path, input)) in [
            (
                "restaurantModifiers.save",
                json!({
                    "siteId": bad_site,
                    "expectedVersion": 0,
                    "name": "Extra",
                    "unitPriceDelta": 1000,
                    "maxQuantity": 1,
                    "requiresManager": false,
                    "isActive": true,
                }),
            ),
            (
                "restaurantModifiers.saveGroup",
                json!({
                    "siteId": bad_site,
                    "expectedVersion": 0,
                    "name": "Grupo",
                    "kind": "extra",
                    "selection": "single",
                    "minSelections": 0,
                    "maxSelections": 1,
                    "isActive": true,
                    "catalogIds": ["c-1"],
                    "productIds": [],
                }),
            ),
            (
                "kds.saveStation",
                json!({
                    "siteId": bad_site,
                    "code": "grill",
                    "name": "Parrilla",
                    "isActive": true,
                    "position": 1,
                    "expectedVersion": 0,
                }),
            ),
            (
                "kds.saveRoutingRule",
                json!({
                    "siteId": bad_site,
                    "targetKind": "product",
                    "targetId": "p-1",
                    "expectedRuleId": null,
                    "expectedVersion": 0,
                    "route": "exclude",
                    "stationId": null,
                }),
            ),
            (
                "kds.removeRoutingRule",
                json!({
                    "siteId": bad_site,
                    "targetKind": "product",
                    "targetId": "p-1",
                    "expectedRuleId": null,
                    "expectedVersion": 0,
                }),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (st, body) = call_mutation(
                &app,
                &admin,
                path,
                &input,
                &format!("bad-site-{bad_site}-{idx}"),
            )
            .await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{path} ({bad_site}): {body}");
            assert_eq!(body["error"]["message"], "Site not found", "{path}");
            assert!(
                body["error"]["data"]["errorCode"].is_null(),
                "{path} should not leak domain errorCode: {body}"
            );
        }
    }

    // Inactive site owned by the caller's tenant still passes ensure_tenant_site and hits domain guards.
    let (st, body) = call_mutation(
        &app,
        &admin,
        "restaurantModifiers.save",
        &json!({
            "siteId": "s-inactive",
            "expectedVersion": 0,
            "name": "Extra",
            "unitPriceDelta": 1000,
            "maxQuantity": 1,
            "requiresManager": false,
            "isActive": true,
        }),
        "inactive-site-mod",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "inactive mod: {body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "RESTAURANT_MODIFIER_UNAVAILABLE"
    );

    let (st, body) = call_query(
        &app,
        &admin,
        "kds.stations",
        &json!({ "siteId": "s-inactive" }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "inactive kds: {body}");
    assert_eq!(body["error"]["data"]["errorCode"], "KDS_ORDER_NOT_FOUND");

    // Additional RBAC denials for cashier.
    let (st, _) = call_mutation(
        &app,
        &cashier,
        "restaurantModifiers.saveGroup",
        &json!({
            "siteId": "s",
            "expectedVersion": 0,
            "name": "Grupo",
            "kind": "extra",
            "selection": "single",
            "minSelections": 0,
            "maxSelections": 1,
            "isActive": true,
            "catalogIds": ["c-1"],
            "productIds": [],
        }),
        "rbac-save-group",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call_query(
        &app,
        &cashier,
        "kds.routingTargets",
        &json!({ "siteId": "s", "targetKind": "product" }),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call_mutation(
        &app,
        &cashier,
        "kds.saveStation",
        &json!({
            "siteId": "s",
            "code": "grill",
            "name": "Parrilla",
            "isActive": true,
            "position": 1,
            "expectedVersion": 0,
        }),
        "rbac-save-station",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn kds_validation_strictness_and_envelope_precedence() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, is_active, created_at, updated_at)
           VALUES ('tbl-v1', 't', 's', 'Mesa 1', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "m@t.co").await;

    // 1) Omitted nullable fields in saveRoutingRule / removeRoutingRule must fail deserialization (not domain errors).
    let (st, body) = call_mutation(
        &app,
        &admin,
        "kds.saveRoutingRule",
        &json!({
            "siteId": "s",
            "targetKind": "product",
            "targetId": "p",
            "expectedVersion": 0,
            "route": "exclude",
            "stationId": null,
        }),
        "kds-omit-rule-id",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "omitted expectedRuleId: {body}"
    );
    assert!(
        body["error"]["data"]["errorCode"].is_null()
            && body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("expectedRuleId"),
        "expected deserialization error for expectedRuleId, got: {body}"
    );

    let (st, body) = call_mutation(
        &app,
        &admin,
        "kds.saveRoutingRule",
        &json!({
            "siteId": "s",
            "targetKind": "product",
            "targetId": "p",
            "expectedRuleId": null,
            "expectedVersion": 0,
            "route": "exclude",
        }),
        "kds-omit-station-id",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "omitted stationId: {body}");
    assert!(
        body["error"]["data"]["errorCode"].is_null()
            && body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("stationId"),
        "expected deserialization error for stationId, got: {body}"
    );

    let (st, body) = call_mutation(
        &app,
        &admin,
        "kds.removeRoutingRule",
        &json!({
            "siteId": "s",
            "targetKind": "product",
            "targetId": "p",
            "expectedVersion": 0,
        }),
        "kds-remove-omit-rule-id",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "remove omitted expectedRuleId: {body}"
    );
    assert!(
        body["error"]["data"]["errorCode"].is_null()
            && body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("expectedRuleId"),
        "expected deserialization error for expectedRuleId on remove, got: {body}"
    );

    // 2) printerConfig.host max length (253) enforced for non-TCP modes too.
    let (st, body) = call_mutation(
        &app,
        &admin,
        "kds.saveStation",
        &json!({
            "siteId": "s",
            "code": "grill",
            "name": "Parrilla",
            "isActive": true,
            "position": 1,
            "expectedVersion": 0,
            "printerConfig": { "mode": "site_printer", "host": "a".repeat(254) },
        }),
        "kds-long-host-site-printer",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "long host non-tcp: {body}");

    // 3) printPrecheck and sales.changeTable run envelope check before input validation.
    for (path, bad_input) in [
        (
            "restaurantServices.printPrecheck",
            json!({ "tableId": "tbl-v1", "tipPercent": 150 }),
        ),
        ("sales.changeTable", json!({ "saleId": "sale-x" })),
    ] {
        let req = Request::post(format!("/api/trpc/{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", admin.token))
            .header(header::COOKIE, &admin.cookie)
            .header("x-csrf-token", &admin.csrf)
            .header("x-site-id", "s")
            .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
            .body(Body::from(bad_input.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body = body_json(resp).await;
        assert_eq!(
            body["error"]["data"]["errorCode"], "DEVICE_NOT_REGISTERED",
            "{path} should check device/envelope before input validation (status {status}): {body}"
        );
    }
}

#[tokio::test]
async fn precheck_null_site_guard_escpos_zero_write_fallback_and_paired_confinement() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name, is_active) VALUES ('s2', 't', 'co', 'Sede B', 1);
         INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES
             ('tbl-a', 't', 's', 'Mesa A', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-null-cap', 't', 's', 'Mesa Patio', NULL, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-b', 't', 's2', 'Mesa B', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
             ('tbl-b-booked', 't', 's2', 'Mesa B Res', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, cost, tracks_stock, is_active)
           VALUES ('p-soup', 't', 'Sopa', 'SOP-1', 12000, 4000, 1, 1);
         INSERT INTO sales (id, tenant_id, sale_number, cash_session_id, created_by, subtotal, tax_amount, discount_amount, service_charge_amount, total, status, table_id, suspended_at, suspended_by, suspended_label, currency_code)
           VALUES ('sale-a', 't', 'V-100', 'cs', 'u', 12000, 0, 0, 0, 12000, 'draft', 'tbl-a', '2026-12-30T12:00:00.000Z', 'u', 'Mesa A', 'COP');
         INSERT INTO sale_items (id, sale_id, product_id, unit_id, quantity, unit_price, total, product_name_snapshot)
           VALUES ('si-a', 'sale-a', 'p-soup', 'un', 1, 12000, 12000, 'Sopa');
         INSERT INTO restaurant_services (id, tenant_id, site_id, table_id, status, guest_count, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('svc-a', 't', 's', 'tbl-a', 'open', 3, 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_checks (id, tenant_id, service_id, sale_id, label, status, opened_by, opened_at, version, created_at, updated_at)
           VALUES ('chk-a', 't', 'svc-a', 'sale-a', 'Mesa A', 'open', 'u', '2026-12-30T12:00:00.000Z', 1, '2026-12-30T12:00:00.000Z', '2026-12-30T12:00:00.000Z');
         INSERT INTO restaurant_check_lines (id, tenant_id, check_id, sale_item_id, created_at)
           VALUES ('cl-a', 't', 'chk-a', 'si-a', '2026-12-30T12:00:00.000Z');
         INSERT INTO kds_orders (id, tenant_id, site_id, sale_id, table_id, table_label, sale_number, station, station_name, dispatch_key, snapshot_version, version, items_json, status, created_at, updated_at)
           VALUES ('kds-a', 't', 's', 'sale-a', 'tbl-a', 'Mesa A', 'V-100', 'main', 'Cocina', 'dk-a', 2, 1, '[{\"saleItemId\":\"si-a\",\"productId\":\"p-soup\",\"productName\":\"Sopa\",\"quantity\":1,\"unitLabel\":null,\"notes\":null,\"roundId\":null,\"roundLabel\":null,\"courseKey\":null,\"dinerLabel\":null,\"modifiers\":[]}]', 'pending', '2026-12-30T12:01:00.000Z', '2026-12-30T12:01:00.000Z');
         INSERT INTO kds_order_lines (id, tenant_id, order_id, source_sale_item_id, product_id, product_name, quantity, modifiers, current_sale_id, current_table_id, current_table_label, status, version, created_at, updated_at)
           VALUES ('kl-a', 't', 'kds-a', 'si-a', 'p-soup', 'Sopa', 1, '[]', 'sale-a', 'tbl-a', 'Mesa A', 'pending', 1, '2026-12-30T12:01:00.000Z', '2026-12-30T12:01:00.000Z');
         INSERT INTO restaurant_reservations (id, tenant_id, site_id, table_id, guest_name, party_size, starts_at, ends_at, status, version, created_at, updated_at)
           VALUES ('res-booked', 't', 's', 'tbl-null-cap', 'Reserva Booked', 2, '2020-01-01T00:00:00.000Z', '2099-01-01T00:00:00.000Z', 'booked', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO site_peripherals (id, tenant_id, site_id, display_name, kind, driver, config_json, is_active, created_at, updated_at)
           VALUES ('per-escpos', 't', 's', 'Caja Thermal', 'printer', 'escpos', '{}', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id, identity_version, authority_role, paired_site_id, is_active, created_at, updated_at)
           VALUES ('dev-paired-b', 't', 'web', 'Caja Sede B', 'm', NULL, 1, 'hub_client', 's2', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;
    let admin = login_with_device(&app, "m@t.co").await;

    // 1) Unpaired caller with missing or invalid x-site-id on multi-site tenant gets RESTAURANT_TABLE_NOT_FOUND.
    for site_hdr in [None, Some("s-missing")] {
        let encoded: String = url::form_urlencoded::byte_serialize(
            json!({ "tableId": "tbl-a" }).to_string().as_bytes(),
        )
        .collect();
        let mut req = Request::get(format!(
            "/api/trpc/restaurantServices.getPrecheck?input={encoded}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {}", cashier.token))
        .header(header::COOKIE, &cashier.cookie)
        .header("x-device-id", &cashier.device_id);
        if let Some(sh) = site_hdr {
            req = req.header("x-site-id", sh);
        }
        let resp = app
            .clone()
            .oneshot(
                req.extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = body_json(resp).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "getPrecheck ({site_hdr:?}): {body}"
        );
        assert_eq!(
            body["error"]["data"]["errorCode"],
            "RESTAURANT_TABLE_NOT_FOUND"
        );

        let envelope = json!({
            "operationId": if site_hdr.is_none() { "11111111-1111-4111-8111-111111111111" } else { "22222222-2222-4222-8222-222222222222" },
            "idempotencyKey": if site_hdr.is_none() { "33333333-3333-4333-8333-333333333333" } else { "44444444-4444-4444-8444-444444444444" },
            "clientCreatedAt": "2026-12-30T12:00:00.000Z",
        });
        let mut mreq = Request::post("/api/trpc/restaurantServices.printPrecheck")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", cashier.token))
            .header(header::COOKIE, &cashier.cookie)
            .header("x-csrf-token", &cashier.csrf)
            .header("x-device-id", &cashier.device_id)
            .header("x-puntovivo-envelope", envelope.to_string());
        if let Some(sh) = site_hdr {
            mreq = mreq.header("x-site-id", sh);
        }
        let mresp = app
            .clone()
            .oneshot(
                mreq.extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                    .body(Body::from(
                        json!({ "tableId": "tbl-a", "markBillRequested": true }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mstatus = mresp.status();
        let mbody = body_json(mresp).await;
        assert_eq!(
            mstatus,
            StatusCode::NOT_FOUND,
            "printPrecheck ({site_hdr:?}): {mbody}"
        );
        assert_eq!(
            mbody["error"]["data"]["errorCode"],
            "RESTAURANT_TABLE_NOT_FOUND"
        );
    }

    // The write procedures refuse a caller without a site too, even with a drawer open there.
    let item = json!({ "productId": "p", "unitId": "un", "quantity": 1, "unitPrice": 1000 });
    for (n, site_hdr) in [None, Some("s-missing")].into_iter().enumerate() {
        for (m, (path, input, expected)) in [
            (
                "splitEqual",
                json!({ "tableId": "tbl-a", "checkId": "chk-a", "expectedCheckVersion": 1, "parts": 2 }),
                "RESTAURANT_TABLE_NOT_FOUND",
            ),
            (
                "splitSharedLine",
                json!({
                    "tableId": "tbl-a", "saleItemId": "si-a", "targetCheckIds": ["chk-a", null],
                    "checks": [{ "checkId": "chk-a", "version": 1 }],
                }),
                "RESTAURANT_TABLE_NOT_FOUND",
            ),
            (
                "addRound",
                json!({ "tableId": "tbl-a", "checkId": "chk-a", "expectedCheckVersion": 1, "items": [item] }),
                "RESTAURANT_TABLE_NOT_FOUND",
            ),
            (
                "openCheck",
                json!({ "tableId": "tbl-a", "guestCount": 3, "items": [item] }),
                "CASH_SESSION_SITE_REQUIRED",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("{n}{m}000000-0000-4000-8000-000000000000");
            let envelope = json!({
                "operationId": id, "idempotencyKey": id,
                "clientCreatedAt": "2026-12-30T12:00:00.000Z",
            });
            let mut req = Request::post(format!("/api/trpc/restaurantServices.{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {}", cashier.token))
                .header(header::COOKIE, &cashier.cookie)
                .header("x-csrf-token", &cashier.csrf)
                .header("x-device-id", &cashier.device_id)
                .header("x-puntovivo-envelope", envelope.to_string());
            if let Some(sh) = site_hdr {
                req = req.header("x-site-id", sh);
            }
            let req = req
                .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                .body(Body::from(input.to_string()))
                .unwrap();
            let body = body_json(app.clone().oneshot(req).await.unwrap()).await;
            assert_eq!(
                body["error"]["data"]["errorCode"], expected,
                "{path} ({site_hdr:?}): {body}"
            );
        }
    }

    // 2) Without an upstream nothing drains the outbox, so the caller prints from the browser.
    let precheck = json!({ "tableId": "tbl-a", "tipPercent": 10, "markBillRequested": false });
    let (st, body) = call_mutation(
        &app,
        &cashier,
        "restaurantServices.printPrecheck",
        &precheck,
        "rs-print-escpos-standalone",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["printedVia"], json!("browser"));
    let queued: i64 = Connection::open(&shop.config.db_path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM hardware_outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(queued, 0);

    // With one, it is queued for the ESC/POS printer and billRequestedAt is marked.
    let hybrid = build_router(
        AppState::open(ServerConfig {
            upstream_fastify_url: Some(mock_upstream().await),
            ..shop.config.clone()
        })
        .unwrap(),
    );
    let (st, ok_body) = call_mutation(
        &hybrid,
        &cashier,
        "restaurantServices.printPrecheck",
        &json!({ "tableId": "tbl-a", "tipPercent": 10, "markBillRequested": true }),
        "rs-print-escpos-native",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "ESC/POS printPrecheck should succeed natively: {ok_body}"
    );
    assert_eq!(
        ok_body["result"]["data"]["printedVia"],
        json!("hardware_outbox")
    );
    let outbox_id = ok_body["result"]["data"]["outboxId"]
        .as_str()
        .expect("outboxId present");
    let db_conn = Connection::open(&shop.config.db_path).unwrap();
    let outbox_kind: String = db_conn
        .query_row(
            "SELECT kind FROM hardware_outbox WHERE id = ?1",
            [outbox_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(outbox_kind, "print-receipt");
    let bill_req: Option<String> = db_conn
        .query_row(
            "SELECT bill_requested_at FROM restaurant_services WHERE id = 'svc-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(bill_req.is_some());

    // 3) Paired terminal confinement (DEVICE_PAIRED_SITE_MISMATCH) + non-string siteId rejection on kds.list.
    let paired_b = AuthSession {
        token: admin.token.clone(),
        cookie: admin.cookie.clone(),
        csrf: admin.csrf.clone(),
        device_id: "dev-paired-b".to_string(),
    };
    let encoded_bad: String =
        url::form_urlencoded::byte_serialize(json!({ "siteId": 123 }).to_string().as_bytes())
            .collect();
    let req = Request::get(format!("/api/trpc/kds.list?input={encoded_bad}"))
        .header(header::AUTHORIZATION, format!("Bearer {}", paired_b.token))
        .header(header::COOKIE, &paired_b.cookie)
        .header("x-site-id", "s2")
        .header("x-device-id", &paired_b.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "non-string siteId on kds.list must not be overwritten"
    );

    for (path, input, is_query) in [
        (
            "kds.markReady",
            json!({ "id": "kds-a", "expectedVersion": 1 }),
            false,
        ),
        (
            "restaurantServices.getTableState",
            json!({ "tableId": "tbl-a" }),
            true,
        ),
        (
            "sales.changeTable",
            json!({ "saleId": "sale-a", "tableId": "tbl-b" }),
            false,
        ),
    ] {
        let (st, body) = if is_query {
            let enc: String =
                url::form_urlencoded::byte_serialize(input.to_string().as_bytes()).collect();
            let qreq = Request::get(format!("/api/trpc/{path}?input={enc}"))
                .header(header::AUTHORIZATION, format!("Bearer {}", paired_b.token))
                .header(header::COOKIE, &paired_b.cookie)
                .header("x-site-id", "s2")
                .header("x-device-id", &paired_b.device_id)
                .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                .body(Body::empty())
                .unwrap();
            let qresp = app.clone().oneshot(qreq).await.unwrap();
            (qresp.status(), body_json(qresp).await)
        } else {
            let env = json!({
                "operationId": "55555555-5555-4555-8555-555555555555",
                "idempotencyKey": "66666666-6666-4666-8666-666666666666",
                "clientCreatedAt": "2026-12-30T12:00:00.000Z",
            });
            let mreq = Request::post(format!("/api/trpc/{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {}", paired_b.token))
                .header(header::COOKIE, &paired_b.cookie)
                .header("x-csrf-token", &paired_b.csrf)
                .header("x-site-id", "s2")
                .header("x-device-id", &paired_b.device_id)
                .header("x-puntovivo-envelope", env.to_string())
                .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
                .body(Body::from(input.to_string()))
                .unwrap();
            let mresp = app.clone().oneshot(mreq).await.unwrap();
            (mresp.status(), body_json(mresp).await)
        };
        assert_eq!(st, StatusCode::FORBIDDEN, "{path} paired mismatch: {body}");
        assert_eq!(
            body["error"]["data"]["errorCode"],
            "DEVICE_PAIRED_SITE_MISMATCH"
        );
    }

    // 4) sales.changeTable: cross-site target rejected, booked reservation hold enforced,
    //    then nullable seat_count target succeeds and persists audit_logs + kds_order_events + kds_outbox.
    let (st, cross) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-a", "tableId": "tbl-b" }),
        "ct-cross-site",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "cross-site target: {cross}");
    assert_eq!(
        cross["error"]["data"]["errorCode"],
        "RESTAURANT_TABLE_NOT_FOUND"
    );

    let (st, booked) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-a", "tableId": "tbl-null-cap" }),
        "ct-booked-hold",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "booked hold: {booked}");
    assert_eq!(
        booked["error"]["data"]["errorCode"],
        "RESERVATION_TABLE_HELD"
    );

    db_conn
        .execute(
            "DELETE FROM restaurant_reservations WHERE id = 'res-booked'",
            [],
        )
        .unwrap();
    let (st, moved) = call_mutation(
        &app,
        &admin,
        "sales.changeTable",
        &json!({ "saleId": "sale-a", "tableId": "tbl-null-cap" }),
        "ct-null-cap-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "null seat_count move: {moved}");
    let sale_audit: i64 = db_conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs
             WHERE action = 'sale.changeTable' AND resource_id = 'sale-a' AND operation_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let kds_audit: i64 = db_conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'kds.order.relocated' AND resource_id = 'kds-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let kds_events: i64 = db_conn
        .query_row(
            "SELECT COUNT(*) FROM kds_order_events WHERE order_id = 'kds-a' AND kind = 'relocated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let kds_outbox: i64 = db_conn
        .query_row(
            "SELECT COUNT(*) FROM kds_outbox o
             INNER JOIN kds_order_events e ON e.id = o.event_id
             WHERE e.order_id = 'kds-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sale_audit, 1);
    assert_eq!(kds_audit, 1);
    assert_eq!(kds_events, 1);
    assert_eq!(kds_outbox, 1);
}

#[tokio::test]
async fn restaurant_orders_report_failures_like_fastify() {
    let shop = Shop::new(
        "INSERT INTO restaurant_tables (id, tenant_id, site_id, name, seat_count, is_active, created_at, updated_at)
           VALUES ('tbl-1', 't', 's', 'Mesa 1', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
                  ('tbl-2', 't', 's', 'Mesa 2', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z'),
                  ('tbl-3', 't', 's', 'Mesa 3', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO tenants (id, name, slug) VALUES ('t-other', 'Other Tenant', 'other-tenant');
         INSERT INTO restaurant_reservations (id, tenant_id, site_id, table_id, guest_name, party_size, starts_at, ends_at, status, arrived_at, version, created_at, updated_at)
           VALUES ('res-1', 't', 's', 'tbl-1', 'Gomez', 2, '2026-12-30T11:00:00.000Z', '2026-12-30T14:00:00.000Z', 'arrived', '2026-12-30T11:05:00.000Z', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
         INSERT INTO products (id, tenant_id, name, sku, price, tracks_stock, sell_by_fraction, is_active)
           VALUES ('p-kg', 't', 'Carne', 'KG-1', 1000, 0, 1, 1), ('p-off', 't', 'Sopa', 'OFF-1', 1000, 0, 0, 0);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('uxp-kg', 'p-kg', 'un', 1, 1000, 1), ('uxp-off', 'p-off', 'un', 1, 1000, 1);",
    );
    let app = shop.router();
    let cashier = login_with_device(&app, "u@t.co").await;
    let conn = Connection::open(&shop.config.db_path).unwrap();
    let open = "restaurantServices.openCheck";
    let order = |table: &str, product: &str, unit: &str, quantity: f64| {
        json!({
            "tableId": table, "guestCount": 2,
            "items": [{ "productId": product, "unitId": unit, "quantity": quantity, "unitPrice": 1000 }],
        })
    };
    let expect = async |input: Value, status: StatusCode, code: &str, name: Option<&str>| {
        let (st, body) = call_mutation(&app, &cashier, open, &input, code).await;
        assert_eq!(st, status, "{code}: {body}");
        assert_eq!(body["error"]["data"]["errorCode"], code, "{body}");
        if let Some(name) = name {
            let details = &body["error"]["data"]["errorDetails"];
            assert_eq!(details["productName"], name, "{body}");
        }
    };
    let bad_request = StatusCode::BAD_REQUEST;
    let input = order("tbl-2", "p-kg", "un", 0.5);
    expect(input, bad_request, "SALE_FRACTION_POLICY_MISSING", None).await;
    let input = order("tbl-2", "p-off", "un", 1.0);
    let not_found = StatusCode::NOT_FOUND;
    expect(input, not_found, "SALE_PRODUCT_INVALID", Some("Sopa")).await;
    let input = order("tbl-2", "p", "other", 1.0);
    expect(input, bad_request, "SALE_UNIT_INVALID", Some("P")).await;

    // Ids are matched trimmed, whichever side carries the spaces.
    let mut input = order("tbl-1", "p", "un", 1.0);
    input["reservation"] = json!({ "id": " res-1 ", "expectedVersion": 1 });
    input["diners"] = json!([{ "clientId": "seat-1 " }]);
    input["items"][0]["dinerClientId"] = json!("seat-1");
    let (st, body) = call_mutation(&app, &cashier, open, &input, "spaced ids").await;
    assert_eq!(st, StatusCode::OK, "spaced ids: {body}");

    let rewind = "UPDATE sequentials SET current_value = current_value - 1";
    conn.execute(rewind, []).unwrap();
    let input = order("tbl-2", "p", "un", 1.0);
    let conflict = StatusCode::CONFLICT;
    expect(input.clone(), conflict, "SALE_NUMBER_COLLISION", None).await;
    conn.execute("UPDATE sequentials SET current_value = 50", [])
        .unwrap();

    // A committed check with a pending transfer payment now hydrates natively in Rust.
    conn.execute_batch(
        "CREATE TRIGGER transfer_sale AFTER INSERT ON sale_payments BEGIN
           UPDATE sale_payments SET method = 'transfer', confirmation_status = 'pending'
           WHERE id = NEW.id;
         END;",
    )
    .unwrap();
    let (st, body) = call_mutation(&app, &cashier, open, &input, "transfer hydrated").await;
    assert_eq!(st, StatusCode::OK, "transfer hydrated: {body}");
    assert_eq!(
        body["result"]["data"]["payments"][0]["method"],
        json!("transfer")
    );
    conn.execute_batch("DROP TRIGGER transfer_sale;").unwrap();

    // A committed check that Rust cannot read back is answered by a replay, never as a failure.
    conn.execute_batch(
        "CREATE TRIGGER unreadable_sale AFTER UPDATE OF status ON idempotency_keys
         WHEN NEW.status = 'succeeded' BEGIN
           UPDATE sales SET tenant_id = 't-other'
           WHERE id = json_extract(NEW.result_ref, '$.__puntovivoCommandResult.saleId');
         END;",
    )
    .unwrap();
    let input_unreadable = order("tbl-3", "p", "un", 1.0);
    let (st, body) = call_mutation(&app, &cashier, open, &input_unreadable, "unreadable").await;
    assert_eq!(st, StatusCode::NOT_FOUND, "unreadable: {body}");
    assert!(body.to_string().contains("No procedure found"), "{body}");
    let checks: i64 = conn
        .query_row("SELECT COUNT(*) FROM restaurant_checks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(checks, 3);
}
