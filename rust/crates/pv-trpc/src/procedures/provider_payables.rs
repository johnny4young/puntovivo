//! Supplier accounts payable procedures (`providerPayables.*`):
//! - `overview`, `availablePurchases`
//! - `createInvoice`, `createOpeningBalance`, `recordPayment`, `recordCredit`

use std::collections::HashSet;

use pv_db::ensure_tenant_site;
use pv_db::idempotency::mark_operation_completed;
use pv_db::provider_payables::{
    AvailableProviderPurchasesInput, CreateOpeningBalanceArgs, CreateProviderInvoiceArgs,
    PayableAllocationInput, ProviderInvoiceLineInput, ProviderPayableError,
    RecordProviderCreditArgs, RecordProviderPaymentArgs, create_provider_invoice_tx,
    create_provider_opening_balance_tx, get_provider_payable_overview, is_valid_calendar_day,
    list_available_provider_purchases, record_provider_credit_tx, record_provider_payment_tx,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{CriticalCommandGate, begin_critical_command, finish_critical_command_err};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

fn map_payable_err(err: ProviderPayableError) -> TrpcError {
    match err {
        ProviderPayableError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        ProviderPayableError::BadRequest {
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
        ProviderPayableError::Conflict {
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
        ProviderPayableError::Internal {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::InternalServerError, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        ProviderPayableError::Db(e) => TrpcError::from(e),
    }
}

fn is_two_decimal_money(value: f64) -> bool {
    if !value.is_finite() {
        return false;
    }
    let scaled = value * 100.0;
    (scaled - scaled.round()).abs() <= 1e-6
}

fn validate_positive_payable_amount(field: &str, value: f64) -> Result<(), TrpcError> {
    if !value.is_finite() || value < 0.01 || !is_two_decimal_money(value) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Amount must be a positive monetary value",
        )
        .with_zod_field_error(
            field,
            "Amount must be at least 0.01 with at most 2 decimals",
        ));
    }
    Ok(())
}

fn validate_non_negative_payable_amount(field: &str, value: f64) -> Result<(), TrpcError> {
    if !value.is_finite() || value < 0.0 || !is_two_decimal_money(value) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Amount must be a non-negative monetary value",
        )
        .with_zod_field_error(field, "Amount must be non-negative with at most 2 decimals"));
    }
    Ok(())
}

fn validate_calendar_day(field: &str, value: &str) -> Result<(), TrpcError> {
    if !is_valid_calendar_day(value) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Expected a valid YYYY-MM-DD calendar day",
        )
        .with_zod_field_error(field, "Expected a valid YYYY-MM-DD calendar day"));
    }
    Ok(())
}

// ============================================================================
// providerPayables.overview
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawOverviewInput {
    provider_id: String,
}

pub async fn overview(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawOverviewInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providerPayables.overview input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "providerId is required",
            )
            .with_zod_field_error("providerId", "providerId is required")));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "providerPayables.overview") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let provider_id = parsed.provider_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_provider_payable_overview(conn, &tenant_id, &provider_id))
            .map_err(map_payable_err)?;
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
// providerPayables.availablePurchases
// ============================================================================

fn default_avail_page() -> i64 {
    1
}

fn default_avail_per_page() -> i64 {
    25
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawAvailablePurchasesInput {
    provider_id: String,
    site_id: Option<String>,
    #[serde(default)]
    search: String,
    #[serde(default = "default_avail_page")]
    page: i64,
    #[serde(default = "default_avail_per_page")]
    per_page: i64,
}

pub async fn available_purchases(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawAvailablePurchasesInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providerPayables.availablePurchases input: {err}"),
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
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }
    let search = parsed.search.trim().to_string();
    if search.chars().count() > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "search must be at most 80 characters",
        )
        .with_zod_field_error("search", "search must be at most 80 characters")));
    }
    if !(1..=1_000_000).contains(&parsed.page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "page must be between 1 and 1000000",
        )
        .with_zod_field_error("page", "page must be between 1 and 1000000")));
    }
    if !(1..=100).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "perPage must be between 1 and 100",
        )
        .with_zod_field_error("perPage", "perPage must be between 1 and 100")));
    }

    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "providerPayables.availablePurchases") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let input = AvailableProviderPurchasesInput {
        provider_id: parsed.provider_id,
        site_id: parsed.site_id,
        search,
        page: parsed.page,
        per_page: parsed.per_page,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = input.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            list_available_provider_purchases(conn, &tenant_id, &input).map_err(map_payable_err)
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
// providerPayables.createInvoice
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawInvoiceLineInput {
    product_id: String,
    quantity: f64,
    unit_cost: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreateInvoiceInput {
    provider_id: String,
    purchase_id: Option<String>,
    purchase_ids: Option<Vec<String>>,
    lines: Option<Vec<RawInvoiceLineInput>>,
    document_number: String,
    issued_at: String,
    due_at: String,
    amount: f64,
    tax_amount: Option<f64>,
    notes: Option<String>,
}

pub async fn create_invoice(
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
    let parsed: RawCreateInvoiceInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid providerPayables.createInvoice input: {err}"),
            )));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }
    if let Some(ref pid) = parsed.purchase_id
        && pid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "purchaseId cannot be empty",
        )
        .with_zod_field_error("purchaseId", "purchaseId cannot be empty")));
    }
    if let Some(ref pids) = parsed.purchase_ids
        && (pids.is_empty() || pids.len() > 50 || pids.iter().any(|s| s.is_empty()))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "purchaseIds must contain between 1 and 50 non-empty IDs",
        )
        .with_zod_field_error(
            "purchaseIds",
            "purchaseIds must contain between 1 and 50 non-empty IDs",
        )));
    }
    let document_number = parsed.document_number.trim().to_string();
    if document_number.is_empty() || document_number.chars().count() > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "documentNumber must be between 1 and 80 characters",
        )
        .with_zod_field_error(
            "documentNumber",
            "documentNumber must be between 1 and 80 characters",
        )));
    }
    if let Err(e) = validate_calendar_day("issuedAt", &parsed.issued_at) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if let Err(e) = validate_calendar_day("dueAt", &parsed.due_at) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if parsed.due_at < parsed.issued_at {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Due date cannot be before issue date",
        )
        .with_zod_field_error("dueAt", "Due date cannot be before issue date")));
    }
    if let Err(e) = validate_positive_payable_amount("amount", parsed.amount) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if let Some(tax) = parsed.tax_amount {
        if let Err(e) = validate_non_negative_payable_amount("taxAmount", tax) {
            return ProcedureOutcome::Handled(Err(e));
        }
        if tax > parsed.amount {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Tax amount cannot exceed the invoice amount",
            )
            .with_zod_field_error("taxAmount", "Tax amount cannot exceed the invoice amount")));
        }
    }
    let notes = parsed
        .notes
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref n) = notes
        && n.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "notes must be at most 500 characters",
        )
        .with_zod_field_error("notes", "notes must be at most 500 characters")));
    }

    let lines: Option<Vec<ProviderInvoiceLineInput>> = match parsed.lines {
        None => None,
        Some(raw_lines) => {
            if raw_lines.is_empty() || raw_lines.len() > 200 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "lines must contain between 1 and 200 items",
                )
                .with_zod_field_error("lines", "lines must contain between 1 and 200 items")));
            }
            let mut out = Vec::with_capacity(raw_lines.len());
            for line in raw_lines {
                if line.product_id.is_empty()
                    || !line.quantity.is_finite()
                    || line.quantity <= 0.0
                    || !line.unit_cost.is_finite()
                    || line.unit_cost < 0.0
                {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Invalid invoice line item",
                    )
                    .with_zod_field_error("lines", "Invalid invoice line item")));
                }
                out.push(ProviderInvoiceLineInput {
                    product_id: line.product_id,
                    quantity: line.quantity,
                    unit_cost: line.unit_cost,
                });
            }
            Some(out)
        }
    };

    let has_lines = lines.as_ref().is_some_and(|l| !l.is_empty());
    let purchase_ids_len = parsed.purchase_ids.as_ref().map(|v| v.len()).unwrap_or(0);
    if purchase_ids_len > 1 && !has_lines {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice lines are required when consolidating several purchases",
        )
        .with_zod_field_error(
            "lines",
            "Invoice lines are required when consolidating several purchases",
        )));
    }
    if has_lines && parsed.purchase_id.is_none() && purchase_ids_len == 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice lines require at least one linked purchase",
        )
        .with_zod_field_error(
            "lines",
            "Invoice lines require at least one linked purchase",
        )));
    }
    if let (Some(pid), Some(pids)) = (parsed.purchase_id.as_ref(), parsed.purchase_ids.as_ref())
        && !pids.is_empty()
        && !pids.contains(pid)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "purchaseId and purchaseIds disagree: include purchaseId in purchaseIds or drop one of them",
        )
        .with_zod_field_error(
            "purchaseIds",
            "purchaseId and purchaseIds disagree: include purchaseId in purchaseIds or drop one of them",
        )));
    }

    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "providerPayables.createInvoice") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let purchase_id = parsed.purchase_id;
    let purchase_ids = parsed.purchase_ids;
    let issued_at = parsed.issued_at;
    let due_at = parsed.due_at;
    let amount = parsed.amount;
    let tax_amount = parsed.tax_amount;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "providerPayables.createInvoice",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                create_provider_invoice_tx(
                    conn,
                    &CreateProviderInvoiceArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        site_id: ctx_clone.site_id.as_deref(),
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        provider_id: &provider_id,
                        purchase_id: purchase_id.as_deref(),
                        purchase_ids: purchase_ids.as_deref(),
                        lines: lines.as_deref(),
                        document_number: &document_number,
                        issued_at: &issued_at,
                        due_at: &due_at,
                        amount,
                        tax_amount,
                        notes: notes.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_payable_err);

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
                    "providerPayables.createInvoice",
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
// providerPayables.createOpeningBalance
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreateOpeningBalanceInput {
    provider_id: String,
    as_of: String,
    due_at: String,
    amount: f64,
    note: String,
}

pub async fn create_opening_balance(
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
    let parsed: RawCreateOpeningBalanceInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid providerPayables.createOpeningBalance input: {err}"),
            )));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }
    if let Err(e) = validate_calendar_day("asOf", &parsed.as_of) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if let Err(e) = validate_calendar_day("dueAt", &parsed.due_at) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if parsed.due_at < parsed.as_of {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Due date cannot be before opening date",
        )
        .with_zod_field_error("dueAt", "Due date cannot be before opening date")));
    }
    if let Err(e) = validate_positive_payable_amount("amount", parsed.amount) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let note = parsed.note.trim().to_string();
    if note.is_empty() || note.chars().count() > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "note must be between 1 and 500 characters",
        )
        .with_zod_field_error("note", "note must be between 1 and 500 characters")));
    }

    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "providerPayables.createOpeningBalance") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let as_of = parsed.as_of;
    let due_at = parsed.due_at;
    let amount = parsed.amount;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "providerPayables.createOpeningBalance",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                create_provider_opening_balance_tx(
                    conn,
                    &CreateOpeningBalanceArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        site_id: ctx_clone.site_id.as_deref(),
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        provider_id: &provider_id,
                        as_of: &as_of,
                        due_at: &due_at,
                        amount,
                        note: &note,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_payable_err);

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
                    "providerPayables.createOpeningBalance",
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
// Shared allocation parser + recordPayment + recordCredit
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawAllocationInput {
    invoice_id: String,
    amount: f64,
}

fn validate_allocations(
    raw: Vec<RawAllocationInput>,
) -> Result<Vec<PayableAllocationInput>, TrpcError> {
    if raw.is_empty() || raw.len() > 100 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one invoice allocation is required",
        )
        .with_zod_field_error(
            "allocations",
            "allocations must contain between 1 and 100 items",
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for alloc in raw {
        if alloc.invoice_id.is_empty() {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "invoiceId is required")
                    .with_zod_field_error("allocations", "invoiceId is required"),
            );
        }
        validate_positive_payable_amount("allocations", alloc.amount)?;
        if !seen.insert(alloc.invoice_id.clone()) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invoice allocations must be unique")
                    .with_zod_field_error("allocations", "Invoice allocations must be unique"),
            );
        }
        out.push(PayableAllocationInput {
            invoice_id: alloc.invoice_id,
            amount: alloc.amount,
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRecordPaymentInput {
    provider_id: String,
    amount: f64,
    method: String,
    reference: Option<String>,
    paid_at: String,
    notes: Option<String>,
    allocations: Vec<RawAllocationInput>,
}

pub async fn record_payment(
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
    let parsed: RawRecordPaymentInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid providerPayables.recordPayment input: {err}"),
            )));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }
    if let Err(e) = validate_positive_payable_amount("amount", parsed.amount) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if !matches!(
        parsed.method.as_str(),
        "cash" | "card" | "transfer" | "other"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid payment method",
        )
        .with_zod_field_error("method", "Invalid payment method")));
    }
    if let Err(e) = validate_calendar_day("paidAt", &parsed.paid_at) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let reference = parsed
        .reference
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref r) = reference
        && r.chars().count() > 120
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "reference must be at most 120 characters",
        )
        .with_zod_field_error("reference", "reference must be at most 120 characters")));
    }
    let notes = parsed
        .notes
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref n) = notes
        && n.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "notes must be at most 500 characters",
        )
        .with_zod_field_error("notes", "notes must be at most 500 characters")));
    }
    let allocations = match validate_allocations(parsed.allocations) {
        Ok(a) => a,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "providerPayables.recordPayment") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let amount = parsed.amount;
    let method = parsed.method;
    let paid_at = parsed.paid_at;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "providerPayables.recordPayment",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                record_provider_payment_tx(
                    conn,
                    &RecordProviderPaymentArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        site_id: ctx_clone.site_id.as_deref(),
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        provider_id: &provider_id,
                        amount,
                        method: &method,
                        reference: reference.as_deref(),
                        paid_at: &paid_at,
                        notes: notes.as_deref(),
                        allocations: &allocations,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_payable_err);

        match tx_res {
            Ok(recorded) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(recorded)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "providerPayables.recordPayment",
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRecordCreditInput {
    provider_id: String,
    amount: f64,
    document_number: String,
    credited_at: String,
    reason: String,
    allocations: Vec<RawAllocationInput>,
}

pub async fn record_credit(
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
    let parsed: RawRecordCreditInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid providerPayables.recordCredit input: {err}"),
            )));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "providerId is required",
        )
        .with_zod_field_error("providerId", "providerId is required")));
    }
    if let Err(e) = validate_positive_payable_amount("amount", parsed.amount) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let document_number = parsed.document_number.trim().to_string();
    if document_number.is_empty() || document_number.chars().count() > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "documentNumber must be between 1 and 80 characters",
        )
        .with_zod_field_error(
            "documentNumber",
            "documentNumber must be between 1 and 80 characters",
        )));
    }
    if let Err(e) = validate_calendar_day("creditedAt", &parsed.credited_at) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let reason = parsed.reason.trim().to_string();
    if reason.is_empty() || reason.chars().count() > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "reason must be between 1 and 500 characters",
        )
        .with_zod_field_error("reason", "reason must be between 1 and 500 characters")));
    }
    let allocations = match validate_allocations(parsed.allocations) {
        Ok(a) => a,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "providerPayables.recordCredit") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let amount = parsed.amount;
    let credited_at = parsed.credited_at;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "providerPayables.recordCredit",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                record_provider_credit_tx(
                    conn,
                    &RecordProviderCreditArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        site_id: ctx_clone.site_id.as_deref(),
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        provider_id: &provider_id,
                        amount,
                        document_number: &document_number,
                        credited_at: &credited_at,
                        reason: &reason,
                        allocations: &allocations,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_payable_err);

        match tx_res {
            Ok(recorded) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(recorded)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "providerPayables.recordCredit",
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
