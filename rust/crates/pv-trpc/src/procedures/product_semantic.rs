//! Product semantic search and embedding procedures:
//! `products.{embeddingHealth,semanticSearch,regenerateEmbeddings,suggestCategory}`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::Utc;
use pv_db::ai::{
    AiProviderId, RecordAiCallArgs, SEMANTIC_SIMILARITY_FLOOR, TokenUsage, calculate_cost_usd,
    cosine_similarity, encode_embedding_vector, has_explicit_model_pricing,
    read_month_cost_summary, record_ai_call, resolve_ai_settings,
};
use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::product_semantic::{
    SEMANTIC_CANDIDATE_LIMIT, find_semantic_product_candidates, get_embedding_health,
    hydrate_semantic_products, list_products_for_embedding, list_tenant_category_candidates,
    load_semantic_candidate_embeddings, save_product_embeddings_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai_providers::{
    ProviderCallError, call_embedding_one, call_embeddings_batch, call_structured_json,
    is_provider_configured, verify_provider_model,
};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const DEFAULT_EMBEDDING_MODEL: &str = "text-embedding-3-small";
const EMBEDDING_BATCH_CHUNK: usize = 256;

async fn run_db<T, F>(db: &pv_db::DbPool, f: F) -> Result<T, TrpcError>
where
    T: Send + 'static,
    F: FnOnce(pv_db::DbPool) -> Result<T, pv_db::DbError> + Send + 'static,
{
    let db = db.clone();
    tokio::task::spawn_blocking(move || f(db).map_err(TrpcError::from))
        .await
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))?
}

fn require_semantic_module(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    admin_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if admin_only {
        if user.role != "admin" {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Only administrators can perform this action",
            ));
        }
    } else if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }

    let active = state
        .db
        .with_conn(|conn| is_module_active_for_tenant(conn, tenant_id, "semantic-search"))?;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'semantic-search' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "semantic-search" })));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

struct EmbeddingCallTarget {
    provider: AiProviderId,
    model_id: &'static str,
    monthly_budget_usd: f64,
}

fn embedding_cost(
    provider: AiProviderId,
    model_id: &str,
    input_tokens: i64,
) -> (f64, &'static str) {
    if provider == AiProviderId::Ollama {
        return (0.0, "local_zero");
    }
    if !has_explicit_model_pricing(provider, model_id) {
        return (0.0, "unknown");
    }
    let cost = calculate_cost_usd(
        provider,
        model_id,
        TokenUsage {
            input_tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    );
    if cost.is_finite() && cost >= 0.0 {
        (cost, "estimated")
    } else {
        (0.0, "unknown")
    }
}

fn failed_cost_state(provider: AiProviderId, err: &ProviderCallError) -> &'static str {
    if err.is_ollama_cloud_refusal() {
        return "not_incurred";
    }
    if provider == AiProviderId::Ollama {
        "local_zero"
    } else {
        "unknown"
    }
}

fn is_valid_vector(vec: &[f64]) -> bool {
    !vec.is_empty() && vec.iter().all(|v| v.is_finite())
}

fn has_valid_batch(embeddings: &[Vec<f64>], expected: usize) -> bool {
    if embeddings.len() != expected || embeddings.is_empty() {
        return false;
    }
    let dims = embeddings[0].len();
    dims > 0
        && embeddings
            .iter()
            .all(|v| v.len() == dims && is_valid_vector(v))
}

#[allow(clippy::too_many_arguments)]
fn audit_embedding_call(
    state: &AppState,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    capability: &str,
    provider: AiProviderId,
    model_id: &str,
    input_tokens: i64,
    cost_usd: f64,
    cost_state: &str,
    duration_ms: i64,
    error_code: Option<&str>,
) {
    let _ = state.db.with_conn(|conn| {
        record_ai_call(
            conn,
            &RecordAiCallArgs {
                id: None,
                tenant_id,
                site_id,
                scope_site_ids: None,
                user_id,
                feature: capability,
                response_mode: None,
                provider_id: provider.as_str(),
                model_id,
                input_tokens,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd,
                cost_state,
                duration_ms,
                error_code,
                created_at: None,
            },
        )
    });
}

fn embedding_budget_allows(
    state: &AppState,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    capability: &str,
    target: &EmbeddingCallTarget,
) -> Result<bool, TrpcError> {
    let started = Instant::now();
    if target.monthly_budget_usd <= 0.0 {
        audit_embedding_call(
            state,
            tenant_id,
            site_id,
            user_id,
            capability,
            target.provider,
            target.model_id,
            0,
            0.0,
            "not_incurred",
            started.elapsed().as_millis() as i64,
            Some("AI_BUDGET_EXCEEDED"),
        );
        return Ok(false);
    }
    let summary = state
        .db
        .with_conn(|conn| read_month_cost_summary(conn, tenant_id, Utc::now()))?;
    if summary.known_spend_usd < target.monthly_budget_usd {
        return Ok(true);
    }
    audit_embedding_call(
        state,
        tenant_id,
        site_id,
        user_id,
        capability,
        target.provider,
        target.model_id,
        0,
        0.0,
        "not_incurred",
        started.elapsed().as_millis() as i64,
        Some("AI_BUDGET_EXCEEDED"),
    );
    Ok(false)
}

async fn resolve_embedding_invocation(
    state: &AppState,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    capability: &str,
    retry_transient: bool,
) -> Result<Option<EmbeddingCallTarget>, TrpcError> {
    let started = Instant::now();
    let settings = state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, tenant_id, Utc::now()))?;
    let provider = settings.effective_provider();
    let model_id = if provider.supports_embeddings() {
        provider
            .default_embedding_model_id()
            .unwrap_or(DEFAULT_EMBEDDING_MODEL)
    } else {
        provider.default_model_id()
    };

    if !settings.enabled {
        audit_embedding_call(
            state,
            tenant_id,
            site_id,
            user_id,
            capability,
            provider,
            model_id,
            0,
            0.0,
            "not_incurred",
            started.elapsed().as_millis() as i64,
            Some("AI_DISABLED"),
        );
        return Ok(None);
    }

    if !provider.supports_embeddings() || !is_provider_configured(provider) {
        audit_embedding_call(
            state,
            tenant_id,
            site_id,
            user_id,
            capability,
            provider,
            model_id,
            0,
            0.0,
            "not_incurred",
            started.elapsed().as_millis() as i64,
            Some("AI_EMBEDDING_UNAVAILABLE"),
        );
        return Ok(None);
    }

    let target = EmbeddingCallTarget {
        provider,
        model_id,
        monthly_budget_usd: settings.monthly_budget_usd,
    };
    if !embedding_budget_allows(state, tenant_id, site_id, user_id, capability, &target)? {
        return Ok(None);
    }

    if let Err(err) = verify_provider_model(provider, model_id, retry_transient).await {
        audit_embedding_call(
            state,
            tenant_id,
            site_id,
            user_id,
            capability,
            provider,
            model_id,
            0,
            0.0,
            "not_incurred",
            started.elapsed().as_millis() as i64,
            Some(err.error_code("AI_PROVIDER_ERROR")),
        );
        return Ok(None);
    }

    Ok(Some(target))
}

fn active_embedding_model_no_network(
    state: &AppState,
    tenant_id: &str,
) -> Result<Option<(AiProviderId, &'static str, String)>, TrpcError> {
    let settings = state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, tenant_id, Utc::now()))?;
    if !settings.enabled {
        return Ok(None);
    }
    let provider = settings.effective_provider();
    if !provider.supports_embeddings() || !is_provider_configured(provider) {
        return Ok(None);
    }
    let embed_model = provider
        .default_embedding_model_id()
        .unwrap_or(DEFAULT_EMBEDDING_MODEL);
    let chat_model = settings.effective_model_id();
    Ok(Some((provider, embed_model, chat_model)))
}

pub fn embedding_health(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_semantic_module(state, ctx, "products.embeddingHealth", false) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let result = state
        .db
        .with_conn(|conn| get_embedding_health(conn, &tenant_id));
    match result {
        Ok(dto) => ProcedureOutcome::Handled(
            serde_json::to_value(dto)
                .map(ProcedureOutput::ok)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string())),
        ),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

fn default_semantic_limit() -> i64 {
    25
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSemanticSearchInput {
    query: String,
    #[serde(default = "default_semantic_limit")]
    limit: i64,
}

pub async fn semantic_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_semantic_module(state, ctx, "products.semanticSearch", false) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let input: RawSemanticSearchInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    let query = input.query.trim().to_string();
    let q_len = js_string_len(&query);
    if q_len == 0 || q_len > 200 || !(1..=50).contains(&input.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid semantic search query or limit",
        )));
    }

    match active_embedding_model_no_network(state, &tenant_id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "mode": "unavailable",
                "results": [],
            }))));
        }
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    }

    let tid = tenant_id.clone();
    let q = query.clone();
    let candidates = match run_db(&state.db, move |db| {
        db.with_conn(|conn| {
            find_semantic_product_candidates(conn, &tid, &q, SEMANTIC_CANDIDATE_LIMIT)
        })
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    if candidates.is_empty() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "mode": "semantic",
            "results": [],
        }))));
    }

    let target = match resolve_embedding_invocation(
        state,
        &tenant_id,
        ctx.site_id.as_deref(),
        Some(user.id.as_str()),
        "semanticSearch",
        false,
    )
    .await
    {
        Ok(Some(t)) => t,
        Ok(None) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "mode": "unavailable",
                "results": [],
            }))));
        }
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let started = Instant::now();
    let query_vec = match call_embedding_one(target.provider, target.model_id, &query).await {
        Ok(out) => {
            let vec = out.embeddings.into_iter().next().unwrap_or_default();
            if !is_valid_vector(&vec) {
                audit_embedding_call(
                    state,
                    &tenant_id,
                    ctx.site_id.as_deref(),
                    Some(user.id.as_str()),
                    "semanticSearch",
                    target.provider,
                    target.model_id,
                    0,
                    0.0,
                    if target.provider == AiProviderId::Ollama {
                        "local_zero"
                    } else {
                        "unknown"
                    },
                    started.elapsed().as_millis() as i64,
                    Some("AI_PROVIDER_ERROR"),
                );
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                    "mode": "unavailable",
                    "results": [],
                }))));
            }
            let tokens = out.tokens.unwrap_or(0).max(0);
            let (cost_usd, cost_state) = embedding_cost(target.provider, target.model_id, tokens);
            audit_embedding_call(
                state,
                &tenant_id,
                ctx.site_id.as_deref(),
                Some(user.id.as_str()),
                "semanticSearch",
                target.provider,
                target.model_id,
                tokens,
                cost_usd,
                cost_state,
                started.elapsed().as_millis() as i64,
                None,
            );
            vec
        }
        Err(err) => {
            audit_embedding_call(
                state,
                &tenant_id,
                ctx.site_id.as_deref(),
                Some(user.id.as_str()),
                "semanticSearch",
                target.provider,
                target.model_id,
                0,
                0.0,
                failed_cost_state(target.provider, &err),
                started.elapsed().as_millis() as i64,
                Some(err.error_code("AI_PROVIDER_ERROR")),
            );
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "mode": "unavailable",
                "results": [],
            }))));
        }
    };

    let tid = tenant_id.clone();
    let cand_clone = candidates.clone();
    let model_id = target.model_id;
    let embedded = match run_db(&state.db, move |db| {
        db.with_conn(|conn| load_semantic_candidate_embeddings(conn, &tid, &cand_clone, model_id))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    if embedded.is_empty() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "mode": "unavailable",
            "results": [],
        }))));
    }

    let literal_rank: HashMap<&str, usize> = candidates
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut scored: Vec<(String, f64)> = Vec::new();
    for row in embedded {
        let sim = cosine_similarity(&query_vec, &row.embedding);
        if sim >= SEMANTIC_SIMILARITY_FLOOR {
            scored.push((row.product_id, sim));
        }
    }
    scored.sort_by(|(id_a, sim_a), (id_b, sim_b)| {
        sim_b
            .partial_cmp(sim_a)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                let ra = literal_rank
                    .get(id_a.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                let rb = literal_rank
                    .get(id_b.as_str())
                    .copied()
                    .unwrap_or(usize::MAX);
                ra.cmp(&rb)
            })
            .then_with(|| id_a.cmp(id_b))
    });
    let top_k = (input.limit as usize).clamp(1, 100);
    scored.truncate(top_k);

    if scored.is_empty() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "mode": "semantic",
            "results": [],
        }))));
    }

    let tid = tenant_id.clone();
    let hydrated = match run_db(&state.db, move |db| {
        db.with_conn(|conn| hydrate_semantic_products(conn, &tid, &scored))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "mode": "semantic",
        "results": hydrated,
    }))))
}

pub async fn regenerate_embeddings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_semantic_module(state, ctx, "products.regenerateEmbeddings", true) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let tid = tenant_id.clone();
    let rows = match run_db(&state.db, move |db| {
        db.with_conn(|conn| list_products_for_embedding(conn, &tid))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    if rows.is_empty() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "reason": "ai-disabled-or-empty",
            "embedded": 0,
        }))));
    }

    let target = match resolve_embedding_invocation(
        state,
        &tenant_id,
        ctx.site_id.as_deref(),
        Some(user.id.as_str()),
        "catalogEmbeddings",
        true,
    )
    .await
    {
        Ok(Some(t)) => t,
        Ok(None) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "ok": false,
                "reason": "ai-disabled-or-empty",
                "embedded": 0,
            }))));
        }
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let texts: Vec<String> = rows.iter().map(|r| r.canonical_text()).collect();
    let mut all_vectors: Vec<Vec<f64>> = Vec::with_capacity(texts.len());

    for (chunk_idx, slice) in texts.chunks(EMBEDDING_BATCH_CHUNK).enumerate() {
        if chunk_idx > 0 {
            match embedding_budget_allows(
                state,
                &tenant_id,
                ctx.site_id.as_deref(),
                Some(user.id.as_str()),
                "catalogEmbeddings",
                &target,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                        "ok": false,
                        "reason": "ai-disabled-or-empty",
                        "embedded": 0,
                    }))));
                }
                Err(e) => return ProcedureOutcome::Handled(Err(e)),
            }
        }
        let started = Instant::now();
        match call_embeddings_batch(target.provider, target.model_id, slice).await {
            Ok(out) => {
                if !has_valid_batch(&out.embeddings, slice.len()) {
                    audit_embedding_call(
                        state,
                        &tenant_id,
                        ctx.site_id.as_deref(),
                        Some(user.id.as_str()),
                        "catalogEmbeddings",
                        target.provider,
                        target.model_id,
                        0,
                        0.0,
                        if target.provider == AiProviderId::Ollama {
                            "local_zero"
                        } else {
                            "unknown"
                        },
                        started.elapsed().as_millis() as i64,
                        Some("AI_PROVIDER_ERROR"),
                    );
                    return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                        "ok": false,
                        "reason": "ai-disabled-or-empty",
                        "embedded": 0,
                    }))));
                }
                let tokens = out.tokens.unwrap_or(0).max(0);
                let (cost_usd, cost_state) =
                    embedding_cost(target.provider, target.model_id, tokens);
                audit_embedding_call(
                    state,
                    &tenant_id,
                    ctx.site_id.as_deref(),
                    Some(user.id.as_str()),
                    "catalogEmbeddings",
                    target.provider,
                    target.model_id,
                    tokens,
                    cost_usd,
                    cost_state,
                    started.elapsed().as_millis() as i64,
                    None,
                );
                all_vectors.extend(out.embeddings);
            }
            Err(err) => {
                audit_embedding_call(
                    state,
                    &tenant_id,
                    ctx.site_id.as_deref(),
                    Some(user.id.as_str()),
                    "catalogEmbeddings",
                    target.provider,
                    target.model_id,
                    0,
                    0.0,
                    failed_cost_state(target.provider, &err),
                    started.elapsed().as_millis() as i64,
                    Some(err.error_code("AI_PROVIDER_ERROR")),
                );
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                    "ok": false,
                    "reason": "ai-disabled-or-empty",
                    "embedded": 0,
                }))));
            }
        }
    }

    let mut encoded_rows: Vec<(String, Vec<u8>)> = Vec::with_capacity(rows.len());
    for (row, vec) in rows.iter().zip(all_vectors.iter()) {
        let blob = match encode_embedding_vector(vec) {
            Ok(b) => b,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    err.to_string(),
                )));
            }
        };
        encoded_rows.push((row.id.clone(), blob));
    }

    let tid = tenant_id.clone();
    let model_id = target.model_id;
    let embedded = match run_db(&state.db, move |db| {
        db.with_conn(|conn| save_product_embeddings_tx(conn, &tid, model_id, &encoded_rows))
    })
    .await
    {
        Ok(n) => n,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "ok": true,
        "embedded": embedded,
        "model": target.model_id,
    }))))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuggestCategoryInput {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

pub async fn suggest_category(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_semantic_module(state, ctx, "products.suggestCategory", false) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let input: RawSuggestCategoryInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    let name = input.name.trim().to_string();
    let name_len = js_string_len(&name);
    if name_len == 0 || name_len > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "name must be between 1 and 200 characters",
        )));
    }
    let description = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref desc) = description
        && js_string_len(desc) > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "description exceeds 2000 characters",
        )));
    }

    let (provider, chat_model) = match active_embedding_model_no_network(state, &tenant_id) {
        Ok(Some((p, _, chat_model))) => (p, chat_model),
        Ok(None) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "ok": false,
                "suggestion": null,
            }))));
        }
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let tid = tenant_id.clone();
    let candidates = match run_db(&state.db, move |db| {
        db.with_conn(|conn| list_tenant_category_candidates(conn, &tid))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if candidates.is_empty() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "suggestion": null,
        }))));
    }

    if verify_provider_model(provider, &chat_model, true)
        .await
        .is_err()
    {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "suggestion": null,
        }))));
    }

    let candidate_ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
    let allowed_ids: HashSet<&str> = candidate_ids.iter().copied().collect();
    let mut prompt_lines = vec![
        "Selecciona la categoría que mejor describe este producto.".to_string(),
        format!("Nombre: {name}"),
    ];
    if let Some(ref desc) = description {
        prompt_lines.push(format!("Descripción: {desc}"));
    }
    prompt_lines.push("Categorías disponibles (id → nombre):".to_string());
    for c in &candidates {
        prompt_lines.push(format!("- {} → {}", c.id, c.name));
    }
    prompt_lines.push(
        "Si ninguna categoría encaja con razonable confianza, retorna la mejor opción con un confidence bajo."
            .to_string(),
    );
    let user_prompt = prompt_lines.join("\n");

    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["categoryId", "confidence"],
        "properties": {
            "categoryId": {
                "type": "string",
                "enum": candidate_ids,
            },
            "confidence": {
                "type": "number",
                "minimum": 0,
                "maximum": 1,
            }
        }
    });

    let Ok(out) = call_structured_json(
        provider,
        &chat_model,
        "Responde únicamente con el objeto JSON solicitado.",
        &user_prompt,
        None,
        "suggest_product_category",
        schema,
    )
    .await
    else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "suggestion": null,
        }))));
    };

    let category_id = out
        .object
        .get("categoryId")
        .and_then(Value::as_str)
        .filter(|id| allowed_ids.contains(id));
    let confidence = out
        .object
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && (0.0..=1.0).contains(c));

    match (category_id, confidence) {
        (Some(cat_id), Some(conf)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": true,
            "suggestion": {
                "categoryId": cat_id,
                "confidence": conf,
            },
        })))),
        _ => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "suggestion": null,
        })))),
    }
}
