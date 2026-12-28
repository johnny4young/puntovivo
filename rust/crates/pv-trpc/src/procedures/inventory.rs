//! Inventory procedures (`listStock`, `listMovements`, `getMovement`, `productStock`,
//! `listBalancesBySite`, `listEntries`, `adjustStock`, `createMovement`, `recordEntry`).

use pv_db::ensure_tenant_site;
use pv_db::idempotency::{mark_operation_completed, update_operation_summary};
use pv_db::inventory::{
    ListEntriesInput, ListMovementsInput, ListStockInput, ensure_inventory_balances_for_site,
    get_inventory_movement, get_product_stock, list_inventory_balances_by_site,
    list_inventory_entries, list_inventory_movements, list_inventory_stock,
};
use pv_db::inventory_write::{
    AdjustStockArgs, CreateMovementArgs, InventoryWriteError, RecordEntryArgs,
    adjust_inventory_stock_tx, create_inventory_movement_tx, record_inventory_entry_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok, publishes_public_event,
};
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

fn map_inventory_write_err(err: InventoryWriteError) -> TrpcError {
    match err {
        InventoryWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        InventoryWriteError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryWriteError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        InventoryWriteError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        InventoryWriteError::ValueInvalid(msg) => {
            TrpcError::new(TrpcCode::Conflict, msg).with_error_code("INVENTORY_VALUE_INVALID")
        }
        InventoryWriteError::Db(e) => TrpcError::from(e),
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

// ============================================================================
// inventory.listEntries
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListEntriesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    product_id: Option<String>,
    mode: Option<String>,
}

pub async fn inventory_list_entries(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListEntriesInput = match raw_input {
        None | Some(Value::Null) => RawListEntriesInput {
            page: 1,
            per_page: 50,
            product_id: None,
            mode: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.listEntries input: {err}"),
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
    if let Some(ref m) = parsed.mode
        && !matches!(m.as_str(), "initial" | "physical")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid inventory entry mode",
        )
        .with_zod_field_error("mode", "Invalid inventory entry mode")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.listEntries") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListEntriesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        product_id: parsed.product_id,
        mode: parsed.mode,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_inventory_entries(conn, &tenant_id, paired_site_id.as_deref(), &input)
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
// inventory.adjustStock (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAdjustStockInput {
    product_id: String,
    new_stock: f64,
    notes: String,
    site_id: Option<String>,
}

pub async fn inventory_adjust_stock(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawAdjustStockInput = match serde_json::from_value(raw_val) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventory.adjustStock input: {err}"),
            )));
        }
    };
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }
    if !parsed.new_stock.is_finite() || parsed.new_stock < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Stock must be non-negative",
        )
        .with_zod_field_error("newStock", "Stock must be non-negative")));
    }
    let notes = parsed.notes.trim().to_string();
    if notes.is_empty() || notes.chars().count() > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A reason is required",
        )
        .with_zod_field_error("notes", "A reason is required")));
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

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.adjustStock") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    match publishes_public_event(&state.db, &tenant_id) {
        Ok(false) => {}
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    }

    // Hash the raw `notes` string (before trimming) to match TS commandEnvelope
    // middleware, which hashes `getRawInput()` prior to Zod transforms.
    let mut canonical_input = json!({
        "productId": parsed.product_id,
        "newStock": parsed.new_stock,
        "notes": parsed.notes,
    });
    if let Some(ref sid) = parsed.site_id {
        canonical_input["siteId"] = json!(sid);
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "inventory.adjustStock",
            &canonical_input,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                adjust_inventory_stock_tx(
                    conn,
                    &AdjustStockArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        request_site_id: ctx_clone.site_id.as_deref(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        product_id: &parsed.product_id,
                        new_stock: parsed.new_stock,
                        notes: &notes,
                        input_site_id: parsed.site_id.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_inventory_write_err);

        match tx_res {
            Ok(outcome) => {
                let summary = json!({
                    "productId": parsed.product_id,
                    "siteId": outcome.site_id,
                    "locationId": Value::Null,
                    "quantityBefore": outcome.previous_stock,
                    "quantityAfter": outcome.new_stock,
                    "delta": outcome.delta,
                    "reasonCode": notes,
                });
                let _ = db.with_conn(|conn| {
                    update_operation_summary(conn, &cmd.operation_event_id, &summary)
                });
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventory.adjustStock",
                    &cmd,
                    &outcome.response,
                    &[],
                );
                Ok(ProcedureOutput::ok(outcome.response))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "inventory.adjustStock", &cmd, &err);
                Err(err)
            }
        }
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
// inventory.createMovement (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateMovementInput {
    product_id: String,
    #[serde(rename = "type")]
    movement_type: String,
    quantity: f64,
    reference: Option<String>,
    notes: Option<String>,
}

pub async fn inventory_create_movement(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawCreateMovementInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventory.createMovement input: {err}"),
            )));
        }
    };
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }
    if !matches!(
        parsed.movement_type.as_str(),
        "purchase" | "sale" | "adjustment" | "transfer" | "return" | "transformation"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid movement type",
        )
        .with_zod_field_error("type", "Invalid movement type")));
    }
    if !parsed.quantity.is_finite() || parsed.quantity <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quantity must be greater than zero",
        )
        .with_zod_field_error("quantity", "Quantity must be greater than zero")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.createMovement") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "inventory.createMovement",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                create_inventory_movement_tx(
                    conn,
                    &CreateMovementArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        request_site_id: ctx_clone.site_id.as_deref(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        product_id: &parsed.product_id,
                        movement_type: &parsed.movement_type,
                        quantity: parsed.quantity,
                        reference: parsed.reference.as_deref(),
                        notes: parsed.notes.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_inventory_write_err);

        match tx_res {
            Ok(created) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(created)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventory.createMovement",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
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
// inventory.recordEntry (non-critical manager/admin mutation)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRecordEntryInput {
    product_id: String,
    unit_id: String,
    mode: String,
    quantity: f64,
    cost: f64,
    notes: Option<String>,
}

pub async fn inventory_record_entry(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawRecordEntryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventory.recordEntry input: {err}"),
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
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }
    if parsed.unit_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unit ID is required",
        )
        .with_zod_field_error("unitId", "Unit ID is required")));
    }
    if !matches!(parsed.mode.as_str(), "initial" | "physical") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid inventory entry mode",
        )
        .with_zod_field_error("mode", "Invalid inventory entry mode")));
    }
    if !parsed.quantity.is_finite() || parsed.quantity <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quantity must be greater than zero",
        )
        .with_zod_field_error("quantity", "Quantity must be greater than zero")));
    }
    if !parsed.cost.is_finite() || parsed.cost < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Cost must be non-negative",
        )
        .with_zod_field_error("cost", "Cost must be non-negative")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.recordEntry") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let request_site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx.request_device_id.clone();
    let anchor = state.audit_anchor.clone();
    // Optional envelope metadata if client sent one on a non-critical call
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| {
                record_inventory_entry_tx(
                    conn,
                    &RecordEntryArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: device_id.as_deref(),
                        operation_id: opt_env.as_ref().map(|e| e.operation_id.as_str()),
                        idempotency_key: opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
                        request_site_id: request_site_id.as_deref(),
                        paired_site_id: paired_site_id.as_deref(),
                        product_id: &parsed.product_id,
                        unit_id: &parsed.unit_id,
                        mode: &parsed.mode,
                        quantity: parsed.quantity,
                        cost: parsed.cost,
                        notes: parsed.notes.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_inventory_write_err)?;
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
