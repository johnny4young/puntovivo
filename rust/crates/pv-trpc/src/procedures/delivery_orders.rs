//! Delivery fulfillment procedures (`deliveryOrders.{list,counts,get,saleOptions,create,createFromSale,advance}`).

use pv_db::delivery_orders::{
    AdvanceDeliveryArgs, CreateDeliveryArgs, CreateDeliveryFromSaleArgs, DELIVERY_STATUSES,
    DeliveryCommandMeta, DeliveryOrderError, ManualDeliveryItem, advance_delivery_tx,
    count_delivery_orders, create_delivery_from_sale_tx, create_delivery_tx, get_delivery_order,
    list_delivery_orders, list_delivery_sale_options,
};
use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn default_list_limit() -> i64 {
    50
}

fn map_err(err: DeliveryOrderError) -> TrpcError {
    match err {
        DeliveryOrderError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        DeliveryOrderError::Forbidden {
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
        DeliveryOrderError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        DeliveryOrderError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        DeliveryOrderError::Db(e) => TrpcError::from(e),
    }
}

async fn require_delivery_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    allow_cashier: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    let allowed = if allow_cashier {
        matches!(user.role.as_str(), "cashier" | "manager" | "admin")
    } else {
        matches!(user.role.as_str(), "manager" | "admin")
    };
    if !allowed {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            if allow_cashier {
                "Only cashiers, managers, and administrators can perform this action"
            } else {
                "Only administrators and managers can perform this action"
            },
        ));
    }
    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "delivery"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'delivery' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "delivery" })));
    }
    Ok((user_owned, tid))
}

fn validate_id(raw: &str, field: &str) -> Result<String, TrpcError> {
    let t = raw.trim();
    if t.is_empty() || js_string_len(t) > 128 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}"))
                .with_zod_field_error(field, "Must be between 1 and 128 characters"),
        );
    }
    Ok(t.to_string())
}

fn validate_money(value: f64, field: &str) -> Result<(), TrpcError> {
    if !value.is_finite()
        || !(0.0..=1_000_000_000.0).contains(&value)
        || (value * 100.0 - (value * 100.0).round()).abs() >= 0.00001
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Amount must have at most two decimals",
        )
        .with_zod_field_error(field, "Amount must have at most two decimals"));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorInput {
    accepted_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListInput {
    site_id: String,
    status: Option<String>,
    #[serde(default = "default_list_limit")]
    limit: i64,
    cursor: Option<CursorInput>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SiteInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetInput {
    site_id: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaleOptionsInput {
    site_id: String,
    #[serde(default)]
    search: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDeliveryItem {
    name: String,
    qty: f64,
    unit_price: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateInput {
    site_id: String,
    customer_id: Option<String>,
    customer_name: String,
    customer_phone: Option<String>,
    address: String,
    address_notes: Option<String>,
    courier_name: Option<String>,
    #[serde(default)]
    total_amount: f64,
    #[serde(default)]
    items: Vec<RawDeliveryItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateFromSaleInput {
    site_id: String,
    sale_id: String,
    customer_name: String,
    customer_phone: Option<String>,
    address: String,
    address_notes: Option<String>,
    courier_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceInput {
    site_id: String,
    id: String,
    expected_version: i64,
    to_status: String,
    courier_name: Option<String>,
    reason: Option<String>,
}

#[allow(clippy::type_complexity)]
fn validate_recipient_fields(
    customer_name: &str,
    customer_phone: Option<&str>,
    address: &str,
    address_notes: Option<&str>,
    courier_name: Option<&str>,
) -> Result<
    (
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
    ),
    TrpcError,
> {
    let cname = customer_name.trim().to_string();
    if cname.is_empty() || js_string_len(&cname) > 160 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid customerName")
            .with_zod_field_error("customerName", "Invalid customerName"));
    }
    let phone = match customer_phone {
        Some(p) => {
            let t = p.trim().to_string();
            if js_string_len(&t) > 40 {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid customerPhone",
                ));
            }
            Some(t)
        }
        None => None,
    };
    let addr = address.trim().to_string();
    if addr.is_empty() || js_string_len(&addr) > 500 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid address")
            .with_zod_field_error("address", "Invalid address"));
    }
    let notes = match address_notes {
        Some(n) => {
            let t = n.trim().to_string();
            if js_string_len(&t) > 500 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid addressNotes"));
            }
            Some(t)
        }
        None => None,
    };
    let courier = match courier_name {
        Some(c) => {
            let t = c.trim().to_string();
            if t.is_empty() || js_string_len(&t) > 120 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid courierName"));
            }
            Some(t)
        }
        None => None,
    };
    Ok((cname, phone, addr, notes, courier))
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_delivery_role(state, ctx, "deliveryOrders.list", false).await
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.list input: {e}"),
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
    let site_id = match validate_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Some(ref st) = parsed.status
        && !DELIVERY_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid status",
        )));
    }
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )));
    }
    let cursor = match parsed.cursor {
        Some(c) => {
            if c.accepted_at.is_empty() || js_string_len(&c.accepted_at) > 40 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid cursor.acceptedAt",
                )));
            }
            let cid = match validate_id(&c.id, "cursor.id") {
                Ok(v) => v,
                Err(err) => return ProcedureOutcome::Handled(Err(err)),
            };
            Some((c.accepted_at, cid))
        }
        None => None,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| {
                list_delivery_orders(
                    conn,
                    &tenant_id,
                    &site_id,
                    parsed.status.as_deref(),
                    cursor.as_ref().map(|(a, i)| (a.as_str(), i.as_str())),
                    parsed.limit,
                )
            })
            .map_err(map_err)?;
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

pub async fn counts(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_delivery_role(state, ctx, "deliveryOrders.counts", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: SiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.counts input: {e}"),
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
    let site_id = match validate_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let map = db
            .with_conn(|conn| count_delivery_orders(conn, &tenant_id, &site_id))
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(Value::Object(map)))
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

pub async fn get(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_delivery_role(state, ctx, "deliveryOrders.get", false).await
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: TargetInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.get input: {e}"),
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
    let site_id = match validate_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let id = match validate_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let detail = db
            .with_conn(|conn| get_delivery_order(conn, &tenant_id, &site_id, &id))
            .map_err(map_err)?;
        let val = serde_json::to_value(detail)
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

pub async fn sale_options(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_delivery_role(state, ctx, "deliveryOrders.saleOptions", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: SaleOptionsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.saleOptions input: {e}"),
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
    let site_id = match validate_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let search = parsed.search.trim().to_string();
    if js_string_len(&search) > 128 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "search exceeds maximum length",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_delivery_sale_options(conn, &tenant_id, &site_id, &search))
            .map_err(map_err)?;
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "deliveryOrders.create", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "deliveryOrders.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: CreateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.create input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "deliveryOrders.create",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Input is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let validated = (|| -> Result<_, TrpcError> {
        let site_id = validate_id(&parsed.site_id, "siteId")?;
        let customer_id = match parsed.customer_id {
            Some(c) => Some(validate_id(&c, "customerId")?),
            None => None,
        };
        let (cname, phone, addr, notes, courier) = validate_recipient_fields(
            &parsed.customer_name,
            parsed.customer_phone.as_deref(),
            &parsed.address,
            parsed.address_notes.as_deref(),
            parsed.courier_name.as_deref(),
        )?;
        validate_money(parsed.total_amount, "totalAmount")?;
        if parsed.items.len() > 200 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Too many delivery items",
            ));
        }
        let mut items = Vec::with_capacity(parsed.items.len());
        for it in parsed.items {
            let name = it.name.trim().to_string();
            if name.is_empty() || js_string_len(&name) > 200 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid item name"));
            }
            if !it.qty.is_finite()
                || it.qty <= 0.0
                || it.qty > 1_000_000.0
                || (it.qty * 1000.0 - (it.qty * 1000.0).round()).abs() >= 0.00001
            {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Quantity must have at most three decimals",
                ));
            }
            validate_money(it.unit_price, "unitPrice")?;
            items.push(ManualDeliveryItem {
                name,
                qty: it.qty,
                unit_price: it.unit_price,
            });
        }
        Ok((
            site_id,
            customer_id,
            cname,
            phone,
            addr,
            notes,
            courier,
            items,
        ))
    })();

    let (site_id, customer_id, cname, phone, addr, notes, courier, items) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let total_amount = parsed.total_amount;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = DeliveryCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "deliveryOrders.create"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                create_delivery_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &CreateDeliveryArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        customer_id: customer_id.as_deref(),
                        customer_name: &cname,
                        customer_phone: phone.as_deref(),
                        address: &addr,
                        address_notes: notes.as_deref(),
                        courier_name: courier.as_deref(),
                        total_amount,
                        items: &items,
                    },
                )
            })
            .map_err(map_err);
        match out {
            Ok(res_dto) => {
                let val = serde_json::to_value(&res_dto)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "deliveryOrders.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "delivery.create",
                        resource_type: "delivery_order",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "deliveryOrders.create", &cmd, &err);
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

pub async fn create_from_sale(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "deliveryOrders.createFromSale", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "deliveryOrders.createFromSale",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: CreateFromSaleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.createFromSale input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "deliveryOrders.createFromSale",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Input is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.createFromSale",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let validated = (|| -> Result<_, TrpcError> {
        let site_id = validate_id(&parsed.site_id, "siteId")?;
        let sale_id = validate_id(&parsed.sale_id, "saleId")?;
        let (cname, phone, addr, notes, courier) = validate_recipient_fields(
            &parsed.customer_name,
            parsed.customer_phone.as_deref(),
            &parsed.address,
            parsed.address_notes.as_deref(),
            parsed.courier_name.as_deref(),
        )?;
        Ok((site_id, sale_id, cname, phone, addr, notes, courier))
    })();
    let (site_id, sale_id, cname, phone, addr, notes, courier) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.createFromSale",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cashier_id = (user.role == "cashier").then_some(user.id.as_str());
        let out = db
            .with_immediate_tx(|tx| {
                let meta = DeliveryCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "deliveryOrders.createFromSale"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                create_delivery_from_sale_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &CreateDeliveryFromSaleArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        cashier_id,
                        sale_id: &sale_id,
                        customer_name: &cname,
                        customer_phone: phone.as_deref(),
                        address: &addr,
                        address_notes: notes.as_deref(),
                        courier_name: courier.as_deref(),
                    },
                )
            })
            .map_err(map_err);
        match out {
            Ok(res_dto) => {
                let val = serde_json::to_value(&res_dto)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "deliveryOrders.createFromSale",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "delivery.create",
                        resource_type: "delivery_order",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "deliveryOrders.createFromSale",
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

pub async fn advance(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "deliveryOrders.advance", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "deliveryOrders.advance",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: AdvanceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid deliveryOrders.advance input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "deliveryOrders.advance",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Input is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.advance",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let validated = (|| -> Result<_, TrpcError> {
        let site_id = validate_id(&parsed.site_id, "siteId")?;
        let id = validate_id(&parsed.id, "id")?;
        if parsed.expected_version < 1 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "expectedVersion must be >= 1",
            ));
        }
        if !DELIVERY_STATUSES.contains(&parsed.to_status.as_str()) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid toStatus"));
        }
        let courier = match parsed.courier_name {
            Some(c) => {
                let t = c.trim().to_string();
                if t.is_empty() || js_string_len(&t) > 120 {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid courierName"));
                }
                Some(t)
            }
            None => None,
        };
        let reason = match parsed.reason {
            Some(r) => {
                let t = r.trim().to_string();
                if t.is_empty() || js_string_len(&t) > 500 {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid reason"));
                }
                Some(t)
            }
            None => None,
        };
        if parsed.to_status == "cancelled" && reason.is_none() {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Cancellation reason is required")
                    .with_zod_field_error("reason", "Cancellation reason is required"),
            );
        }
        Ok((site_id, id, courier, reason))
    })();

    let (site_id, id, courier, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "deliveryOrders.advance",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let expected_version = parsed.expected_version;
    let to_status = parsed.to_status;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = DeliveryCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "deliveryOrders.advance"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                advance_delivery_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &AdvanceDeliveryArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        id: &id,
                        expected_version,
                        to_status: &to_status,
                        courier_name: courier.as_deref(),
                        reason: reason.as_deref(),
                    },
                )
            })
            .map_err(map_err);
        match out {
            Ok(res_dto) => {
                let val = serde_json::to_value(&res_dto)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "deliveryOrders.advance",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "delivery.transition",
                        resource_type: "delivery_order",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "deliveryOrders.advance", &cmd, &err);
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
