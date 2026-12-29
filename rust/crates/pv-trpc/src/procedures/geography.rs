//! Geography procedures:
//! `countries.{list,getById,create,update,delete,search}`,
//! `departments.{list,getById,create,update,delete,search}`,
//! `cities.{list,getById,create,update,delete,search}`.

use pv_db::geography::{
    CityListInput, CountryListInput, CreateCityInput, CreateCountryInput, CreateDepartmentInput,
    DepartmentListInput, GeographyWriteError, UpdateCityInput, UpdateCountryInput,
    UpdateDepartmentInput, create_city_tx, create_country_tx, create_department_tx, delete_city_tx,
    delete_country_tx, delete_department_tx, get_city_by_id, get_country_by_id,
    get_department_by_id, list_cities, list_countries, list_departments, search_cities,
    search_countries, search_departments, update_city_tx, update_country_tx, update_department_tx,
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

fn map_geo_err(err: GeographyWriteError) -> TrpcError {
    match err {
        GeographyWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        GeographyWriteError::BadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        GeographyWriteError::Conflict(msg) => TrpcError::new(TrpcCode::Conflict, msg),
        GeographyWriteError::Db(e) => TrpcError::from(e),
    }
}

fn validate_code_name(code: Option<&str>, name: Option<&str>) -> Result<(), TrpcError> {
    if let Some(c) = code
        && (c.is_empty() || js_string_len(c) > 50)
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Code must be between 1 and 50 characters",
        ));
    }
    if let Some(n) = name
        && (n.is_empty() || js_string_len(n) > 255)
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name must be between 1 and 255 characters",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCountryListInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDepartmentListInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
    country_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCityListInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
    department_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    is_active: Option<bool>,
    department_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateCountryInput {
    code: String,
    name: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateCountryInput {
    id: String,
    code: Option<String>,
    name: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateDepartmentInput {
    country_id: String,
    code: String,
    name: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateDepartmentInput {
    id: String,
    country_id: Option<String>,
    code: Option<String>,
    name: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateCityInput {
    department_id: String,
    code: String,
    name: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateCityInput {
    id: String,
    department_id: Option<String>,
    code: Option<String>,
    name: Option<String>,
    is_active: Option<bool>,
}

fn parse_id(raw_input: Option<Value>) -> Result<String, TrpcError> {
    let parsed: RawIdInput = match raw_input {
        Some(v) => serde_json::from_value(v)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?,
        None => return Err(TrpcError::new(TrpcCode::BadRequest, "ID is required")),
    };
    if parsed.id.is_empty() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "ID is required"));
    }
    Ok(parsed.id)
}

fn parse_search(raw_input: Option<Value>) -> Result<RawSearchInput, TrpcError> {
    let parsed: RawSearchInput = match raw_input {
        Some(v) => serde_json::from_value(v).map_err(|e| {
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid search input: {e}"))
        })?,
        None => {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Search query is required",
            ));
        }
    };
    if parsed.q.is_empty() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        ));
    }
    if !(1..=50).contains(&parsed.limit) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        ));
    }
    Ok(parsed)
}

// ============================================================================
// countries.*
// ============================================================================

pub async fn countries_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "countries.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCountryListInput = match raw_input {
        None | Some(Value::Null) => RawCountryListInput {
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
                    format!("Invalid countries.list input: {e}"),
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
    let input = CountryListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_countries(conn, &tenant_id, &input))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn countries_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "countries.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let item = db.with_conn(|conn| get_country_by_id(conn, &tenant_id, &id))?;
        let Some(item) = item else {
            return Err(TrpcError::new(TrpcCode::NotFound, "Country not found"));
        };
        Ok(ProcedureOutput::ok(serde_json::to_value(item).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn countries_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "countries.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCreateCountryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid countries.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid countries.create input",
            )));
        }
    };
    if let Err(err) = validate_code_name(Some(&parsed.code), Some(&parsed.name)) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = CreateCountryInput {
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| create_country_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn countries_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "countries.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawUpdateCountryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid countries.update input: {e}"),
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
    if let Err(err) = validate_code_name(parsed.code.as_deref(), parsed.name.as_deref()) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = UpdateCountryInput {
        id: parsed.id,
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| update_country_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn countries_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "countries.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| delete_country_tx(conn, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_geo_err)?;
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

pub async fn countries_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "countries.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed = match parse_search(raw_input) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            search_countries(conn, &tenant_id, &parsed.q, parsed.limit, parsed.is_active)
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

// ============================================================================
// departments.*
// ============================================================================

pub async fn departments_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "departments.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawDepartmentListInput = match raw_input {
        None | Some(Value::Null) => RawDepartmentListInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
            country_id: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid departments.list input: {e}"),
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
    let input = DepartmentListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
        country_id: parsed.country_id,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_departments(conn, &tenant_id, &input))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn departments_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "departments.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let item = db.with_conn(|conn| get_department_by_id(conn, &tenant_id, &id))?;
        let Some(item) = item else {
            return Err(TrpcError::new(TrpcCode::NotFound, "Department not found"));
        };
        Ok(ProcedureOutput::ok(serde_json::to_value(item).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn departments_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "departments.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCreateDepartmentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid departments.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid departments.create input",
            )));
        }
    };
    if parsed.country_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Country is required",
        )));
    }
    if let Err(err) = validate_code_name(Some(&parsed.code), Some(&parsed.name)) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = CreateDepartmentInput {
        country_id: parsed.country_id,
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| create_department_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn departments_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "departments.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawUpdateDepartmentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid departments.update input: {e}"),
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
    if let Some(ref cid) = parsed.country_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Country is required",
        )));
    }
    if let Err(err) = validate_code_name(parsed.code.as_deref(), parsed.name.as_deref()) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = UpdateDepartmentInput {
        id: parsed.id,
        country_id: parsed.country_id,
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| update_department_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn departments_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "departments.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| delete_department_tx(conn, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_geo_err)?;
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

pub async fn departments_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "departments.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed = match parse_search(raw_input) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            search_departments(conn, &tenant_id, &parsed.q, parsed.limit, parsed.is_active)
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

// ============================================================================
// cities.*
// ============================================================================

pub async fn cities_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "cities.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCityListInput = match raw_input {
        None | Some(Value::Null) => RawCityListInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
            department_id: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid cities.list input: {e}"),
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
    let input = CityListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
        department_id: parsed.department_id,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_cities(conn, &tenant_id, &input))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn cities_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "cities.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let item = db.with_conn(|conn| get_city_by_id(conn, &tenant_id, &id))?;
        let Some(item) = item else {
            return Err(TrpcError::new(TrpcCode::NotFound, "City not found"));
        };
        Ok(ProcedureOutput::ok(serde_json::to_value(item).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn cities_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "cities.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCreateCityInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid cities.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid cities.create input",
            )));
        }
    };
    if parsed.department_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Department is required",
        )));
    }
    if let Err(err) = validate_code_name(Some(&parsed.code), Some(&parsed.name)) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = CreateCityInput {
        department_id: parsed.department_id,
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| create_city_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn cities_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "cities.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawUpdateCityInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid cities.update input: {e}"),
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
    if let Some(ref did) = parsed.department_id
        && did.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Department is required",
        )));
    }
    if let Err(err) = validate_code_name(parsed.code.as_deref(), parsed.name.as_deref()) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let input = UpdateCityInput {
        id: parsed.id,
        department_id: parsed.department_id,
        code: parsed.code,
        name: parsed.name,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| update_city_tx(conn, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_geo_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn cities_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "cities.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match parse_id(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let device_id = active_device_id(ctx);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| delete_city_tx(conn, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_geo_err)?;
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

pub async fn cities_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "cities.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed = match parse_search(raw_input) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            search_cities(
                conn,
                &tenant_id,
                &parsed.q,
                parsed.limit,
                parsed.is_active,
                parsed.department_id.as_deref(),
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
