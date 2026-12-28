//! Catalog and register-settings procedures: `categories.*`, `products.categoryCounts`,
//! `products.topSelling`, `quickKeys.list`, and `cashCloseSettings.get`.

use pv_db::catalog::{
    CategoryWriteError, ListCategoriesInput, create_category_tx, delete_category_tx,
    get_cash_close_settings, get_category_by_id, list_categories, list_categories_tree,
    list_site_quick_keys, product_category_counts, top_selling_products, update_category_tx,
};
use pv_db::ensure_tenant_site;
use serde::Deserialize;
use serde_json::{Value, json};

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
struct CreateCategoryInput {
    name: String,
    description: Option<String>,
    parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCategoryInput {
    id: String,
    version: i64,
    name: Option<String>,
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    parent_id: Option<Option<String>>,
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

fn map_category_write_error(err: CategoryWriteError) -> TrpcError {
    match err {
        CategoryWriteError::NotFound => TrpcError::new(TrpcCode::NotFound, "Category not found"),
        CategoryWriteError::ParentNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Parent category not found")
        }
        CategoryWriteError::SelfParent => {
            TrpcError::new(TrpcCode::BadRequest, "A category cannot be its own parent")
        }
        CategoryWriteError::HierarchyCycle => TrpcError::new(
            TrpcCode::BadRequest,
            "Category hierarchy cannot contain cycles",
        ),
        CategoryWriteError::StaleVersion { expected } => TrpcError::new(
            TrpcCode::Conflict,
            "category was modified by another session; reload and retry",
        )
        .with_error_code("STALE_VERSION")
        .with_details(json!({ "entity": "category", "expectedVersion": expected })),
        CategoryWriteError::HasChildren => TrpcError::new(
            TrpcCode::BadRequest,
            "Delete or reassign child categories before removing this category",
        ),
        CategoryWriteError::HasProviderAssignments => TrpcError::new(
            TrpcCode::BadRequest,
            "Remove provider assignments before deleting this category",
        ),
        CategoryWriteError::Db(e) => TrpcError::from(e),
    }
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

pub async fn categories_tree(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "categories.tree", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| list_categories_tree(conn, &tenant_id))?;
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

pub async fn categories_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "categories.create", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }
    let parsed: CreateCategoryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid categories.create input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Name is required",
            )));
        }
    };
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| {
                create_category_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &parsed.name,
                    parsed.description.as_deref(),
                    parsed.parent_id.as_deref(),
                )
            })
            .map_err(map_category_write_error)?;
        let val = serde_json::to_value(created)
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

pub async fn categories_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "categories.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }
    let parsed: UpdateCategoryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid categories.update input: {err}"),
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
    if parsed.id.is_empty() || parsed.version < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid category update parameters",
        )));
    }
    if let Some(ref n) = parsed.name
        && (n.is_empty() || n.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name must be between 1 and 255 characters",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let parent_ref = parsed.parent_id.as_ref().map(|inner| inner.as_deref());
        let updated = db
            .with_conn(|conn| {
                update_category_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &parsed.id,
                    parsed.version,
                    parsed.name.as_deref(),
                    parsed.description.as_deref(),
                    parent_ref,
                )
            })
            .map_err(map_category_write_error)?;
        let val = serde_json::to_value(updated)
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

pub async fn categories_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "categories.delete", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid categories.delete input: {err}"),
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

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            delete_category_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &parsed.id)
        })
        .map_err(map_category_write_error)?;
        Ok(ProcedureOutput::ok(json!({
            "success": true,
            "id": parsed.id,
        })))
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListQuickKeysInput {
    site_id: String,
}

pub async fn quick_keys_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListQuickKeysInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid quickKeys.list input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "siteId is required",
            )
            .with_zod_field_error("siteId", "siteId is required")));
        }
    };
    if parsed.site_id.is_empty() || parsed.site_id.len() > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )
        .with_zod_field_error("siteId", "siteId is required")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "quickKeys.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_site_quick_keys(conn, &tenant_id, &site_id)?)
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

pub async fn cash_close_settings_get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "cashCloseSettings.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_cash_close_settings(conn, &tenant_id))?;
        let val = serde_json::to_value(out)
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
