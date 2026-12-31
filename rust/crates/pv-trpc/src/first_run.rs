//! First-run setup for a native shell that embeds this server.

use std::net::{Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::security::generate_pre_auth_csrf_token;
use crate::{AppState, build_router};

fn refused(error_code: &str) -> Value {
    json!({ "ok": false, "errorCode": error_code })
}

/// Creates the first business and returns what `session.completeSetup` promises the web app.
/// The caller vouches for its page: the installation code is added here and never handed out.
pub async fn claim_installation(state: &AppState, input: Value) -> Value {
    let lookup = state.clone();
    let token = tokio::task::spawn_blocking(move || lookup.setup_token()).await;
    let token = match token {
        Ok(Ok(Some(token))) => token,
        Ok(Ok(None)) => return refused("SETUP_ALREADY_COMPLETED"),
        Ok(Err(_)) | Err(_) => return refused("INTERNAL_SERVER_ERROR"),
    };
    let Value::Object(mut fields) = input else {
        return refused("VALIDATION_ERROR");
    };
    fields.insert("token".to_string(), Value::String(token));

    let csrf = generate_pre_auth_csrf_token();
    let request = Request::post("/api/trpc/auth.completeSetup")
        .header(header::ORIGIN, "puntovivo-app://app")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("puntovivo_csrf={csrf}"))
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
        .body(Body::from(Value::Object(fields).to_string()));
    let Ok(request) = request else {
        return refused("INTERNAL_SERVER_ERROR");
    };
    let Ok(response) = build_router(state.clone()).oneshot(request).await;
    let status = response.status();
    let body: Value = match response.into_body().collect().await {
        Ok(bytes) => serde_json::from_slice(&bytes.to_bytes()).unwrap_or_default(),
        Err(_) => Value::Null,
    };

    let data = &body["result"]["data"];
    if status == StatusCode::OK && data["created"] == json!(true) {
        return json!({ "ok": true, "recoveryCodes": data["recoveryCodes"] });
    }
    // Only setup codes cross to the page, never a database message.
    match body["error"]["data"]["errorCode"].as_str() {
        Some(code) if code.starts_with("SETUP_") => refused(code),
        _ if status == StatusCode::BAD_REQUEST => refused("VALIDATION_ERROR"),
        _ => refused("INTERNAL_SERVER_ERROR"),
    }
}
