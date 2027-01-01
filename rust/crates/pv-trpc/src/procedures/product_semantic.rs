//! Product semantic search and embedding procedures:
//! `products.{embeddingHealth,semanticSearch,regenerateEmbeddings,suggestCategory}`.

use std::time::{Duration, Instant};

use chrono::Utc;
use pv_db::ai::{
    AiBudgetAdmissionOptions, AiProviderId, AiSettings, encode_embedding_vector,
    resolve_ai_settings,
};
use pv_db::modules::is_module_active_for_tenant;
use pv_db::product_semantic::{
    find_semantic_candidates, get_embedding_health, load_category_options,
    load_embeddable_products, rank_semantic_candidates, store_product_embeddings,
};
use pv_db::{Connection, DbError, DbPool, js_string_len, now_iso_utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai::{
    BudgetWait, CATALOG_PAUSE, EMBEDDING_BATCH_SIZE, EmbeddingRequest, embed_texts,
    reserve_budget_within, run_detached_reserved,
};
use crate::procedures::ai_call::{AiCall, CallCost, most_tokens, provider_failed};
use crate::procedures::ai_providers::{
    AI_CALL_DEADLINE_SECS, EmbeddingPace, StructuredLimits, StructuredRequest,
    call_structured_json, is_provider_configured,
};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

/// A longer enum can pass the size limit of a strict schema; the answer is checked anyway.
const MAX_CATEGORY_ENUM: usize = 250;

/// The answer is an id and a number; the rest leaves room for a model that reasons first.
const CATEGORY_MAX_OUTPUT_TOKENS: u64 = 2_000;

/// Someone is filling in the form, and the call holds the tenant's AI budget meanwhile. A local
/// model gets longer: it may have to load first.
fn category_limits(provider: AiProviderId) -> StructuredLimits {
    let seconds = match provider {
        AiProviderId::Ollama => AI_CALL_DEADLINE_SECS,
        AiProviderId::Anthropic | AiProviderId::Openai => 20,
    };
    StructuredLimits {
        deadline: Duration::from_secs(seconds),
        max_output_tokens: Some(CATEGORY_MAX_OUTPUT_TOKENS),
    }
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

fn handled<T: Serialize>(result: Result<T, TrpcError>) -> ProcedureOutcome {
    ProcedureOutcome::Handled(result.and_then(|value| {
        serde_json::to_value(value)
            .map(ProcedureOutput::ok)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    }))
}

fn parse_input<T: serde::de::DeserializeOwned>(raw_input: Option<Value>) -> Result<T, TrpcError> {
    serde_json::from_value(raw_input.unwrap_or(Value::Null))
        .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))
}

/// Catalog-wide reads and writes stay off the async workers.
async fn on_db_thread<T: Send + 'static>(
    db: &DbPool,
    work: impl FnOnce(&DbPool) -> Result<T, DbError> + Send + 'static,
) -> Result<T, TrpcError> {
    let db = db.clone();
    tokio::task::spawn_blocking(move || work(&db))
        .await
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))?
        .map_err(TrpcError::from)
}

/// The tenant's provider when AI is on and it can embed right now, without a network call.
fn embedding_provider(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<(AiProviderId, AiSettings)>, DbError> {
    let settings = resolve_ai_settings(conn, tenant_id, Utc::now())?;
    let provider = settings.effective_provider();
    let usable =
        settings.enabled && provider.supports_embeddings() && is_provider_configured(provider);
    Ok(usable.then_some((provider, settings)))
}

fn active_embedding_model(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<&'static str>, DbError> {
    Ok(embedding_provider(conn, tenant_id)?
        .and_then(|(provider, _)| provider.default_embedding_model_id()))
}

pub fn embedding_health(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    handled(
        require_semantic_module(state, ctx, "products.embeddingHealth", false).and_then(
            |(_, tenant_id)| {
                let health = state.db.with_conn(|conn| {
                    let active_model = active_embedding_model(conn, &tenant_id)?;
                    get_embedding_health(conn, &tenant_id, active_model)
                })?;
                Ok(health)
            },
        ),
    )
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
    handled(search_products_by_meaning(state, ctx, raw_input).await)
}

async fn search_products_by_meaning(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> Result<Value, TrpcError> {
    let (user, tenant_id) = require_semantic_module(state, ctx, "products.semanticSearch", false)?;
    let input: RawSemanticSearchInput = parse_input(raw_input)?;
    let query = input.query.trim().to_string();
    if !(1..=200).contains(&js_string_len(&query)) || !(1..=50).contains(&input.limit) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid semantic search query or limit",
        ));
    }
    let unavailable = json!({ "mode": "unavailable", "results": [] });

    let candidates = on_db_thread(&state.db, {
        let (tenant_id, query) = (tenant_id.clone(), query.clone());
        move |db| {
            db.with_conn(|conn| match active_embedding_model(conn, &tenant_id)? {
                Some(_) => find_semantic_candidates(conn, &tenant_id, &query).map(Some),
                None => Ok(None),
            })
        }
    })
    .await?;
    let Some(candidates) = candidates else {
        return Ok(unavailable);
    };
    if candidates.is_empty() {
        return Ok(json!({ "mode": "semantic", "results": [] }));
    }

    let request = EmbeddingRequest {
        tenant_id: &tenant_id,
        site_id: ctx.site_id.as_deref(),
        user_id: Some(&user.id),
        capability: "semanticSearch",
        pace: EmbeddingPace::Interactive,
        budget_wait: BudgetWait::AtMost(Duration::from_secs(1)),
    };
    // An error here only means another AI call kept the budget; text search still answers.
    let Ok(Some(embedded)) = embed_texts(state, &request, &[query]).await else {
        return Ok(unavailable);
    };
    let Some(query_vector) = embedded.vectors.into_iter().next() else {
        return Ok(unavailable);
    };
    let (model_id, limit) = (embedded.model_id, input.limit as usize);
    let ranked = on_db_thread(&state.db, move |db| {
        db.with_conn(|conn| {
            rank_semantic_candidates(
                conn,
                &tenant_id,
                &query_vector,
                model_id,
                &candidates,
                limit,
            )
        })
    })
    .await?;
    Ok(match ranked {
        Some(results) => json!({ "mode": "semantic", "results": results }),
        None => unavailable,
    })
}

pub async fn regenerate_embeddings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    handled(start_catalog_run(state, ctx).await)
}

async fn start_catalog_run(state: &AppState, ctx: &RequestContext) -> Result<Value, TrpcError> {
    let (user, tenant_id) =
        require_semantic_module(state, ctx, "products.regenerateEmbeddings", true)?;
    let run = state.catalog_runs.start(&tenant_id).ok_or_else(|| {
        TrpcError::new(
            TrpcCode::Conflict,
            "The product catalog is already being embedded",
        )
        .with_error_code("AI_BUDGET_BUSY")
    })?;
    let (state, site_id) = (state.clone(), ctx.site_id.clone());
    // Detached as a whole: a closed tab must not discard vectors already paid for.
    run_detached_reserved(async move {
        let _run = run;
        embed_catalog(&state, tenant_id, site_id.as_deref(), &user.id).await
    })
    .await
}

async fn embed_catalog(
    state: &AppState,
    tenant_id: String,
    site_id: Option<&str>,
    user_id: &str,
) -> Result<Value, TrpcError> {
    let unavailable = |stored: usize| json!({ "ok": false, "reason": "ai-disabled-or-empty", "embedded": stored });
    let products = on_db_thread(&state.db, {
        let tenant_id = tenant_id.clone();
        move |db| db.with_conn(|conn| load_embeddable_products(conn, &tenant_id))
    })
    .await?;
    if products.is_empty() {
        return Ok(unavailable(0));
    }
    let (ids, texts): (Vec<String>, Vec<String>) =
        products.into_iter().map(|p| (p.id, p.text)).unzip();

    let request = EmbeddingRequest {
        tenant_id: &tenant_id,
        site_id,
        user_id: Some(user_id),
        capability: "catalogEmbeddings",
        pace: EmbeddingPace::Batch,
        // A run that gives up starts over and pays again, so outlast the longest AI call.
        budget_wait: BudgetWait::AtMost(
            StructuredLimits::DOCUMENT.deadline + Duration::from_secs(5),
        ),
    };
    let (mut stored, mut model_id) = (0, "");
    let chunks = ids
        .chunks(EMBEDDING_BATCH_SIZE)
        .zip(texts.chunks(EMBEDDING_BATCH_SIZE));
    for (index, (ids, texts)) in chunks.enumerate() {
        if index > 0 {
            tokio::time::sleep(CATALOG_PAUSE).await;
        }
        let Some(embedded) = embed_texts(state, &request, texts).await? else {
            return Ok(unavailable(stored));
        };
        model_id = embedded.model_id;
        let vectors: Vec<(String, Vec<u8>)> = ids
            .iter()
            .zip(&embedded.vectors)
            .map(|(id, vector)| encode_embedding_vector(vector).map(|blob| (id.clone(), blob)))
            .collect::<Result<_, _>>()
            .map_err(|_| provider_failed("AI embedding call returned an unusable vector"))?;
        let tenant_id = tenant_id.clone();
        // Stored as soon as it is paid: search ignores the vectors of another model, so a run
        // that stops halfway leaves a catalog that is only partly searchable by meaning.
        stored += on_db_thread(&state.db, move |db| {
            db.with_immediate_tx(|tx| {
                store_product_embeddings(tx, &tenant_id, model_id, &now_iso_utc(), &vectors)
            })
        })
        .await?;
    }
    Ok(json!({ "ok": true, "embedded": stored, "model": model_id }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuggestCategoryInput {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CategorySuggestion {
    category_id: String,
    confidence: f64,
}

pub async fn suggest_category(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    handled(
        suggest_product_category(state, ctx, raw_input)
            .await
            .map(|suggestion| json!({ "ok": suggestion.is_some(), "suggestion": suggestion })),
    )
}

/// `None` whenever there is no usable suggestion: the form works without it.
async fn suggest_product_category(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> Result<Option<CategorySuggestion>, TrpcError> {
    let (user, tenant_id) = require_semantic_module(state, ctx, "products.suggestCategory", false)?;
    let input: RawSuggestCategoryInput = parse_input(raw_input)?;
    let name = input.name.trim();
    if !(1..=200).contains(&js_string_len(name)) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "name must be between 1 and 200 characters",
        ));
    }
    let description = input.description.as_deref().unwrap_or_default().trim();
    if js_string_len(description) > 2000 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "description exceeds 2000 characters",
        ));
    }

    let (target, categories) = state.db.with_conn(|conn| {
        Ok::<_, DbError>((
            embedding_provider(conn, &tenant_id)?,
            load_category_options(conn, &tenant_id)?,
        ))
    })?;
    let Some((provider, settings)) = target.filter(|_| !categories.is_empty()) else {
        return Ok(None);
    };

    let limits = category_limits(provider);
    let model_id = settings.effective_model_id();
    let mut call = AiCall {
        db: state.db.clone(),
        tenant_id: tenant_id.clone(),
        site_id: ctx.site_id.clone(),
        scope_site_ids: None,
        user_id: Some(user.id),
        feature: "autoCategorize",
        response_mode: None,
        provider_id: provider.as_str(),
        model_id: model_id.clone(),
        started_at: Instant::now(),
    };
    if call
        .verify_model(provider, true, "Category suggestion failed")
        .await
        .is_err()
    {
        return Ok(None);
    }
    let Ok(reservation) = reserve_budget_within(
        state,
        &tenant_id,
        BudgetWait::AtMost(limits.deadline + Duration::from_secs(1)),
        &AiBudgetAdmissionOptions::default(),
    )
    .await
    else {
        call.record_not_sent("AI_BUDGET_EXCEEDED");
        return Ok(None);
    };
    call.started_at = Instant::now();

    let prompt = category_prompt(name, description, &categories);
    let schema = category_schema(&categories);
    let most = Some(most_tokens(
        &format!("{CATEGORY_SYSTEM_PROMPT}{prompt}{schema}"),
        CATEGORY_MAX_OUTPUT_TOKENS,
    ));
    let suggestion = run_detached_reserved(async move {
        let answer = call_structured_json(
            provider,
            &model_id,
            StructuredRequest {
                system: CATEGORY_SYSTEM_PROMPT,
                user_text: &prompt,
                attachment: None,
                schema_name: "suggest_product_category",
                json_schema: schema,
                limits,
            },
        )
        .await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => {
                call.settle(
                    &reservation,
                    CallCost::from_failure(provider, &model_id, &err)
                        .or_at_most(provider, &model_id, most),
                    call.elapsed_ms(),
                    Some(err.error_code("AI_PROVIDER_ERROR")),
                )?;
                return Ok(None);
            }
        };
        let cost = CallCost::from_usage(provider, &model_id, answer.usage)
            .or_at_most(provider, &model_id, most);
        let suggestion = serde_json::from_value::<CategorySuggestion>(answer.object)
            .ok()
            .filter(|s| {
                (0.0..=1.0).contains(&s.confidence)
                    && categories.iter().any(|(id, _)| *id == s.category_id)
            });
        let error_code = suggestion.is_none().then_some("AI_PROVIDER_ERROR");
        call.settle(&reservation, cost, call.elapsed_ms(), error_code)?;
        Ok(suggestion)
    })
    .await;
    // Settlement failures are already logged, and the form does not need the suggestion.
    Ok(suggestion.unwrap_or(None))
}

const CATEGORY_SYSTEM_PROMPT: &str = "Selecciona la categoría que mejor describe este producto. \
Si ninguna categoría encaja con razonable confianza, retorna la mejor opción con un confidence bajo.";

fn category_prompt(name: &str, description: &str, categories: &[(String, String)]) -> String {
    let mut lines = vec![format!("Nombre: {name}")];
    if !description.is_empty() {
        lines.push(format!("Descripción: {description}"));
    }
    lines.push("Categorías disponibles (id → nombre):".to_string());
    lines.extend(
        categories
            .iter()
            .map(|(id, name)| format!("- {id} → {name}")),
    );
    lines.join("\n")
}

fn category_schema(categories: &[(String, String)]) -> Value {
    let mut category_id = json!({ "type": "string" });
    if categories.len() <= MAX_CATEGORY_ENUM {
        category_id["enum"] = categories.iter().map(|(id, _)| id.as_str()).collect();
    }
    json!({
        "type": "object",
        "properties": {
            "categoryId": category_id,
            "confidence": { "type": "number", "minimum": 0, "maximum": 1 }
        },
        "required": ["categoryId", "confidence"]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_model_has_time_to_load_before_suggesting_a_category() {
        let seconds = |provider| category_limits(provider).deadline.as_secs();
        assert_eq!(seconds(AiProviderId::Openai), 20);
        assert_eq!(seconds(AiProviderId::Anthropic), 20);
        assert_eq!(seconds(AiProviderId::Ollama), 60);
    }
}
