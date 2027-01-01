//! HTTP contract tests for Wave A1 (`sales.getById`, `peripherals.*` with fiscal
//! documents and transfer deposit accumulation) and Wave A2 (`products.semanticSearch`,
//! `products.regenerateEmbeddings`, `products.suggestCategory`), all running natively
//! in Rust with `proxy = None`.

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
use axum::http::{Request, Response, StatusCode, header};
use axum::routing::post;
use common::seeded_shop;
use http_body_util::BodyExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use pv_trpc::procedures::ai_providers::{AiProviderEnvOverrides, set_ai_provider_env_overrides};
use pv_trpc::{AppState, ServerConfig, build_router, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use support::{LOCAL, PASSWORD, server_config};
use tempfile::TempDir;
use tokio::sync::Mutex as AsyncMutex;
use tower::ServiceExt;

static PROVIDER_ENV_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();

async fn lock_provider_env() -> tokio::sync::MutexGuard<'static, ()> {
    PROVIDER_ENV_LOCK
        .get_or_init(|| AsyncMutex::new(()))
        .lock()
        .await
}

struct OverrideGuard;

impl OverrideGuard {
    fn set(ov: AiProviderEnvOverrides) -> Self {
        set_ai_provider_env_overrides(Some(ov));
        Self
    }
}

impl Drop for OverrideGuard {
    fn drop(&mut self) {
        set_ai_provider_env_overrides(None);
    }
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

async fn spawn_mock_http(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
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
    let sess = login(&app, "admin@t.co").await;

    // 1. sales.getById natively hydrates fiscalDocuments and transfer appliedAmount/surplusAmount
    let (status, body) = query(
        &app,
        &sess,
        "sales.getById",
        Some(json!({ "id": "sale-fisc-trf" })),
        Some("s"),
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
    let (r_status, r_body) = query(
        &app,
        &sess,
        "peripherals.renderReceiptHtml",
        Some(json!({ "saleId": "sale-fisc-trf", "siteId": "s" })),
        Some("s"),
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
    let (s_status, s_body) = query(
        &app,
        &sess,
        "peripherals.renderReceiptShare",
        Some(json!({ "saleId": "sale-fisc-trf", "siteId": "s" })),
        Some("s"),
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
async fn product_semantic_regenerate_search_and_suggest_category_run_natively() {
    let _guard = lock_provider_env().await;

    let extra_sql = r#"
        UPDATE tenants
        SET settings = '{"modules":{"semantic-search":true},"ai":{"enabled":true,"providerId":"openai","modelId":"gpt-4o-mini","monthlyBudgetUsd":25}}'
        WHERE id = 't';

        INSERT INTO categories (id, tenant_id, name, created_at, updated_at)
        VALUES
            ('cat-bebidas', 't', 'Bebidas Calientes', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
            ('cat-snacks', 't', 'Snacks Salados', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');

        INSERT INTO products (
            id, tenant_id, name, sku, description, category_id, price, cost,
            tax_rate, tax_kind, catalog_type, is_active, created_at, updated_at
        ) VALUES
            ('p-cafe', 't', 'Cafe Molido Premium', 'CAFE-900', 'Grano tostado de origen', 'cat-bebidas', 18000, 9000, 0, 'iva', 'standard', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'),
            ('p-papas', 't', 'Papas Fritas Natural', 'PAPA-100', 'Snack crocante de papa', 'cat-snacks', 4500, 2000, 0, 'iva', 'standard', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
    "#;

    let shop = Shop::new(extra_sql);
    let app = shop.app();
    let sess = login(&app, "admin@t.co").await;

    let embed_calls = Arc::new(AtomicUsize::new(0));
    let embed_calls_c = embed_calls.clone();

    let mock_router = Router::new()
        .route(
            "/v1/embeddings",
            post(move |axum::Json(payload): axum::Json<Value>| {
                let calls = embed_calls_c.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let inputs = payload["input"].as_array().cloned().unwrap_or_default();
                    let data: Vec<Value> = inputs
                        .iter()
                        .enumerate()
                        .map(|(i, val)| {
                            let text = val.as_str().unwrap_or("").to_lowercase();
                            let vec = if text.contains("cafe") || text.contains("tostado") {
                                vec![0.99, 0.01, 0.0, 0.0]
                            } else if text.contains("papa") || text.contains("snack") {
                                vec![0.01, 0.99, 0.0, 0.0]
                            } else {
                                vec![0.0, 0.0, 1.0, 0.0]
                            };
                            json!({ "index": i, "embedding": vec })
                        })
                        .collect();
                    axum::Json(json!({
                        "data": data,
                        "usage": { "prompt_tokens": 24, "total_tokens": 24 }
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|axum::Json(payload): axum::Json<Value>| async move {
                let user_msg = payload["messages"]
                    .as_array()
                    .and_then(|arr| arr.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("");
                let content = if user_msg.contains("HALLUCINATE") {
                    json!({ "categoryId": "cat-does-not-exist", "confidence": 0.95 }).to_string()
                } else {
                    json!({ "categoryId": "cat-bebidas", "confidence": 0.92 }).to_string()
                };
                axum::Json(json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "content": content }
                    }],
                    "usage": { "prompt_tokens": 40, "completion_tokens": 12 }
                }))
            }),
        );

    let mock_base = spawn_mock_http(mock_router).await;
    let _ov = OverrideGuard::set(AiProviderEnvOverrides {
        openai_api_key: Some("test-key".to_string()),
        openai_base_url: Some(format!("{mock_base}/v1")),
        ..Default::default()
    });

    // 1. Regenerate embeddings atomically
    let (regen_status, regen_body) = mutate(
        &app,
        &sess,
        "products.regenerateEmbeddings",
        json!({}),
        Some("s"),
    )
    .await;
    assert_eq!(
        regen_status,
        StatusCode::OK,
        "regenerate failed: {regen_body}"
    );
    assert_eq!(regen_body["result"]["data"]["ok"], true);
    assert_eq!(
        regen_body["result"]["data"]["model"],
        "text-embedding-3-small"
    );
    assert!(regen_body["result"]["data"]["embedded"].as_i64().unwrap() >= 2);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

    // Verify PVEC BLOB persisted & audit log recorded
    {
        let conn = shop.open_db();
        let (blob_len, model): (i64, String) = conn
            .query_row(
                "SELECT length(embedding_blob), embedding_model FROM products WHERE id = 'p-cafe'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(blob_len > 0);
        assert_eq!(model, "text-embedding-3-small");

        let audit_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM ai_audit_log WHERE tenant_id = 't' AND feature = 'catalogEmbeddings' AND error_code IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit_count, 1);
    }

    // 2. Semantic search reranks candidates and returns hydrated rows with similarity
    let (search_status, search_body) = query(
        &app,
        &sess,
        "products.semanticSearch",
        Some(json!({ "query": "cafe", "limit": 10 })),
        Some("s"),
    )
    .await;
    assert_eq!(
        search_status,
        StatusCode::OK,
        "semanticSearch failed: {search_body}"
    );
    assert_eq!(search_body["result"]["data"]["mode"], "semantic");
    let results = search_body["result"]["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["id"], "p-cafe");
    assert_eq!(results[0]["categoryName"], "Bebidas Calientes");
    assert!(results[0]["similarity"].as_f64().unwrap() > 0.99);

    // 3. Suggest category constrains to existing tenant categories
    let (sug_status, sug_body) = mutate(
        &app,
        &sess,
        "products.suggestCategory",
        json!({ "name": "Espresso Doble", "description": "Bebida caliente" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        sug_status,
        StatusCode::OK,
        "suggestCategory failed: {sug_body}"
    );
    assert_eq!(sug_body["result"]["data"]["ok"], true);
    assert_eq!(
        sug_body["result"]["data"]["suggestion"]["categoryId"],
        "cat-bebidas"
    );
    assert_eq!(sug_body["result"]["data"]["suggestion"]["confidence"], 0.92);

    // 4. Hallucinated categoryId is rejected cleanly
    let (bad_status, bad_body) = mutate(
        &app,
        &sess,
        "products.suggestCategory",
        json!({ "name": "HALLUCINATE product" }),
        Some("s"),
    )
    .await;
    assert_eq!(
        bad_status,
        StatusCode::OK,
        "suggestCategory hallucination failed: {bad_body}"
    );
    assert_eq!(bad_body["result"]["data"]["ok"], false);
    assert!(bad_body["result"]["data"]["suggestion"].is_null());

    // 5. Budget = 0 rejects search cleanly with AI_BUDGET_EXCEEDED audit row
    {
        let conn = shop.open_db();
        conn.execute(
            "UPDATE tenants SET settings = '{\"modules\":{\"semantic-search\":true},\"ai\":{\"enabled\":true,\"providerId\":\"openai\",\"modelId\":\"gpt-4o-mini\",\"monthlyBudgetUsd\":0}}' WHERE id = 't'",
            [],
        )
        .unwrap();
    }
    let (b_status, b_body) = query(
        &app,
        &sess,
        "products.semanticSearch",
        Some(json!({ "query": "cafe", "limit": 10 })),
        Some("s"),
    )
    .await;
    assert_eq!(b_status, StatusCode::OK);
    assert_eq!(b_body["result"]["data"]["mode"], "unavailable");
    {
        let conn = shop.open_db();
        let budget_audits: i64 = conn
            .query_row(
                "SELECT count(*) FROM ai_audit_log WHERE tenant_id = 't' AND feature = 'semanticSearch' AND error_code = 'AI_BUDGET_EXCEEDED'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(budget_audits, 1);
    }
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
    let sess = login(&app, "admin@t.co").await;

    let (status, body) = query(
        &app,
        &sess,
        "peripherals.renderReceiptShare",
        Some(json!({ "saleId": "sale-snap", "siteId": "s" })),
        Some("s"),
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

#[tokio::test]
async fn regenerate_embeddings_rejects_non_numeric_elements_and_float32_overflow() {
    let _lock = lock_provider_env().await;

    let extra_sql = r#"
        UPDATE tenants
        SET settings = '{"modules":{"semantic-search":true},"ai":{"enabled":true,"providerId":"openai","modelId":"gpt-4o-mini","monthlyBudgetUsd":10}}'
        WHERE id = 't';

        INSERT INTO products (
            id, tenant_id, name, sku, price, cost, tax_rate, tax_kind,
            catalog_type, is_active, embedding_model, embedding_blob, created_at, updated_at
        ) VALUES (
            'p-embed-guard', 't', 'Guardia Cafe', 'GRD-1', 5000, 2000, 0, 'iva',
            'standard', 1, 'old-model', X'50564543', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
        );
    "#;

    let shop = Shop::new(extra_sql);
    let app = shop.app();
    let sess = login(&app, "admin@t.co").await;

    // 1. Non-numeric element inside embedding vector must fail rather than shrink vector dims.
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_c = mode.clone();
    let mock_router = Router::new().route(
        "/v1/embeddings",
        post(move |axum::Json(payload): axum::Json<Value>| {
            let mode = mode_c.clone();
            async move {
                let inputs = payload["input"].as_array().cloned().unwrap_or_default();
                let m = mode.load(Ordering::SeqCst);
                let data: Vec<Value> = inputs
                    .iter()
                    .enumerate()
                    .map(|(i, _)| {
                        if m == 0 {
                            json!({ "index": i, "embedding": [0.5, null, 0.5] })
                        } else {
                            json!({ "index": i, "embedding": [1.0e308, 0.0] })
                        }
                    })
                    .collect();
                axum::Json(json!({
                    "data": data,
                    "usage": { "prompt_tokens": 10, "total_tokens": 10 }
                }))
            }
        }),
    );

    let mock_base = spawn_mock_http(mock_router).await;
    let _ov = OverrideGuard::set(AiProviderEnvOverrides {
        openai_api_key: Some("test-key".to_string()),
        openai_base_url: Some(format!("{mock_base}/v1")),
        ..Default::default()
    });

    let (st1, body1) = mutate(
        &app,
        &sess,
        "products.regenerateEmbeddings",
        json!({}),
        Some("s"),
    )
    .await;
    assert_eq!(st1, StatusCode::OK, "malformed vector: {body1}");
    assert_eq!(
        body1["result"]["data"]["ok"], false,
        "non-numeric embedding element must fail, not shrink vector: {body1}"
    );

    // 2. Float32 overflow during PVEC encoding must fail with 500 INTERNAL_SERVER_ERROR
    //    and leave existing embeddings untouched.
    mode.store(1, Ordering::SeqCst);
    let (st2, body2) = mutate(
        &app,
        &sess,
        "products.regenerateEmbeddings",
        json!({}),
        Some("s"),
    )
    .await;
    assert_eq!(
        st2,
        StatusCode::INTERNAL_SERVER_ERROR,
        "float32 overflow must return 500 INTERNAL_SERVER_ERROR: {body2}"
    );

    let conn = shop.open_db();
    let model: String = conn
        .query_row(
            "SELECT embedding_model FROM products WHERE id = 'p-embed-guard'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        model, "old-model",
        "existing embedding must remain untouched"
    );
}
