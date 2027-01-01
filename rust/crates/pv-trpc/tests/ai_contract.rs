//! Comprehensive HTTP contract tests for all 17 native Rust `ai.*` procedures:
//! 1. `ai.settings.voiceAvailability`
//! 2. `ai.settings.get`
//! 3. `ai.settings.update`
//! 4. `ai.copilot.setResponseMode`
//! 5. `ai.copilot.chat`
//! 6. `ai.anomalies.list`
//! 7. `ai.anomalies.snooze`
//! 8. `ai.invoiceOcr.extract`
//! 9. `ai.invoiceOcr.confirm`
//! 10. `ai.usage`
//! 11. `ai.usageByBreakdown`
//! 12. `ai.extractInvoiceLines`
//! 13. `ai.matchInvoiceLines`
//! 14. `ai.transcribeAudio`
//! 15. `ai.parseCartCommand`
//! 16. `ai.completeTest`
//! 17. `ai.reconcileBudgetHold`

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;
mod support;

use std::net::SocketAddr;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, Response, StatusCode, header};
use axum::routing::{get, post};
use base64::Engine as _;
use common::seeded_shop;
use http_body_util::BodyExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use pv_db::ai::encode_embedding_vector;
use pv_trpc::procedures::ai_providers::{AiProviderEnvOverrides, set_ai_provider_env_overrides};
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup, params};
use serde_json::{Value, json};
use support::{LOCAL, PASSWORD, server_config};
use tempfile::TempDir;
use tokio::sync::Mutex as AsyncMutex;
use tower::ServiceExt;

/// Serializes tests that touch global `AiProviderEnvOverrides`.
static PROVIDER_ENV_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();

async fn lock_provider_env() -> tokio::sync::MutexGuard<'static, ()> {
    PROVIDER_ENV_LOCK
        .get_or_init(|| AsyncMutex::new(()))
        .lock()
        .await
}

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
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('mgr', 't', 'mgr@t.co', 'Manager User', ?1, 'manager')",
            [hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tenants (id, name, slug) VALUES ('t2', 'Other Shop', 't2')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO companies (id, tenant_id, name) VALUES ('co2', 't2', 'Other Co')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s2', 't2', 'co2', 'S2')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('admin2', 't2', 'admin2@t2.co', 'Other Admin', ?1, 'admin')",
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

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<String>, Value) {
    let resp: Response<Body> = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookies: Vec<String> = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(ToString::to_string))
        .collect();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cookies, json)
}

fn with_ip(mut req: Request<Body>) -> Request<Body> {
    req.extensions_mut()
        .insert(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()));
    req
}

struct Session {
    token: String,
    csrf_cookie: String,
    csrf_val: String,
}

async fn login(app: &Router, email: &str) -> Session {
    let req = with_ip(
        Request::builder()
            .method("POST")
            .uri("/api/trpc/auth.login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "email": email, "password": PASSWORD }).to_string(),
            ))
            .unwrap(),
    );
    let (status, cookies, body) = send(app, req).await;
    assert_eq!(status, StatusCode::OK, "login failed: {body}");
    let token = body["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();
    let csrf_cookie = cookies
        .iter()
        .find(|c| c.starts_with("puntovivo_csrf="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf_val = csrf_cookie
        .strip_prefix("puntovivo_csrf=")
        .unwrap()
        .to_string();
    Session {
        token,
        csrf_cookie,
        csrf_val,
    }
}

async fn query(
    app: &Router,
    session: &Session,
    path: &str,
    input: Option<Value>,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let uri = match input {
        Some(v) => {
            let encoded = utf8_percent_encode(&v.to_string(), NON_ALPHANUMERIC).to_string();
            format!("/api/trpc/{path}?input={encoded}")
        }
        None => format!("/api/trpc/{path}"),
    };
    let mut b = Request::builder()
        .method("GET")
        .uri(&uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token));
    if let Some(sid) = site_id {
        b = b.header("x-site-id", sid);
    }
    let (status, _, body) = send(app, with_ip(b.body(Body::empty()).unwrap())).await;
    (status, body)
}

async fn mutate(
    app: &Router,
    session: &Session,
    path: &str,
    input: Value,
    site_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.csrf_cookie)
        .header("x-csrf-token", &session.csrf_val);
    if let Some(sid) = site_id {
        b = b.header("x-site-id", sid);
    }
    let (status, _, body) =
        send(app, with_ip(b.body(Body::from(input.to_string())).unwrap())).await;
    (status, body)
}

fn set_module_active(conn: &mut Connection, tenant_id: &str, module_id: &str, active: bool) {
    let tx = conn.transaction().unwrap();
    pv_db::modules::set_module_active_tx(&tx, None, tenant_id, "admin", None, module_id, active)
        .unwrap();
    tx.commit().unwrap();
}

async fn start_mock_server(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

// ============================================================================
// 1. Settings, Retired Model Migration, RBAC, Voice Availability
// ============================================================================

#[tokio::test]
async fn settings_get_update_voice_availability_and_rbac() {
    let _guard = lock_provider_env().await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_api_key: Some("sk-ant-test".to_string()),
        ..Default::default()
    }));

    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;
    let cashier = login(&app, "u@t.co").await;

    // Cashier cannot read full AI settings or update them
    let (st, _) = query(&app, &cashier, "ai.settings.get", None, Some("s")).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = mutate(
        &app,
        &cashier,
        "ai.settings.update",
        json!({ "enabled": true }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // Manager can read settings but cannot update
    let (st, body) = query(&app, &mgr, "ai.settings.get", None, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "mgr settings.get: {body}");
    let data = &body["result"]["data"];
    assert_eq!(data["enabled"], false);
    assert_eq!(data["providerId"], "anthropic");
    assert_eq!(data["defaultModelId"], "claude-haiku-5-5");
    assert_eq!(data["effectiveModelId"], "claude-haiku-5-5");
    assert_eq!(data["providerConfigured"], true);
    assert_eq!(data["transcriptionAvailable"], false);
    assert_eq!(data["quotas"]["copilot"]["limit"], 800);
    assert_eq!(data["quotas"]["invoiceOcr"]["limit"], 200);
    assert!(data["availableProviders"].as_array().unwrap().len() == 3);

    let (st, _) = mutate(
        &app,
        &mgr,
        "ai.settings.update",
        json!({ "enabled": true }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // voiceAvailability requires semantic-search module (deactivate then reactivate)
    set_module_active(&mut shop.open_db(), "t", "semantic-search", false);
    let (st, body) = query(
        &app,
        &cashier,
        "ai.settings.voiceAvailability",
        None,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["data"]["errorCode"], "MODULE_NOT_ACTIVATED");

    set_module_active(&mut shop.open_db(), "t", "semantic-search", true);
    let (st, body) = query(
        &app,
        &cashier,
        "ai.settings.voiceAvailability",
        None,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["enabled"], false);

    // Admin updates settings with partial features
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true,
            "monthlyBudgetUsd": 25.5,
            "providerId": "openai",
            "modelId": "gpt-6-luna",
            "features": {
                "copilot": { "enabled": true },
                "anomalies": { "enabled": true, "alertSeverityThreshold": "alta" },
                "invoiceOcr": { "enabled": true, "provider": "textract" }
            }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "settings.update failed: {body}");
    assert_eq!(body["result"]["data"]["ok"], true);

    let (st, body) = query(
        &app,
        &cashier,
        "ai.settings.voiceAvailability",
        None,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["enabled"], true);

    let (st, body) = query(&app, &admin, "ai.settings.get", None, Some("s")).await;
    assert_eq!(st, StatusCode::OK);
    let data = &body["result"]["data"];
    assert_eq!(data["enabled"], true);
    assert_eq!(data["providerId"], "openai");
    assert_eq!(data["modelId"], "gpt-6-luna");
    assert_eq!(data["transcriptionAvailable"], true);
    assert_eq!(data["features"]["copilot"]["enabled"], true);
    assert_eq!(
        data["features"]["anomalies"]["alertSeverityThreshold"],
        "alta"
    );
    assert_eq!(data["features"]["invoiceOcr"]["enabled"], true);

    // Reject retired model
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "anthropic", "modelId": "claude-sonnet-4-5" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_MODEL_RETIRED");

    // Reject unknown model
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "anthropic", "modelId": "claude-nonexistent-99" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_MODEL_UNKNOWN");

    // Reject Ollama cloud model
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "ollama", "modelId": "llama3.2:cloud" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "AI_OLLAMA_CLOUD_MODEL_REFUSED"
    );

    // Stored retired model auto-migrates to provider default and reports `modelMigratedFrom`
    shop.open_db()
        .execute(
            "UPDATE tenants SET settings = ?1 WHERE id = 't'",
            [json!({
                "ai": {
                    "enabled": true,
                    "monthlyBudgetUsd": 10,
                    "providerId": "anthropic",
                    "modelId": "claude-sonnet-4-5"
                }
            })
            .to_string()],
        )
        .unwrap();
    let (st, body) = query(&app, &admin, "ai.settings.get", None, Some("s")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body["result"]["data"]["modelId"].is_null());
    assert_eq!(
        body["result"]["data"]["effectiveModelId"],
        "claude-haiku-5-5"
    );
    assert_eq!(
        body["result"]["data"]["modelMigratedFrom"],
        "claude-sonnet-4-5"
    );

    set_ai_provider_env_overrides(None);
}

// ============================================================================
// 2. completeTest (Anthropic, OpenAI, Ollama), Budget Holds, Reconcile, Usage
// ============================================================================

#[tokio::test]
async fn complete_test_providers_budget_hold_reconciliation_and_usage() {
    let _guard = lock_provider_env().await;
    let anthropic_calls = Arc::new(AtomicUsize::new(0));
    let anthropic_calls_c = Arc::clone(&anthropic_calls);

    let mock_router = Router::new()
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, body: String| {
                let calls = Arc::clone(&anthropic_calls_c);
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(headers.get("x-api-key").unwrap(), "sk-ant-mock");
                    assert_eq!(headers.get("anthropic-version").unwrap(), "2023-06-01");
                    let req: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(req["thinking"]["type"], "disabled");
                    match n {
                        0 => (
                            StatusCode::OK,
                            axum::Json(json!({
                                "content": [{ "type": "text", "text": "pong" }],
                                "usage": {
                                    "input_tokens": 100,
                                    "output_tokens": 5,
                                    "cache_read_input_tokens": 0,
                                    "cache_creation_input_tokens": 0
                                }
                            })),
                        ),
                        // 2nd call: definitive 429 -> releases hold (not_incurred)
                        1 => (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({ "error": { "type": "rate_limit_error" } })),
                        ),
                        // 3rd call: uncertain 500 -> keeps unknown-cost hold
                        _ => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({ "error": { "type": "api_error" } })),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, body: String| async move {
                assert_eq!(
                    headers.get("authorization").unwrap(),
                    "Bearer sk-openai-mock"
                );
                let req: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(req["reasoning_effort"], "none");
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "choices": [{ "message": { "content": "pong" } }],
                        "usage": { "prompt_tokens": 120, "completion_tokens": 4 }
                    })),
                )
            }),
        )
        .route(
            "/api/tags",
            get(|| async {
                axum::Json(json!({
                    "models": [
                        { "name": "llama3.2:latest", "model": "llama3.2:latest" },
                        { "name": "remote-proxy:latest", "remote_host": "https://ollama.com" }
                    ]
                }))
            }),
        )
        .route(
            "/api/chat",
            post(|| async {
                axum::Json(json!({
                    "message": { "role": "assistant", "content": "pong" },
                    "prompt_eval_count": 20,
                    "eval_count": 3
                }))
            }),
        );

    let mock_base = start_mock_server(mock_router).await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_base_url: Some(mock_base.clone()),
        anthropic_api_key: Some("sk-ant-mock".to_string()),
        openai_base_url: Some(mock_base.clone()),
        openai_api_key: Some("sk-openai-mock".to_string()),
        ollama_base_url: Some(mock_base.clone()),
        ..Default::default()
    }));

    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let admin2 = login(&app, "admin2@t2.co").await;

    // Enable Anthropic with $10 budget
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "enabled": true, "monthlyBudgetUsd": 10.0, "providerId": "anthropic" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1. Anthropic completeTest succeeds
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::OK, "anthropic completeTest: {body}");
    assert_eq!(body["result"]["data"]["text"], "pong");
    assert_eq!(body["result"]["data"]["provider"], "anthropic");
    assert!(body["result"]["data"]["costUsd"].as_f64().unwrap() > 0.0);

    // 2. Anthropic 429 definitive rejection does NOT lock budget
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_PROVIDER_ERROR");

    // 3. Anthropic 500 uncertain failure locks budget with unknown hold
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_PROVIDER_ERROR");

    // Subsequent call blocked by unknown-cost hold
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_BUDGET_EXCEEDED");

    // Reconcile the unknown hold
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.02, "note": "Verified on Anthropic console" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reconcile failed: {body}");
    assert_eq!(body["result"]["data"]["reconciledCalls"], 1);
    assert_eq!(body["result"]["data"]["releasedReservation"], true);
    assert_eq!(body["result"]["data"]["costUsd"], 0.02);

    // 4. Switch to OpenAI and run completeTest
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "openai" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::OK, "openai completeTest: {body}");
    assert_eq!(body["result"]["data"]["provider"], "openai");
    assert_eq!(body["result"]["data"]["model"], "gpt-6-luna");
    assert_eq!(body["result"]["data"]["text"], "pong");

    // 5. Switch to Ollama local model -> succeeds with 0 cost
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "ollama", "modelId": "llama3.2" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::OK, "ollama completeTest: {body}");
    assert_eq!(body["result"]["data"]["provider"], "ollama");
    assert_eq!(body["result"]["data"]["costUsd"], 0.0);

    // Ollama model advertising remote_host in /api/tags is refused!
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "ollama", "modelId": "remote-proxy" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "AI_OLLAMA_CLOUD_MODEL_REFUSED"
    );

    // 6. Usage pagination (`ai.usage`) & breakdown (`ai.usageByBreakdown`) + tenant isolation
    let (st, page1) = query(
        &app,
        &admin,
        "ai.usage",
        Some(json!({ "limit": 2 })),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items1 = page1["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(items1.len(), 2);
    let cursor = page1["result"]["data"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, page2) = query(
        &app,
        &admin,
        "ai.usage",
        Some(json!({ "limit": 2, "cursor": cursor })),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items2 = page2["result"]["data"]["items"].as_array().unwrap();
    assert_eq!(items2.len(), 2);
    assert_ne!(items1[0]["id"], items2[0]["id"]);

    let (st, bd) = query(
        &app,
        &admin,
        "ai.usageByBreakdown",
        Some(json!({ "scope": "provider" })),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let entries = bd["result"]["data"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["scopeKey"] == "anthropic"));
    assert!(entries.iter().any(|e| e["scopeKey"] == "openai"));
    assert!(entries.iter().any(|e| e["scopeKey"] == "ollama"));

    // Tenant 2 sees empty usage & breakdown
    let (st, t2_usage) = query(&app, &admin2, "ai.usage", Some(json!({})), Some("s2")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        t2_usage["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    set_ai_provider_env_overrides(None);
}

// ============================================================================
// 3. Co-pilot (`ai.copilot.setResponseMode`, `ai.copilot.chat`)
// ============================================================================

#[tokio::test]
async fn copilot_set_response_mode_and_chat_verified_and_guided() {
    let _guard = lock_provider_env().await;
    let step_counter = Arc::new(AtomicUsize::new(0));
    let step_counter_c = Arc::clone(&step_counter);

    let mock_router = Router::new().route(
        "/v1/messages",
        post(move |body: String| {
            let counter = Arc::clone(&step_counter_c);
            async move {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let req: Value = serde_json::from_str(&body).unwrap();
                // Verify real customer name was pseudonymized before reaching the model!
                let body_str = req.to_string();
                assert!(
                    !body_str.contains("Maria Real Secret"),
                    "customer PII leaked to provider payload: {body_str}"
                );
                match n {
                    // Verified mode: single tool_use runReadOnlySQL -> engine stops after SQL!
                    0 => axum::Json(json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_1",
                            "name": "runReadOnlySQL",
                            "input": {
                                "query": "SELECT site_name, SUM(total) AS revenue FROM sales_summary GROUP BY site_name"
                            }
                        }],
                        "usage": { "input_tokens": 300, "output_tokens": 40 }
                    })),
                    // Guided mode step 1: getCurrentSiteContext
                    1 => axum::Json(json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_2",
                            "name": "getCurrentSiteContext",
                            "input": {}
                        }],
                        "usage": { "input_tokens": 200, "output_tokens": 20 }
                    })),
                    // Guided mode step 2: runReadOnlySQL
                    2 => axum::Json(json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_3",
                            "name": "runReadOnlySQL",
                            "input": {
                                "query": "SELECT product_name, SUM(quantity) AS qty FROM sale_line_items GROUP BY product_name"
                            }
                        }],
                        "usage": { "input_tokens": 250, "output_tokens": 30 }
                    })),
                    // Guided mode step 3: final text (discarded -> answer is "")
                    3 => axum::Json(json!({
                        "content": [{ "type": "text", "text": "Done" }],
                        "usage": { "input_tokens": 260, "output_tokens": 10 }
                    })),
                    // Unsafe SQL attempt
                    _ => axum::Json(json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_bad",
                            "name": "runReadOnlySQL",
                            "input": { "query": "SELECT * FROM sqlite_master" }
                        }],
                        "usage": { "input_tokens": 100, "output_tokens": 15 }
                    })),
                }
            }
        }),
    );

    let mock_base = start_mock_server(mock_router).await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_base_url: Some(mock_base),
        anthropic_api_key: Some("sk-ant-copilot".to_string()),
        ..Default::default()
    }));

    let now_iso = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let shop = Shop::new(&format!(
        "INSERT INTO customers (id, tenant_id, name, created_at, updated_at)
           VALUES ('cust1', 't', 'Maria Real Secret', '{now_iso}', '{now_iso}');
         INSERT INTO sales (id, tenant_id, sale_number, customer_id, subtotal, tax_amount,
                            discount_amount, total, payment_method, payment_status, status,
                            cash_session_id, created_by, created_at, updated_at)
           VALUES ('sale1', 't', 'V-000001', 'cust1', 5000, 0, 0, 5000, 'cash', 'paid',
                   'completed', 'cs', 'u', '{now_iso}', '{now_iso}');
         INSERT INTO sale_items (id, sale_id, product_id, quantity, unit_price, discount,
                                 tax_rate, tax_amount, cost_at_sale, total)
           VALUES ('si1', 'sale1', 'p', 5, 1000, 0, 0, 0, 500, 5000);"
    ));
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;

    // Gated by copilot module (deactivate then reactivate)
    set_module_active(&mut shop.open_db(), "t", "copilot", false);
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.copilot.chat",
        json!({ "messages": [{ "role": "user", "content": "Ventas de hoy" }] }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["data"]["errorCode"], "MODULE_NOT_ACTIVATED");

    set_module_active(&mut shop.open_db(), "t", "copilot", true);
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true,
            "monthlyBudgetUsd": 10.0,
            "providerId": "anthropic",
            "features": { "copilot": { "enabled": true } }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Set response mode -> verified
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.copilot.setResponseMode",
        json!({ "responseMode": "verified" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["responseMode"], "verified");
    assert_eq!(body["result"]["data"]["changed"], true);

    // Idempotent second call -> changed: false
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.copilot.setResponseMode",
        json!({ "responseMode": "verified" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["changed"], false);

    // Verified chat
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.copilot.chat",
        json!({
            "messages": [{ "role": "user", "content": "Cuanto compro Maria Real Secret?" }],
            "context": { "siteId": "s" }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "verified copilot.chat failed: {body}");
    let d = &body["result"]["data"];
    assert_eq!(d["responseMode"], "verified");
    assert_eq!(d["answer"], "");
    assert_eq!(d["rowCount"], 1);
    assert_eq!(d["rows"][0]["revenue"], 5000.0);
    assert_eq!(d["chart"]["type"], "bar");
    assert_eq!(d["queries"].as_array().unwrap().len(), 1);
    assert!(d["auditLogId"].as_str().is_some());

    // Switch back to guided mode and run multi-step chat
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.copilot.setResponseMode",
        json!({ "responseMode": "guided" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.copilot.chat",
        json!({ "messages": [{ "role": "user", "content": "Top productos" }] }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "guided copilot.chat failed: {body}");
    assert_eq!(body["result"]["data"]["responseMode"], "guided");
    assert_eq!(body["result"]["data"]["rows"][0]["qty"], 5.0);

    // Unsafe SQL rejected with AI_COPILOT_SQL_REJECTED
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.copilot.setResponseMode",
        json!({ "responseMode": "verified" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.copilot.chat",
        json!({ "messages": [{ "role": "user", "content": "Show schema" }] }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "AI_COPILOT_SQL_REJECTED"
    );

    set_ai_provider_env_overrides(None);
}

// ============================================================================
// 4. Anomalies (`ai.anomalies.list`, `ai.anomalies.snooze`)
// ============================================================================

#[tokio::test]
async fn anomalies_list_detects_outlier_and_snooze_silences_it() {
    let now_iso = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut seed = String::new();
    // Create 12 completed sales and 12 refunds: 11 normal (~50) and 1 extreme (50000)
    // so the outlier's z-score easily clears 3.0σ.
    for i in 1..=12 {
        let refund = if i == 12 {
            50000.0
        } else {
            50.0 + (i % 3) as f64
        };
        seed.push_str(&format!(
            "INSERT INTO sales (id, tenant_id, sale_number, subtotal, tax_amount, discount_amount,
                                total, payment_method, payment_status, status, cash_session_id,
                                created_by, created_at, updated_at)
             VALUES ('asale{i}', 't', 'AV-{i:04}', {refund}, 0, 0, {refund}, 'cash', 'paid',
                     'completed', 'cs', 'u', '{now_iso}', '{now_iso}');
             INSERT INTO sale_returns (id, tenant_id, sale_id, refund_amount, reason,
                                       created_by, created_at, updated_at)
             VALUES ('aret{i}', 't', 'asale{i}', {refund}, 'defective', 'u', '{now_iso}', '{now_iso}');"
        ));
    }

    let shop = Shop::new(&seed);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;

    // Module gate (deactivate then reactivate)
    set_module_active(&mut shop.open_db(), "t", "anomaly-detection", false);
    let (st, body) = query(&app, &mgr, "ai.anomalies.list", Some(json!({})), Some("s")).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["data"]["errorCode"], "MODULE_NOT_ACTIVATED");

    set_module_active(&mut shop.open_db(), "t", "anomaly-detection", true);

    // Disabled AI short-circuits cleanly
    let (st, body) = query(&app, &mgr, "ai.anomalies.list", Some(json!({})), Some("s")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["enabled"], false);
    assert_eq!(body["result"]["data"]["totalCount"], 0);

    // Enable AI + anomalies
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true,
            "monthlyBudgetUsd": 5.0,
            "features": { "anomalies": { "enabled": true } }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Detects the extreme refund
    let (st, body) = query(&app, &mgr, "ai.anomalies.list", Some(json!({})), Some("s")).await;
    assert_eq!(st, StatusCode::OK, "anomalies.list failed: {body}");
    let d = &body["result"]["data"];
    assert_eq!(d["enabled"], true);
    assert_eq!(d["totalCount"], 1);
    assert_eq!(d["kindCounts"]["refundAmount"], 1);
    assert_eq!(d["alerts"][0]["kind"], "refundAmount");
    assert_eq!(d["alerts"][0]["evidenceRef"], "asale12");
    assert_eq!(d["alerts"][0]["observed"], 50000.0);

    // Snoozing a cashier from another tenant is rejected
    let (st, _) = mutate(
        &app,
        &mgr,
        "ai.anomalies.snooze",
        json!({
            "kind": "refundAmount",
            "cashierId": "admin2",
            "evidenceRef": "asale12",
            "durationDays": 7
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Snooze the real alert
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.anomalies.snooze",
        json!({
            "kind": "refundAmount",
            "cashierId": "u",
            "evidenceRef": "asale12",
            "durationDays": 14,
            "reason": "Verified high-ticket return"
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "anomalies.snooze failed: {body}");
    assert_eq!(body["result"]["data"]["ok"], true);
    assert!(body["result"]["data"]["snoozedUntil"].as_str().is_some());

    // Subsequent list filters out the snoozed alert
    let (st, body) = query(&app, &mgr, "ai.anomalies.list", Some(json!({})), Some("s")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["result"]["data"]["totalCount"], 0);
}

// ============================================================================
// 5. Invoice OCR (`ai.invoiceOcr.extract`, `ai.invoiceOcr.confirm`) + SigV4
// ============================================================================

#[tokio::test]
async fn invoice_ocr_textract_sigv4_extract_and_confirm_idempotency() {
    let _guard = lock_provider_env().await;
    let mock_router = Router::new().route(
        "/",
        post(|headers: HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIA_TEST/"),
                "missing AWS SigV4 header: {auth}"
            );
            assert_eq!(
                headers.get("x-amz-target").unwrap(),
                "Textract.AnalyzeExpense"
            );
            axum::Json(json!({
                "DocumentMetadata": { "Pages": 1 },
                "ExpenseDocuments": [{
                    "SummaryFields": [
                        { "Type": { "Text": "VENDOR_NAME" }, "ValueDetection": { "Text": "Distribuidora Alfa SAS" } },
                        { "Type": { "Text": "VENDOR_TAX_ID" }, "ValueDetection": { "Text": "900.123.456-7" } },
                        { "Type": { "Text": "INVOICE_RECEIPT_ID" }, "ValueDetection": { "Text": "FE-0042" } },
                        { "Type": { "Text": "SUBTOTAL" }, "ValueDetection": { "Text": "10000" } },
                        { "Type": { "Text": "TAX" }, "ValueDetection": { "Text": "1900" } },
                        { "Type": { "Text": "TOTAL" }, "ValueDetection": { "Text": "11900" } }
                    ],
                    "LineItemGroups": [{
                        "LineItems": [{
                            "LineItemExpenseFields": [
                                { "Type": { "Text": "ITEM" }, "ValueDetection": { "Text": "ARROZ PREMIUM SKU-ARROZ" } },
                                { "Type": { "Text": "QUANTITY" }, "ValueDetection": { "Text": "2" } },
                                { "Type": { "Text": "UNIT_PRICE" }, "ValueDetection": { "Text": "5000" } },
                                { "Type": { "Text": "PRICE" }, "ValueDetection": { "Text": "5000" } },
                                { "Type": { "Text": "EXPENSE_ROW" }, "ValueDetection": { "Text": "10000" } }
                            ]
                        }]
                    }]
                }]
            }))
        }),
    );

    let mock_base = start_mock_server(mock_router).await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        textract_base_url: Some(mock_base),
        textract_prices_usd: Some(r#"{"us-east-1": 0.01}"#.to_string()),
        aws_region: Some("us-east-1".to_string()),
        aws_access_key_id: Some("AKIA_TEST".to_string()),
        aws_secret_access_key: Some("SECRET_TEST".to_string()),
        ..Default::default()
    }));

    let shop = Shop::new(
        "INSERT INTO providers (id, tenant_id, name, tax_id, is_active)
           VALUES ('prov1', 't', 'Distribuidora Alfa', '900123456-7', 1);
         INSERT INTO products (id, tenant_id, name, sku, cost, price, is_active)
           VALUES ('prod_arroz', 't', 'Arroz Premium', 'SKU-ARROZ', 4500, 6000, 1);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('ux_arroz', 'prod_arroz', 'un', 1, 6000, 1);
         INSERT INTO sequentials (id, tenant_id, site_id, document_type, prefix, current_value)
           VALUES ('seq_p', 't', 's', 'purchase', 'COM-', 0);",
    );
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;

    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true,
            "monthlyBudgetUsd": 5.0,
            "features": { "invoiceOcr": { "enabled": true, "provider": "textract" } }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Upload a tiny PNG via native upload.uploadInvoice
    let img_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfakepng");
    let (st, up_body) = mutate(
        &app,
        &mgr,
        "upload.uploadInvoice",
        json!({ "imageBase64": img_b64, "mimeType": "image/png", "fileName": "inv.png" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "uploadInvoice failed: {up_body}");
    let upload_id = up_body["result"]["data"]["uploadId"]
        .as_str()
        .unwrap()
        .to_string();

    // Extract via Textract
    let (st, ext_body) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.extract",
        json!({ "uploadId": upload_id }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "invoiceOcr.extract failed: {ext_body}");
    let draft = &ext_body["result"]["data"];
    assert_eq!(draft["supplier"]["nit"], "900123456-7");
    assert_eq!(draft["providerId"], "prov1");
    assert_eq!(draft["invoiceNumber"]["value"], "FE-0042");
    assert_eq!(draft["lines"][0]["matchedProductId"], "prod_arroz");
    assert_eq!(draft["lines"][0]["matchedBy"], "sku");
    assert_eq!(draft["meta"]["costUsd"], 0.01);
    let extract_audit_id = draft["extractAuditId"].as_str().unwrap().to_string();

    // Confirm reviewed draft -> creates draft purchase
    let confirm_payload = json!({
        "uploadId": upload_id,
        "extractAuditId": extract_audit_id,
        "providerId": "prov1",
        "supplier": { "name": "Distribuidora Alfa SAS", "nit": "900123456-7" },
        "invoiceNumber": "FE-0042",
        "totals": { "subtotal": 10000, "iva": 1900, "total": 11900, "linesSum": 11900 },
        "lines": [{
            "description": "ARROZ PREMIUM SKU-ARROZ",
            "quantity": 2,
            "unitPrice": 5000,
            "netCostConfirmed": true,
            "matchedProductId": "prod_arroz",
            "unitId": "un"
        }]
    });
    let (st, conf_body) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.confirm",
        confirm_payload.clone(),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "invoiceOcr.confirm failed: {conf_body}");
    let purchase_id = conf_body["result"]["data"]["purchase"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        conf_body["result"]["data"]["purchase"]["purchaseNumber"],
        "COM-000001"
    );
    assert_eq!(conf_body["result"]["data"]["purchase"]["status"], "draft");

    // Identical retry is idempotent
    let (st, retry_body) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.confirm",
        confirm_payload,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(retry_body["result"]["data"]["purchase"]["id"], purchase_id);

    // Different payload for same extraction returns CONFLICT
    let (st, _) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.confirm",
        json!({
            "uploadId": upload_id,
            "extractAuditId": extract_audit_id,
            "providerId": "prov1",
            "supplier": { "name": "Different Supplier", "nit": "900123456-7" },
            "invoiceNumber": "FE-0042",
            "totals": { "subtotal": 10000, "iva": 1900, "total": 11900, "linesSum": 11900 },
            "lines": [{
                "description": "ARROZ PREMIUM SKU-ARROZ",
                "quantity": 2,
                "unitPrice": 5000,
                "netCostConfirmed": true,
                "matchedProductId": "prod_arroz",
                "unitId": "un"
            }]
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 2-page PDF rejected by preflight with AI_VISION_PDF_PAGE_LIMIT
    let two_page_pdf = base64::engine::general_purpose::STANDARD.encode(
        b"%PDF-1.4\n1 0 obj << /Type /Pages /Count 2 >> endobj\n2 0 obj << /Type /Page >> endobj\n3 0 obj << /Type /Page >> endobj\n%%EOF",
    );
    let (st, up2) = mutate(
        &app,
        &mgr,
        "upload.uploadInvoice",
        json!({ "imageBase64": two_page_pdf, "mimeType": "application/pdf", "fileName": "two.pdf" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, err2) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.extract",
        json!({ "uploadId": up2["result"]["data"]["uploadId"] }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        err2["error"]["data"]["errorCode"],
        "AI_VISION_PDF_PAGE_LIMIT"
    );

    set_ai_provider_env_overrides(None);
}

// ============================================================================
// 6. Legacy Vision, Embeddings Matching & Voice (`extractInvoiceLines`,
//    `matchInvoiceLines`, `transcribeAudio`, `parseCartCommand`)
// ============================================================================

#[tokio::test]
async fn vision_match_transcribe_and_parse_cart_command() {
    let _guard = lock_provider_env().await;
    let chat_call_idx = Arc::new(AtomicUsize::new(0));
    let chat_call_idx_c = Arc::clone(&chat_call_idx);

    let mock_router = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |body: String| {
                let idx = Arc::clone(&chat_call_idx_c);
                async move {
                    let n = idx.fetch_add(1, Ordering::SeqCst);
                    let req: Value = serde_json::from_str(&body).unwrap();
                    let schema_name = req["response_format"]["json_schema"]["name"]
                        .as_str()
                        .unwrap_or("");
                    let content = match (schema_name, n) {
                        ("extract_invoice_lines", _) => json!({
                            "supplierName": "Bodega Central",
                            "supplierTaxId": "800987654-1",
                            "invoiceNumber": "INV-77",
                            "invoiceDate": "2026-05-10",
                            "currencyCode": "COP",
                            "lines": [{
                                "description": "Coca Cola 350ml",
                                "quantity": 12,
                                "unitPrice": 2500,
                                "totalLine": 30000
                            }],
                            "subtotal": 30000,
                            "taxAmount": 0,
                            "total": 30000
                        })
                        .to_string(),
                        ("parse_voice_cart_command", 1) => json!({
                            "items": [{
                                "productHint": "coca cola",
                                "quantity": 2,
                                "note": "  sin hielo  "
                            }],
                            "confidence": "high",
                            "reason": null
                        })
                        .to_string(),
                        _ => json!({
                            "items": [],
                            "confidence": "low",
                            "reason": "No identifiqué productos"
                        })
                        .to_string(),
                    };
                    axum::Json(json!({
                        "choices": [{ "message": { "content": content } }],
                        "usage": { "prompt_tokens": 180, "completion_tokens": 60 }
                    }))
                }
            }),
        )
        .route(
            "/v1/embeddings",
            post(|body: String| async move {
                let req: Value = serde_json::from_str(&body).unwrap();
                let count = req["input"].as_array().map(Vec::len).unwrap_or(1);
                let data: Vec<Value> = (0..count)
                    .map(|i| json!({ "index": i, "embedding": [1.0, 0.0, 0.0, 0.0] }))
                    .collect();
                axum::Json(json!({
                    "data": data,
                    "usage": { "prompt_tokens": 12, "total_tokens": 12 }
                }))
            }),
        )
        .route(
            "/v1/audio/transcriptions",
            post(|headers: HeaderMap, body: String| async move {
                let ct = headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert!(ct.starts_with("multipart/form-data; boundary="));
                assert!(body.contains("name=\"file\""));
                assert!(body.contains("whisper-1"));
                assert!(body.contains("verbose_json"));
                axum::Json(json!({
                    "text": "agrega dos cocas sin hielo",
                    "language": "es",
                    "duration": 6.0
                }))
            }),
        );

    let mock_base = start_mock_server(mock_router).await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(mock_base),
        openai_api_key: Some("sk-openai-vv".to_string()),
        ..Default::default()
    }));

    let shop = Shop::new("");
    let conn = shop.open_db();
    let vec_blob = encode_embedding_vector(&[1.0, 0.0, 0.0, 0.0]).unwrap();
    conn.execute(
        "UPDATE products SET name = 'Coca Cola 350ml', embedding_blob = ?1,
                             embedding_model = 'text-embedding-3-small',
                             embedded_at = '2026-05-01T00:00:00.000Z'
         WHERE id = 'p' AND tenant_id = 't'",
        params![vec_blob],
    )
    .unwrap();
    drop(conn);

    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;
    let cashier = login(&app, "u@t.co").await;

    // On Anthropic, transcribeAudio returns AI_VOICE_NOT_AVAILABLE
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "enabled": true, "monthlyBudgetUsd": 10.0, "providerId": "anthropic" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let audio_b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-webm-audio");
    let (st, body) = mutate(
        &app,
        &cashier,
        "ai.transcribeAudio",
        json!({ "audioBase64": audio_b64, "mimeType": "audio/webm" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["data"]["errorCode"], "AI_VOICE_NOT_AVAILABLE");

    // Switch to OpenAI
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "openai" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1. ai.extractInvoiceLines (with data-url prefix stripped)
    let img_b64 = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(b"fake-jpeg-bytes")
    );
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.extractInvoiceLines",
        json!({ "imageBase64": img_b64, "mimeType": "image/jpeg" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "extractInvoiceLines failed: {body}");
    assert_eq!(
        body["result"]["data"]["invoice"]["supplierName"],
        "Bodega Central"
    );
    assert_eq!(
        body["result"]["data"]["invoice"]["lines"][0]["quantity"],
        12.0
    );
    assert_eq!(body["result"]["data"]["provider"], "openai");

    // 2. ai.matchInvoiceLines
    let (st, body) = mutate(
        &app,
        &mgr,
        "ai.matchInvoiceLines",
        json!({
            "lines": [{
                "description": "Coca Cola 350ml",
                "quantity": 12,
                "unitPrice": 2500,
                "totalLine": 30000
            }]
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "matchInvoiceLines failed: {body}");
    assert_eq!(body["result"]["data"]["mode"], "matched");
    assert_eq!(body["result"]["data"]["matches"][0]["source"], "embedding");
    assert_eq!(
        body["result"]["data"]["matches"][0]["product"]["productId"],
        "p"
    );

    // 3. ai.transcribeAudio (cashier)
    let (st, body) = mutate(
        &app,
        &cashier,
        "ai.transcribeAudio",
        json!({
            "audioBase64": format!("data:audio/webm;base64,{audio_b64}"),
            "mimeType": "audio/webm"
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "transcribeAudio failed: {body}");
    let tr = &body["result"]["data"];
    assert_eq!(tr["transcript"], "agrega dos cocas sin hielo");
    assert_eq!(tr["language"], "es");
    assert_eq!(tr["audioDurationSeconds"], 6.0);
    assert_eq!(tr["model"], "whisper-1");
    assert!((tr["costUsd"].as_f64().unwrap() - 0.0006).abs() < 1e-9);

    // 4. ai.parseCartCommand (parsed + hydrated cart product)
    let (st, body) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "agrega dos cocas sin hielo" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "parseCartCommand parsed failed: {body}");
    let parsed = &body["result"]["data"];
    assert_eq!(parsed["mode"], "parsed");
    assert_eq!(parsed["confidence"], "high");
    assert_eq!(parsed["matches"][0]["quantity"], 2.0);
    assert_eq!(parsed["matches"][0]["note"], "sin hielo");
    assert_eq!(parsed["matches"][0]["product"]["productId"], "p");
    assert_eq!(parsed["matches"][0]["product"]["unitPrice"], 1000.0);
    assert_eq!(parsed["matches"][0]["product"]["siteStock"], 10.0);

    // 5. ai.parseCartCommand (unrecognized)
    let (st, body) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "hola buenos dias" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "parseCartCommand unrecognized failed: {body}"
    );
    assert_eq!(body["result"]["data"]["mode"], "unrecognized");
    assert_eq!(body["result"]["data"]["reason"], "No identifiqué productos");

    set_ai_provider_env_overrides(None);
}
