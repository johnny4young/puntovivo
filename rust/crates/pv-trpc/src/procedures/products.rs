//! Product search Wave 1 procedure: `products.search`.

use pv_db::ensure_tenant_site;
use pv_db::products::{ProductSearchInput, search_products};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchInput {
    q: String,
    #[serde(default = "default_limit")]
    limit: i64,
    category_id: Option<String>,
    provider_id: Option<String>,
    is_active: Option<bool>,
    tracks_stock: Option<bool>,
    pharmacy_only: Option<bool>,
    site_id: Option<String>,
    #[serde(default)]
    include_next_lot: bool,
}

fn default_limit() -> i64 {
    20
}

pub async fn search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid search input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Search query is required",
            )
            .with_zod_field_error("q", "Search query is required")));
        }
    };

    let q = parsed.q.trim().to_string();
    if q.is_empty() || q.chars().count() > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query must be between 1 and 120 characters")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }
    if parsed.site_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }

    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.search", parsed.site_id.as_deref()) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let search_input = ProductSearchInput {
        q,
        limit: parsed.limit,
        category_id: parsed.category_id,
        provider_id: parsed.provider_id,
        is_active: parsed.is_active,
        tracks_stock: parsed.tracks_stock,
        pharmacy_only: parsed.pharmacy_only,
        site_id: parsed.site_id,
        include_next_lot: parsed.include_next_lot,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(
            |conn| -> Result<Vec<pv_db::products::SearchProductItem>, TrpcError> {
                if let Some(ref site_id) = search_input.site_id
                    && !ensure_tenant_site(conn, &tenant_id, site_id)?
                {
                    return Err(
                        TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                            .with_error_code("SITE_INVALID"),
                    );
                }
                Ok(search_products(
                    conn,
                    &tenant_id,
                    Some(user.role.as_str()),
                    &search_input,
                )?)
            },
        )?;

        let items_json = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": items_json })))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
