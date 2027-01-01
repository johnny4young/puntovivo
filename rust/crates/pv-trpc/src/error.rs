//! tRPC v11 error wire shape matching `packages/server/src/trpc/init.ts`.

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrpcCode {
    ParseError,
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    MethodNotSupported,
    Conflict,
    PreconditionFailed,
    PayloadTooLarge,
    TooManyRequests,
    BadGateway,
    InternalServerError,
}

impl TrpcCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "PARSE_ERROR",
            Self::BadRequest => "BAD_REQUEST",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::Forbidden => "FORBIDDEN",
            Self::NotFound => "NOT_FOUND",
            Self::MethodNotSupported => "METHOD_NOT_SUPPORTED",
            Self::Conflict => "CONFLICT",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
            Self::PayloadTooLarge => "PAYLOAD_TOO_LARGE",
            Self::TooManyRequests => "TOO_MANY_REQUESTS",
            Self::BadGateway => "BAD_GATEWAY",
            Self::InternalServerError => "INTERNAL_SERVER_ERROR",
        }
    }

    pub fn jsonrpc_code(self) -> i32 {
        match self {
            Self::ParseError => -32700,
            Self::BadRequest => -32600,
            Self::Unauthorized => -32001,
            Self::Forbidden => -32003,
            Self::NotFound => -32004,
            Self::MethodNotSupported => -32005,
            Self::Conflict => -32009,
            Self::PreconditionFailed => -32012,
            Self::PayloadTooLarge => -32013,
            Self::TooManyRequests => -32029,
            Self::BadGateway => -32502,
            Self::InternalServerError => -32603,
        }
    }

    pub fn http_status(self) -> StatusCode {
        match self {
            Self::ParseError | Self::BadRequest => StatusCode::BAD_REQUEST,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::MethodNotSupported => StatusCode::METHOD_NOT_ALLOWED,
            Self::Conflict => StatusCode::CONFLICT,
            Self::PreconditionFailed => StatusCode::PRECONDITION_FAILED,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            Self::BadGateway => StatusCode::BAD_GATEWAY,
            Self::InternalServerError => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrpcError {
    pub code: TrpcCode,
    pub message: String,
    pub error_code: Option<String>,
    pub error_details: Option<Box<Value>>,
    pub zod_error: Option<Box<Value>>,
}

impl TrpcError {
    pub fn new(code: TrpcCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            error_code: None,
            error_details: None,
            zod_error: None,
        }
    }

    pub fn with_error_code(mut self, error_code: impl Into<String>) -> Self {
        self.error_code = Some(error_code.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.error_details = Some(Box::new(details));
        self
    }

    pub fn with_zod_field_error(mut self, field: &str, msg: &str) -> Self {
        self.zod_error = Some(Box::new(json!({
            "formErrors": [],
            "fieldErrors": { field: [msg] }
        })));
        self
    }

    pub fn to_wire_json(&self, path: Option<&str>) -> Value {
        let mut data = serde_json::Map::new();
        data.insert("code".to_string(), json!(self.code.as_str()));
        data.insert(
            "httpStatus".to_string(),
            json!(self.code.http_status().as_u16()),
        );
        if let Some(p) = path {
            data.insert("path".to_string(), json!(p));
        }
        data.insert(
            "zodError".to_string(),
            self.zod_error.as_deref().cloned().unwrap_or(Value::Null),
        );
        data.insert(
            "errorCode".to_string(),
            self.error_code
                .as_ref()
                .map_or(Value::Null, |c| Value::String(c.clone())),
        );
        data.insert(
            "errorDetails".to_string(),
            self.error_details
                .as_deref()
                .cloned()
                .unwrap_or(Value::Null),
        );

        json!({
            "error": {
                "message": self.message,
                "code": self.code.jsonrpc_code(),
                "data": Value::Object(data),
            }
        })
    }
}

/// A critical command that fails with this code can be retried with the same envelope.
pub const COMMAND_DATABASE_BUSY: &str = "COMMAND_DATABASE_BUSY";
pub const COMMAND_IN_PROGRESS: &str = "COMMAND_IN_PROGRESS";

impl TrpcError {
    /// Fastify answers a busy database with a conflict only for critical commands. Elsewhere
    /// it must stay a server error, or the web client ends the session on a failed refresh.
    pub fn for_command(self) -> Self {
        if self.error_code.as_deref() != Some(COMMAND_DATABASE_BUSY) {
            return self;
        }
        Self {
            code: TrpcCode::Conflict,
            message:
                "The local command store is temporarily busy. Retry the same command envelope."
                    .to_string(),
            ..self
        }
    }
}

impl From<pv_db::DbError> for TrpcError {
    fn from(err: pv_db::DbError) -> Self {
        match err {
            pv_db::DbError::AuthIdentityChanged => {
                return Self::new(TrpcCode::Unauthorized, err.to_string())
                    .with_error_code("AUTH_IDENTITY_CHANGED");
            }
            pv_db::DbError::CommandLeaseLost => {
                return Self::new(TrpcCode::Conflict, err.to_string())
                    .with_error_code(COMMAND_IN_PROGRESS);
            }
            _ if err.is_busy() => {
                return Self::new(
                    TrpcCode::InternalServerError,
                    "The database is temporarily busy",
                )
                .with_error_code(COMMAND_DATABASE_BUSY);
            }
            _ => {}
        }
        tracing::error!(error = %err, "database error");
        Self::new(TrpcCode::InternalServerError, "Internal database error")
    }
}

#[derive(Debug, Serialize)]
pub struct TrpcSuccessEnvelope<T: Serialize> {
    pub result: TrpcResultData<T>,
}

#[derive(Debug, Serialize)]
pub struct TrpcResultData<T: Serialize> {
    pub data: T,
}

pub fn wrap_success(data: Value) -> Value {
    json!({ "result": { "data": data } })
}
