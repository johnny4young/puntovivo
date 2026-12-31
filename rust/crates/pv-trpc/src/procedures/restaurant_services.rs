//! Restaurant dining-room service procedures:
//! `restaurantServices.{getTableState,setBillRequested,setPendingRound,getPrecheck,printPrecheck,openCheck,addRound,splitEqual,splitSharedLine,regroupChecks}`.

use std::collections::HashSet;

use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::kds::KdsError;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::restaurant_ordering::{
    AddRoundArgs, DinerInput, OpenCheckArgs, OrderItemInput, ReservationRefInput,
    RestaurantOrderError, add_restaurant_round_tx, open_restaurant_check_tx,
};
use pv_db::restaurant_services::{
    DEFAULT_PRECHECK_TIP_PERCENT, PrecheckBuildArgs, RestaurantServiceError,
    build_restaurant_precheck_snapshot, get_table_state, print_browser_precheck_tx,
    set_bill_requested_tx, set_pending_round_tx, site_has_active_escpos_printer,
};
use pv_db::restaurant_split::{
    CheckVersionView, RESTAURANT_REGROUP_MAX_ACCOUNTS, RegroupAccountTarget, RegroupChecksArgs,
    RegroupPlan, RestaurantSplitError, SplitEqualArgs, SplitSharedLineArgs,
    regroup_restaurant_checks_tx, split_restaurant_check_equal_tx, split_restaurant_shared_line_tx,
};
use pv_db::sales_create::CreateSaleError;
use pv_db::sales_read::{GetSaleRecordOutcome, get_sale_record, resolve_sale_result_ref};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, abort_critical_command_for_fallback, begin_critical_command_async,
    finish_critical_command_err_async, finish_critical_command_ok,
    try_abort_critical_command_for_fallback,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn default_tip_percent() -> f64 {
    DEFAULT_PRECHECK_TIP_PERCENT
}

fn default_true() -> bool {
    true
}

fn map_service_err(err: RestaurantServiceError) -> TrpcError {
    match err {
        RestaurantServiceError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        RestaurantServiceError::Conflict {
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
        RestaurantServiceError::FallbackEscpos => TrpcError::new(
            TrpcCode::InternalServerError,
            "ESC/POS printer requires Fastify fallback",
        ),
        RestaurantServiceError::Db(e) => TrpcError::from(e),
    }
}

pub(crate) fn map_split_err(err: RestaurantSplitError) -> TrpcError {
    match err {
        RestaurantSplitError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantSplitError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantSplitError::NotFound {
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
        RestaurantSplitError::Conflict {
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
        RestaurantSplitError::Kds(kds_err) => match kds_err {
            KdsError::BadRequest {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
            KdsError::Forbidden {
                error_code,
                message,
                details,
            } => {
                let mut e =
                    TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
                if let Some(d) = details {
                    e = e.with_details(d);
                }
                e
            }
            KdsError::NotFound {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
            KdsError::Conflict {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
            KdsError::Db(e) => TrpcError::from(e),
        },
        RestaurantSplitError::Db(e) => TrpcError::from(e),
    }
}

fn map_order_err(err: RestaurantOrderError) -> TrpcError {
    match err {
        RestaurantOrderError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantOrderError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantOrderError::NotFound {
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
        RestaurantOrderError::Conflict {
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
        RestaurantOrderError::Kds(kds_err) => match kds_err {
            KdsError::BadRequest {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
            KdsError::Forbidden {
                error_code,
                message,
                details,
            } => {
                let mut e =
                    TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
                if let Some(d) = details {
                    e = e.with_details(d);
                }
                e
            }
            KdsError::NotFound {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
            KdsError::Conflict {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
            KdsError::Db(e) => TrpcError::from(e),
        },
        RestaurantOrderError::CreateSale(ce) => match ce {
            CreateSaleError::CashSessionRequired => TrpcError::new(
                TrpcCode::BadRequest,
                "An open cash session is required at this site",
            )
            .with_error_code("CASH_SESSION_REQUIRED"),
            CreateSaleError::SequentialMissing { site_id } => TrpcError::new(
                TrpcCode::BadRequest,
                "No active sale sequential is configured for the active site",
            )
            .with_error_code("SALE_SEQUENTIAL_MISSING")
            .with_details(json!({ "siteId": site_id })),
            CreateSaleError::ProductInvalid { product_id } => {
                TrpcError::new(TrpcCode::BadRequest, "Product not found or inactive")
                    .with_error_code("SALE_PRODUCT_INVALID")
                    .with_details(json!({ "productId": product_id }))
            }
            CreateSaleError::UnitInvalid {
                product_id,
                unit_id,
            } => TrpcError::new(
                TrpcCode::BadRequest,
                "Unit not assigned to product or inactive",
            )
            .with_error_code("SALE_UNIT_INVALID")
            .with_details(json!({ "productId": product_id, "unitId": unit_id })),
            CreateSaleError::QuantityNonPositive => {
                TrpcError::new(TrpcCode::BadRequest, "Quantity must be positive")
                    .with_error_code("SALE_QUANTITY_INVALID")
            }
            CreateSaleError::QuantityNotWhole { product, .. } => TrpcError::new(
                TrpcCode::BadRequest,
                format!("Fractional quantity is not allowed for {product}"),
            )
            .with_error_code("SALE_QUANTITY_NOT_WHOLE"),
            CreateSaleError::QuantityBelowMinimum {
                product,
                fraction_minimum,
                ..
            } => TrpcError::new(
                TrpcCode::BadRequest,
                format!("Quantity for {product} is below the minimum ({fraction_minimum})"),
            )
            .with_error_code("SALE_QUANTITY_BELOW_MINIMUM"),
            CreateSaleError::QuantityNotAligned {
                product,
                fraction_step,
                ..
            } => TrpcError::new(
                TrpcCode::BadRequest,
                format!("Quantity for {product} must follow step {fraction_step}"),
            )
            .with_error_code("SALE_QUANTITY_NOT_ALIGNED"),
            CreateSaleError::InventoryValueChanged => TrpcError::new(
                TrpcCode::Conflict,
                "Inventory valuation changed concurrently; please retry",
            )
            .with_error_code("INVENTORY_VALUE_CHANGED"),
            other => TrpcError::new(TrpcCode::BadRequest, format!("{other:?}")),
        },
        RestaurantOrderError::FallbackToFastify => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        RestaurantOrderError::Db(e) => TrpcError::from(e),
    }
}

fn default_price_tier() -> i64 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenCheckInput {
    #[serde(default)]
    reservation: Option<ReservationRefInput>,
    table_id: String,
    guest_count: i64,
    #[serde(default = "default_price_tier")]
    price_tier: i64,
    #[serde(default)]
    check_label: Option<String>,
    #[serde(default)]
    round_label: Option<String>,
    #[serde(default)]
    diners: Vec<DinerInput>,
    items: Vec<OrderItemInput>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddRoundInput {
    table_id: String,
    check_id: String,
    expected_check_version: i64,
    #[serde(default)]
    round_label: Option<String>,
    #[serde(default)]
    diners: Vec<DinerInput>,
    items: Vec<OrderItemInput>,
}

fn validate_diners_and_items(
    diners: &[DinerInput],
    items: &[OrderItemInput],
    max_guest_count: Option<i64>,
) -> Result<(), TrpcError> {
    if items.is_empty() || items.len() > 200 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one item is required (max 200)",
        ));
    }
    if diners.len() > 200 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Too many diners (max 200)",
        ));
    }
    if let Some(gc) = max_guest_count
        && (diners.len() as i64) > gc
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Diner count cannot exceed the guest count",
        ));
    }
    let mut seen_clients: HashSet<&str> = HashSet::new();
    let mut seen_seats: HashSet<i64> = HashSet::new();
    for d in diners {
        let cid = d.client_id.trim();
        if cid.is_empty() || cid.len() > 80 || !seen_clients.insert(cid) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Diner ids must be unique and non-empty",
            ));
        }
        if let Some(ref lbl) = d.label {
            let t = lbl.trim();
            if t.is_empty() || t.len() > 80 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid diner label"));
            }
        }
        if let Some(sn) = d.seat_number {
            if !(1..=200).contains(&sn) || !seen_seats.insert(sn) {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Diner seat numbers must be unique and within 1..=200",
                ));
            }
            if let Some(gc) = max_guest_count
                && sn > gc
            {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Diner seats cannot exceed the guest count",
                ));
            }
        }
    }

    for item in items {
        if item.product_id.is_empty()
            || item.unit_id.is_empty()
            || !item.quantity.is_finite()
            || item.quantity <= 0.0
            || !item.unit_price.is_finite()
            || item.unit_price < 0.0
            || !matches!(
                item.course_key.as_str(),
                "starter" | "main" | "dessert" | "drink" | "other"
            )
            || item.modifiers.len() > 20
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid order item fields",
            ));
        }
        if let Some(ref dcid) = item.diner_client_id
            && !seen_clients.contains(dcid.trim())
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Order line references an unknown diner",
            ));
        }
        let mut seen_mod_names: HashSet<String> = HashSet::new();
        for m in &item.modifiers {
            let nm = m.name.trim();
            if nm.is_empty()
                || nm.len() > 80
                || !(1..=20).contains(&m.quantity)
                || !m.unit_price_delta.is_finite()
                || m.unit_price_delta < 0.0
                || m.unit_price_delta > 1_000_000_000.0
                || m.catalog_id.is_some() != m.catalog_version.is_some()
                || (m.group_id.is_some() && m.catalog_id.is_none())
                || m.catalog_id
                    .as_deref()
                    .is_some_and(|s| s.trim().is_empty() || s.len() > 128)
                || m.catalog_version.is_some_and(|v| v < 1)
                || !seen_mod_names.insert(nm.to_lowercase())
            {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid modifier fields or duplicate modifier names",
                ));
            }
        }
    }
    Ok(())
}

async fn require_dine_in_manager(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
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

async fn require_dine_in_staff(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetTableStateInput {
    table_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetBillRequestedInput {
    table_id: String,
    requested: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetPendingRoundInput {
    table_id: String,
    item_count: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetPrecheckInput {
    table_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    check_id: Option<String>,
    #[serde(default = "default_tip_percent")]
    tip_percent: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PrintPrecheckInput {
    table_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    check_id: Option<String>,
    #[serde(default = "default_tip_percent")]
    tip_percent: f64,
    #[serde(default = "default_true")]
    mark_bill_requested: bool,
}

pub async fn get_table_state_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.getTableState").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: GetTableStateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantServices.getTableState input: {err}"),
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
    if parsed.table_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "tableId is required")));
    }

    let site_id = ctx.site_id.clone();
    let table_id = parsed.table_id;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_table_state(conn, &tenant_id, site_id.as_deref(), &table_id))
            .map_err(map_service_err)?;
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

pub async fn set_bill_requested(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.setBillRequested").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: SetBillRequestedInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantServices.setBillRequested input: {err}"),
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
    if parsed.table_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "tableId is required")));
    }

    let site_id = ctx.site_id.clone();
    let table_id = parsed.table_id;
    let requested = parsed.requested;
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                set_bill_requested_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    site_id.as_deref(),
                    &user.id,
                    &table_id,
                    requested,
                )
            })
            .map_err(map_service_err)?;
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

pub async fn set_pending_round(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.setPendingRound").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: SetPendingRoundInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantServices.setPendingRound input: {err}"),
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
    if parsed.table_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "tableId is required")));
    }
    if !(0..=1000).contains(&parsed.item_count) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid itemCount",
        )
        .with_zod_field_error("itemCount", "Must be between 0 and 1000")));
    }

    let site_id = ctx.site_id.clone();
    let table_id = parsed.table_id;
    let item_count = parsed.item_count;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let pending = db
            .with_conn(|conn| {
                set_pending_round_tx(
                    conn,
                    &tenant_id,
                    site_id.as_deref(),
                    &user.id,
                    &table_id,
                    item_count,
                )
            })
            .map_err(map_service_err)?;
        Ok(ProcedureOutput::ok(json!({ "pending": pending })))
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

pub async fn get_precheck(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.getPrecheck").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: GetPrecheckInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantServices.getPrecheck input: {err}"),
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
    if parsed.table_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "tableId is required")));
    }
    if let Some(ref cid) = parsed.check_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "checkId must not be empty",
        )
        .with_zod_field_error("checkId", "checkId must not be empty")));
    }
    if !parsed.tip_percent.is_finite() || parsed.tip_percent < 0.0 || parsed.tip_percent > 100.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid tipPercent",
        )
        .with_zod_field_error("tipPercent", "Must be between 0 and 100")));
    }

    let site_id = ctx.site_id.clone();
    let table_id = parsed.table_id;
    let check_id = parsed.check_id;
    let tip_percent = parsed.tip_percent;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let args = PrecheckBuildArgs {
                    tenant_id: &tenant_id,
                    caller_site_id: site_id.as_deref(),
                    actor_id: &user.id,
                    table_id: &table_id,
                    check_id: check_id.as_deref(),
                    tip_percent,
                };
                build_restaurant_precheck_snapshot(conn, &args)
            })
            .map_err(map_service_err)?;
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

pub async fn print_precheck(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.printPrecheck").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.unwrap_or(Value::Null);
    let site_id = ctx.site_id.clone();

    // Check ESC/POS fallback before reserving idempotency state so fallback stays side-effect-free.
    let table_id_hint = raw_for_hash
        .get("tableId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(sid), Some(tid)) = (site_id.clone(), table_id_hint) {
        let db = state.db.clone();
        let tenant_check = tenant_id.clone();
        let has_escpos = tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| {
                site_has_active_escpos_printer(conn, &tenant_check, Some(&sid), &tid)
            })
        })
        .await;
        match has_escpos {
            Ok(Ok(true)) => return ProcedureOutcome::FallbackToFastify,
            Ok(Ok(false)) => {}
            Ok(Err(e)) => {
                return ProcedureOutcome::Handled(Err(TrpcError::from(e).for_command()));
            }
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                )));
            }
        }
    }

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.printPrecheck",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed = (|| -> Result<PrintPrecheckInput, TrpcError> {
        let parsed: PrintPrecheckInput = serde_json::from_value(raw_for_hash).map_err(|err| {
            TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.printPrecheck input: {err}"),
            )
        })?;
        if parsed.table_id.is_empty() {
            return Err(TrpcError::new(TrpcCode::BadRequest, "tableId is required")
                .with_zod_field_error("tableId", "tableId is required"));
        }
        if let Some(ref cid) = parsed.check_id
            && cid.is_empty()
        {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "checkId must not be empty")
                    .with_zod_field_error("checkId", "checkId must not be empty"),
            );
        }
        if !parsed.tip_percent.is_finite() || parsed.tip_percent < 0.0 || parsed.tip_percent > 100.0
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid tipPercent")
                .with_zod_field_error("tipPercent", "Must be between 0 and 100"));
        }
        Ok(parsed)
    })();
    let parsed = match parsed {
        Ok(p) => p,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "restaurantServices.printPrecheck",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let table_id = parsed.table_id;
    let check_id = parsed.check_id;
    let tip_percent = parsed.tip_percent;
    let mark_bill_requested = parsed.mark_bill_requested;
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.printPrecheck",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let build_args = PrecheckBuildArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &table_id,
            check_id: check_id.as_deref(),
            tip_percent,
        };
        let tx_res = db.with_conn(|conn| {
            print_browser_precheck_tx(
                conn,
                anchor.as_ref(),
                &build_args,
                mark_bill_requested,
                &cmd.envelope.operation_id,
                &idem_guard,
            )
        });
        match tx_res {
            Ok(result) => {
                let val = serde_json::to_value(&result).expect("PrintPrecheckResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantServices.printPrecheck",
                    &cmd,
                    &val,
                    &[],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(RestaurantServiceError::FallbackEscpos) => {
                match try_abort_critical_command_for_fallback(
                    &db,
                    &tenant_id,
                    "restaurantServices.printPrecheck",
                    &cmd,
                ) {
                    Ok(()) => ProcedureOutcome::FallbackToFastify,
                    Err(err) => ProcedureOutcome::Handled(Err(err)),
                }
            }
            Err(err) => {
                let trpc_err = map_service_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.printPrecheck",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SplitEqualInput {
    table_id: String,
    check_id: String,
    expected_check_version: i64,
    parts: i64,
}

pub async fn split_equal(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.splitEqual").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: SplitEqualInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.splitEqual input: {err}"),
            )));
        }
    };
    if parsed.table_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "tableId is required")));
    }
    if parsed.check_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "checkId is required",
        )
        .with_zod_field_error("checkId", "checkId is required")));
    }
    if parsed.expected_check_version < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid expectedCheckVersion",
        )
        .with_zod_field_error("expectedCheckVersion", "Must be >= 1")));
    }
    if !(2..=RESTAURANT_REGROUP_MAX_ACCOUNTS).contains(&parsed.parts) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid parts",
        )
        .with_zod_field_error("parts", "Must be between 2 and 100")));
    }

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.splitEqual",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.splitEqual",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let args = SplitEqualArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &parsed.table_id,
            check_id: &parsed.check_id,
            expected_check_version: parsed.expected_check_version,
            parts: parsed.parts as usize,
            operation_id: &cmd.envelope.operation_id,
        };
        match db.with_conn(|conn| {
            split_restaurant_check_equal_tx(conn, anchor.as_ref(), &args, &idem_guard)
        }) {
            Ok(result) => {
                let val =
                    serde_json::to_value(&result).expect("SplitChecksSummaryResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantServices.splitEqual",
                    &cmd,
                    &val,
                    &[],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => {
                let trpc_err = map_split_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.splitEqual",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SplitSharedLineInput {
    table_id: String,
    checks: Vec<CheckVersionView>,
    sale_item_id: String,
    target_check_ids: Vec<Option<String>>,
}

pub async fn split_shared_line(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.splitSharedLine").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: SplitSharedLineInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.splitSharedLine input: {err}"),
            )));
        }
    };
    if parsed.table_id.is_empty()
        || parsed.sale_item_id.is_empty()
        || parsed.checks.is_empty()
        || (parsed.checks.len() as i64) > RESTAURANT_REGROUP_MAX_ACCOUNTS
        || parsed
            .checks
            .iter()
            .any(|c| c.check_id.is_empty() || c.version < 1)
        || !(2..=10).contains(&parsed.target_check_ids.len())
        || parsed
            .target_check_ids
            .iter()
            .any(|id| id.as_deref().is_some_and(str::is_empty))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid restaurantServices.splitSharedLine input",
        )));
    }
    let mut seen_targets: HashSet<&str> = HashSet::new();
    for tid in parsed.target_check_ids.iter().flatten() {
        if !seen_targets.insert(tid.as_str()) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "A check can only receive one share of the same dish",
            )
            .with_zod_field_error(
                "targetCheckIds",
                "A check can only receive one share of the same dish",
            )));
        }
    }

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.splitSharedLine",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.splitSharedLine",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let args = SplitSharedLineArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &parsed.table_id,
            checks: &parsed.checks,
            sale_item_id: &parsed.sale_item_id,
            target_check_ids: &parsed.target_check_ids,
            operation_id: &cmd.envelope.operation_id,
        };
        match db.with_conn(|conn| {
            split_restaurant_shared_line_tx(conn, anchor.as_ref(), &args, &idem_guard)
        }) {
            Ok(result) => {
                let val =
                    serde_json::to_value(&result).expect("SplitChecksSummaryResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantServices.splitSharedLine",
                    &cmd,
                    &val,
                    &[],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => {
                let trpc_err = map_split_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.splitSharedLine",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRegroupAccount {
    check_id: Option<String>,
    sale_item_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum RawRegroupPlan {
    ByDiner,
    Accounts { accounts: Vec<RawRegroupAccount> },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegroupChecksInput {
    table_id: String,
    checks: Vec<CheckVersionView>,
    plan: RawRegroupPlan,
}

pub async fn regroup_checks(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_manager(state, ctx, "restaurantServices.regroupChecks").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: RegroupChecksInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.regroupChecks input: {err}"),
            )));
        }
    };
    if parsed.table_id.is_empty()
        || parsed.checks.is_empty()
        || (parsed.checks.len() as i64) > RESTAURANT_REGROUP_MAX_ACCOUNTS
        || parsed
            .checks
            .iter()
            .any(|c| c.check_id.is_empty() || c.version < 1)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid restaurantServices.regroupChecks input",
        )));
    }
    let plan = match parsed.plan {
        RawRegroupPlan::ByDiner => RegroupPlan::ByDiner,
        RawRegroupPlan::Accounts { accounts } => {
            if accounts.is_empty() || (accounts.len() as i64) > RESTAURANT_REGROUP_MAX_ACCOUNTS {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid plan.accounts",
                )));
            }
            let mut seen_cids: HashSet<&str> = HashSet::new();
            let mut targets = Vec::with_capacity(accounts.len());
            for acc in &accounts {
                if let Some(ref cid) = acc.check_id {
                    if cid.is_empty() {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "checkId must not be empty",
                        )));
                    }
                    if !seen_cids.insert(cid.as_str()) {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "A check can appear only once in the plan",
                        )));
                    }
                } else if acc.sale_item_ids.is_empty() {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "A new check needs at least one line",
                    )));
                }
                if acc.sale_item_ids.len() > 1000
                    || acc.sale_item_ids.iter().any(|id| id.is_empty())
                {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Invalid saleItemIds in regroup plan",
                    )));
                }
                targets.push(RegroupAccountTarget {
                    check_id: acc.check_id.clone(),
                    sale_item_ids: acc.sale_item_ids.clone(),
                });
            }
            RegroupPlan::Accounts(targets)
        }
    };

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.regroupChecks",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.regroupChecks",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let args = RegroupChecksArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &parsed.table_id,
            checks: &parsed.checks,
            plan: &plan,
            operation_id: &cmd.envelope.operation_id,
        };
        match db.with_conn(|conn| {
            regroup_restaurant_checks_tx(conn, anchor.as_ref(), &args, &idem_guard)
        }) {
            Ok(result) => {
                let val = serde_json::to_value(&result).expect("RegroupChecksResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantServices.regroupChecks",
                    &cmd,
                    &val,
                    &[],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => {
                let trpc_err = map_split_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.regroupChecks",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn open_check(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.openCheck").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: OpenCheckInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.openCheck input: {err}"),
            )));
        }
    };
    if parsed.table_id.is_empty()
        || !(1..=200).contains(&parsed.guest_count)
        || !matches!(parsed.price_tier, 1..=3)
        || parsed
            .check_label
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.trim().len() > 80)
        || parsed
            .round_label
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.trim().len() > 80)
        || parsed
            .reservation
            .as_ref()
            .is_some_and(|r| r.id.trim().is_empty() || r.expected_version < 1)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid restaurantServices.openCheck input",
        )));
    }
    if let Err(err) =
        validate_diners_and_items(&parsed.diners, &parsed.items, Some(parsed.guest_count))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.openCheck",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(cached)) => {
            let db = state.db.clone();
            let tid = tenant_id.clone();
            return match tokio::task::spawn_blocking(move || {
                db.with_conn(|conn| resolve_sale_result_ref(conn, &tid, cached))
            })
            .await
            {
                Ok(Ok(Some(resolved))) => {
                    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(resolved)))
                }
                Ok(Ok(None)) => ProcedureOutcome::FallbackToFastify,
                Ok(Err(err)) => ProcedureOutcome::Handled(Err(TrpcError::from(err))),
                Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                ))),
            };
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.openCheck",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let args = OpenCheckArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &parsed.table_id,
            guest_count: parsed.guest_count,
            price_tier: parsed.price_tier,
            check_label: parsed.check_label.as_deref(),
            round_label: parsed.round_label.as_deref(),
            reservation: parsed.reservation.as_ref(),
            diners: &parsed.diners,
            items: &parsed.items,
            operation_id: &cmd.envelope.operation_id,
        };
        match db
            .with_conn(|conn| open_restaurant_check_tx(conn, anchor.as_ref(), &args, &idem_guard))
        {
            Ok(outcome) => {
                let hydrated =
                    db.with_conn(|conn| get_sale_record(conn, &tenant_id, &outcome.sale_id));
                match hydrated {
                    Ok(GetSaleRecordOutcome::Found(record)) => {
                        let mut val = serde_json::to_value(record).expect("SaleRecord serializes");
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("change".to_string(), json!(0));
                            obj.insert("loyaltyPointsEarned".to_string(), json!(0));
                        }
                        finish_critical_command_ok(
                            &db,
                            &tenant_id,
                            "restaurantServices.openCheck",
                            &cmd,
                            &val,
                            &[],
                        );
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
                    }
                    _ => {
                        let err = TrpcError::new(
                            TrpcCode::InternalServerError,
                            "Failed to hydrate newly opened restaurant check",
                        );
                        crate::envelope::finish_critical_command_err(
                            &db,
                            &tenant_id,
                            "restaurantServices.openCheck",
                            &cmd,
                            &err,
                        );
                        ProcedureOutcome::Handled(Err(err))
                    }
                }
            }
            Err(RestaurantOrderError::FallbackToFastify) => {
                abort_critical_command_for_fallback(
                    &db,
                    &tenant_id,
                    "restaurantServices.openCheck",
                    &cmd,
                );
                ProcedureOutcome::FallbackToFastify
            }
            Err(err) => {
                let trpc_err = map_order_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.openCheck",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn add_round(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_staff(state, ctx, "restaurantServices.addRound").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: AddRoundInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantServices.addRound input: {err}"),
            )));
        }
    };
    if parsed.table_id.is_empty()
        || parsed.check_id.is_empty()
        || parsed.expected_check_version < 1
        || parsed
            .round_label
            .as_deref()
            .is_some_and(|s| s.trim().is_empty() || s.trim().len() > 80)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid restaurantServices.addRound input",
        )));
    }
    if let Err(err) = validate_diners_and_items(&parsed.diners, &parsed.items, None) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantServices.addRound",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantServices.addRound",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let args = AddRoundArgs {
            tenant_id: &tenant_id,
            caller_site_id: site_id.as_deref(),
            actor_id: &user.id,
            table_id: &parsed.table_id,
            check_id: &parsed.check_id,
            expected_check_version: parsed.expected_check_version,
            round_label: parsed.round_label.as_deref(),
            diners: &parsed.diners,
            items: &parsed.items,
            operation_id: &cmd.envelope.operation_id,
        };
        match db
            .with_conn(|conn| add_restaurant_round_tx(conn, anchor.as_ref(), &args, &idem_guard))
        {
            Ok(result) => {
                let val = serde_json::to_value(&result).expect("AddRoundResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantServices.addRound",
                    &cmd,
                    &val,
                    &[],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(RestaurantOrderError::FallbackToFastify) => {
                abort_critical_command_for_fallback(
                    &db,
                    &tenant_id,
                    "restaurantServices.addRound",
                    &cmd,
                );
                ProcedureOutcome::FallbackToFastify
            }
            Err(err) => {
                let trpc_err = map_order_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantServices.addRound",
                    &cmd,
                    &trpc_err,
                );
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
