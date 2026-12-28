//! Wave 4 procedures:
//! - `dashboard.summary`
//! - `inventory.{listStock,listMovements,getMovement,productStock,listBalancesBySite}`

use pv_db::ensure_tenant_site;
use pv_db::wave4::{
    DashboardError, ListMovementsInput, ListStockInput, ensure_inventory_balances_for_site,
    get_dashboard_summary, get_inventory_movement, get_product_stock,
    list_inventory_balances_by_site, list_inventory_movements, list_inventory_stock,
};
use serde::Deserialize;
use serde_json::Value;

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

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

// ============================================================================
// dashboard.summary
// ============================================================================

pub async fn dashboard_summary(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "dashboard.summary", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "admin" | "manager" | "viewer") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators, managers, and viewers can view dashboard summaries",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_dashboard_summary(conn, &tenant_id, paired_site_id.as_deref()))
            .map_err(|err| match err {
                DashboardError::TenantTimezoneInvalid => TrpcError::new(
                    TrpcCode::PreconditionFailed,
                    "Tenant business timezone is unsupported",
                )
                .with_error_code("TENANT_TIMEZONE_INVALID"),
                DashboardError::Db(e) => TrpcError::from(e),
            })?;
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

// ============================================================================
// inventory.listStock
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListStockInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    category_id: Option<String>,
    low_stock_only: Option<bool>,
}

pub async fn inventory_list_stock(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListStockInput = match raw_input {
        None | Some(Value::Null) => RawListStockInput {
            page: 1,
            per_page: 50,
            search: None,
            category_id: None,
            low_stock_only: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.listStock input: {err}"),
                )));
            }
        },
    };
    if parsed.page < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "page must be at least 1",
        )
        .with_zod_field_error("page", "page must be at least 1")));
    }
    if !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "perPage must be between 1 and 200",
        )
        .with_zod_field_error("perPage", "perPage must be between 1 and 200")));
    }
    let trimmed_search = match parsed.search {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "search must not be empty",
                )
                .with_zod_field_error("search", "search must not be empty")));
            }
            Some(trimmed)
        }
        None => None,
    };
    if let Some(ref cid) = parsed.category_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "categoryId must not be empty",
        )
        .with_zod_field_error("categoryId", "categoryId must not be empty")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.listStock") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListStockInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: trimmed_search,
        category_id: parsed.category_id,
        low_stock_only: parsed.low_stock_only,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_inventory_stock(conn, &tenant_id, paired_site_id.as_deref(), &input)
        })?;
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

// ============================================================================
// inventory.listMovements
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListMovementsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    product_id: Option<String>,
    site_id: Option<String>,
    #[serde(rename = "type")]
    movement_type: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn inventory_list_movements(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListMovementsInput = match raw_input {
        None | Some(Value::Null) => RawListMovementsInput {
            page: 1,
            per_page: 50,
            product_id: None,
            site_id: None,
            movement_type: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.listMovements input: {err}"),
                )));
            }
        },
    };
    if parsed.page < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "page must be at least 1",
        )
        .with_zod_field_error("page", "page must be at least 1")));
    }
    if !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "perPage must be between 1 and 200",
        )
        .with_zod_field_error("perPage", "perPage must be between 1 and 200")));
    }
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site ID is required",
        )
        .with_zod_field_error("siteId", "Site ID is required")));
    }
    if let Some(ref mt) = parsed.movement_type
        && !matches!(
            mt.as_str(),
            "purchase" | "sale" | "adjustment" | "transfer" | "return" | "transformation"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid movement type",
        )
        .with_zod_field_error("type", "Invalid movement type")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.listMovements") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let effective_site_id = match ctx.paired_site_id {
        Some(ref psid) => {
            if let Some(ref req_sid) = parsed.site_id
                && req_sid != psid
            {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "This terminal is paired to a different site and cannot operate on the requested site",
                )
                .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
            }
            Some(psid.clone())
        }
        None => parsed.site_id,
    };

    let input = ListMovementsInput {
        page: parsed.page,
        per_page: parsed.per_page,
        product_id: parsed.product_id,
        site_id: effective_site_id,
        movement_type: parsed.movement_type,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = input.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_inventory_movements(conn, &tenant_id, &input)?)
        })?;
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

// ============================================================================
// inventory.getMovement
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawIdInput {
    id: String,
}

pub async fn inventory_get_movement(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.getMovement input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.getMovement") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let movement = db
            .with_conn(|conn| get_inventory_movement(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Inventory movement not found"))?;
        if let Some(ref psid) = paired_site_id
            && movement.site_id.as_deref() != Some(psid.as_str())
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This terminal is paired to a different site and cannot operate on the requested site",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let val = serde_json::to_value(movement)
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
// inventory.productStock
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProductStockInput {
    product_id: String,
}

pub async fn inventory_product_stock(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawProductStockInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.productStock input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Product ID is required",
            )
            .with_zod_field_error("productId", "Product ID is required")));
        }
    };
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.productStock") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let product_id = parsed.product_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let stock = db
            .with_conn(|conn| {
                get_product_stock(conn, &tenant_id, paired_site_id.as_deref(), &product_id)
            })?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Product not found"))?;
        let val = serde_json::to_value(stock)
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
// inventory.listBalancesBySite
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListBalancesBySiteInput {
    site_id: String,
}

pub async fn inventory_list_balances_by_site(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListBalancesBySiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.listBalancesBySite input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Site ID is required",
            )
            .with_zod_field_error("siteId", "Site ID is required")));
        }
    };
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site ID is required",
        )
        .with_zod_field_error("siteId", "Site ID is required")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.listBalancesBySite")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let valid_site = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
        if !valid_site {
            return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
        }
        ensure_inventory_balances_for_site(&db, &tenant_id, &site_id)?;
        let out =
            db.with_conn(|conn| list_inventory_balances_by_site(conn, &tenant_id, &site_id))?;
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
