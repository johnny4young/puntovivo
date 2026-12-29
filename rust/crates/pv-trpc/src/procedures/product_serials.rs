//! Serialized inventory procedures (`productSerials.{receive,list,hasTrackedProducts,lookup}`).

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate};
use pv_db::js_string_len;
use pv_db::product_serials::{
    ProductSerialError, ReceiveProductSerialsArgs, has_tracked_serial_products,
    list_product_serials, lookup_product_serial, normalize_serial_number,
    receive_product_serials_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

/// Matches `isStrictIsoInstant` from `@puntovivo/shared/iso-date`.
fn is_strict_iso_instant(raw: &str) -> bool {
    let value = raw.trim();
    if value.len() == 10 {
        return NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok();
    }
    let Some((date_part, time_part)) = value.split_once('T') else {
        return false;
    };
    if date_part.len() != 10 || NaiveDate::parse_from_str(date_part, "%Y-%m-%d").is_err() {
        return false;
    }
    // Check explicit RFC3339 or zone-less ISO timestamp (anchored to UTC like JS helper).
    let with_zone = if time_part.ends_with('Z')
        || time_part
            .rsplit_once(['+', '-'])
            .is_some_and(|(_, z)| z.len() == 5 && z.as_bytes().get(2) == Some(&b':'))
    {
        value.to_string()
    } else {
        format!("{value}Z")
    };
    // Reject leap seconds (`:60`) and `24:00`.
    let time_only = time_part
        .trim_end_matches('Z')
        .split(['+', '-'])
        .next()
        .unwrap_or("");
    let time_fields: Vec<&str> = time_only.split(':').collect();
    if !(2..=3).contains(&time_fields.len()) {
        return false;
    }
    let Ok(hour) = time_fields[0].parse::<u32>() else {
        return false;
    };
    let Ok(minute) = time_fields[1].parse::<u32>() else {
        return false;
    };
    if hour > 23 || minute > 59 {
        return false;
    }
    if time_fields.len() == 3 {
        let sec_part = time_fields[2].split('.').next().unwrap_or("");
        let Ok(sec) = sec_part.parse::<u32>() else {
            return false;
        };
        if sec > 59 {
            return false;
        }
    }
    // Allow `HH:MM` without seconds by appending `:00` before RFC3339 parse.
    let parse_candidate = if time_fields.len() == 2 {
        let idx = with_zone.find('T').unwrap();
        let after_t = &with_zone[idx + 1..];
        let zone_pos = after_t.find(['Z', '+', '-']).unwrap_or(after_t.len());
        format!(
            "{}T{}:00{}",
            date_part,
            &after_t[..zone_pos],
            &after_t[zone_pos..]
        )
    } else {
        with_zone
    };
    DateTime::parse_from_rfc3339(&parse_candidate).is_ok()
}

fn map_serial_err(err: ProductSerialError) -> TrpcError {
    match err {
        ProductSerialError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        ProductSerialError::BadRequest {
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
        ProductSerialError::Conflict {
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
        ProductSerialError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReceiveSerialsInput {
    site_id: String,
    product_id: String,
    serial_numbers: Vec<String>,
    unit_cost: f64,
    warranty_expires_at: Option<String>,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListSerialsInput {
    site_id: String,
    product_id: String,
    #[serde(default)]
    sellable_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookupSerialInput {
    serial_number: String,
}

pub async fn receive(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "productSerials.receive", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let parsed: ReceiveSerialsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid productSerials.receive input: {e}"),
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

    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site is required",
        )
        .with_zod_field_error("siteId", "Site is required")));
    }
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product is required",
        )
        .with_zod_field_error("productId", "Product is required")));
    }
    if parsed.serial_numbers.is_empty() || parsed.serial_numbers.len() > 100 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "serialNumbers must contain between 1 and 100 items",
        )
        .with_zod_field_error("serialNumbers", "Array length out of bounds")));
    }

    let mut normalized = Vec::with_capacity(parsed.serial_numbers.len());
    let mut seen = HashSet::with_capacity(parsed.serial_numbers.len());
    for raw in &parsed.serial_numbers {
        let trimmed = raw.trim();
        if trimmed.is_empty() || js_string_len(trimmed) > 120 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each serial number must be between 1 and 120 characters",
            )
            .with_zod_field_error("serialNumbers", "Invalid serial number length")));
        }
        let norm = normalize_serial_number(trimmed);
        if !seen.insert(norm.clone()) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Serial numbers must be unique within a receipt",
            )
            .with_zod_field_error(
                "serialNumbers",
                "Serial numbers must be unique within a receipt",
            )));
        }
        normalized.push(norm);
    }

    if !parsed.unit_cost.is_finite() || parsed.unit_cost < 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unit cost cannot be negative",
        )
        .with_zod_field_error("unitCost", "Unit cost cannot be negative")));
    }

    let warranty_expires_at = match parsed.warranty_expires_at {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() || !is_strict_iso_instant(&trimmed) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Must be a valid ISO date",
                )
                .with_zod_field_error("warrantyExpiresAt", "Must be a valid ISO date")));
            }
            Some(trimmed)
        }
        None => None,
    };

    let notes = match parsed.notes {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 500 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "notes must be at most 500 characters",
                )
                .with_zod_field_error("notes", "String must contain at most 500 character(s)")));
            }
            Some(trimmed)
        }
        None => None,
    };

    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db
            .with_immediate_tx(|tx| {
                receive_product_serials_tx(
                    tx,
                    anchor.as_ref(),
                    &ReceiveProductSerialsArgs {
                        tenant_id: &tenant_id,
                        site_id: &parsed.site_id,
                        product_id: &parsed.product_id,
                        actor_id: &user.id,
                        device_id: device_id.as_deref(),
                        serial_numbers: &normalized,
                        unit_cost: parsed.unit_cost,
                        warranty_expires_at: warranty_expires_at.as_deref(),
                        notes: notes.as_deref(),
                    },
                )
            })
            .map_err(map_serial_err)?;
        let count = items.len();
        let items_val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(
            json!({ "items": items_val, "count": count }),
        ))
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
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "productSerials.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListSerialsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid productSerials.list input: {e}"),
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
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site is required",
        )
        .with_zod_field_error("siteId", "Site is required")));
    }
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product is required",
        )
        .with_zod_field_error("productId", "Product is required")));
    }

    let include_cost = matches!(user.role.as_str(), "admin" | "manager");
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db
            .with_conn(|conn| {
                list_product_serials(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    &parsed.product_id,
                    parsed.sellable_only,
                    include_cost,
                )
            })
            .map_err(map_serial_err)?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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

pub async fn has_tracked_products(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_tenant(&state.db, ctx, "productSerials.hasTrackedProducts", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let tracked = db.with_conn(|conn| has_tracked_serial_products(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(
            json!({ "hasTrackedProducts": tracked }),
        ))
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

pub async fn lookup(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "productSerials.lookup", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: LookupSerialInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid productSerials.lookup input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "serialNumber is required",
            )
            .with_zod_field_error("serialNumber", "Required")));
        }
    };
    let trimmed = parsed.serial_number.trim();
    if trimmed.is_empty() || js_string_len(trimmed) > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "serialNumber must be between 1 and 120 characters",
        )
        .with_zod_field_error("serialNumber", "Invalid serial number")));
    }
    let serial_number = normalize_serial_number(trimmed);

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| lookup_product_serial(conn, &tenant_id, &serial_number))?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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
