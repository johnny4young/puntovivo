//! Catalog read procedures: `categories.list`, `categories.getById`,
//! `products.categoryCounts`, and `products.topSelling`.

use pv_db::catalog::{
    ListCategoriesInput, get_category_by_id, list_categories, product_category_counts,
    top_selling_products,
};
use pv_db::ensure_tenant_site;
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListCategoriesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    parent_id: Option<Option<String>>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn deserialize_tri_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

impl Default for RawListCategoriesInput {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            search: None,
            parent_id: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct IdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TopSellingInput {
    site_id: String,
    #[serde(default = "default_days")]
    days: i64,
    #[serde(default = "default_top_limit")]
    limit: i64,
}

fn default_days() -> i64 {
    7
}

fn default_top_limit() -> i64 {
    10
}

pub async fn categories_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListCategoriesInput = match raw_input {
        None | Some(Value::Null) => RawListCategoriesInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid categories.list input: {err}"),
                )));
            }
        },
    };
    if parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination bounds",
        )));
    }

    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "categories.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListCategoriesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        parent_id: parsed.parent_id,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let page = db.with_conn(|conn| list_categories(conn, &tenant_id, &input))?;
        let val = serde_json::to_value(page)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn categories_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid categories.getById input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )));
    }

    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "categories.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let Some(cat) = db.with_conn(|conn| get_category_by_id(conn, &tenant_id, &parsed.id))?
        else {
            return Err(TrpcError::new(TrpcCode::NotFound, "Category not found"));
        };
        let val = serde_json::to_value(cat)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn products_category_counts(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "products.categoryCounts", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let counts = db.with_conn(|conn| product_category_counts(conn, &tenant_id))?;
        let val = serde_json::to_value(counts)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn products_top_selling(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: TopSellingInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid topSelling input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "siteId is required",
            )));
        }
    };
    if parsed.site_id.is_empty()
        || !(1..=30).contains(&parsed.days)
        || !(1..=20).contains(&parsed.limit)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid topSelling parameters",
        )));
    }

    let (_user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "products.topSelling",
        Some(parsed.site_id.as_str()),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(
                    TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                        .with_error_code("SITE_INVALID"),
                );
            }
            Ok(top_selling_products(
                conn,
                &tenant_id,
                &parsed.site_id,
                parsed.days,
                parsed.limit,
            )?)
        })?;
        let val = serde_json::to_value(rows)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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
