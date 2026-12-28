//! Purchasing and order read procedures (`purchases.{list,getById}`, `orders.{list,getById}`).

use pv_db::purchasing::{
    ListOrdersInput, ListPurchasesInput, get_order_record, get_purchase_record, list_orders,
    list_purchases,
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

#[derive(Debug, Deserialize)]
struct RawIdInput {
    id: String,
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
// purchases.{list,getById}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListPurchasesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    provider_id: Option<String>,
    status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn purchases_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListPurchasesInput = match raw_input {
        None | Some(Value::Null) => RawListPurchasesInput {
            page: 1,
            per_page: 50,
            provider_id: None,
            status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid purchases.list input: {err}"),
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
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "draft" | "completed" | "partial_returned" | "returned" | "voided"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid purchase status",
        )
        .with_zod_field_error("status", "Invalid purchase status")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListPurchasesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        provider_id: parsed.provider_id,
        status: parsed.status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_purchases(conn, &tenant_id, paired_site_id.as_deref(), &input)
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

pub async fn purchases_get_by_id(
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
                    format!("Invalid purchases.getById input: {err}"),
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

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let record = db
            .with_conn(|conn| get_purchase_record(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Purchase not found"))?;
        if let Some(ref psid) = paired_site_id
            && record.site_id != *psid
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This terminal is paired to a different site and cannot operate on the requested site",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let val = serde_json::to_value(record)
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
// orders.{list,getById}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListOrdersInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    provider_id: Option<String>,
    status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn orders_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListOrdersInput = match raw_input {
        None | Some(Value::Null) => RawListOrdersInput {
            page: 1,
            per_page: 50,
            provider_id: None,
            status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid orders.list input: {err}"),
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
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "draft" | "submitted" | "partial_received" | "received" | "voided"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid order status",
        )
        .with_zod_field_error("status", "Invalid order status")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "orders.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListOrdersInput {
        page: parsed.page,
        per_page: parsed.per_page,
        provider_id: parsed.provider_id,
        status: parsed.status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| list_orders(conn, &tenant_id, paired_site_id.as_deref(), &input))?;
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

pub async fn orders_get_by_id(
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
                    format!("Invalid orders.getById input: {err}"),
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

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "orders.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let record = db
            .with_conn(|conn| get_order_record(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Order not found"))?;
        if let Some(ref psid) = paired_site_id
            && record.site_id != *psid
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This terminal is paired to a different site and cannot operate on the requested site",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let val = serde_json::to_value(record)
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
