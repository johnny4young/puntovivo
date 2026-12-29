//! Restaurant physical table catalog and operational floor summary procedures
//! (`restaurantTables.{list,listWithDraftStatus,listSummary,getById,create,update,archive}`).

use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::restaurant_tables::{
    CreateRestaurantTableArgs, MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE, RestaurantTableError,
    UpdateRestaurantTableArgs, archive_restaurant_table_tx, create_restaurant_table_tx,
    get_restaurant_table_by_id, list_restaurant_table_summary, list_restaurant_tables,
    list_restaurant_tables_with_draft_status, update_restaurant_table_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn default_limit() -> i64 {
    MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn map_table_err(err: RestaurantTableError) -> TrpcError {
    match err {
        RestaurantTableError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantTableError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantTableError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        RestaurantTableError::Db(e) => TrpcError::from(e),
    }
}

async fn require_dine_in_role(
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
    } else if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }

    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "dine-in"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;

    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'dine-in' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "dine-in" })));
    }
    Ok((user_owned, tid))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListTablesInput {
    site_id: String,
    #[serde(default)]
    include_archived: bool,
    search: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListSummaryInput {
    site_id: String,
    search: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

#[derive(Debug, Deserialize)]
struct TableIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTableInput {
    site_id: String,
    name: String,
    seat_count: Option<i64>,
    area: Option<String>,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTableInput {
    id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    seat_count: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    area: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    notes: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    is_active: Option<bool>,
}

fn validate_list_bounds(
    site_id: &str,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Option<String>, TrpcError> {
    if site_id.is_empty() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "siteId is required")
            .with_zod_field_error("siteId", "siteId is required"));
    }
    let trimmed_search = match search {
        Some(s) => {
            let t = s.trim();
            if js_string_len(t) > 80 {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "search must be at most 80 characters",
                )
                .with_zod_field_error("search", "String must contain at most 80 character(s)"));
            }
            Some(t.to_string())
        }
        None => None,
    };
    if !(1..=MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE).contains(&limit) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "limit must be between 1 and 500")
                .with_zod_field_error("limit", "limit out of bounds"),
        );
    }
    if offset < 0 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "offset must be >= 0")
            .with_zod_field_error("offset", "Number must be greater than or equal to 0"));
    }
    Ok(trimmed_search)
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.list", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListTablesInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.list input: {e}"),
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
    let search = match validate_list_bounds(
        &parsed.site_id,
        parsed.search.as_deref(),
        parsed.limit,
        parsed.offset,
    ) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_restaurant_tables(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    parsed.include_archived,
                    search.as_deref(),
                    parsed.limit,
                    parsed.offset,
                )
            })
            .map_err(map_table_err)?;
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

pub async fn list_with_draft_status(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.listWithDraftStatus", false).await
        {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListTablesInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.listWithDraftStatus input: {e}"),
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
    let search = match validate_list_bounds(
        &parsed.site_id,
        parsed.search.as_deref(),
        parsed.limit,
        parsed.offset,
    ) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_restaurant_tables_with_draft_status(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    parsed.include_archived,
                    search.as_deref(),
                    parsed.limit,
                    parsed.offset,
                )
            })
            .map_err(map_table_err)?;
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

pub async fn list_summary(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.listSummary", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListSummaryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.listSummary input: {e}"),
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
    let search = match validate_list_bounds(
        &parsed.site_id,
        parsed.search.as_deref(),
        parsed.limit,
        parsed.offset,
    ) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_restaurant_table_summary(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    &user.role,
                    &user.id,
                    search.as_deref(),
                    parsed.limit,
                    parsed.offset,
                )
            })
            .map_err(map_table_err)?;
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

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.getById", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: TableIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.getById input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id is required",
            )
            .with_zod_field_error("id", "Required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )
        .with_zod_field_error("id", "String must contain at least 1 character(s)")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_conn(|conn| get_restaurant_table_by_id(conn, &tenant_id, &parsed.id))
            .map_err(map_table_err)?;
        let val = serde_json::to_value(row)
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.create", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: CreateTableInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )
        .with_zod_field_error("siteId", "Required")));
    }
    let name = parsed.name.trim().to_string();
    if name.is_empty() || js_string_len(&name) > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "name is required",
        )
        .with_zod_field_error("name", "name must be between 1 and 80 characters")));
    }
    if let Some(sc) = parsed.seat_count
        && !(1..=200).contains(&sc)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "seatCount must be between 1 and 200",
        )
        .with_zod_field_error("seatCount", "seatCount must be between 1 and 200")));
    }
    let area = match parsed.area {
        Some(a) => {
            let t = a.trim().to_string();
            if js_string_len(&t) > 80 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "area must be at most 80 characters",
                )
                .with_zod_field_error("area", "String must contain at most 80 character(s)")));
            }
            Some(t)
        }
        None => None,
    };
    let notes = match parsed.notes {
        Some(n) => {
            let t = n.trim().to_string();
            if js_string_len(&t) > 280 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "notes must be at most 280 characters",
                )
                .with_zod_field_error("notes", "String must contain at most 280 character(s)")));
            }
            Some(t)
        }
        None => None,
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_immediate_tx(|tx| {
                create_restaurant_table_tx(
                    tx,
                    anchor.as_ref(),
                    &CreateRestaurantTableArgs {
                        tenant_id: &tenant_id,
                        site_id: &parsed.site_id,
                        actor_id: &user.id,
                        name: &name,
                        seat_count: parsed.seat_count,
                        area: area.as_deref(),
                        notes: notes.as_deref(),
                    },
                )
            })
            .map_err(map_table_err)?;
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.update", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: UpdateTableInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )
        .with_zod_field_error("id", "Required")));
    }
    let name = match parsed.name {
        Some(n) => {
            let t = n.trim().to_string();
            if t.is_empty() || js_string_len(&t) > 80 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "name must be between 1 and 80 characters",
                )
                .with_zod_field_error("name", "name must be between 1 and 80 characters")));
            }
            Some(t)
        }
        None => None,
    };
    if let Some(Some(sc)) = parsed.seat_count
        && !(1..=200).contains(&sc)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "seatCount must be between 1 and 200",
        )
        .with_zod_field_error("seatCount", "seatCount must be between 1 and 200")));
    }
    let area = match parsed.area {
        None => None,
        Some(None) => Some(None),
        Some(Some(a)) => {
            let t = a.trim().to_string();
            if js_string_len(&t) > 80 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "area must be at most 80 characters",
                )
                .with_zod_field_error("area", "String must contain at most 80 character(s)")));
            }
            Some(Some(t))
        }
    };
    let notes = match parsed.notes {
        None => None,
        Some(None) => Some(None),
        Some(Some(n)) => {
            let t = n.trim().to_string();
            if js_string_len(&t) > 280 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "notes must be at most 280 characters",
                )
                .with_zod_field_error("notes", "String must contain at most 280 character(s)")));
            }
            Some(Some(t))
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_immediate_tx(|tx| {
                update_restaurant_table_tx(
                    tx,
                    anchor.as_ref(),
                    &UpdateRestaurantTableArgs {
                        tenant_id: &tenant_id,
                        actor_id: &user.id,
                        id: &parsed.id,
                        name: name.as_deref(),
                        seat_count: parsed.seat_count,
                        area: area.as_ref().map(|o| o.as_deref()),
                        notes: notes.as_ref().map(|o| o.as_deref()),
                        is_active: parsed.is_active,
                    },
                )
            })
            .map_err(map_table_err)?;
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

pub async fn archive(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_role(state, ctx, "restaurantTables.archive", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: TableIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantTables.archive input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id is required",
            )
            .with_zod_field_error("id", "Required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )
        .with_zod_field_error("id", "String must contain at least 1 character(s)")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let archived = db
            .with_immediate_tx(|tx| {
                archive_restaurant_table_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &parsed.id)
            })
            .map_err(map_table_err)?;
        let val = serde_json::to_value(archived)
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
