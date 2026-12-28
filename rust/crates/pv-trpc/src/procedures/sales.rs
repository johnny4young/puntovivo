//! Sales read procedures: `sales.list`, `sales.summary`, `sales.findByReceipt`.

use pv_db::sales::{ListSalesInput, find_sale_by_receipt, get_sales_summary, list_sales};
use pv_db::sales_read::{
    DraftAccessError, GetSaleRecordOutcome, check_can_view_sale_draft, get_sale_record,
    site_of_sale,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListSalesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    customer_id: Option<String>,
    status: Option<String>,
    payment_status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFindByReceiptInput {
    code: String,
}

pub async fn summary(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.summary", None) {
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
        let out =
            db.with_conn(|conn| get_sales_summary(conn, &tenant_id, paired_site_id.as_deref()))?;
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

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListSalesInput = match raw_input {
        None | Some(Value::Null) => RawListSalesInput {
            page: 1,
            per_page: 50,
            customer_id: None,
            status: None,
            payment_status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sales list input: {err}"),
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
    if let Some(ref s) = parsed.status
        && !matches!(s.as_str(), "draft" | "completed" | "cancelled" | "voided")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid sale status",
        )
        .with_zod_field_error("status", "Invalid sale status")));
    }
    if let Some(ref ps) = parsed.payment_status
        && !matches!(
            ps.as_str(),
            "pending" | "paid" | "partial" | "partially_refunded" | "refunded"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid payment status",
        )
        .with_zod_field_error("paymentStatus", "Invalid payment status")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListSalesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        customer_id: parsed.customer_id,
        status: parsed.status,
        payment_status: parsed.payment_status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_sales(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                paired_site_id.as_deref(),
                &input,
            )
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

pub async fn find_by_receipt(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawFindByReceiptInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receipt code input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "code is required",
            )
            .with_zod_field_error("code", "code is required")));
        }
    };
    let code = parsed.code.trim().to_string();
    let len = code.chars().count();
    if !(1..=512).contains(&len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "code must be between 1 and 512 characters",
        )
        .with_zod_field_error("code", "code must be between 1 and 512 characters")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.findByReceipt", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let found = db.with_conn(|conn| find_sale_by_receipt(conn, &tenant_id, &code))?;
        let Some(row) = found else {
            return Ok(ProcedureOutput::ok(Value::Null));
        };
        if let Some(ref paired) = paired_site_id
            && row.site_id.as_deref() != Some(paired.as_str())
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This paired terminal is confined to its assigned site",
            )
            .with_error_code("DEVICE_SITE_CONFINEMENT"));
        }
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGetSaleInput {
    id: String,
}

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawGetSaleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sale id input: {err}"),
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

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let sale_id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();
    let active_site_id = ctx.site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let outcome = db.with_conn(|conn| -> Result<Option<ProcedureOutput>, TrpcError> {
            if let Some(ref paired) = paired_site_id
                && let Some(record_site) = site_of_sale(conn, &tenant_id, &sale_id)?
                && record_site != *paired
            {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "This paired terminal is confined to its assigned site",
                )
                .with_error_code("DEVICE_SITE_CONFINEMENT"));
            }

            match get_sale_record(conn, &tenant_id, &sale_id)? {
                GetSaleRecordOutcome::NotFound => {
                    Err(TrpcError::new(TrpcCode::NotFound, "Sale not found")
                        .with_error_code("SALE_NOT_FOUND"))
                }
                GetSaleRecordOutcome::FallbackToFastify => Ok(None),
                GetSaleRecordOutcome::Found(sale) => {
                    if let Err(err) = check_can_view_sale_draft(
                        conn,
                        &tenant_id,
                        active_site_id.as_deref(),
                        &user.id,
                        &user.role,
                        &sale,
                    ) {
                        let msg = match err {
                            DraftAccessError::ViewerForbidden => {
                                "Only cashiers, managers, and administrators can view sale drafts"
                            }
                            DraftAccessError::CashierNotOwner => {
                                "You do not have permission to view this sale draft"
                            }
                        };
                        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
                    }
                    let val = serde_json::to_value(*sale).map_err(|e| {
                        TrpcError::new(TrpcCode::InternalServerError, e.to_string())
                    })?;
                    Ok(Some(ProcedureOutput::ok(val)))
                }
            }
        });

        match outcome {
            Ok(Some(out)) => ProcedureOutcome::Handled(Ok(out)),
            Ok(None) => ProcedureOutcome::FallbackToFastify,
            Err(err) => ProcedureOutcome::Handled(Err(err)),
        }
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
