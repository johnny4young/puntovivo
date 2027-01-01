//! Product semantic search and embedding procedures:
//! `products.{embeddingHealth,semanticSearch,regenerateEmbeddings,suggestCategory}`.

use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::product_semantic::{
    count_tenant_categories, count_tenant_products, get_embedding_health,
    resolve_active_embedding_model_id,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

pub fn semantic_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_semantic_module(state, ctx, "products.semanticSearch", false)
    {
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

    let query = input.query.trim();
    let q_len = js_string_len(query);
    if q_len == 0 || q_len > 200 || !(1..=50).contains(&input.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid semantic search query or limit",
        )));
    }

    let active_model = match state
        .db
        .with_conn(|conn| resolve_active_embedding_model_id(conn, &tenant_id))
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    if active_model.is_none() {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "mode": "unavailable",
            "results": [],
        }))));
    }

    // Live provider embeddings run through upstream Fastify when available so
    // AI SDK pricing, locality verification, and budget accounting stay unified.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "mode": "unavailable",
        "results": [],
    }))))
}

pub fn regenerate_embeddings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_semantic_module(state, ctx, "products.regenerateEmbeddings", true) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let check = state.db.with_conn(|conn| {
        let count = count_tenant_products(conn, &tenant_id)?;
        let active = resolve_active_embedding_model_id(conn, &tenant_id)?;
        Ok::<_, pv_db::DbError>((count, active))
    });
    let (product_count, active_model) = match check {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    if product_count == 0 {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "reason": "ai-disabled-or-empty",
            "embedded": 0,
        }))));
    }

    if active_model.is_some() && state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "ok": false,
        "reason": "ai-disabled-or-empty",
        "embedded": 0,
    }))))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuggestCategoryInput {
    name: String,
    #[serde(default)]
    description: Option<String>,
}

pub fn suggest_category(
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

    let name = input.name.trim();
    let name_len = js_string_len(name);
    if name_len == 0 || name_len > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "name must be between 1 and 200 characters",
        )));
    }
    if let Some(desc) = input.description.as_deref()
        && js_string_len(desc.trim()) > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "description exceeds 2000 characters",
        )));
    }

    let check = state.db.with_conn(|conn| {
        let active = resolve_active_embedding_model_id(conn, &tenant_id)?;
        let cat_count = count_tenant_categories(conn, &tenant_id)?;
        Ok::<_, pv_db::DbError>((active, cat_count))
    });
    let (active_model, cat_count) = match check {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    if active_model.is_none() || cat_count == 0 {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "ok": false,
            "suggestion": null,
        }))));
    }

    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "ok": false,
        "suggestion": null,
    }))))
}
