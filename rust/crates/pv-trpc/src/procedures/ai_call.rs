//! One metered AI provider call: who made it, what it cost and how its budget
//! hold is settled. Every audit row of a call goes through [`AiCall`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use pv_db::DbPool;
use pv_db::ai::{
    AiBudgetReservation, AiProviderId, AiSettings, RecordAiCallArgs, TokenUsage,
    calculate_cost_usd, record_ai_call, settle_ai_budget,
};

use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai_providers::{
    ProviderCallError, has_usable_remote_usage, is_provider_configured, verify_provider_model,
};

const PROVIDER_ERROR: &str = "AI_PROVIDER_ERROR";

pub(super) fn provider_failed(message: &str) -> TrpcError {
    TrpcError::new(TrpcCode::BadGateway, message).with_error_code(PROVIDER_ERROR)
}

/// A refused Ollama cloud model keeps its own error; the rest use `message`.
pub(super) fn provider_call_failed(err: &ProviderCallError, message: &str) -> TrpcError {
    err.to_domain_trpc_error()
        .unwrap_or_else(|| provider_failed(message))
}

pub(super) fn require_configured(provider: AiProviderId) -> Result<(), TrpcError> {
    if is_provider_configured(provider) {
        return Ok(());
    }
    Err(TrpcError::new(
        TrpcCode::BadRequest,
        format!(
            "Provider {} is not configured (set the API key env var)",
            provider.as_str()
        ),
    )
    .with_error_code(PROVIDER_ERROR))
}

pub(super) fn require_budget(settings: &AiSettings) -> Result<(), TrpcError> {
    if settings.monthly_budget_usd > 0.0 {
        return Ok(());
    }
    Err(
        TrpcError::new(TrpcCode::BadRequest, "AI monthly budget is zero")
            .with_error_code("AI_BUDGET_EXCEEDED"),
    )
}

/// Upper bound of a call's tokens: a token covers at least one byte of the prompt, and the
/// margin covers the message wrapping.
pub(super) fn most_tokens(prompt: &str, max_output_tokens: u64) -> TokenUsage {
    let tokens = |count: usize| i64::try_from(count).unwrap_or(i64::MAX);
    TokenUsage {
        input_tokens: tokens(prompt.len().saturating_add(500)),
        output_tokens: i64::try_from(max_output_tokens).unwrap_or(i64::MAX),
        ..TokenUsage::default()
    }
}

/// Tenants whose whole catalog is being embedded. One process serves a database, so memory is
/// enough to keep a second click from paying for it twice.
#[derive(Clone, Default)]
pub(crate) struct CatalogRuns(Arc<Mutex<HashSet<String>>>);

/// Ends the run when dropped, also after a failure or a panic.
pub(super) struct CatalogRun {
    runs: CatalogRuns,
    tenant_id: String,
}

impl CatalogRuns {
    fn tenants(&self) -> MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` while another run of the tenant is going on.
    pub(super) fn start(&self, tenant_id: &str) -> Option<CatalogRun> {
        let started = self.tenants().insert(tenant_id.to_string());
        started.then(|| CatalogRun {
            runs: self.clone(),
            tenant_id: tenant_id.to_string(),
        })
    }

    pub(super) fn is_running(&self, tenant_id: &str) -> bool {
        self.tenants().contains(tenant_id)
    }
}

impl Drop for CatalogRun {
    fn drop(&mut self) {
        self.runs.tenants().remove(&self.tenant_id);
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CallCost {
    usage: TokenUsage,
    pub(super) usd: f64,
    state: &'static str,
}

impl CallCost {
    fn new(state: &'static str, usage: TokenUsage, usd: f64) -> Self {
        Self { usage, usd, state }
    }

    pub(super) fn not_incurred() -> Self {
        Self::new("not_incurred", TokenUsage::default(), 0.0)
    }

    /// The provider may have billed the call; an admin must reconcile the hold.
    pub(super) fn unknown(usage: TokenUsage) -> Self {
        Self::new("unknown", usage, 0.0)
    }

    pub(super) fn estimated(usage: TokenUsage, usd: f64) -> Self {
        Self::new("estimated", usage, usd)
    }

    pub(super) fn metered(provider: AiProviderId, usage: TokenUsage, usd: f64) -> Self {
        let state = if provider == AiProviderId::Ollama {
            "local_zero"
        } else {
            "estimated"
        };
        Self::new(state, usage, usd)
    }

    pub(super) fn from_usage(
        provider: AiProviderId,
        model_id: &str,
        usage: Option<TokenUsage>,
    ) -> Self {
        let tokens = usage.unwrap_or_default();
        if provider == AiProviderId::Ollama || has_usable_remote_usage(usage.as_ref()) {
            let usd = calculate_cost_usd(provider, model_id, tokens);
            Self::metered(provider, tokens, usd)
        } else {
            Self::unknown(tokens)
        }
    }

    pub(super) fn from_failure(
        provider: AiProviderId,
        model_id: &str,
        err: &ProviderCallError,
    ) -> Self {
        let remote = provider != AiProviderId::Ollama;
        if err.is_ollama_cloud_refusal() || (remote && err.is_definitive_rejection()) {
            return Self::not_incurred();
        }
        let usage = match err {
            ProviderCallError::ParseFailure { usage, .. } => *usage,
            _ => None,
        };
        Self::from_usage(provider, model_id, usage)
    }

    /// For a small call, closes an unknown cost at the most it can have cost. The budget is never
    /// undercounted, and one timeout does not stop the tenant's AI until it is reconciled.
    pub(super) fn or_at_most(
        self,
        provider: AiProviderId,
        model_id: &str,
        most: Option<TokenUsage>,
    ) -> Self {
        match most {
            Some(usage) if self.is_unknown() => Self::metered(
                provider,
                usage,
                calculate_cost_usd(provider, model_id, usage),
            ),
            _ => self,
        }
    }

    pub(super) fn is_unknown(&self) -> bool {
        self.state == "unknown"
    }
}

#[derive(Clone)]
pub(super) struct AiCall {
    pub(super) db: DbPool,
    pub(super) tenant_id: String,
    pub(super) site_id: Option<String>,
    pub(super) scope_site_ids: Option<Vec<String>>,
    pub(super) user_id: Option<String>,
    pub(super) feature: &'static str,
    pub(super) response_mode: Option<&'static str>,
    pub(super) provider_id: &'static str,
    pub(super) model_id: String,
    pub(super) started_at: Instant,
}

impl AiCall {
    pub(super) fn elapsed_ms(&self) -> i64 {
        i64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    fn audit_row<'a>(
        &'a self,
        cost: CallCost,
        duration_ms: i64,
        error_code: Option<&'a str>,
    ) -> RecordAiCallArgs<'a> {
        RecordAiCallArgs {
            id: None,
            tenant_id: &self.tenant_id,
            site_id: self.site_id.as_deref(),
            scope_site_ids: self.scope_site_ids.as_deref(),
            user_id: self.user_id.as_deref(),
            feature: self.feature,
            response_mode: self.response_mode,
            provider_id: self.provider_id,
            model_id: &self.model_id,
            input_tokens: cost.usage.input_tokens,
            output_tokens: cost.usage.output_tokens,
            cache_read_tokens: cost.usage.cache_read_tokens,
            cache_write_tokens: cost.usage.cache_write_tokens,
            cost_usd: cost.usd,
            cost_state: cost.state,
            duration_ms,
            error_code,
            created_at: None,
        }
    }

    /// Audits a call that stopped before admission, so it holds no budget.
    pub(super) fn record_not_sent(&self, error_code: &str) {
        let row = self.audit_row(
            CallCost::not_incurred(),
            self.elapsed_ms(),
            Some(error_code),
        );
        let _ = self.db.with_conn(|conn| record_ai_call(conn, &row));
    }

    pub(super) async fn verify_model(
        &self,
        provider: AiProviderId,
        retry: bool,
        failure_message: &str,
    ) -> Result<(), TrpcError> {
        let Err(err) = verify_provider_model(provider, &self.model_id, retry).await else {
            return Ok(());
        };
        self.record_not_sent(err.error_code(PROVIDER_ERROR));
        Err(provider_call_failed(&err, failure_message))
    }

    /// Writes the audit row and closes the hold together. An unknown cost keeps the hold.
    pub(super) fn settle(
        &self,
        reservation: &AiBudgetReservation,
        cost: CallCost,
        duration_ms: i64,
        error_code: Option<&str>,
    ) -> Result<String, TrpcError> {
        let row = self.audit_row(cost, duration_ms, error_code);
        settle_ai_budget(&self.db, reservation, &row, cost.is_unknown()).map_err(|_| {
            tracing::error!(
                tenant_id = %reservation.tenant_id,
                reservation_id = %reservation.id,
                "AI budget settlement failed"
            );
            provider_failed("AI call could not be recorded")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejection() -> ProviderCallError {
        ProviderCallError::DefinitiveRejection {
            status: Some(401),
            message: String::new(),
        }
    }

    fn parse_failure(usage: Option<TokenUsage>) -> ProviderCallError {
        ProviderCallError::ParseFailure {
            usage,
            audio_duration_seconds: None,
            message: String::new(),
        }
    }

    #[test]
    fn failures_keep_the_hold_only_when_the_provider_may_have_billed() {
        let used = Some(TokenUsage {
            input_tokens: 10,
            ..TokenUsage::default()
        });
        let timeout = ProviderCallError::UncertainFailure {
            status: None,
            message: String::new(),
        };
        let refused = ProviderCallError::OllamaCloudRefused("m:cloud".to_string());
        let (remote, local) = (AiProviderId::Openai, AiProviderId::Ollama);
        for (provider, err, state) in [
            (remote, rejection(), "not_incurred"),
            (remote, timeout, "unknown"),
            (remote, parse_failure(None), "unknown"),
            (remote, parse_failure(used), "estimated"),
            (local, refused, "not_incurred"),
            (local, rejection(), "local_zero"),
            (local, parse_failure(used), "local_zero"),
        ] {
            let cost = CallCost::from_failure(provider, "gpt-6-luna", &err);
            assert_eq!(cost.state, state, "{provider:?} {err:?}");
            assert_eq!(cost.is_unknown(), state == "unknown");
            assert_eq!(cost.usd > 0.0, state == "estimated");
        }
    }
}
