//! Restaurant reservation procedures (`reservations.{list,get,create,update,advance}`).

use chrono::{DateTime, SecondsFormat, Utc};
use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::reservations::{
    AdvanceReservationArgs, CreateReservationArgs, ReservationCommandMeta, ReservationError,
    UpdateReservationArgs, advance_reservation_tx, create_reservation_tx, get_reservation,
    list_reservations, update_reservation_tx,
};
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

const RESERVATION_STATUSES: &[&str] = &["booked", "arrived", "seated", "cancelled", "no_show"];
const ADVANCE_TARGETS: &[&str] = &["arrived", "cancelled", "no_show"];
const MAX_SLOT_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_LIST_SPAN_MS: i64 = 31 * 24 * 60 * 60 * 1000;

fn default_limit() -> i64 {
    50
}

fn map_err(err: ReservationError) -> TrpcError {
    match err {
        ReservationError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        ReservationError::Forbidden {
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
        ReservationError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        ReservationError::Db(e) => TrpcError::from(e),
    }
}

async fn require_dine_in_cashier_or_above(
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

fn parse_utc_timestamp(raw: &str, field: &str) -> Result<(String, i64), TrpcError> {
    let dt = DateTime::parse_from_rfc3339(raw).map_err(|_| {
        TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field} timestamp"))
            .with_zod_field_error(field, "Invalid ISO datetime with offset")
    })?;
    let utc = dt.with_timezone(&Utc);
    Ok((
        utc.to_rfc3339_opts(SecondsFormat::Millis, true),
        utc.timestamp_millis(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorInput {
    starts_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListInput {
    site_id: String,
    from: String,
    to: String,
    status: Option<String>,
    cursor: Option<CursorInput>,
    #[serde(default = "default_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetInput {
    site_id: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateInput {
    site_id: String,
    #[serde(default)]
    table_id: Option<String>,
    guest_name: String,
    phone: Option<String>,
    party_size: i64,
    starts_at: String,
    ends_at: String,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateInput {
    site_id: String,
    id: String,
    expected_version: i64,
    #[serde(default)]
    table_id: Option<String>,
    guest_name: String,
    phone: Option<String>,
    party_size: i64,
    starts_at: String,
    ends_at: String,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceInput {
    site_id: String,
    id: String,
    expected_version: i64,
    to_status: String,
    reason: Option<String>,
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn validate_booking_fields(
    table_id: Option<String>,
    guest_name: &str,
    phone: Option<String>,
    party_size: i64,
    starts_at: &str,
    ends_at: &str,
    notes: Option<String>,
) -> Result<
    (
        Option<String>,
        String,
        Option<String>,
        String,
        String,
        Option<String>,
    ),
    TrpcError,
> {
    let tid = match table_id {
        Some(t) => Some(validate_id(&t, "tableId")?),
        None => None,
    };
    let gname = guest_name.trim().to_string();
    if gname.is_empty() || js_string_len(&gname) > 160 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid guestName"));
    }
    let phone_norm = match phone {
        Some(p) => {
            let t = p.trim().to_string();
            if js_string_len(&t) > 40 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid phone"));
            }
            Some(t)
        }
        None => None,
    };
    if !(1..=200).contains(&party_size) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "partySize must be between 1 and 200",
        ));
    }
    let (start_iso, start_ms) = parse_utc_timestamp(starts_at, "startsAt")?;
    let (end_iso, end_ms) = parse_utc_timestamp(ends_at, "endsAt")?;
    let duration = end_ms - start_ms;
    if duration <= 0 || duration > MAX_SLOT_MS {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reservation duration must be positive and at most 24 hours",
        ));
    }
    let notes_norm = match notes {
        Some(n) => {
            let t = n.trim().to_string();
            if js_string_len(&t) > 500 {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid notes"));
            }
            Some(t)
        }
        None => None,
    };
    Ok((tid, gname, phone_norm, start_iso, end_iso, notes_norm))
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_dine_in_cashier_or_above(state, ctx, "reservations.list").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reservations.list input: {e}"),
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
    let (from_iso, from_ms) = match parse_utc_timestamp(&parsed.from, "from") {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (to_iso, to_ms) = match parse_utc_timestamp(&parsed.to, "to") {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let span = to_ms - from_ms;
    if span <= 0 || span > MAX_LIST_SPAN_MS {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Read window must be positive and at most 31 days",
        )));
    }
    if let Some(ref st) = parsed.status
        && !RESERVATION_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid status",
        )));
    }
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let cursor = match parsed.cursor {
        Some(c) => {
            let (cs, _) = match parse_utc_timestamp(&c.starts_at, "cursor.startsAt") {
                Ok(p) => p,
                Err(err) => return ProcedureOutcome::Handled(Err(err)),
            };
            let cid = match validate_id(&c.id, "cursor.id") {
                Ok(v) => v,
                Err(err) => return ProcedureOutcome::Handled(Err(err)),
            };
            Some((cs, cid))
        }
        None => None,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_reservations(
                    conn,
                    &tenant_id,
                    &site_id,
                    &from_iso,
                    &to_iso,
                    parsed.status.as_deref(),
                    cursor.as_ref().map(|(s, i)| (s.as_str(), i.as_str())),
                    parsed.limit,
                )
            })
            .map_err(map_err)?;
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

pub async fn get(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_dine_in_cashier_or_above(state, ctx, "reservations.get").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: TargetInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reservations.get input: {e}"),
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
        let out = db
            .with_conn(|conn| get_reservation(conn, &tenant_id, &site_id, &id))
            .map_err(map_err)?;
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) =
        match require_dine_in_cashier_or_above(state, ctx, "reservations.create").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "reservations.create",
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
                    format!("Invalid reservations.create input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "reservations.create",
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
                "reservations.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let validated = (|| -> Result<_, TrpcError> {
        let site_id = validate_id(&parsed.site_id, "siteId")?;
        let fields = validate_booking_fields(
            parsed.table_id,
            &parsed.guest_name,
            parsed.phone,
            parsed.party_size,
            &parsed.starts_at,
            &parsed.ends_at,
            parsed.notes,
        )?;
        Ok((site_id, fields))
    })();
    let (site_id, (table_id, guest_name, phone, starts_at, ends_at, notes)) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "reservations.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let party_size = parsed.party_size;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = ReservationCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "reservations.create"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                create_reservation_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &CreateReservationArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        table_id: table_id.as_deref(),
                        guest_name: &guest_name,
                        phone: phone.as_deref(),
                        party_size,
                        starts_at: &starts_at,
                        ends_at: &ends_at,
                        notes: notes.as_deref(),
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
                    "reservations.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "reservation.create",
                        resource_type: "restaurant_reservation",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "reservations.create", &cmd, &err);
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) =
        match require_dine_in_cashier_or_above(state, ctx, "reservations.update").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "reservations.update",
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

    let parsed: UpdateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reservations.update input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "reservations.update",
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
                "reservations.update",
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
        let fields = validate_booking_fields(
            parsed.table_id,
            &parsed.guest_name,
            parsed.phone,
            parsed.party_size,
            &parsed.starts_at,
            &parsed.ends_at,
            parsed.notes,
        )?;
        Ok((site_id, id, fields))
    })();
    let (site_id, id, (table_id, guest_name, phone, starts_at, ends_at, notes)) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "reservations.update",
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
    let party_size = parsed.party_size;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                let meta = ReservationCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "reservations.update"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                update_reservation_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &UpdateReservationArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        id: &id,
                        expected_version,
                        table_id: table_id.as_deref(),
                        guest_name: &guest_name,
                        phone: phone.as_deref(),
                        party_size,
                        starts_at: &starts_at,
                        ends_at: &ends_at,
                        notes: notes.as_deref(),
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
                    "reservations.update",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "reservation.update",
                        resource_type: "restaurant_reservation",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "reservations.update", &cmd, &err);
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
        match require_dine_in_cashier_or_above(state, ctx, "reservations.advance").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "reservations.advance",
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
                    format!("Invalid reservations.advance input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "reservations.advance",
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
                "reservations.advance",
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
        if !ADVANCE_TARGETS.contains(&parsed.to_status.as_str()) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid toStatus"));
        }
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
        if parsed.to_status != "arrived" && reason.is_none() {
            return Err(TrpcError::new(TrpcCode::BadRequest, "A reason is required")
                .with_zod_field_error("reason", "A reason is required"));
        }
        Ok((site_id, id, reason))
    })();
    let (site_id, id, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "reservations.advance",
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
                let meta = ReservationCommandMeta {
                    lookup: cmd.lookup(&tenant_id, "reservations.advance"),
                    identity: cmd.identity(),
                    reservation_id: &cmd.reservation_id,
                    request_hash: &cmd.request_hash,
                    operation_id: &cmd.envelope.operation_id,
                };
                advance_reservation_tx(
                    tx,
                    anchor.as_ref(),
                    &meta,
                    &AdvanceReservationArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        actor_id: &user.id,
                        id: &id,
                        expected_version,
                        to_status: &to_status,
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
                    "reservations.advance",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "reservation.update",
                        resource_type: "restaurant_reservation",
                        resource_id: res_dto.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "reservations.advance", &cmd, &err);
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
