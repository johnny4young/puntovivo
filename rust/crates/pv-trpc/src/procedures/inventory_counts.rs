//! Blind physical inventory count sessions, replenishment suggestions, countable
//! product picker, and movement source resolution tRPC handlers:
//! `inventory.{listCountSessions, getCountSession, listCountableProducts,
//! listReplenishmentSuggestions, resolveMovementSource, createCountSession,
//! saveCountSession, submitCountSession, approveCountSession, rejectCountSession}`.

use std::collections::HashSet;

use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::inventory_counts::{
    CountCommandMeta, InventoryCountError, SaveCountIdentityInput, SaveCountLineInput,
    approve_count_session_tx, create_count_session_tx, get_count_session, list_count_sessions,
    list_countable_products_by_site, list_replenishment_suggestions, reject_count_session_tx,
    resolve_movement_source, save_count_session_tx, submit_count_session_tx,
};
use pv_db::js_string_len;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err_async,
    finish_critical_command_ok, try_abort_critical_command_for_fallback,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_manager_or_admin<'a>(
    state: &AppState,
    ctx: &'a RequestContext,
    procedure: &str,
) -> Result<(&'a AuthUser, &'a str), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        ));
    }
    Ok((user, tenant_id))
}

fn map_count_err(err: InventoryCountError) -> TrpcError {
    match err {
        InventoryCountError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(c) = error_code {
                e = e.with_error_code(c);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryCountError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        InventoryCountError::Conflict {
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
        InventoryCountError::FallbackToFastify => TrpcError::new(
            TrpcCode::InternalServerError,
            "Unexpected unhandled fallback",
        ),
        InventoryCountError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn default_page() -> i64 {
    1
}
fn default_per_page() -> i64 {
    50
}

// ============================================================================
// Queries
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListCountSessionsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default)]
    site_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

pub async fn list_count_sessions_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.listCountSessions") {
        Ok(p) => (p.0.clone(), p.1.to_string()),
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let parsed: ListCountSessionsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid listCountSessions input: {e}"),
                )));
            }
        },
        None => ListCountSessionsInput {
            page: 1,
            per_page: 50,
            site_id: None,
            status: None,
        },
    };
    if parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination bounds",
        )));
    }
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "counting" | "submitted" | "approved" | "rejected"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid inventory count status",
        )));
    }
    if let Some(ref s) = parsed.site_id
        && s.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_count_sessions(
                    conn,
                    &tenant_id,
                    parsed.site_id.as_deref(),
                    parsed.status.as_deref(),
                    parsed.page,
                    parsed.per_page,
                )
            })
            .map_err(map_count_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdInput {
    id: String,
}

pub async fn get_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.getCountSession") {
        Ok(p) => (p.0.clone(), p.1.to_string()),
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getCountSession input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Count session ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Count session ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_count_session(conn, &tenant_id, &parsed.id))
            .map_err(map_count_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteIdInput {
    site_id: String,
}

pub async fn list_countable_products_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.listCountableProducts") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid listCountableProducts input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Site ID is required",
            )));
        }
    };
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site ID is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = list_countable_products_by_site(&db, &tenant_id, &parsed.site_id)
            .map_err(map_count_err)?;
        Ok(ProcedureOutput::ok(json!({
            "items": items,
            "siteId": parsed.site_id,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListReplenishmentInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    site_id: String,
    #[serde(default)]
    search: Option<String>,
}

pub async fn list_replenishment_suggestions_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.listReplenishmentSuggestions") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let parsed: ListReplenishmentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid listReplenishmentSuggestions input: {e}"),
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
    if parsed.site_id.is_empty() || parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid replenishment input",
        )));
    }
    let search = parsed
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref s) = search
        && js_string_len(s) > 120
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is too long",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_replenishment_suggestions(
                    conn,
                    &tenant_id,
                    &parsed.site_id,
                    search.as_deref(),
                    parsed.page,
                    parsed.per_page,
                )
            })
            .map_err(map_count_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveMovementSourceInput {
    movement_id: String,
}

pub async fn resolve_movement_source_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.resolveMovementSource") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let parsed: ResolveMovementSourceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid resolveMovementSource input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Movement ID is required",
            )));
        }
    };
    if parsed.movement_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Movement ID is required",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                resolve_movement_source(
                    conn,
                    &tenant_id,
                    paired_site_id.as_deref(),
                    &parsed.movement_id,
                )
            })
            .map_err(map_count_err)?;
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

// ============================================================================
// Mutations (critical command wrapped)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCountSessionInput {
    site_id: String,
    product_ids: Vec<String>,
    #[serde(default)]
    notes: Option<String>,
}

pub async fn create_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.createCountSession") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: CreateCountSessionInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid createCountSession input: {e}"),
            )));
        }
    };
    if parsed.site_id.is_empty()
        || parsed.product_ids.is_empty()
        || parsed.product_ids.len() > 500
        || parsed.product_ids.iter().any(|p| p.is_empty())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid count session products",
        )));
    }
    let uniq: HashSet<&str> = parsed.product_ids.iter().map(String::as_str).collect();
    if uniq.len() != parsed.product_ids.len() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Products cannot be repeated",
        )));
    }
    let notes = parsed
        .notes
        .as_deref()
        .map(str::trim)
        .map(ToString::to_string);
    if let Some(ref n) = notes
        && js_string_len(n) > 1000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes exceed 1000 characters",
        )));
    }

    let gate = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventory.createCountSession",
        &raw_for_hash,
    )
    .await
    {
        Ok(g) => g,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let active = match gate {
        CriticalCommandGate::Cached(v) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        CriticalCommandGate::Proceed(a) => a,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = active_device_id(ctx);
    let cmd_clone = active.clone();
    let actor_id = user.id.clone();
    let tid = tenant_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let guard = TxIdempotencyGuard {
            device_id: &cmd_clone.device_id,
            identity: cmd_clone.identity(),
            idempotency_key: &cmd_clone.envelope.idempotency_key,
            operation_kind: "inventory.createCountSession",
            reservation_id: &cmd_clone.reservation_id,
            request_hash: &cmd_clone.request_hash,
        };
        db.with_immediate_tx(|tx| {
            let meta = CountCommandMeta {
                tenant_id: &tid,
                actor_id: &actor_id,
                operation_id: &cmd_clone.envelope.operation_id,
                device_id: device_id.as_deref(),
                idempotency_guard: &guard,
            };
            create_count_session_tx(
                tx,
                anchor.as_ref(),
                &meta,
                &parsed.site_id,
                &parsed.product_ids,
                notes.as_deref(),
            )
        })
    })
    .await;

    match res {
        Ok(Ok(detail)) => {
            let val = serde_json::to_value(detail).unwrap_or(Value::Null);
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "inventory.createCountSession",
                &active,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            let te = map_count_err(err);
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.createCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
        Err(e) => {
            let te = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.createCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSaveIdentity {
    code: String,
    quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSaveLine {
    line_id: String,
    counted_quantity: f64,
    version: i64,
    #[serde(default)]
    identities: Option<Vec<RawSaveIdentity>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveCountSessionInput {
    id: String,
    version: i64,
    lines: Vec<RawSaveLine>,
}

pub async fn save_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "inventory.saveCountSession")
    {
        Ok(p) => (p.0.clone(), p.1.to_string()),
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: SaveCountSessionInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid saveCountSession input: {e}"),
            )));
        }
    };
    if parsed.id.is_empty()
        || parsed.version < 0
        || parsed.lines.is_empty()
        || parsed.lines.len() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid saveCountSession payload",
        )));
    }
    let mut seen_lines = HashSet::new();
    let mut mapped_lines = Vec::with_capacity(parsed.lines.len());
    for l in parsed.lines {
        if l.line_id.is_empty()
            || !seen_lines.insert(l.line_id.clone())
            || l.version < 0
            || !l.counted_quantity.is_finite()
            || l.counted_quantity < 0.0
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid count line input",
            )));
        }
        let idents = match l.identities {
            None => None,
            Some(xs) => {
                if xs.len() > 10_000 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Too many identities on line",
                    )));
                }
                let mut out = Vec::with_capacity(xs.len());
                for x in xs {
                    let c = x.code.trim().to_string();
                    if c.is_empty()
                        || js_string_len(&c) > 200
                        || !x.quantity.is_finite()
                        || x.quantity < 0.0
                    {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Invalid identity entry",
                        )));
                    }
                    out.push(SaveCountIdentityInput {
                        code: c,
                        quantity: x.quantity,
                    });
                }
                Some(out)
            }
        };
        mapped_lines.push(SaveCountLineInput {
            line_id: l.line_id,
            counted_quantity: l.counted_quantity,
            version: l.version,
            identities: idents,
        });
    }

    let gate = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventory.saveCountSession",
        &raw_for_hash,
    )
    .await
    {
        Ok(g) => g,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let active = match gate {
        CriticalCommandGate::Cached(v) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        CriticalCommandGate::Proceed(a) => a,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = active_device_id(ctx);
    let cmd_clone = active.clone();
    let actor_id = user.id.clone();
    let tid = tenant_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let guard = TxIdempotencyGuard {
            device_id: &cmd_clone.device_id,
            identity: cmd_clone.identity(),
            idempotency_key: &cmd_clone.envelope.idempotency_key,
            operation_kind: "inventory.saveCountSession",
            reservation_id: &cmd_clone.reservation_id,
            request_hash: &cmd_clone.request_hash,
        };
        db.with_immediate_tx(|tx| {
            let meta = CountCommandMeta {
                tenant_id: &tid,
                actor_id: &actor_id,
                operation_id: &cmd_clone.envelope.operation_id,
                device_id: device_id.as_deref(),
                idempotency_guard: &guard,
            };
            save_count_session_tx(
                tx,
                anchor.as_ref(),
                &meta,
                &parsed.id,
                parsed.version,
                &mapped_lines,
            )
        })
    })
    .await;

    match res {
        Ok(Ok(detail)) => {
            let val = serde_json::to_value(detail).unwrap_or(Value::Null);
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "inventory.saveCountSession",
                &active,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            let te = map_count_err(err);
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.saveCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
        Err(e) => {
            let te = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.saveCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionedIdInput {
    id: String,
    version: i64,
}

pub async fn submit_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.submitCountSession") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: VersionedIdInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid submitCountSession input: {e}"),
            )));
        }
    };
    if parsed.id.is_empty() || parsed.version < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid submitCountSession payload",
        )));
    }

    let gate = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventory.submitCountSession",
        &raw_for_hash,
    )
    .await
    {
        Ok(g) => g,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let active = match gate {
        CriticalCommandGate::Cached(v) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        CriticalCommandGate::Proceed(a) => a,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = active_device_id(ctx);
    let cmd_clone = active.clone();
    let actor_id = user.id.clone();
    let tid = tenant_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let guard = TxIdempotencyGuard {
            device_id: &cmd_clone.device_id,
            identity: cmd_clone.identity(),
            idempotency_key: &cmd_clone.envelope.idempotency_key,
            operation_kind: "inventory.submitCountSession",
            reservation_id: &cmd_clone.reservation_id,
            request_hash: &cmd_clone.request_hash,
        };
        db.with_immediate_tx(|tx| {
            let meta = CountCommandMeta {
                tenant_id: &tid,
                actor_id: &actor_id,
                operation_id: &cmd_clone.envelope.operation_id,
                device_id: device_id.as_deref(),
                idempotency_guard: &guard,
            };
            submit_count_session_tx(tx, anchor.as_ref(), &meta, &parsed.id, parsed.version)
        })
    })
    .await;

    match res {
        Ok(Ok(detail)) => {
            let val = serde_json::to_value(detail).unwrap_or(Value::Null);
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "inventory.submitCountSession",
                &active,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            let te = map_count_err(err);
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.submitCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
        Err(e) => {
            let te = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.submitCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
    }
}

pub async fn approve_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.approveCountSession") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: VersionedIdInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid approveCountSession input: {e}"),
            )));
        }
    };
    if parsed.id.is_empty() || parsed.version < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid approveCountSession payload",
        )));
    }

    let gate = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventory.approveCountSession",
        &raw_for_hash,
    )
    .await
    {
        Ok(g) => g,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let active = match gate {
        CriticalCommandGate::Cached(v) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        CriticalCommandGate::Proceed(a) => a,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = active_device_id(ctx);
    let cmd_clone = active.clone();
    let actor_id = user.id.clone();
    let tid = tenant_id.clone();
    let has_proxy = state.proxy.is_some();
    let res = tokio::task::spawn_blocking(move || {
        let guard = TxIdempotencyGuard {
            device_id: &cmd_clone.device_id,
            identity: cmd_clone.identity(),
            idempotency_key: &cmd_clone.envelope.idempotency_key,
            operation_kind: "inventory.approveCountSession",
            reservation_id: &cmd_clone.reservation_id,
            request_hash: &cmd_clone.request_hash,
        };
        db.with_immediate_tx(|tx| {
            let meta = CountCommandMeta {
                tenant_id: &tid,
                actor_id: &actor_id,
                operation_id: &cmd_clone.envelope.operation_id,
                device_id: device_id.as_deref(),
                idempotency_guard: &guard,
            };
            approve_count_session_tx(
                tx,
                anchor.as_ref(),
                &meta,
                &parsed.id,
                parsed.version,
                has_proxy,
            )
        })
    })
    .await;

    match res {
        Ok(Ok(detail)) => {
            let val = serde_json::to_value(detail).unwrap_or(Value::Null);
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "inventory.approveCountSession",
                &active,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(InventoryCountError::FallbackToFastify)) => {
            if let Err(err) = try_abort_critical_command_for_fallback(
                &state.db,
                &tenant_id,
                "inventory.approveCountSession",
                &active,
            ) {
                return ProcedureOutcome::Handled(Err(err));
            }
            ProcedureOutcome::FallbackToFastify
        }
        Ok(Err(err)) => {
            let te = map_count_err(err);
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.approveCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
        Err(e) => {
            let te = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.approveCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RejectCountSessionInput {
    id: String,
    version: i64,
    reason: String,
}

pub async fn reject_count_session_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventory.rejectCountSession") {
            Ok(p) => (p.0.clone(), p.1.to_string()),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Input is required",
        )));
    };
    let parsed: RejectCountSessionInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid rejectCountSession input: {e}"),
            )));
        }
    };
    let reason = parsed.reason.trim().to_string();
    if parsed.id.is_empty()
        || parsed.version < 0
        || js_string_len(&reason) < 3
        || js_string_len(&reason) > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A rejection reason is required",
        )));
    }

    let gate = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventory.rejectCountSession",
        &raw_for_hash,
    )
    .await
    {
        Ok(g) => g,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let active = match gate {
        CriticalCommandGate::Cached(v) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        CriticalCommandGate::Proceed(a) => a,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = active_device_id(ctx);
    let cmd_clone = active.clone();
    let actor_id = user.id.clone();
    let tid = tenant_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let guard = TxIdempotencyGuard {
            device_id: &cmd_clone.device_id,
            identity: cmd_clone.identity(),
            idempotency_key: &cmd_clone.envelope.idempotency_key,
            operation_kind: "inventory.rejectCountSession",
            reservation_id: &cmd_clone.reservation_id,
            request_hash: &cmd_clone.request_hash,
        };
        db.with_immediate_tx(|tx| {
            let meta = CountCommandMeta {
                tenant_id: &tid,
                actor_id: &actor_id,
                operation_id: &cmd_clone.envelope.operation_id,
                device_id: device_id.as_deref(),
                idempotency_guard: &guard,
            };
            reject_count_session_tx(
                tx,
                anchor.as_ref(),
                &meta,
                &parsed.id,
                parsed.version,
                &reason,
            )
        })
    })
    .await;

    match res {
        Ok(Ok(detail)) => {
            let val = serde_json::to_value(detail).unwrap_or(Value::Null);
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "inventory.rejectCountSession",
                &active,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            let te = map_count_err(err);
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.rejectCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
        Err(e) => {
            let te = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventory.rejectCountSession",
                active,
                &te,
            )
            .await;
            ProcedureOutcome::Handled(Err(te))
        }
    }
}
