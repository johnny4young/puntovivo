//! Receipt template CRUD, variable-availability, and live preview procedures:
//! `receiptTemplates.{list,getById,create,update,delete,setDefault,duplicate,variableAvailability,renderPreview}`.

use pv_db::js_string_len;
use pv_db::locale::resolve_tenant_locale;
use pv_db::receipt_renderer::{ReceiptRenderLabels, render_receipt_preview};
use pv_db::receipt_templates::{
    RECEIPT_TEMPLATE_KINDS, ReceiptTemplateError, create_receipt_template_tx,
    delete_receipt_template_tx, duplicate_receipt_template_tx, get_receipt_template_by_id,
    list_receipt_templates, receipt_variable_availability, set_default_receipt_template_tx,
    update_receipt_template_tx, validate_receipt_layout,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

fn map_rt_err(err: ReceiptTemplateError) -> TrpcError {
    match err {
        ReceiptTemplateError::NotFound {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::NotFound, message)
            .with_error_code(error_code)
            .with_details(details),
        ReceiptTemplateError::BadRequest {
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
        ReceiptTemplateError::Db(e) => TrpcError::from(e),
    }
}

fn validate_name(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Name is required"));
    }
    if len > 100 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name cannot exceed 100 characters",
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListInput {
    kind: Option<String>,
    include_inactive: Option<bool>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateInput {
    kind: String,
    name: String,
    layout: Value,
    is_default: Option<bool>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateInput {
    id: String,
    name: Option<String>,
    layout: Option<Value>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDuplicateInput {
    id: String,
    name: Option<String>,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawListInput = match raw_input {
        None | Some(Value::Null) => RawListInput {
            kind: None,
            include_inactive: None,
            limit: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receiptTemplates.list input: {e}"),
                )));
            }
        },
    };
    if let Some(ref k) = parsed.kind
        && !RECEIPT_TEMPLATE_KINDS.contains(&k.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid template kind",
        )));
    }
    let limit = parsed.limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )));
    }

    let db = state.db.clone();
    let include_inactive = parsed.include_inactive.unwrap_or(false);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            list_receipt_templates(
                conn,
                &tenant_id,
                parsed.kind.as_deref(),
                include_inactive,
                limit,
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

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getById input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Template ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Template ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let item = db.with_conn(|conn| get_receipt_template_by_id(conn, &tenant_id, &parsed.id))?;
        let Some(item) = item else {
            return Err(
                TrpcError::new(TrpcCode::NotFound, "Receipt template not found")
                    .with_error_code("RECEIPT_TEMPLATE_NOT_FOUND")
                    .with_details(json!({ "templateId": parsed.id })),
            );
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "receiptTemplates.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawCreateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receiptTemplates.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid receiptTemplates.create input",
            )));
        }
    };
    if !RECEIPT_TEMPLATE_KINDS.contains(&parsed.kind.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid template kind",
        )));
    }
    let name = match validate_name(&parsed.name) {
        Ok(n) => n,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let paper_width = match validate_receipt_layout(&parsed.layout) {
        Ok(pw) => pw,
        Err(msg) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, msg)));
        }
    };

    let db = state.db.clone();
    let actor_id = user.id;
    let is_default = parsed.is_default.unwrap_or(false);
    let is_active = parsed.is_active.unwrap_or(true);
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                create_receipt_template_tx(
                    conn,
                    &tenant_id,
                    &parsed.kind,
                    &name,
                    &paper_width,
                    &parsed.layout,
                    is_default,
                    is_active,
                    &actor_id,
                )
            })
            .map_err(map_rt_err)?;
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "receiptTemplates.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawUpdateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receiptTemplates.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Template ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Template ID is required",
        )));
    }
    let name = match parsed.name {
        Some(ref raw) => match validate_name(raw) {
            Ok(n) => Some(n),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    let validated_layout: Option<(Value, String)> = match parsed.layout {
        Some(l) => match validate_receipt_layout(&l) {
            Ok(pw) => Some((l, pw)),
            Err(msg) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, msg)));
            }
        },
        None => None,
    };

    let db = state.db.clone();
    let actor_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let layout_arg = validated_layout.as_ref().map(|(l, pw)| (l, pw.as_str()));
                update_receipt_template_tx(
                    conn,
                    &tenant_id,
                    &parsed.id,
                    name.as_deref(),
                    layout_arg,
                    parsed.is_active,
                    &actor_id,
                )
            })
            .map_err(map_rt_err)?;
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

pub async fn delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receiptTemplates.delete input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Template ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Template ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let id = db
            .with_conn(|conn| delete_receipt_template_tx(conn, &tenant_id, &parsed.id))
            .map_err(map_rt_err)?;
        Ok(ProcedureOutput::ok(json!({ "id": id })))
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

pub async fn set_default(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.setDefault") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid setDefault input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Template ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Template ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| set_default_receipt_template_tx(conn, &tenant_id, &parsed.id))
            .map_err(map_rt_err)?;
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

pub async fn duplicate(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "receiptTemplates.duplicate") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawDuplicateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid duplicate input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Template ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Template ID is required",
        )));
    }
    let name = match parsed.name {
        Some(ref raw) => match validate_name(raw) {
            Ok(n) => Some(n),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };

    let db = state.db.clone();
    let actor_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                duplicate_receipt_template_tx(
                    conn,
                    &tenant_id,
                    &parsed.id,
                    name.as_deref(),
                    &actor_id,
                )
            })
            .map_err(map_rt_err)?;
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

pub async fn variable_availability(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.variableAvailability") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| receipt_variable_availability(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(out))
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
struct RenderPreviewInput {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    layout: Option<Value>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    labels: Option<ReceiptRenderLabels>,
}

fn validate_label_field(name: &str, value: &mut String, max_len: usize) -> Result<(), TrpcError> {
    let trimmed = value.trim().to_string();
    let len = trimmed.chars().count();
    if len == 0 || len > max_len {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid receipt label {name}: expected 1..={max_len} characters"),
        ));
    }
    *value = trimmed;
    Ok(())
}

fn validate_render_labels(labels: &mut ReceiptRenderLabels) -> Result<(), TrpcError> {
    validate_label_field("documentTitle", &mut labels.document_title, 100)?;
    validate_label_field("itemColumns.name", &mut labels.item_columns.name, 50)?;
    validate_label_field("itemColumns.qty", &mut labels.item_columns.qty, 50)?;
    validate_label_field(
        "itemColumns.unitPrice",
        &mut labels.item_columns.unit_price,
        50,
    )?;
    validate_label_field(
        "itemColumns.taxPercent",
        &mut labels.item_columns.tax_percent,
        50,
    )?;
    validate_label_field(
        "itemColumns.discount",
        &mut labels.item_columns.discount,
        50,
    )?;
    validate_label_field("itemColumns.total", &mut labels.item_columns.total, 50)?;
    validate_label_field(
        "totalsLines.subtotal",
        &mut labels.totals_lines.subtotal,
        50,
    )?;
    validate_label_field(
        "totalsLines.discount",
        &mut labels.totals_lines.discount,
        50,
    )?;
    validate_label_field(
        "totalsLines.taxTotal",
        &mut labels.totals_lines.tax_total,
        50,
    )?;
    validate_label_field("totalsLines.taxIva", &mut labels.totals_lines.tax_iva, 50)?;
    validate_label_field("totalsLines.taxInc", &mut labels.totals_lines.tax_inc, 50)?;
    validate_label_field("totalsLines.tip", &mut labels.totals_lines.tip, 50)?;
    validate_label_field(
        "totalsLines.serviceCharge",
        &mut labels.totals_lines.service_charge,
        50,
    )?;
    validate_label_field(
        "totalsLines.grandTotal",
        &mut labels.totals_lines.grand_total,
        50,
    )?;
    validate_label_field("tendersTable.method", &mut labels.tenders_table.method, 50)?;
    validate_label_field(
        "tendersTable.reference",
        &mut labels.tenders_table.reference,
        50,
    )?;
    validate_label_field("tendersTable.amount", &mut labels.tenders_table.amount, 50)?;
    if let Some(ref mut received) = labels.tenders_table.received {
        validate_label_field("tendersTable.received", received, 50)?;
    }
    validate_label_field("tendersTable.change", &mut labels.tenders_table.change, 50)?;
    validate_label_field("tendersTable.points", &mut labels.tenders_table.points, 50)?;
    validate_label_field(
        "tendersTable.methods.cash",
        &mut labels.tenders_table.methods.cash,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.card",
        &mut labels.tenders_table.methods.card,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.transfer",
        &mut labels.tenders_table.methods.transfer,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.credit",
        &mut labels.tenders_table.methods.credit,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.loyalty",
        &mut labels.tenders_table.methods.loyalty,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.storeCredit",
        &mut labels.tenders_table.methods.store_credit,
        50,
    )?;
    validate_label_field(
        "tendersTable.methods.other",
        &mut labels.tenders_table.methods.other,
        50,
    )?;
    Ok(())
}

pub async fn render_preview(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "receiptTemplates.renderPreview") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let mut parsed: RenderPreviewInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid renderPreview input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "renderPreview requires either an inline layout or a template id",
            )));
        }
    };
    if let Some(ref k) = parsed.kind
        && !RECEIPT_TEMPLATE_KINDS.contains(&k.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid template kind",
        )));
    }
    if let Some(ref layout) = parsed.layout
        && let Err(msg) = validate_receipt_layout(layout)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, msg)));
    }
    if let Some(ref mut labels) = parsed.labels
        && let Err(err) = validate_render_labels(labels)
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let (layout, kind) = if let Some(inline_layout) = parsed.layout {
            (
                inline_layout,
                parsed.kind.unwrap_or_else(|| "sale".to_string()),
            )
        } else {
            let Some(ref tid) = parsed.id else {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "renderPreview requires either an inline layout or a template id",
                ));
            };
            if tid.is_empty() {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "renderPreview requires either an inline layout or a template id",
                ));
            }
            let persisted = db
                .with_conn(|conn| get_receipt_template_by_id(conn, &tenant_id, tid))?
                .ok_or_else(|| {
                    TrpcError::new(TrpcCode::NotFound, "Receipt template not found")
                        .with_error_code("RECEIPT_TEMPLATE_NOT_FOUND")
                        .with_details(json!({ "templateId": tid }))
                })?;
            (persisted.layout, parsed.kind.unwrap_or(persisted.kind))
        };

        let locale = db.with_conn(|conn| resolve_tenant_locale(conn, &tenant_id))?;
        let labels = parsed.labels.unwrap_or_default();
        let rendered = render_receipt_preview(&layout, &kind, &locale, &labels);
        Ok(ProcedureOutput::ok(json!({
            "kind": kind,
            "html": rendered.html,
            "escposByteLength": rendered.escpos.len(),
        })))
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
