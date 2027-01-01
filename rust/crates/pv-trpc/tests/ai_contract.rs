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
        anthropic_base_url: Some(format!("{mock_base}/v1")),
        anthropic_api_key: Some("sk-ant-mock".to_string()),
        openai_base_url: Some(format!("{mock_base}/v1")),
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
        anthropic_base_url: Some(format!("{mock_base}/v1")),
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

/// `both` behaves normally at site `s` and trips every detector at site `b`.
fn cashier_at_two_sites_sql() -> String {
    let at = |minutes: i64| {
        (chrono::Utc::now() - chrono::Duration::days(5) + chrono::Duration::minutes(minutes))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let mut sql =
        "INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('b', 't', 'co', 'B');"
            .to_string();
    let mut next = 0;
    let mut session = |sql: &mut String, site: &str, cashier: &str| {
        next += 1;
        *sql += &format!(
            "INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, status,
                opening_float, expected_balance, opening_count_denominations, opened_at, closed_at)
             VALUES ('cs{next}', 't', '{site}', '{cashier}', 'R{next}', 'closed', 0, 0, '[]', '{}', '{}');",
            at(0), at(60),
        );
        format!("cs{next}")
    };
    let mut next = 0;
    let mut sale = |sql: &mut String, session: &str, cashier: &str, status: &str, minutes: i64| {
        next += 1;
        *sql += &format!(
            "INSERT INTO sales (id, tenant_id, sale_number, subtotal, total, payment_method,
                payment_status, status, cash_session_id, created_by, created_at)
             VALUES ('x{next}', 't', 'X-{next}', 50, 50, 'cash', 'paid', '{status}', '{session}',
                '{cashier}', '{}');",
            at(minutes),
        );
        format!("x{next}")
    };
    let mut next = 0;
    let mut refund = |sql: &mut String, sale: &str, amount: i64| {
        next += 1;
        *sql += &format!(
            "INSERT INTO sale_returns (id, tenant_id, sale_id, refund_amount, created_by, created_at)
             VALUES ('r{next}', 't', '{sale}', {amount}, 'both', '{}');",
            at(0),
        );
    };
    for cashier in ["both", "c1", "c2", "c3", "c4", "c5"] {
        sql += &format!(
            "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
             VALUES ('{cashier}', 't', '{cashier}@t.co', '{cashier}', 'x', 'cashier');"
        );
        for site in ["s", "b"] {
            let open = session(&mut sql, site, cashier);
            let sold = sale(&mut sql, &open, cashier, "completed", 0);
            refund(&mut sql, &sold, 50);
            refund(&mut sql, &sold, 51);
        }
    }
    let calm = session(&mut sql, "s", "both");
    for hour in 1..8 {
        for _ in 0..(1 + hour % 2) {
            sale(&mut sql, &calm, "both", "completed", hour * 60);
        }
    }
    let busy = session(&mut sql, "b", "both");
    for hour in 20..40 {
        for _ in 0..(if hour == 30 { 30 } else { 1 }) {
            sale(&mut sql, &busy, "both", "completed", hour * 60);
        }
    }
    for void in 0..25 {
        let voided = sale(&mut sql, &busy, "both", "voided", 0);
        sql += &format!(
            "INSERT INTO audit_logs (id, tenant_id, actor_id, action, resource_type, resource_id, created_at)
             VALUES ('v{void}', 't', 'both', 'sale.void', 'sale', '{voided}', '{}');",
            at(0),
        );
    }
    let sold = sale(&mut sql, &busy, "both", "completed", 0);
    refund(&mut sql, &sold, 90_000);
    for _ in 0..4 {
        session(&mut sql, "b", "both");
    }
    sql
}

#[tokio::test]
async fn anomalies_of_a_paired_site_come_only_from_its_own_transactions() {
    let shop = Shop::new(&cashier_at_two_sites_sql());
    let state = AppState::open(shop.config.clone()).unwrap();
    let now = chrono::Utc::now();
    let detect = |site: Option<&str>| {
        let from = now - chrono::Duration::days(30);
        let found =
            pv_db::ai_anomalies::detect_anomalies(&state.db, None, "t", from, now, site, now)
                .unwrap();
        let mut alerts: Vec<(&str, f64)> = found
            .alerts
            .iter()
            .inspect(|alert| assert_eq!(alert.cashier_id.as_deref(), Some("both")))
            .map(|alert| (alert.kind.as_str(), alert.observed))
            .collect();
        alerts.sort_by(|a, b| a.0.cmp(b.0));
        alerts
    };
    assert_eq!(detect(Some("s")), []);
    // 25 voids against the 51 sales completed at this site, not the 63 of both.
    let at_b = [
        ("noSaleSessions", 4.0),
        ("refundAmount", 90_000.0),
        ("ticketsPerHourSpike", 30.0),
        ("voidRate", 25.0 / 51.0),
    ];
    assert_eq!(detect(Some("b")), at_b);
    let everywhere = detect(None);
    assert_eq!(everywhere.len(), 4);
    assert_eq!(everywhere[..3], at_b[..3]);

    // Each scope keeps its own history, because the same day gives different numbers.
    let audited = |site: &str| -> i64 {
        shop.open_db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action = 'ai.anomaly.detected'
                   AND COALESCE(json_extract(metadata, '$.siteId'), '') = ?1",
                [site],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!([audited("s"), audited("b"), audited("")], [0, 4, 4]);
}

#[tokio::test]
async fn a_snooze_silences_only_the_site_where_it_was_made() {
    let shop = Shop::new(&cashier_at_two_sites_sql());
    let state = AppState::open(shop.config.clone()).unwrap();
    let now = chrono::Utc::now();
    let detected = |site: Option<&str>| {
        let from = now - chrono::Duration::days(30);
        pv_db::ai_anomalies::detect_anomalies(&state.db, None, "t", from, now, site, now)
            .unwrap()
            .total_count
    };
    let snooze = |site: Option<&str>, kind, evidence: Option<&str>| {
        state
            .db
            .with_immediate_tx(|tx| {
                pv_db::ai_anomalies::snooze_anomaly_tx(
                    tx,
                    None,
                    "t",
                    "admin",
                    site,
                    kind,
                    Some("both"),
                    evidence,
                    7,
                    None,
                    now,
                )
            })
            .unwrap();
    };
    use pv_db::ai_anomalies::AnomalyKind::{NoSaleSessions, RefundAmount, VoidRate};
    assert_eq!([detected(Some("b")), detected(None)], [4, 4]);

    snooze(Some("s"), VoidRate, None);
    assert_eq!([detected(Some("b")), detected(None)], [4, 4]);
    snooze(Some("b"), VoidRate, None);
    assert_eq!([detected(Some("b")), detected(None)], [3, 4]);
    let refund: String = shop
        .open_db()
        .query_row(
            "SELECT sale_id FROM sale_returns WHERE refund_amount = 90000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    snooze(Some("b"), RefundAmount, Some("another-sale"));
    assert_eq!(detected(Some("b")), 3);
    snooze(Some("b"), RefundAmount, Some(&refund));
    assert_eq!([detected(Some("b")), detected(None)], [2, 4]);
    // Without a site, as every snooze made before sites counted.
    snooze(None, NoSaleSessions, None);
    assert_eq!([detected(Some("b")), detected(None)], [1, 3]);
}

/// The day close adds up every site, so it must still honor what one of them silenced.
#[tokio::test]
async fn the_day_close_honors_the_snoozes_of_a_site() {
    use pv_db::ai_anomalies::AnomalyKind::{self, RefundAmount, VoidRate};
    let shop = Shop::new(&format!(
        "{}
         INSERT INTO tenant_locale_settings (tenant_id, country_code, timezone_override)
         VALUES ('t', 'CO', 'UTC');",
        cashier_at_two_sites_sql()
    ));
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let state = AppState::open(shop.config.clone()).unwrap();
    let now = chrono::Utc::now();
    let timezone = state
        .db
        .with_conn(|conn| pv_db::locale::resolve_tenant_locale(conn, "t"))
        .unwrap()
        .timezone;
    assert_eq!(timezone, "UTC");
    let count = async |kind: &str, days_ago: i64| {
        let day = now - chrono::Duration::days(days_ago);
        let input = json!({ "date": day.format("%Y-%m-%d").to_string() });
        let path = "reports.dayClose.preview";
        let (st, body) = query(&app, &admin, path, Some(input), None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        body["result"]["data"]["anomalies"]["byKind"][kind].clone()
    };
    let snooze = |site: &str, kind: AnomalyKind| {
        state
            .db
            .with_immediate_tx(|tx| {
                pv_db::ai_anomalies::snooze_anomaly_tx(
                    tx,
                    None,
                    "t",
                    "admin",
                    Some(site),
                    kind,
                    Some("both"),
                    None,
                    7,
                    None,
                    now,
                )
            })
            .unwrap();
    };

    assert_eq!(count("refundAmount", 5).await, 1);
    snooze("s", RefundAmount);
    assert_eq!(
        count("refundAmount", 5).await,
        1,
        "the sale is from another site"
    );
    snooze("b", RefundAmount);
    assert_eq!(count("refundAmount", 5).await, 0);

    snooze("b", VoidRate);
    assert_eq!(count("voidRate", 0).await, 1, "it adds up two sites");
    shop.open_db()
        .execute("UPDATE sites SET is_active = 0 WHERE id = 's'", [])
        .unwrap();
    assert_eq!(count("voidRate", 0).await, 0, "the only site silenced it");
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
    // A variant matrix parent cannot hold stock, so its draft is refused.
    for (catalog_type, tracks_stock, error_code) in [
        ("variant_parent", 1, "PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
        ("standard", 0, "PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
    ] {
        shop.open_db()
            .execute(
                "UPDATE products SET catalog_type = ?1, tracks_stock = ?2 WHERE id = 'prod_arroz'",
                params![catalog_type, tracks_stock],
            )
            .unwrap();
        let (st, refused) = mutate(
            &app,
            &mgr,
            "ai.invoiceOcr.confirm",
            confirm_payload.clone(),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["error"]["data"]["errorCode"], error_code);
    }
    shop.open_db()
        .execute(
            "UPDATE products SET catalog_type = 'standard', tracks_stock = 1 WHERE id = 'prod_arroz'",
            [],
        )
        .unwrap();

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
    let two_page_pdf = base64::engine::general_purpose::STANDARD
        .encode(include_bytes!("fixtures/pdf/objstm-two-pages.pdf"));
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
        openai_base_url: Some(format!("{mock_base}/v1")),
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

#[tokio::test]
async fn ai_review_regressions_security_durability_and_isolation() {
    let _guard = lock_provider_env().await;

    let shop = Shop::new(
        "
        INSERT INTO sites (id, tenant_id, company_id, name, is_active)
        VALUES ('s-b', 't', 'co', 'Sede B', 1);
        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, initial_cost,
            currency_code, min_stock, is_active, tracks_stock, tracks_serials,
            sync_status, sync_version
        ) VALUES (
            'p-serial', 't', 'Celular Serializado', 'SER-1', 500000, 350000, 350000,
            'COP', 0, 1, 1, 1, 'pending', 1
        );
        INSERT INTO units (id, tenant_id, name, abbreviation, is_active)
        VALUES ('u-ser', 't', 'Unidad', 'UND', 1);
        INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
        VALUES ('uxp-ser', 'p-serial', 'u-ser', 1, 500000, 1);
        INSERT INTO sequentials (id, tenant_id, site_id, document_type, prefix, current_value)
        VALUES ('seq_p_ser', 't', 's', 'purchase', 'COM-', 0);
        ",
    );
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let mgr = login(&app, "mgr@t.co").await;
    let cashier = login(&app, "u@t.co").await;
    let admin2 = login(&app, "admin2@t2.co").await;

    // Mock server covering: 500 wire code, 307 redirect leak check, delayed disconnect,
    // and malformed parseCartCommand item.
    let leak_hits = Arc::new(AtomicUsize::new(0));
    let leak_hits_srv = Arc::clone(&leak_hits);
    let leak_router = Router::new().route(
        "/v1/messages",
        post(move || {
            let hits = Arc::clone(&leak_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "{}")
            }
        }),
    );
    let leak_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let leak_addr = leak_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(leak_listener, leak_router).await.unwrap();
    });

    let mode = Arc::new(AtomicUsize::new(0));
    let mode_srv = Arc::clone(&mode);
    let openai_chat_mode = Arc::new(AtomicUsize::new(0));
    let openai_chat_mode_srv = Arc::clone(&openai_chat_mode);
    let leak_target = format!("http://{leak_addr}/v1/messages");
    let mock_router = Router::new()
        .route(
            "/v1/messages",
            post(move || {
                let m = mode_srv.load(Ordering::SeqCst);
                let target = leak_target.clone();
                async move {
                    match m {
                        0 => Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .body(Body::from("upstream boom"))
                            .unwrap(),
                        1 => Response::builder()
                            .status(StatusCode::TEMPORARY_REDIRECT)
                            .header(header::LOCATION, target)
                            .body(Body::empty())
                            .unwrap(),
                        _ => {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Body::from(
                                    json!({
                                        "content": [{ "type": "text", "text": "pong" }],
                                        "usage": { "input_tokens": 10, "output_tokens": 2 }
                                    })
                                    .to_string(),
                                ))
                                .unwrap()
                        }
                    }
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move || {
                let m = openai_chat_mode_srv.load(Ordering::SeqCst);
                async move {
                    match m {
                        0 => (
                            StatusCode::OK,
                            json!({
                                "choices": [{
                                    "message": {
                                        "content": json!({
                                            "items": [{ "productHint": "   ", "quantity": 1, "note": null }],
                                            "confidence": "high",
                                            "reason": null
                                        }).to_string()
                                    }
                                }],
                                "usage": { "prompt_tokens": 20, "completion_tokens": 10 }
                            })
                            .to_string(),
                        ),
                        1 => (StatusCode::INTERNAL_SERVER_ERROR, "openai boom".to_string()),
                        _ => (
                            StatusCode::OK,
                            json!({
                                "choices": [{
                                    "message": {
                                        "content": json!({
                                            "items": [],
                                            "confidence": "low",
                                            "reason": "Sin productos"
                                        }).to_string()
                                    }
                                }]
                            })
                            .to_string(),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1/embeddings",
            post(|| async move {
                (
                    StatusCode::OK,
                    json!({
                        "data": [{ "index": 0, "embedding": [1.0, 0.0, 0.0, 0.0] }]
                    })
                    .to_string(),
                )
            }),
        );
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(mock_listener, mock_router).await.unwrap();
    });

    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_base_url: Some(format!("http://{mock_addr}/v1")),
        anthropic_api_key: Some("sk-ant-secret".to_string()),
        openai_base_url: Some(format!("http://{mock_addr}/v1")),
        openai_api_key: Some("sk-openai-secret".to_string()),
        ..Default::default()
    }));

    // Enable AI for tenant t with Anthropic first.
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true,
            "providerId": "anthropic",
            "monthlyBudgetUsd": 20.0
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 1. TrpcCode::BadGateway wire parity: JSON-RPC code must be -32603 (tRPC v11).
    mode.store(0, Ordering::SeqCst);
    let (st, err_body) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "expected 502: {err_body}");
    assert_eq!(err_body["error"]["code"], -32603);
    assert_eq!(err_body["error"]["data"]["code"], "BAD_GATEWAY");

    // Reconcile the unknown hold left by the 500 error before next call.
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "500 test" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Cross-host HTTP 307 redirect must NOT be followed (x-api-key must not leak).
    mode.store(1, Ordering::SeqCst);
    let (st, _) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(
        leak_hits.load(Ordering::SeqCst),
        0,
        "provider client must not follow redirects and leak x-api-key"
    );
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "redirect test" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 3. Client disconnect / future drop must NOT strand `ai_budget_reservations` in `pending`.
    mode.store(2, Ordering::SeqCst);
    let app_drop = app.clone();
    let token_drop = admin.token.clone();
    let csrf_cookie_drop = admin.csrf_cookie.clone();
    let csrf_val_drop = admin.csrf_val.clone();
    let req_handle = tokio::spawn(async move {
        let req = with_ip(
            Request::builder()
                .method("POST")
                .uri("/api/trpc/ai.completeTest")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token_drop}"))
                .header(header::COOKIE, csrf_cookie_drop)
                .header("x-csrf-token", csrf_val_drop)
                .header("x-site-id", "s")
                .body(Body::from("{}"))
                .unwrap(),
        );
        let _ = app_drop.oneshot(req).await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    req_handle.abort();
    tokio::time::sleep(std::time::Duration::from_millis(320)).await;
    {
        let db = shop.open_db();
        let pending_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM ai_budget_reservations WHERE tenant_id = 't' AND state = 'pending'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            pending_count, 0,
            "detached task must settle reservation even after caller drops request"
        );
    }

    // 4. Settlement failure must NOT be swallowed: returns 502 AI_PROVIDER_ERROR ("AI call could not be recorded").
    mode.store(0, Ordering::SeqCst);
    shop.open_db()
        .execute_batch(
            "CREATE TRIGGER fail_ai_audit_insert BEFORE INSERT ON ai_audit_log
             BEGIN SELECT RAISE(ABORT, 'forced_settlement_fail'); END;",
        )
        .unwrap();
    let (st, settle_err) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert_eq!(
        settle_err["error"]["message"],
        "AI call could not be recorded"
    );
    shop.open_db()
        .execute_batch(
            "DROP TRIGGER fail_ai_audit_insert;
             DELETE FROM ai_budget_reservations WHERE tenant_id = 't' AND state = 'pending';",
        )
        .unwrap();

    // 5. Pending hold concurrency & reconcileBudgetHold guard: live pending hold returns 409 AI_BUDGET_BUSY.
    {
        let db = shop.open_db();
        let now = chrono::Utc::now();
        let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let (month_start, _) = pv_db::ai::ai_cost_month_window(now);
        db.execute(
            "INSERT INTO ai_budget_reservations (id, tenant_id, month_start, state, created_at)
             VALUES ('res-busy', 't', ?1, 'pending', ?2)",
            params![month_start, now_iso],
        )
        .unwrap();
    }
    let (st, busy_err) = mutate(&app, &admin, "ai.completeTest", json!({}), Some("s")).await;
    assert_eq!(st, StatusCode::CONFLICT, "expected 409 busy: {busy_err}");
    assert_eq!(busy_err["error"]["data"]["errorCode"], "AI_BUDGET_BUSY");
    let (st, rec_err) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "cannot clear live pending" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "expected 409 busy on reconcile: {rec_err}"
    );
    assert_eq!(rec_err["error"]["data"]["errorCode"], "AI_BUDGET_BUSY");
    shop.open_db()
        .execute(
            "DELETE FROM ai_budget_reservations WHERE id = 'res-busy'",
            [],
        )
        .unwrap();

    // 6. ai.parseCartCommand accounting & validation:
    // - blank productHint fails with 502 AND preserves billable token usage
    // - remote 500 records unknown cost and locks budget hold (preventing embedding bypass)
    // - valid response without usage fails with 502 and records unknown cost
    // - OpenAI embeddings missing usage records unknown cost instead of $0 estimated
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "providerId": "openai" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    openai_chat_mode.store(0, Ordering::SeqCst);
    let (st, parse_err) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "agrega algo" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_GATEWAY,
        "blank productHint must fail: {parse_err}"
    );
    assert_eq!(parse_err["error"]["data"]["errorCode"], "AI_PROVIDER_ERROR");
    {
        let db = shop.open_db();
        let (in_toks, out_toks, state_str): (i64, i64, String) = db
            .query_row(
                "SELECT input_tokens, output_tokens, cost_state FROM ai_audit_log
                 WHERE tenant_id = 't' AND feature = 'voiceCartCommand'
                 ORDER BY created_at DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (in_toks, out_toks, state_str.as_str()),
            (20, 10, "estimated")
        );
    }

    // Remote 500 on parseCartCommand must record `unknown` and lock budget hold.
    openai_chat_mode.store(1, Ordering::SeqCst);
    let (st, _) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "dos cocas" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let (st, locked_err) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "dos cocas" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "must lock hold: {locked_err}");
    assert_eq!(
        locked_err["error"]["data"]["errorCode"],
        "AI_BUDGET_EXCEEDED"
    );
    {
        let db = shop.open_db();
        let unknown_holds: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM ai_budget_reservations WHERE tenant_id = 't' AND state = 'unknown'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unknown_holds, 1);
    }
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "reconcile parse 500" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Valid response without token usage must fail with 502 and record `unknown`.
    openai_chat_mode.store(2, Ordering::SeqCst);
    let (st, no_usage_err) = mutate(
        &app,
        &cashier,
        "ai.parseCartCommand",
        json!({ "transcript": "hola" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_GATEWAY,
        "missing usage must fail: {no_usage_err}"
    );
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "reconcile missing parse usage" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Embeddings missing OpenAI usage must record `unknown` (not $0 estimated) and fall back.
    {
        let db = shop.open_db();
        let vec_blob = encode_embedding_vector(&[1.0, 0.0, 0.0, 0.0]).unwrap();
        db.execute(
            "UPDATE products SET embedding_blob = ?1 WHERE id = 'p' AND tenant_id = 't'",
            params![vec_blob],
        )
        .unwrap();
    }
    let (st, match_body) = mutate(
        &app,
        &mgr,
        "ai.matchInvoiceLines",
        json!({
            "lines": [{
                "description": "Producto sin uso",
                "quantity": 1,
                "unitPrice": 1000,
                "totalLine": 1000
            }]
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "matchInvoiceLines failed: {match_body}");
    assert_eq!(match_body["result"]["data"]["mode"], "unavailable");
    {
        let db = shop.open_db();
        let emb_state: String = db
            .query_row(
                "SELECT cost_state FROM ai_audit_log
                 WHERE tenant_id = 't' AND feature = 'invoiceLineMatch'
                 ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(emb_state, "unknown");
    }
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.reconcileBudgetHold",
        json!({ "costUsd": 0.0, "note": "reconcile missing embed usage" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 7. ai.invoiceOcr.confirm rejects tracks_serials products (whole and fractional).
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "providerId": "anthropic",
            "features": {
                "invoiceOcr": { "enabled": true, "provider": "textract" },
                "copilot": { "enabled": true }
            }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = mutate(
        &app,
        &admin2,
        "ai.settings.update",
        json!({
            "enabled": true,
            "providerId": "anthropic",
            "monthlyBudgetUsd": 20.0,
            "features": {
                "invoiceOcr": { "enabled": true, "provider": "textract" }
            }
        }),
        Some("s2"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let img_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfakepng");
    let (st, up_body) = mutate(
        &app,
        &mgr,
        "upload.uploadInvoice",
        json!({ "imageBase64": img_b64, "mimeType": "image/png", "fileName": "ser.png" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "uploadInvoice failed: {up_body}");
    let ser_upload_id = up_body["result"]["data"]["uploadId"]
        .as_str()
        .unwrap()
        .to_string();
    {
        let db = shop.open_db();
        let now_iso = chrono::Utc::now().to_rfc3339();
        db.execute(
            "INSERT INTO providers (id, tenant_id, name, tax_id, is_active, created_at, updated_at)
             VALUES ('prov-ser', 't', 'Prov Serial', '900111222-3', 1, ?1, ?1)",
            params![now_iso],
        )
        .unwrap();
        let payload_hash: String = db
            .query_row(
                "SELECT payload_hash FROM invoice_uploads WHERE id = ?1",
                params![ser_upload_id],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO ai_audit_log (
                id, tenant_id, site_id, user_id, feature, provider_id, model_id,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                cost_usd, cost_state, duration_ms, created_at
             ) VALUES (
                'ocr-aud-1', 't', 's', 'mgr', 'invoiceOcr', 'textract',
                'aws-textract-analyze-expense', 0, 0, 0, 0, 0.01, 'estimated', 50, ?1
             )",
            params![now_iso],
        )
        .unwrap();
        db.execute(
            "INSERT INTO audit_logs (
                id, tenant_id, actor_id, action, resource_type, resource_id, metadata, created_at
             ) VALUES (
                'aud-ocr-link', 't', 'mgr', 'ai.invoice_ocr.extract', 'ai_feature', ?1, ?2, ?3
             )",
            params![
                ser_upload_id,
                json!({ "aiAuditLogId": "ocr-aud-1", "payloadHash": payload_hash }).to_string(),
                now_iso
            ],
        )
        .unwrap();
    }
    let (st, ser_err) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.confirm",
        json!({
            "uploadId": ser_upload_id,
            "extractAuditId": "ocr-aud-1",
            "providerId": "prov-ser",
            "supplier": { "name": "Prov Serial", "nit": "900111222-3" },
            "invoiceNumber": "FV-SER-1",
            "totals": { "subtotal": 500000, "iva": 0, "total": 500000, "linesSum": 500000 },
            "lines": [{
                "description": "Celular Serializado",
                "matchedProductId": "p-serial",
                "unitId": "u-ser",
                "quantity": 1,
                "unitPrice": 500000,
                "netCostConfirmed": true
            }]
        }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "expected 400 serialized: {ser_err}"
    );
    assert_eq!(
        ser_err["error"]["data"]["errorCode"], "PRODUCT_SERIAL_SELECTION_REQUIRED",
        "unexpected error body: {ser_err}"
    );

    let (st, frac_err) = mutate(
        &app,
        &mgr,
        "ai.invoiceOcr.confirm",
        json!({
            "uploadId": ser_upload_id,
            "extractAuditId": "ocr-aud-1",
            "providerId": "prov-ser",
            "supplier": { "name": "Prov Serial", "nit": "900111222-3" },
            "invoiceNumber": "FV-SER-2",
            "totals": { "subtotal": 750000, "iva": 0, "total": 750000, "linesSum": 750000 },
            "lines": [{
                "description": "Celular Serializado",
                "matchedProductId": "p-serial",
                "unitId": "u-ser",
                "quantity": 1.5,
                "unitPrice": 500000,
                "netCostConfirmed": true
            }]
        }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "expected 400 fractional: {frac_err}"
    );
    assert_eq!(
        frac_err["error"]["data"]["errorCode"], "PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED",
        "unexpected error body: {frac_err}"
    );

    // 8. Cross-tenant isolation + role denials.
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.copilot.chat",
        json!({
            "messages": [{ "role": "user", "content": "Ventas de hoy" }],
            "context": { "siteId": "s2" }
        }),
        Some("s"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "foreign tenant siteId must be rejected"
    );

    let (st, foreign_conf) = mutate(
        &app,
        &admin2,
        "ai.invoiceOcr.confirm",
        json!({
            "uploadId": ser_upload_id,
            "extractAuditId": "ocr-aud-1",
            "providerId": "prov-ser",
            "supplier": { "name": "Other" },
            "invoiceNumber": "FV-X",
            "totals": { "subtotal": 100, "iva": 0, "total": 100, "linesSum": 100 },
            "lines": [{
                "description": "Item",
                "matchedProductId": "p-serial",
                "unitId": "u-ser",
                "quantity": 1,
                "unitPrice": 100,
                "netCostConfirmed": true
            }]
        }),
        Some("s2"),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "foreign tenant extractAuditId must be rejected: {foreign_conf}"
    );

    // Role boundaries: cashier denied on manager/admin endpoints; manager denied on admin-only endpoints.
    for (sess, proc, is_query) in [
        (&cashier, "ai.anomalies.list", true),
        (&cashier, "ai.copilot.chat", false),
        (&mgr, "ai.usage", true),
        (&mgr, "ai.usageByBreakdown", true),
        (&mgr, "ai.completeTest", false),
        (&mgr, "ai.reconcileBudgetHold", false),
        (&mgr, "ai.copilot.setResponseMode", false),
    ] {
        let (st, _) = if is_query {
            query(&app, sess, proc, Some(json!({})), Some("s")).await
        } else {
            mutate(&app, sess, proc, json!({}), Some("s")).await
        };
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 on {proc}");
    }

    set_ai_provider_env_overrides(None);
}

/// Each settings write re-reads the blob, so a concurrent change to another key must survive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_settings_writes_keep_each_other() {
    let mut shop = Shop::new("");
    shop.config.db_pool_size = 2;
    let app = shop.app();
    let admin = std::sync::Arc::new(login(&app, "admin@t.co").await);
    let db = shop.open_db();
    for i in 0..150 {
        let mode = if i % 2 == 0 { "verified" } else { "guided" };
        let budget = i % 7 + 5;
        let start = |path: &'static str, input: Value| {
            let (app, admin) = (app.clone(), admin.clone());
            tokio::spawn(async move { mutate(&app, &admin, path, input, None).await })
        };
        let a = start("ai.settings.update", json!({ "monthlyBudgetUsd": budget }));
        let b = start(
            "ai.copilot.setResponseMode",
            json!({ "responseMode": mode }),
        );
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert_eq!(a.0, StatusCode::OK, "{}", a.1);
        assert_eq!(b.0, StatusCode::OK, "{}", b.1);
        let stored: (Option<String>, Option<f64>) = db
            .query_row(
                "SELECT json_extract(settings, '$.ai.features.copilot.responseMode'),
                        json_extract(settings, '$.ai.monthlyBudgetUsd')
                 FROM tenants WHERE id = 't'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            stored,
            (Some(mode.to_string()), Some(f64::from(budget))),
            "round {i}"
        );
    }
}

/// The draft can only be confirmed through the audit row, which must survive a closed connection.
#[tokio::test]
async fn invoice_extraction_is_recorded_after_the_client_disconnects() {
    let _guard = lock_provider_env().await;
    let mock_base = start_mock_server(Router::new().route(
        "/",
        post(|| async {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            axum::Json(json!({
                "DocumentMetadata": { "Pages": 1 },
                "ExpenseDocuments": [{ "SummaryFields": [], "LineItemGroups": [] }]
            }))
        }),
    ))
    .await;
    let overrides = AiProviderEnvOverrides {
        textract_base_url: Some(mock_base),
        textract_prices_usd: Some(r#"{"us-east-1": 0.01}"#.to_string()),
        aws_region: Some("us-east-1".to_string()),
        aws_access_key_id: Some("AKIA_TEST".to_string()),
        aws_secret_access_key: Some("SECRET_TEST".to_string()),
        ..Default::default()
    };
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        aws_access_key_id: Some(String::new()),
        ..overrides.clone()
    }));

    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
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
    let image = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfakepng");
    let (st, upload) = mutate(
        &app,
        &admin,
        "upload.uploadInvoice",
        json!({ "imageBase64": image, "mimeType": "image/png", "fileName": "inv.png" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{upload}");
    let input = json!({ "uploadId": upload["result"]["data"]["uploadId"] });
    let count = |sql: &str| -> i64 { shop.open_db().query_row(sql, [], |r| r.get(0)).unwrap() };

    // Missing credentials are reported as configuration, before anything is reserved.
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.invoiceOcr.extract",
        input.clone(),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("AWS_ACCESS_KEY_ID"),
        "{body}"
    );
    assert_eq!(count("SELECT count(*) FROM ai_budget_reservations"), 0);

    set_ai_provider_env_overrides(Some(overrides));
    let request = tokio::spawn({
        let app = app.clone();
        async move { mutate(&app, &admin, "ai.invoiceOcr.extract", input, Some("s")).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    request.abort();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        count("SELECT count(*) FROM audit_logs WHERE action = 'ai.invoice_ocr.extract'"),
        1
    );
    set_ai_provider_env_overrides(None);
}

/// Claude 5.5 models answer 400 to a forced `tool_choice`, and a cut answer is not an invoice.
#[tokio::test]
async fn anthropic_invoice_extraction_uses_structured_outputs() {
    let _guard = lock_provider_env().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let (calls_srv, bodies_srv) = (Arc::clone(&calls), Arc::clone(&bodies));
    let mock_base = start_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: String| {
            bodies_srv
                .lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap());
            let call = calls_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                let invoice = json!({
                    "supplierName": "Bodega Central", "supplierTaxId": null,
                    "invoiceNumber": null, "invoiceDate": null, "currencyCode": "COP",
                    "lines": [], "subtotal": null, "taxAmount": null, "total": null
                });
                axum::Json(json!({
                    "content": [{ "type": "text", "text": invoice.to_string() }],
                    "stop_reason": if call == 0 { "end_turn" } else { "max_tokens" },
                    "usage": { "input_tokens": 100, "output_tokens": 50 }
                }))
            }
        }),
    ))
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_base_url: Some(format!("{mock_base}/v1")),
        anthropic_api_key: Some("sk-ant-test".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let (st, body) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({
            "enabled": true, "monthlyBudgetUsd": 5.0,
            "providerId": "anthropic", "modelId": "claude-sonnet-5-5"
        }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let image = base64::engine::general_purpose::STANDARD.encode(b"fake-jpeg-bytes");
    let input = json!({ "imageBase64": image, "mimeType": "image/jpeg" });

    let (st, body) = mutate(
        &app,
        &admin,
        "ai.extractInvoiceLines",
        input.clone(),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["result"]["data"]["invoice"]["supplierName"],
        "Bodega Central"
    );
    {
        let bodies = bodies.lock().unwrap();
        let request = &bodies[0];
        assert!(request.get("tool_choice").is_none(), "{request}");
        assert_eq!(request["max_tokens"], 10_000);
        let format = &request["output_config"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["schema"]["additionalProperties"], false);
        assert_eq!(
            format["schema"]["properties"]["lines"]["items"]["additionalProperties"],
            false
        );
    }

    let (st, body) = mutate(&app, &admin, "ai.extractInvoiceLines", input, Some("s")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["data"]["errorCode"], "AI_VISION_PARSE_FAILED");
    let billed: i64 = shop
        .open_db()
        .query_row(
            "SELECT count(*) FROM ai_audit_log WHERE cost_usd > 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(billed, 2, "the cut answer was billed too");
    set_ai_provider_env_overrides(None);
}

#[tokio::test]
async fn invoice_matching_survives_transient_failures_and_waits_for_the_budget() {
    let _guard = lock_provider_env().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&calls);
    let mock_base = start_mock_server(Router::new().route(
        "/v1/embeddings",
        post(move || {
            let call = calls_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                let status = if call == 0 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                };
                let body = json!({
                    "data": [{ "index": 0, "embedding": [1.0, 0.0] }],
                    "usage": { "prompt_tokens": 3, "total_tokens": 3 }
                });
                (status, axum::Json(body))
            }
        }),
    ))
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{mock_base}/v1")),
        openai_api_key: Some("sk-openai-test".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new("");
    shop.open_db()
        .execute(
            "UPDATE products SET embedding_blob = ?1, embedding_model = 'text-embedding-3-small',
                                 embedded_at = '2026-05-01T00:00:00.000Z'
             WHERE id = 'p' AND tenant_id = 't'",
            params![encode_embedding_vector(&[1.0, 0.0]).unwrap()],
        )
        .unwrap();
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "enabled": true, "monthlyBudgetUsd": 5.0, "providerId": "openai" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let input = json!({ "lines": [{
        "description": "Coca Cola", "quantity": 1, "unitPrice": 1, "totalLine": 1
    }] });

    let (st, body) = mutate(
        &app,
        &admin,
        "ai.matchInvoiceLines",
        input.clone(),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["mode"], "matched", "{body}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Another AI call holds the budget: wait for it, and say so if it does not finish.
    let hold = || {
        let now = chrono::Utc::now();
        let (month_start, _) = pv_db::ai::ai_cost_month_window(now);
        shop.open_db()
            .execute(
                "INSERT INTO ai_budget_reservations (id, tenant_id, month_start, state, created_at)
                 VALUES ('res-other', 't', ?1, 'pending', ?2)",
                params![
                    month_start,
                    now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                ],
            )
            .unwrap();
    };
    let release = || {
        shop.open_db()
            .execute(
                "DELETE FROM ai_budget_reservations WHERE id = 'res-other'",
                [],
            )
            .unwrap();
    };
    hold();
    let ((st, body), ()) = tokio::join!(
        mutate(
            &app,
            &admin,
            "ai.matchInvoiceLines",
            input.clone(),
            Some("s")
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            release();
        }
    );
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["mode"], "matched", "{body}");

    hold();
    let (st, body) = mutate(&app, &admin, "ai.matchInvoiceLines", input, Some("s")).await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["data"]["errorCode"], "AI_BUDGET_BUSY");
    set_ai_provider_env_overrides(None);
}

/// The sent schema carries limits as descriptions, like the AI SDK, so they are enforced here.
#[tokio::test]
async fn anthropic_cart_command_sends_a_supported_schema_and_enforces_limits() {
    let _guard = lock_provider_env().await;
    let schemas = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let schemas_srv = Arc::clone(&schemas);
    let mock_base = start_mock_server(Router::new().route(
        "/v1/messages",
        post(move |body: String| {
            let request: Value = serde_json::from_str(&body).unwrap();
            let call = {
                let mut schemas = schemas_srv.lock().unwrap();
                schemas.push(request["output_config"]["format"]["schema"].clone());
                schemas.len()
            };
            async move {
                let note = "x".repeat(if call == 1 { 200 } else { 201 });
                let cart = json!({
                    "items": [{ "productHint": "coca cola", "quantity": 2, "note": note }],
                    "confidence": "high", "reason": null
                });
                axum::Json(json!({
                    "content": [{ "type": "text", "text": cart.to_string() }],
                    "stop_reason": "end_turn",
                    "usage": { "input_tokens": 100, "output_tokens": 50 }
                }))
            }
        }),
    ))
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        anthropic_base_url: Some(format!("{mock_base}/v1")),
        anthropic_api_key: Some("sk-ant-test".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let (st, _) = mutate(
        &app,
        &admin,
        "ai.settings.update",
        json!({ "enabled": true, "monthlyBudgetUsd": 5.0, "providerId": "anthropic" }),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let input = json!({ "transcript": "agrega dos cocas" });

    let (st, body) = mutate(
        &app,
        &admin,
        "ai.parseCartCommand",
        input.clone(),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let nullable_string = json!(["string", "null"]);
    assert_eq!(
        schemas.lock().unwrap()[0],
        json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "description": "Add-to-cart actions extracted from the transcript. max items: 50.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "productHint": {
                                "type": "string",
                                "description": "Free-text product reference as the cashier spoke it. min length: 1; max length: 200."
                            },
                            "quantity": {
                                "type": ["number", "null"],
                                "description": "Quantity stated by the cashier; null if not stated."
                            },
                            "note": {
                                "anyOf": [
                                    { "type": "string", "description": "max length: 200." },
                                    { "type": "null" }
                                ],
                                "description": "Free-form modifier as the cashier spoke it; null when no modifier."
                            }
                        },
                        "required": ["productHint", "quantity", "note"],
                        "additionalProperties": false
                    }
                },
                "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
                "reason": {
                    "type": nullable_string,
                    "description": "Operator-readable hint when items=[]; explains why nothing was extracted."
                }
            },
            "required": ["items", "confidence", "reason"],
            "additionalProperties": false
        })
    );

    let (st, body) = mutate(&app, &admin, "ai.parseCartCommand", input, Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "{body}");
    set_ai_provider_env_overrides(None);
}

/// OpenAI rejects a strict schema whose objects are open or leave a property optional.
fn assert_strict_schema(schema: &Value) {
    match schema {
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(fields["additionalProperties"], false, "{schema}");
                let mut names: Vec<&str> = fields["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                let mut required: Vec<&str> = fields["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                names.sort_unstable();
                required.sort_unstable();
                assert_eq!(names, required, "{schema}");
            }
            fields.values().for_each(assert_strict_schema);
        }
        Value::Array(items) => items.iter().for_each(assert_strict_schema),
        _ => {}
    }
}

#[tokio::test]
async fn openai_structured_calls_send_strict_schemas_and_enforce_limits() {
    let _guard = lock_provider_env().await;
    let formats = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let formats_srv = Arc::clone(&formats);
    let mock_base = start_mock_server(Router::new().route(
        "/v1/chat/completions",
        post(move |body: String| {
            let request: Value = serde_json::from_str(&body).unwrap();
            let format = request["response_format"].clone();
            let is_cart = format["json_schema"]["name"] == "parse_voice_cart_command";
            formats_srv.lock().unwrap().push(format);
            async move {
                let content = if is_cart {
                    json!({
                        "items": [{ "productHint": "coca", "quantity": 1, "note": "x".repeat(201) }],
                        "confidence": "high", "reason": null
                    })
                } else {
                    json!({
                        "supplierName": "Bodega", "supplierTaxId": null, "invoiceNumber": null,
                        "invoiceDate": null, "currencyCode": null, "lines": [],
                        "subtotal": null, "taxAmount": null, "total": null
                    })
                };
                axum::Json(json!({
                    "choices": [{ "message": { "content": content.to_string() } }],
                    "usage": { "prompt_tokens": 180, "completion_tokens": 60 }
                }))
            }
        }),
    ))
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{mock_base}/v1")),
        openai_api_key: Some("sk-openai-strict".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new("");
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let settings = json!({ "enabled": true, "monthlyBudgetUsd": 5.0, "providerId": "openai" });
    let (st, body) = mutate(&app, &admin, "ai.settings.update", settings, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let image = base64::engine::general_purpose::STANDARD.encode(b"fake-jpeg-bytes");
    let input = json!({ "imageBase64": image, "mimeType": "image/jpeg" });
    let (st, body) = mutate(&app, &admin, "ai.extractInvoiceLines", input, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let input = json!({ "transcript": "agrega una coca" });
    let (st, body) = mutate(&app, &admin, "ai.parseCartCommand", input, Some("s")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY, "a 201 character note: {body}");

    let formats = formats.lock().unwrap();
    assert_eq!(formats.len(), 2);
    for format in formats.iter() {
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["json_schema"]["strict"], true, "{format}");
        assert_strict_schema(&format["json_schema"]["schema"]);
    }
    let invoice = &formats[0]["json_schema"]["schema"]["properties"];
    assert_eq!(
        invoice["invoiceDate"]["description"],
        "Invoice date in ISO yyyy-mm-dd format, when readable."
    );
    let items = &formats[1]["json_schema"]["schema"]["properties"]["items"];
    assert_eq!(items["maxItems"], 50, "OpenAI supports these limits");
    assert_eq!(
        items["items"]["properties"]["note"],
        json!({
            "anyOf": [{ "type": "string", "maxLength": 200 }, { "type": "null" }],
            "description": "Free-form modifier as the cashier spoke it; null when no modifier."
        })
    );
    set_ai_provider_env_overrides(None);
}

const WINE_CATALOG_SQL: &str = "
    INSERT INTO categories (id, tenant_id, name) VALUES ('wines', 't', 'Vinos'), ('foreign', 't2', 'Ajena');
    INSERT INTO products (id, tenant_id, name, description, sku, price, embedding, embedding_model) VALUES
      ('red', 't', 'Vino tinto reserva', 'Botella 750 ml', 'VIN-1', 50000, '[0.5,0.5]', 'old-model'),
      ('white', 't', 'Vino blanco', NULL, 'VIN-2', 40000, NULL, NULL),
      ('soda', 't', 'Gaseosa sabor vino', NULL, 'GAS-1', 3000, NULL, NULL),
      ('other', 't2', 'Vino reserva ajeno', NULL, 'VIN-1', 1, NULL, NULL);";

/// Embeds wine names near each other and records what each embeddings request sent.
async fn start_wine_provider(
    inputs: Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    chat_answer: Arc<std::sync::Mutex<Value>>,
) -> String {
    let embeddings = post(move |body: String| {
        let request: Value = serde_json::from_str(&body).unwrap();
        let texts: Vec<String> = serde_json::from_value(request["input"].clone()).unwrap();
        let data: Vec<Value> = texts
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let vector = if text.contains("reserva") {
                    [1.0, 0.0]
                } else if text.contains("blanco") {
                    [0.6, 0.8]
                } else {
                    [0.0, 1.0]
                };
                json!({ "index": index, "embedding": vector })
            })
            .collect();
        inputs.lock().unwrap().push(texts);
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            axum::Json(json!({ "data": data, "usage": { "prompt_tokens": 12 } }))
        }
    });
    let chat = post(move || {
        let content = chat_answer.lock().unwrap().to_string();
        async move {
            axum::Json(json!({
                "choices": [{ "message": { "content": content } }],
                "usage": { "prompt_tokens": 180, "completion_tokens": 20 }
            }))
        }
    });
    let base = start_mock_server(
        Router::new()
            .route("/v1/embeddings", embeddings)
            .route("/v1/chat/completions", chat),
    )
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{base}/v1")),
        openai_api_key: Some("sk-openai-wine".to_string()),
        ..Default::default()
    }));
    base
}

async fn enable_openai(app: &Router, admin: &Session) {
    let settings = json!({ "enabled": true, "monthlyBudgetUsd": 5.0, "providerId": "openai" });
    let (st, body) = mutate(app, admin, "ai.settings.update", settings, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn product_embeddings_and_search_work_without_fastify() {
    let _guard = lock_provider_env().await;
    let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
    start_wine_provider(Arc::clone(&inputs), Arc::default()).await;
    let shop = Shop::new(WINE_CATALOG_SQL);
    let mut conn = shop.open_db();
    set_module_active(&mut conn, "t", "semantic-search", true);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let manager = login(&app, "mgr@t.co").await;
    enable_openai(&app, &admin).await;
    let search = async |text: &str| {
        let input = json!({ "query": text });
        let (st, body) = query(
            &app,
            &manager,
            "products.semanticSearch",
            Some(input),
            Some("s"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        body["result"]["data"].clone()
    };

    // A vector of another model does not count, so the screen keeps its text search.
    assert_eq!(
        search("vino").await,
        json!({ "mode": "unavailable", "results": [] })
    );

    inputs.lock().unwrap().clear();
    let (st, body) = mutate(
        &app,
        &admin,
        "products.regenerateEmbeddings",
        Value::Null,
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["result"]["data"],
        json!({ "ok": true, "embedded": 4, "model": "text-embedding-3-small" })
    );
    let mut sent = inputs.lock().unwrap().concat();
    sent.sort_unstable();
    assert_eq!(
        sent,
        [
            "Gaseosa sabor vino — GAS-1",
            "P — P",
            "Vino blanco — VIN-2",
            "Vino tinto reserva — Botella 750 ml — VIN-1",
        ],
        "only products of the tenant leave the store"
    );
    let (legacy, blob, model, at): (Option<String>, Vec<u8>, String, String) = conn
        .query_row(
            "SELECT embedding, embedding_blob, embedding_model, embedded_at FROM products WHERE id = 'red'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(legacy, None);
    assert_eq!(blob, encode_embedding_vector(&[1.0, 0.0]).unwrap());
    assert_eq!(model, "text-embedding-3-small");
    assert!(at.ends_with('Z'), "{at}");

    let (_, health) = query(&app, &manager, "products.embeddingHealth", None, Some("s")).await;
    let health = &health["result"]["data"];
    assert_eq!(health["mode"], "available");
    assert_eq!(health["embeddedCount"], 4);
    assert_eq!(health["staleCount"], 0);

    let found = search("vino reserva").await;
    assert_eq!(found["mode"], "semantic");
    let results = found["results"].as_array().unwrap();
    let ids: Vec<&Value> = results.iter().map(|r| &r["id"]).collect();
    assert_eq!(ids, ["red", "white"], "soda is under the floor: {found}");
    assert_eq!(results[0]["similarity"], 1.0);
    assert_eq!(results[0]["sku"], "VIN-1");
    assert!(results[0].get("pharmacy").is_some(), "{found}");

    let calls = inputs.lock().unwrap().len();
    assert_eq!(
        search("zzzz").await,
        json!({ "mode": "semantic", "results": [] })
    );
    assert_eq!(
        inputs.lock().unwrap().len(),
        calls,
        "nothing to rank is not paid"
    );

    let spent: Vec<(String, i64, bool)> = conn
        .prepare(
            "SELECT feature, count(*), min(cost_usd) > 0 FROM ai_audit_log
             WHERE tenant_id = 't' AND error_code IS NULL GROUP BY feature ORDER BY feature",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        spent,
        [
            ("catalogEmbeddings".to_string(), 1, true),
            ("semanticSearch".to_string(), 2, true)
        ]
    );
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("SELECT count(*) FROM ai_budget_reservations"), 0);

    // Another AI call holds the budget: typing falls back to text search instead of failing.
    let now = chrono::Utc::now();
    conn.execute(
        "INSERT INTO ai_budget_reservations (id, tenant_id, month_start, state, created_at)
         VALUES ('hold', 't', ?1, 'pending', ?2)",
        params![pv_db::ai::ai_cost_month_window(now).0, now.to_rfc3339()],
    )
    .unwrap();
    assert_eq!(search("vino").await["mode"], "unavailable");
    set_ai_provider_env_overrides(None);
}

#[tokio::test]
async fn catalog_embeddings_keep_what_was_paid_and_survive_a_disconnect() {
    let _guard = lock_provider_env().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&calls);
    let base = start_mock_server(Router::new().route(
        "/v1/embeddings",
        post(move |body: String| {
            let request: Value = serde_json::from_str(&body).unwrap();
            let count = request["input"].as_array().unwrap().len();
            assert!(count <= 256, "{count}");
            let call = calls_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                if call == 1 {
                    return (StatusCode::UNAUTHORIZED, axum::Json(json!({})));
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let data: Vec<Value> = (0..count)
                    .map(|index| json!({ "index": index, "embedding": [1.0, 0.0] }))
                    .collect();
                let usage = json!({ "prompt_tokens": 12 });
                (
                    StatusCode::OK,
                    axum::Json(json!({ "data": data, "usage": usage })),
                )
            }
        }),
    ))
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{base}/v1")),
        openai_api_key: Some("sk-openai-catalog".to_string()),
        ..Default::default()
    }));
    // One seeded product plus 299 more need two requests of at most 256.
    let shop = Shop::new(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 299)
         INSERT INTO products (id, tenant_id, name, sku, price)
         SELECT 'n' || i, 't', 'Producto ' || i, 'N-' || i, 1 FROM n;",
    );
    let mut conn = shop.open_db();
    set_module_active(&mut conn, "t", "semantic-search", true);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    enable_openai(&app, &admin).await;
    let embedded = || -> i64 {
        conn.query_row(
            "SELECT count(*) FROM products WHERE embedding_blob IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let path = "products.regenerateEmbeddings";

    let (st, body) = mutate(&app, &admin, path, Value::Null, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        body["result"]["data"],
        json!({ "ok": false, "reason": "ai-disabled-or-empty", "embedded": 256 })
    );
    assert_eq!((calls.load(Ordering::SeqCst), embedded()), (2, 256));

    let request = tokio::spawn({
        let app = app.clone();
        async move { mutate(&app, &admin, path, Value::Null, Some("s")).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    request.abort();
    for _ in 0..100 {
        if embedded() == 300 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(embedded(), 300, "both paid requests were kept");
    set_ai_provider_env_overrides(None);
}

#[tokio::test]
async fn category_suggestions_are_checked_metered_and_native() {
    let _guard = lock_provider_env().await;
    let answer = Arc::new(std::sync::Mutex::new(Value::Null));
    start_wine_provider(Arc::default(), Arc::clone(&answer)).await;
    let shop = Shop::new(WINE_CATALOG_SQL);
    let mut conn = shop.open_db();
    set_module_active(&mut conn, "t", "semantic-search", true);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    let manager = login(&app, "mgr@t.co").await;
    enable_openai(&app, &admin).await;

    for (category, confidence, ok) in [
        ("wines", 0.9, true),
        ("foreign", 0.9, false),
        ("wines", 1.5, false),
    ] {
        *answer.lock().unwrap() = json!({ "categoryId": category, "confidence": confidence });
        let input = json!({ "name": " Vino tinto ", "description": null });
        let (st, body) = mutate(&app, &manager, "products.suggestCategory", input, Some("s")).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let suggestion = if ok {
            json!({ "categoryId": category, "confidence": confidence })
        } else {
            Value::Null
        };
        assert_eq!(
            body["result"]["data"],
            json!({ "ok": ok, "suggestion": suggestion })
        );
    }
    let (rows, billed): (i64, i64) = conn
        .query_row(
            "SELECT count(*), sum(cost_usd > 0) FROM ai_audit_log WHERE feature = 'autoCategorize'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((rows, billed), (3, 3));
    set_ai_provider_env_overrides(None);
}

/// An outage in a small call must not stop the tenant's AI until an admin reconciles it.
#[tokio::test]
async fn small_calls_close_their_budget_when_the_provider_fails() {
    let _guard = lock_provider_env().await;
    let caps = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let caps_srv = Arc::clone(&caps);
    let broken = || async { StatusCode::INTERNAL_SERVER_ERROR };
    let chat = post(move |body: String| {
        let request: Value = serde_json::from_str(&body).unwrap();
        caps_srv
            .lock()
            .unwrap()
            .push(request["max_completion_tokens"].clone());
        broken()
    });
    let base = start_mock_server(
        Router::new()
            .route("/v1/embeddings", post(broken))
            .route("/v1/chat/completions", chat),
    )
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{base}/v1")),
        openai_api_key: Some("sk-openai-down".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new(WINE_CATALOG_SQL);
    let mut conn = shop.open_db();
    set_module_active(&mut conn, "t", "semantic-search", true);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    enable_openai(&app, &admin).await;
    let state_of = |feature: &str| -> (String, f64, i64) {
        conn.query_row(
            "SELECT cost_state, cost_usd, (SELECT count(*) FROM ai_budget_reservations)
             FROM ai_audit_log WHERE feature = ?1",
            [feature],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };

    let input = json!({ "query": "vino" });
    let (st, body) = query(
        &app,
        &admin,
        "products.semanticSearch",
        Some(input),
        Some("s"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["mode"], "unavailable");
    let (state, cost, holds) = state_of("semanticSearch");
    assert_eq!((state.as_str(), holds), ("estimated", 0));
    assert!(cost > 0.0);

    let input = json!({ "name": "Vino" });
    let (st, body) = mutate(&app, &admin, "products.suggestCategory", input, Some("s")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["ok"], false);
    let (state, cost, holds) = state_of("autoCategorize");
    assert_eq!((state.as_str(), holds), ("estimated", 0));
    assert!(cost > 0.0);
    assert_eq!(*caps.lock().unwrap(), [json!(2_000)]);

    // A catalog run is large, so an admin still decides what its failure cost.
    let path = "products.regenerateEmbeddings";
    let (_, body) = mutate(&app, &admin, path, Value::Null, Some("s")).await;
    assert_eq!(body["result"]["data"]["ok"], false, "{body}");
    let (state, _, holds) = state_of("catalogEmbeddings");
    assert_eq!((state.as_str(), holds), ("unknown", 1));
    set_ai_provider_env_overrides(None);
}

#[tokio::test]
async fn a_catalog_run_is_paid_once_and_lets_other_calls_through() {
    let _guard = lock_provider_env().await;
    let chunks = Arc::new(AtomicUsize::new(0));
    let chunks_srv = Arc::clone(&chunks);
    let embeddings = post(move |body: String| {
        let request: Value = serde_json::from_str(&body).unwrap();
        let count = request["input"].as_array().unwrap().len();
        chunks_srv.fetch_add(1, Ordering::SeqCst);
        async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let data: Vec<Value> = (0..count)
                .map(|index| json!({ "index": index, "embedding": [1.0, 0.0] }))
                .collect();
            axum::Json(json!({ "data": data, "usage": { "prompt_tokens": 12 } }))
        }
    });
    let chat = post(|| async {
        let cart = json!({ "items": [], "confidence": "low", "reason": "nada" }).to_string();
        axum::Json(json!({
            "choices": [{ "message": { "content": cart } }],
            "usage": { "prompt_tokens": 180, "completion_tokens": 60 }
        }))
    });
    let base = start_mock_server(
        Router::new()
            .route("/v1/embeddings", embeddings)
            .route("/v1/chat/completions", chat),
    )
    .await;
    set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
        openai_base_url: Some(format!("{base}/v1")),
        openai_api_key: Some("sk-openai-turns".to_string()),
        ..Default::default()
    }));
    let shop = Shop::new(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
         INSERT INTO products (id, tenant_id, name, sku, price)
         SELECT 'n' || i, 't', 'Producto ' || i, 'N-' || i, 1 FROM n;",
    );
    let mut conn = shop.open_db();
    set_module_active(&mut conn, "t", "semantic-search", true);
    let app = shop.app();
    let admin = login(&app, "admin@t.co").await;
    enable_openai(&app, &admin).await;
    let regenerate = async || {
        mutate(
            &app,
            &admin,
            "products.regenerateEmbeddings",
            Value::Null,
            Some("s"),
        )
        .await
    };

    let others = async {
        while chunks.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (st, body) = regenerate().await;
        assert_eq!(st, StatusCode::CONFLICT, "a second click: {body}");
        assert_eq!(body["error"]["data"]["errorCode"], "AI_BUDGET_BUSY");

        let input = json!({ "transcript": "agrega una coca" });
        let (st, body) = mutate(&app, &admin, "ai.parseCartCommand", input, Some("s")).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let sent = chunks.load(Ordering::SeqCst);
        assert!(sent < 4, "it waited for the whole run: {sent} chunks");
    };
    let ((st, body), ()) = tokio::join!(regenerate(), others);
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["data"]["embedded"], 1001);
    assert_eq!(chunks.load(Ordering::SeqCst), 4);

    let (st, body) = regenerate().await;
    assert_eq!(st, StatusCode::OK, "the run ended: {body}");
    set_ai_provider_env_overrides(None);
}
