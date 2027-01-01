//! Native Rust tRPC procedure implementations organized by business domain.

pub mod ai;
pub(crate) mod ai_call;
mod ai_pdf;
pub mod ai_providers;
pub mod audit_logs;
pub mod auth;
pub mod auth_recovery;
pub mod authority;
mod aws_credentials;
pub mod bootstrap;
pub mod cash_session_controls;
pub mod cash_sessions;
pub mod catalog;
pub mod companies;
pub mod companion;
pub mod customer_catalogs;
pub mod customer_ledger;
pub mod customers;
pub mod dashboard;
pub mod data_retention;
pub mod delivery_orders;
pub mod employee_attendance;
pub mod employee_schedules;
pub mod employee_shifts;
pub mod events;
pub mod external_orders;
pub mod fiscal_numbering;
pub mod fiscal_settings;
pub mod geography;
pub mod health;
pub mod inventory;
pub mod inventory_counts;
pub mod inventory_lots;
pub mod inventory_transformations;
pub mod kds;
pub mod launch_migration;
pub mod locale;
pub mod logos;
pub mod loss_prevention;
pub mod loyalty;
pub mod manager_approvals;
pub mod modules;
pub mod observability;
pub mod operations;
pub mod owner_push;
pub mod password_policy;
pub mod payment_settings;
pub mod payments;
pub mod peripherals;
pub mod pharmacy;
pub mod product_semantic;
pub mod product_serials;
pub mod products;
pub mod promotions;
pub mod provider_payables;
pub mod providers;
pub mod purchasing;
pub mod quotations;
pub mod receipt_templates;
pub mod reference;
pub mod register_incidents;
pub mod register_zones;
pub mod reports;
pub mod reports_accounting;
pub mod reports_day_close;
pub mod reports_diagnostics;
pub mod reports_fiscal;
pub mod reports_profit;
pub mod reservations;
pub mod restaurant_modifiers;
pub mod restaurant_services;
pub mod restaurant_settings;
pub mod restaurant_tables;
pub mod sales;
pub mod sales_drafts;
pub mod sales_returns;
pub mod sequentials;
pub mod setup_readiness;
pub mod sites;
pub mod surfaces;
pub mod sync;
pub mod transfer_destinations;
pub mod transfers;
pub mod upload;
pub mod users;
pub mod whats_new;
pub mod workforce_availability;
pub mod workforce_contracts;
pub mod workforce_payroll;
pub mod workforce_schedule_plans;
pub mod workforce_shift_swaps;
pub mod workforce_time_off;

use axum::http::HeaderValue;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::TrpcError;

/// `z.string().nullable()`: null clears the value, but a missing key is an error.
/// Serde defaults a missing `Option` to `None`, which would clear it silently.
pub(crate) fn required_nullable<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}

/// Mirrors Zod `.optional()` (non-nullable): omitted field deserializes as `None`
/// via `#[serde(default)]`, while explicit JSON `null` fails deserialization.
pub(crate) fn deserialize_non_null_option<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(d).map(Some)
}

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
