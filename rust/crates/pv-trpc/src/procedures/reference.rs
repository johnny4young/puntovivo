//! Catalog reference procedures:
//! `vatRates.{list,getById,create,update,delete,search}`,
//! `units.{list,getById,create,update,delete,search}`,
//! `locations.{list,getById,create,update,delete,search}`.

use pv_db::reference::{
    CreateLocationInput, CreateUnitInput, CreateVatRateInput, ReferenceListInput,
    ReferenceWriteError, UpdateLocationInput, UpdateUnitInput, UpdateVatRateInput,
    create_location_tx, create_unit_tx, create_vat_rate_tx, delete_location_tx, delete_unit_tx,
    delete_vat_rate_tx, get_location_by_id, get_unit_by_id, get_vat_rate_by_id, list_locations,
    list_units, list_vat_rates, search_locations, search_units, search_vat_rates,
    update_location_tx, update_unit_tx, update_vat_rate_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const UNIT_DIMENSIONS: &[&str] = &["count", "mass", "volume", "length", "area", "time", "other"];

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

fn map_ref_err(err: ReferenceWriteError) -> TrpcError {
    match err {
        ReferenceWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        ReferenceWriteError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        ReferenceWriteError::Db(e) => TrpcError::from(e),
    }
}

fn default_true() -> bool {
    true
}

fn default_iva() -> String {
    "iva".to_string()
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

// ============================================================================
// VAT Rates mutations & search
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateVatRateInput {
    name: String,
    rate: f64,
    #[serde(default = "default_iva")]
    kind: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateVatRateInput {
    id: String,
    name: Option<String>,
    rate: Option<f64>,
    kind: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchLocationsInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    is_active: Option<bool>,
}

pub async fn vat_rates_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateVatRateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid vatRates.create input: {e}"),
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
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    if !parsed.rate.is_finite() || parsed.rate < 0.0 || parsed.rate > 100.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Rate must be between 0 and 100",
        )
        .with_zod_field_error("rate", "Rate must be between 0 and 100")));
    }
    if !matches!(parsed.kind.as_str(), "iva" | "inc") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid tax kind",
        )
        .with_zod_field_error("kind", "Invalid tax kind")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "vatRates.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let input = CreateVatRateInput {
        name: parsed.name,
        rate: parsed.rate,
        kind: parsed.kind,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                create_vat_rate_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_ref_err)?;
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

pub async fn vat_rates_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateVatRateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid vatRates.update input: {e}"),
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
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid name",
        )
        .with_zod_field_error("name", "Invalid name")));
    }
    if let Some(rate) = parsed.rate
        && (!rate.is_finite() || !(0.0..=100.0).contains(&rate))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Rate must be between 0 and 100",
        )
        .with_zod_field_error("rate", "Rate must be between 0 and 100")));
    }
    if let Some(ref kind) = parsed.kind
        && !matches!(kind.as_str(), "iva" | "inc")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid tax kind",
        )
        .with_zod_field_error("kind", "Invalid tax kind")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "vatRates.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let input = UpdateVatRateInput {
        id: parsed.id,
        name: parsed.name,
        rate: parsed.rate,
        kind: parsed.kind,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                update_vat_rate_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_ref_err)?;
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

pub async fn vat_rates_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (user, tenant_id) = match require_admin(state, ctx, "vatRates.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| {
            delete_vat_rate_tx(
                tx,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                device_id.as_deref(),
                &id,
            )
        })
        .map_err(map_ref_err)?;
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

pub async fn vat_rates_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid vatRates.search input: {e}"),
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
    if parsed.q.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query is required")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "vatRates.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items =
            db.with_conn(|conn| search_vat_rates(conn, &tenant_id, &parsed.q, parsed.limit))?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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
// Units mutations & search
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateUnitInput {
    name: String,
    abbreviation: String,
    dimension: Option<String>,
    standard_code: Option<String>,
    reference_factor: Option<f64>,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateUnitInput {
    id: String,
    name: Option<String>,
    abbreviation: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    dimension: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    standard_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    reference_factor: Option<Option<f64>>,
    is_active: Option<bool>,
}

fn validate_standard_code(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 12 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "standardCode must be 1 to 12 characters",
        )
        .with_zod_field_error("standardCode", "standardCode must be 1 to 12 characters"));
    }
    Ok(trimmed.to_string())
}

pub async fn units_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateUnitInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid units.create input: {e}"),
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
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    if parsed.abbreviation.is_empty() || parsed.abbreviation.chars().count() > 20 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Abbreviation is required",
        )
        .with_zod_field_error("abbreviation", "Abbreviation is required")));
    }
    if let Some(ref dim) = parsed.dimension
        && !UNIT_DIMENSIONS.contains(&dim.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid unit dimension",
        )
        .with_zod_field_error("dimension", "Invalid unit dimension")));
    }
    let standard_code = match parsed.standard_code.as_deref() {
        Some(sc) => match validate_standard_code(sc) {
            Ok(s) => Some(s),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    if let Some(rf) = parsed.reference_factor
        && (!rf.is_finite() || rf <= 0.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "referenceFactor must be positive",
        )
        .with_zod_field_error("referenceFactor", "referenceFactor must be positive")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "units.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let input = CreateUnitInput {
        name: parsed.name,
        abbreviation: parsed.abbreviation,
        dimension: parsed.dimension,
        standard_code,
        reference_factor: parsed.reference_factor,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                create_unit_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_ref_err)?;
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

pub async fn units_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateUnitInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid units.update input: {e}"),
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
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid name",
        )
        .with_zod_field_error("name", "Invalid name")));
    }
    if let Some(ref abbr) = parsed.abbreviation
        && (abbr.is_empty() || abbr.chars().count() > 20)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid abbreviation",
        )
        .with_zod_field_error("abbreviation", "Invalid abbreviation")));
    }
    if let Some(Some(ref dim)) = parsed.dimension
        && !UNIT_DIMENSIONS.contains(&dim.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid unit dimension",
        )
        .with_zod_field_error("dimension", "Invalid unit dimension")));
    }
    let standard_code = match parsed.standard_code {
        Some(Some(ref sc)) => match validate_standard_code(sc) {
            Ok(s) => Some(Some(s)),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        Some(None) => Some(None),
        None => None,
    };
    if let Some(Some(rf)) = parsed.reference_factor
        && (!rf.is_finite() || rf <= 0.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "referenceFactor must be positive",
        )
        .with_zod_field_error("referenceFactor", "referenceFactor must be positive")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "units.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let input = UpdateUnitInput {
        id: parsed.id,
        name: parsed.name,
        abbreviation: parsed.abbreviation,
        dimension: parsed.dimension,
        standard_code,
        reference_factor: parsed.reference_factor,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                update_unit_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_ref_err)?;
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

pub async fn units_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (user, tenant_id) = match require_admin(state, ctx, "units.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| {
            delete_unit_tx(
                tx,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                device_id.as_deref(),
                &id,
            )
        })
        .map_err(map_ref_err)?;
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

pub async fn units_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid units.search input: {e}"),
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
    if parsed.q.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query is required")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "units.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| search_units(conn, &tenant_id, &parsed.q, parsed.limit))?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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
// Locations mutations & search
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateLocationInput {
    code: String,
    name: String,
    description: Option<String>,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateLocationInput {
    id: String,
    code: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    description: Option<Option<String>>,
    is_active: Option<bool>,
}

pub async fn locations_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateLocationInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid locations.create input: {e}"),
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
    if parsed.code.is_empty() || parsed.code.chars().count() > 50 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Code is required",
        )
        .with_zod_field_error("code", "Code is required")));
    }
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }

    let (_, tenant_id) = match require_admin(state, ctx, "locations.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let input = CreateLocationInput {
        code: parsed.code,
        name: parsed.name,
        description: parsed.description,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                create_location_tx(tx, &tenant_id, device_id.as_deref(), &input)
            })
            .map_err(map_ref_err)?;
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

pub async fn locations_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateLocationInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid locations.update input: {e}"),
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
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref code) = parsed.code
        && (code.is_empty() || code.chars().count() > 50)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid code",
        )
        .with_zod_field_error("code", "Invalid code")));
    }
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid name",
        )
        .with_zod_field_error("name", "Invalid name")));
    }

    let (_, tenant_id) = match require_admin(state, ctx, "locations.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let input = UpdateLocationInput {
        id: parsed.id,
        code: parsed.code,
        name: parsed.name,
        description: parsed.description,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                update_location_tx(tx, &tenant_id, device_id.as_deref(), &input)
            })
            .map_err(map_ref_err)?;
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

pub async fn locations_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let id = match parse_id_input(raw_input) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_admin(state, ctx, "locations.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| delete_location_tx(tx, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_ref_err)?;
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

pub async fn locations_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchLocationsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid locations.search input: {e}"),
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
    if parsed.q.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query is required")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "locations.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            search_locations(conn, &tenant_id, &parsed.q, parsed.limit, parsed.is_active)
        })?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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
