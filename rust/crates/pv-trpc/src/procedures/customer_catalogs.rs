//! Customer catalog master procedures:
//! `identificationTypes.*`, `personTypes.*`, `regimeTypes.*`,
//! `clientTypes.*`, `commercialActivities.*` (6 procedures each = 30 total).

use pv_db::customer_catalogs::{
    CreateCustomerCatalogItemInput, CustomerCatalogKind, CustomerCatalogListInput,
    CustomerCatalogWriteError, UpdateCustomerCatalogItemInput, create_customer_catalog_item_tx,
    delete_customer_catalog_item_tx, get_customer_catalog_item_by_id, list_customer_catalog_items,
    search_customer_catalog_items, update_customer_catalog_item_tx,
};
use pv_db::js_string_len;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_true() -> bool {
    true
}

fn default_search_limit() -> i64 {
    20
}

fn deserialize_tri_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_err(err: CustomerCatalogWriteError) -> TrpcError {
    match err {
        CustomerCatalogWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        CustomerCatalogWriteError::Conflict(msg) => TrpcError::new(TrpcCode::Conflict, msg),
        CustomerCatalogWriteError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateInput {
    code: String,
    name: String,
    description: Option<String>,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateInput {
    id: String,
    code: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    description: Option<Option<String>>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    is_active: Option<bool>,
}

pub async fn dispatch(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    operation: &str,
    procedure: &str,
    input: Option<Value>,
) -> ProcedureOutcome {
    match operation {
        "list" => list(state, ctx, kind, procedure, input).await,
        "getById" => get_by_id(state, ctx, kind, procedure, input).await,
        "create" => create(state, ctx, kind, procedure, input).await,
        "update" => update(state, ctx, kind, procedure, input).await,
        "delete" => delete(state, ctx, kind, procedure, input).await,
        "search" => search(state, ctx, kind, procedure, input).await,
        _ => ProcedureOutcome::FallbackToFastify,
    }
}

async fn list(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, procedure, None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawListInput = match raw_input {
        None | Some(Value::Null) => RawListInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid list input: {e}"),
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

    let input = CustomerCatalogListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| list_customer_catalog_items(conn, kind, &tenant_id, &input))?;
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

async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, procedure, None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getById input: {e}"),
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
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let item = db.with_conn(|conn| {
            get_customer_catalog_item_by_id(conn, kind, &tenant_id, &parsed.id)
        })?;
        let Some(item) = item else {
            return Err(TrpcError::new(
                TrpcCode::NotFound,
                format!("{} not found", kind.singular_name()),
            ));
        };
        let val = serde_json::to_value(item)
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

async fn create(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, procedure) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCreateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid create input: input is required",
            )));
        }
    };
    if parsed.code.is_empty() || js_string_len(&parsed.code) > 50 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Code must be between 1 and 50 characters",
        )));
    }
    if parsed.name.is_empty() || js_string_len(&parsed.name) > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name must be between 1 and 255 characters",
        )));
    }

    let input = CreateCustomerCatalogItemInput {
        code: parsed.code,
        name: parsed.name,
        description: parsed.description,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                create_customer_catalog_item_tx(
                    conn,
                    kind,
                    &tenant_id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_err)?;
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

async fn update(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, procedure) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawUpdateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid update input: {e}"),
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
    if let Some(ref c) = parsed.code
        && (c.is_empty() || js_string_len(c) > 50)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Code must be between 1 and 50 characters",
        )));
    }
    if let Some(ref n) = parsed.name
        && (n.is_empty() || js_string_len(n) > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name must be between 1 and 255 characters",
        )));
    }

    let input = UpdateCustomerCatalogItemInput {
        id: parsed.id,
        code: parsed.code,
        name: parsed.name,
        description: parsed.description,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                update_customer_catalog_item_tx(
                    conn,
                    kind,
                    &tenant_id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_err)?;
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

async fn delete(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, procedure) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid delete input: {e}"),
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

    let id = parsed.id;
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            delete_customer_catalog_item_tx(conn, kind, &tenant_id, device_id.as_deref(), &id)
        })
        .map_err(map_err)?;
        Ok(ProcedureOutput::ok(json!({ "success": true, "id": id })))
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

async fn search(
    state: &AppState,
    ctx: &RequestContext,
    kind: CustomerCatalogKind,
    procedure: &str,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, procedure, None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawSearchInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid search input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Search query is required",
            )));
        }
    };
    if parsed.q.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            search_customer_catalog_items(
                conn,
                kind,
                &tenant_id,
                &parsed.q,
                parsed.limit,
                parsed.is_active,
            )
        })?;
        Ok(ProcedureOutput::ok(json!({ "items": items })))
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
