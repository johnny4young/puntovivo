//! Site transfer destination procedures (`transferDestinations.{list,set,reorder,remove,forCharge}`).

use pv_db::js_string_len;
use pv_db::transfer_destinations::{
    LIMIT_ACCOUNT, LIMIT_BANK_NAME, LIMIT_HOLDER_ID, LIMIT_HOLDER_NAME, LIMIT_LABEL,
    LIMIT_QR_PAYLOAD, MAX_SITE_TRANSFER_DESTINATIONS, SetTransferDestinationArgs,
    TransferDestinationError, list_charge_transfer_destinations, list_site_transfer_destinations,
    remove_site_transfer_destination_tx, reorder_site_transfer_destinations_tx,
    set_site_transfer_destination_tx,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const KINDS: &[&str] = &["bre_b", "nequi", "daviplata", "bank_account"];
const ACCOUNT_TYPES: &[&str] = &["savings", "checking"];
const QR_LOCALES: &[&str] = &["es", "en"];

fn default_locale() -> String {
    "es".to_string()
}

fn validate_id(value: &str, field: &str) -> Result<(), TrpcError> {
    if value.is_empty() || js_string_len(value) > 64 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}"))
                .with_zod_field_error(field, "Must be between 1 and 64 characters"),
        );
    }
    Ok(())
}

fn validate_optional_text(
    raw: Option<String>,
    field: &str,
    max: usize,
) -> Result<Option<String>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let trimmed = s.trim().to_string();
            if js_string_len(&trimmed) > max {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("{field} must be at most {max} characters"),
                )
                .with_zod_field_error(field, "String too long"));
            }
            Ok(Some(trimmed))
        }
    }
}

fn map_dest_err(err: TransferDestinationError) -> TrpcError {
    match err {
        TransferDestinationError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        TransferDestinationError::BadRequest {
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
        TransferDestinationError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        TransferDestinationError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteIdInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetDestinationInput {
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    id: Option<String>,
    kind: String,
    label: Option<String>,
    account: String,
    bank_name: Option<String>,
    account_type: Option<String>,
    holder_name: Option<String>,
    holder_id: Option<String>,
    qr_payload: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderInput {
    site_id: String,
    ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveInput {
    site_id: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForChargeInput {
    site_id: String,
    amount: Option<f64>,
    #[serde(default = "default_locale")]
    locale: String,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "transferDestinations.list", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transferDestinations.list input: {e}"),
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
    if let Err(err) = validate_id(&parsed.site_id, "siteId") {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_site_transfer_destinations(conn, &tenant_id, &parsed.site_id))
            .map_err(map_dest_err)?;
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

pub async fn set(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "transferDestinations.set", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: SetDestinationInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transferDestinations.set input: {e}"),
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

    if let Err(err) = validate_id(&parsed.site_id, "siteId") {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref id) = parsed.id
        && let Err(err) = validate_id(id, "id")
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if !KINDS.contains(&parsed.kind.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid destination kind",
        )
        .with_zod_field_error("kind", "Invalid enum value")));
    }
    let account = parsed.account.trim().to_string();
    if account.is_empty() || js_string_len(&account) > LIMIT_ACCOUNT {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "account is required",
        )
        .with_zod_field_error("account", "Invalid account length")));
    }
    if let Some(ref at) = parsed.account_type
        && !ACCOUNT_TYPES.contains(&at.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid accountType",
        )
        .with_zod_field_error("accountType", "Invalid enum value")));
    }
    let label = match validate_optional_text(parsed.label, "label", LIMIT_LABEL) {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let bank_name = match validate_optional_text(parsed.bank_name, "bankName", LIMIT_BANK_NAME) {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let holder_name =
        match validate_optional_text(parsed.holder_name, "holderName", LIMIT_HOLDER_NAME) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let holder_id = match validate_optional_text(parsed.holder_id, "holderId", LIMIT_HOLDER_ID) {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let qr_payload = match validate_optional_text(parsed.qr_payload, "qrPayload", LIMIT_QR_PAYLOAD)
    {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_immediate_tx(|tx| {
                set_site_transfer_destination_tx(
                    tx,
                    anchor.as_ref(),
                    &SetTransferDestinationArgs {
                        tenant_id: &tenant_id,
                        site_id: &parsed.site_id,
                        actor_id: &user.id,
                        id: parsed.id.as_deref(),
                        kind: &parsed.kind,
                        label: label.as_deref(),
                        account: &account,
                        bank_name: bank_name.as_deref(),
                        account_type: parsed.account_type.as_deref(),
                        holder_name: holder_name.as_deref(),
                        holder_id: holder_id.as_deref(),
                        qr_payload: qr_payload.as_deref(),
                    },
                )
            })
            .map_err(map_dest_err)?;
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

pub async fn reorder(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "transferDestinations.reorder", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: ReorderInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transferDestinations.reorder input: {e}"),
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
    if let Err(err) = validate_id(&parsed.site_id, "siteId") {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.ids.len() > MAX_SITE_TRANSFER_DESTINATIONS {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Too many destination IDs",
        )
        .with_zod_field_error("ids", "Array exceeds maximum length")));
    }
    for id in &parsed.ids {
        if let Err(err) = validate_id(id, "ids") {
            return ProcedureOutcome::Handled(Err(err));
        }
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_immediate_tx(|tx| {
                reorder_site_transfer_destinations_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &parsed.site_id,
                    &user.id,
                    &parsed.ids,
                )
            })
            .map_err(map_dest_err)?;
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

pub async fn remove(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "transferDestinations.remove", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: RemoveInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transferDestinations.remove input: {e}"),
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
    if let Err(err) = validate_id(&parsed.site_id, "siteId") {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Err(err) = validate_id(&parsed.id, "id") {
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_immediate_tx(|tx| {
                remove_site_transfer_destination_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &parsed.site_id,
                    &user.id,
                    &parsed.id,
                )
            })
            .map_err(map_dest_err)?;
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

pub async fn for_charge(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "transferDestinations.forCharge", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let parsed: ForChargeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transferDestinations.forCharge input: {e}"),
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
    if let Err(err) = validate_id(&parsed.site_id, "siteId") {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(a) = parsed.amount
        && (!a.is_finite() || !(0.0..=1e12).contains(&a))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "amount must be between 0 and 1e12",
        )
        .with_zod_field_error("amount", "amount out of bounds")));
    }
    if !QR_LOCALES.contains(&parsed.locale.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid locale",
        )
        .with_zod_field_error("locale", "Invalid enum value")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_charge_transfer_destinations(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    parsed.amount,
                    &parsed.locale,
                )
            })
            .map_err(map_dest_err)?;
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
