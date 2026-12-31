//! Company settings and discount settings procedures.

use pv_db::companies::{
    CompanyWriteError, ExpiryDiscountTier, UpsertCompanyInput, acknowledge_setup,
    get_current_company, get_discount_settings, get_pricing_settings, is_url_scheme_blocked,
    set_company_logo_tx, update_discount_settings_tx, update_price_includes_tax_tx,
    update_telemetry_opt_in_tx, upsert_company_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

// ============================================================================
// companies.*
// ============================================================================

pub async fn companies_get_current(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "companies.getCurrent", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_current_company(conn, &tenant_id))?;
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

pub async fn companies_get_pricing_settings(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "companies.getPricingSettings", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_pricing_settings(conn, &tenant_id))?;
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

pub async fn companies_acknowledge_setup(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "companies.acknowledgeSetup", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let acknowledged_at = db.with_conn(|conn| acknowledge_setup(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(
            json!({ "acknowledgedAt": acknowledged_at }),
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

// ============================================================================
// discountSettings.get
// ============================================================================

pub async fn discount_settings_get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "discountSettings.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_discount_settings(conn, &tenant_id))?;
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

fn map_company_err(err: CompanyWriteError) -> TrpcError {
    match err {
        CompanyWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        CompanyWriteError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn deserialize_tri_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn normalize_company_email(raw: &str) -> Result<String, TrpcError> {
    if raw.chars().count() < 3 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    let normalized = raw.trim().to_lowercase();
    let Some((local, domain)) = normalized.split_once('@') else {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    };
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || normalized.chars().any(char::is_whitespace)
    {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    Ok(normalized)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpsertCompanyInput {
    name: String,
    tax_id: Option<String>,
    address: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    logo_id: Option<Option<String>>,
    logo_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSetCompanyLogoInput {
    #[serde(deserialize_with = "super::required_nullable")]
    logo_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdatePriceIncludesTaxInput {
    price_includes_tax: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExpiryTierInput {
    max_days: i64,
    pct: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateDiscountSettingsInput {
    expiry_tiers: Option<Vec<RawExpiryTierInput>>,
}

pub async fn companies_upsert(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpsertCompanyInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid companies.upsert input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Company name is required",
            )));
        }
    };
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Company name is required",
        )
        .with_zod_field_error("name", "Company name is required")));
    }
    let email = match parsed.email.as_deref() {
        Some(e) => match normalize_company_email(e) {
            Ok(v) => Some(v),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    if let Some(ref logo_url) = parsed.logo_url {
        if url::Url::parse(logo_url).is_err() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid logo URL",
            )
            .with_zod_field_error("logoUrl", "Invalid logo URL")));
        }
        if is_url_scheme_blocked(logo_url) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "URL scheme not permitted",
            )
            .with_zod_field_error("logoUrl", "URL scheme not permitted")));
        }
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "companies.upsert", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let device_id = active_device_id(ctx);
    let input = UpsertCompanyInput {
        name: parsed.name,
        tax_id: parsed.tax_id,
        address: parsed.address,
        phone: parsed.phone,
        email,
        logo_id: parsed.logo_id,
        logo_url: parsed.logo_url,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| upsert_company_tx(tx, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_company_err)?;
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

pub async fn companies_set_logo(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSetCompanyLogoInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid companies.setLogo input: {e}"),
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
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "companies.setLogo", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let device_id = active_device_id(ctx);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                set_company_logo_tx(
                    tx,
                    &tenant_id,
                    device_id.as_deref(),
                    parsed.logo_id.as_deref(),
                )
            })
            .map_err(map_company_err)?;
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

pub async fn companies_update_price_includes_tax(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdatePriceIncludesTaxInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid companies.updatePriceIncludesTax input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "priceIncludesTax is required",
            )));
        }
    };
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "companies.updatePriceIncludesTax", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated_at = db.with_immediate_tx(|tx| {
            update_price_includes_tax_tx(
                tx,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                parsed.price_includes_tax,
            )
        })?;
        Ok(ProcedureOutput::ok(json!({
            "priceIncludesTax": parsed.price_includes_tax,
            "updatedAt": updated_at,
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

pub async fn discount_settings_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateDiscountSettingsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid discountSettings.update input: {e}"),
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
    let tiers: Option<Vec<ExpiryDiscountTier>> = if let Some(raw_tiers) = parsed.expiry_tiers {
        if raw_tiers.is_empty() || raw_tiers.len() > 5 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "expiryTiers must contain between 1 and 5 tiers",
            )));
        }
        let mut out = Vec::with_capacity(raw_tiers.len());
        for t in raw_tiers {
            if !(1..=365).contains(&t.max_days) || !(1..=99).contains(&t.pct) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid expiry tier bounds",
                )));
            }
            out.push(ExpiryDiscountTier {
                max_days: t.max_days,
                pct: t.pct,
            });
        }
        Some(out)
    } else {
        None
    };

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "discountSettings.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_immediate_tx(|tx| {
            update_discount_settings_tx(tx, &tenant_id, tiers.as_deref())
        })?;
        Ok(ProcedureOutput::ok(json!({ "expiryTiers": out })))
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
struct UpdateTelemetryOptInInput {
    opted_in: bool,
}

pub async fn companies_update_telemetry_opt_in(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    // In hybrid proxy mode, Fastify keeps an in-memory telemetry opt-in cache
    // (`clearTelemetryOptInCacheForTenant`), so forward while upstream is attached.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "companies.updateTelemetryOptIn", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }
    let parsed: UpdateTelemetryOptInInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid updateTelemetryOptIn input: {err}"),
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

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let actor_id = user.id.clone();
    let opted_in = parsed.opted_in;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated_at = db.with_immediate_tx(|tx| {
            update_telemetry_opt_in_tx(tx, anchor.as_ref(), &tenant_id, &actor_id, opted_in)
        })?;
        Ok(ProcedureOutput::ok(json!({
            "telemetryOptIn": opted_in,
            "updatedAt": updated_at,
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
