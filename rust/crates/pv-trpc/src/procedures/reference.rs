//! Catalog reference read procedures:
//! `vatRates.{list,getById}`, `units.{list,getById}`, `locations.{list,getById}`.

use pv_db::reference::{
    ReferenceListInput, get_location_by_id, get_unit_by_id, get_vat_rate_by_id, list_locations,
    list_units, list_vat_rates,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRefListInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdInput {
    id: String,
}

fn parse_list_input(raw_input: Option<Value>) -> Result<ReferenceListInput, TrpcError> {
    let parsed: RawRefListInput = match raw_input {
        None | Some(Value::Null) => RawRefListInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
        },
        Some(v) => serde_json::from_value(v).map_err(|e| {
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid list input: {e}"))
        })?,
    };
    if parsed.page < 1 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "page must be at least 1")
                .with_zod_field_error("page", "page must be at least 1"),
        );
    }
    if !(1..=200).contains(&parsed.per_page) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "perPage must be between 1 and 200")
                .with_zod_field_error("perPage", "perPage must be between 1 and 200"),
        );
    }
    Ok(ReferenceListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    })
}

fn parse_id_input(raw_input: Option<Value>) -> Result<String, TrpcError> {
    let parsed: RawIdInput = match raw_input {
        Some(v) => serde_json::from_value(v)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid id input: {e}")))?,
        None => {
            return Err(TrpcError::new(TrpcCode::BadRequest, "ID is required")
                .with_zod_field_error("id", "ID is required"));
        }
    };
    if parsed.id.is_empty() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "ID is required")
            .with_zod_field_error("id", "ID is required"));
    }
    Ok(parsed.id)
}

pub async fn vat_rates_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let input = match parse_list_input(raw_input) {
        Ok(i) => i,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "vatRates.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_vat_rates(conn, &tenant_id, &input))?;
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

pub async fn vat_rates_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "vatRates.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_conn(|conn| get_vat_rate_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "VAT rate not found"))?;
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

pub async fn units_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let input = match parse_list_input(raw_input) {
        Ok(i) => i,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "units.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_units(conn, &tenant_id, &input))?;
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

pub async fn units_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "units.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_conn(|conn| get_unit_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Unit not found"))?;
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

pub async fn locations_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let input = match parse_list_input(raw_input) {
        Ok(i) => i,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "locations.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_locations(conn, &tenant_id, &input))?;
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

pub async fn locations_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "locations.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_conn(|conn| get_location_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Location not found"))?;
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
