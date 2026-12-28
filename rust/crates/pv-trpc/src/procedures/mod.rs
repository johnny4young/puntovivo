//! Wave 1 native Rust procedure implementations.

pub mod auth;
pub mod bootstrap;
pub mod cash_sessions;
pub mod catalog;
pub mod customers;
pub mod health;
pub mod locale;
pub mod products;
pub mod reference;
pub mod sales;
pub mod wave3;
pub mod wave4;
pub mod wave5;
pub mod wave6;

use axum::http::HeaderValue;
use serde_json::Value;

use crate::error::TrpcError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcedureKind {
    Query,
    Mutation,
}

#[derive(Debug)]
pub struct ProcedureOutput {
    pub data: Value,
    pub set_cookies: Vec<HeaderValue>,
}

impl ProcedureOutput {
    pub fn ok(data: Value) -> Self {
        Self {
            data,
            set_cookies: Vec::new(),
        }
    }

    pub fn with_cookies(data: Value, cookies: Vec<String>) -> Self {
        let set_cookies = cookies
            .into_iter()
            .filter_map(|c| HeaderValue::from_str(&c).ok())
            .collect();
        Self { data, set_cookies }
    }
}

pub enum ProcedureOutcome {
    Handled(Result<ProcedureOutput, TrpcError>),
    HandledError {
        error: TrpcError,
        set_cookies: Vec<HeaderValue>,
    },
    /// Delegates a single call back to upstream Fastify (e.g. `auth.logout`
    /// when active resumed drafts must be parked into Fastify's audit chain).
    FallbackToFastify,
}
