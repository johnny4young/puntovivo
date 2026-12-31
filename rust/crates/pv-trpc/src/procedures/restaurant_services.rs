//! Restaurant dining-room service procedures:
//! `restaurantServices.{getTableState,setBillRequested,setPendingRound,getPrecheck,printPrecheck}`.

use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::restaurant_services::{
    DEFAULT_PRECHECK_TIP_PERCENT, PrecheckBuildArgs, RestaurantServiceError,
    build_restaurant_precheck_snapshot, get_table_state, print_browser_precheck_tx,
    set_bill_requested_tx, set_pending_round_tx, site_has_active_escpos_printer,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err_async,
    finish_critical_command_ok, try_abort_critical_command_for_fallback,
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
