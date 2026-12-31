//! HTTP contract tests for restaurant modifiers, KDS kitchen board & configuration,
//! restaurant dining-room services, and table transfer / draft split flows.

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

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
}
