//! Health endpoints: legacy `GET /api/health` and canonical `health.check`.

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use pv_db::health::{count_active_devices, current_schema_version};
use pv_db::now_iso_utc;
use serde_json::json;

use crate::AppState;
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

pub async fn http_health(State(state): State<AppState>) -> Response {
    let db = state.db.clone();
    let fingerprint = db.db_path_fingerprint().to_string();
    let authority_mode = state.config.authority_mode.clone();
    let app_version = state.config.app_version.clone();

    let (schema_version, active_devices) = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<(Option<i64>, i64), pv_db::DbError> {
            Ok((current_schema_version(conn), count_active_devices(conn)))
        })
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or((None, 0));

    let body = json!({
        "status": "ok",
        "timestamp": now_iso_utc(),
        "compatibility": true,
        "canonicalProcedure": "health.check",
        "canonicalPath": "/api/trpc/health.check",
        "authorityMode": authority_mode,
        "appVersion": app_version,
        "dbSchemaVersion": schema_version,
        "dbPathFingerprint": fingerprint,
        "activeDeviceCount": active_devices,
    });

    let mut resp = (StatusCode::OK, axum::Json(body)).into_response();
    resp.headers_mut().insert(
        axum::http::HeaderName::from_static("x-puntovivo-compat"),
        HeaderValue::from_static("legacy-health"),
    );
    resp
}

pub fn trpc_health_check() -> ProcedureOutcome {
    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "status": "ok",
        "timestamp": now_iso_utc(),
        "message": "tRPC is working correctly",
    }))))
}
