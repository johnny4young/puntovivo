//! Sync procedures (`sync.*`, 11/11).

use pv_db::sync_ops::{
    SyncOpsError, add_to_sync_queue, build_sync_contract_manifest, get_sync_overview,
    is_valid_sync_entity_type, list_sync_conflicts, list_sync_queue, peek_sync_outbox,
    pull_sync_snapshot, push_sync_outbox, remove_from_sync_queue, resolve_sync_conflict,
    retry_sync_outbox,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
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
            "Only managers and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn require_cashier_manager_or_admin(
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
    Ok((user.clone(), tenant_id.to_string()))
}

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

fn map_err(err: SyncOpsError) -> TrpcError {
    match err {
        SyncOpsError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        SyncOpsError::NotFoundWithCode {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        SyncOpsError::BadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        SyncOpsError::BadRequestWithCode {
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
        SyncOpsError::ConflictWithCode {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        SyncOpsError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit50Input {
    #[serde(default = "default_50")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit20Input {
    #[serde(default = "default_20")]
    limit: i64,
}

fn default_50() -> i64 {
    50
}

fn default_20() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullInput {
    #[serde(default = "default_20")]
    queue_limit: i64,
    #[serde(default = "default_20")]
    conflict_limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddToQueueInput {
    entity_type: String,
    entity_id: String,
    operation: String,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveConflictInput {
    id: String,
    resolution: String,
    #[serde(default)]
    merged_data: Option<Value>,
}

pub async fn get_contract(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Err(err) = require_manager_or_admin(state, ctx, "sync.getContract") {
        return ProcedureOutcome::Handled(Err(err));
    }
    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(build_sync_contract_manifest())))
}

pub async fn status(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "sync.status", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| get_sync_overview(conn, &tenant_id))
    })
    .await
    {
        Ok(Ok(overview)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(overview)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn pull(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.pull") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: PullInput = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.pull input: {e}"),
                )));
            }
        },
        _ => PullInput {
            queue_limit: 20,
            conflict_limit: 20,
        },
    };
    if !(1..=100).contains(&parsed.queue_limit) || !(1..=100).contains(&parsed.conflict_limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "queueLimit and conflictLimit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            pull_sync_snapshot(conn, &tenant_id, parsed.queue_limit, parsed.conflict_limit)
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn list_queue(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.listQueue") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: Limit50Input = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.listQueue input: {e}"),
                )));
            }
        },
        _ => Limit50Input { limit: 50 },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| list_sync_queue(conn, &tenant_id, parsed.limit))
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn add_to_queue(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.addToQueue") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: AddToQueueInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.addToQueue input: {e}"),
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
    if !is_valid_sync_entity_type(&parsed.entity_type) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Unsupported sync entityType: {}", parsed.entity_type),
        )));
    }
    if parsed.entity_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Entity ID is required",
        )));
    }
    if !matches!(parsed.operation.as_str(), "create" | "update" | "delete") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid sync operation",
        )));
    }
    if let Some(ref d) = parsed.data
        && !d.is_object()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "data must be an object",
        )));
    }

    let db = state.db.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            add_to_sync_queue(
                conn,
                &tenant_id,
                device_id.as_deref(),
                &parsed.entity_type,
                &parsed.entity_id,
                &parsed.operation,
                parsed.data.as_ref(),
            )
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn remove_from_queue(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.removeFromQueue") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.removeFromQueue input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| remove_from_sync_queue(conn, &tenant_id, &parsed.id))
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn list_conflicts(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.listConflicts") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: Limit50Input = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.listConflicts input: {e}"),
                )));
            }
        },
        _ => Limit50Input { limit: 50 },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| list_sync_conflicts(conn, &tenant_id, parsed.limit))
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn resolve(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "sync.resolve") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ResolveConflictInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.resolve input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Conflict ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Conflict ID is required",
        )));
    }
    if !matches!(
        parsed.resolution.as_str(),
        "local_wins" | "remote_wins" | "merged"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid conflict resolution",
        )));
    }
    if parsed.resolution == "merged" {
        match parsed.merged_data {
            Some(Value::Object(_)) => {}
            _ => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Merged data is required when using merged resolution",
                )));
            }
        }
    } else if let Some(ref md) = parsed.merged_data
        && !md.is_object()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "mergedData must be an object",
        )));
    }

    let db = state.db.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    let anchor = state.audit_anchor.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            resolve_sync_conflict(
                conn,
                &tenant_id,
                &user.id,
                device_id.as_deref(),
                anchor.as_ref(),
                &parsed.id,
                &parsed.resolution,
                parsed.merged_data.as_ref(),
            )
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn push(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_cashier_manager_or_admin(state, ctx, "sync.push") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: Limit50Input = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.push input: {e}"),
                )));
            }
        },
        _ => Limit50Input { limit: 50 },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| push_sync_outbox(conn, &tenant_id, parsed.limit))
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn peek_outbox(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "sync.peekOutbox") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: Limit20Input = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.peekOutbox input: {e}"),
                )));
            }
        },
        _ => Limit20Input { limit: 20 },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| peek_sync_outbox(conn, &tenant_id, parsed.limit))
    })
    .await
    {
        Ok(Ok(rows)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(rows)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn retry(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "sync.retry") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sync.retry input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "sync_outbox row id is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "sync_outbox row id is required",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| retry_sync_outbox(conn, &tenant_id, &parsed.id))
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
