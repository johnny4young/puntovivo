//! The only place that builds an outgoing HTTP client, so every one trusts the same certificates.

use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

use rustls_platform_verifier::BuilderVerifierExt;

/// A client without a timeout, for requests that stream.
#[allow(clippy::disallowed_methods)]
pub(crate) fn builder() -> reqwest::ClientBuilder {
    with_tls(reqwest::Client::builder(), tls_config())
}

pub(crate) fn builder_with_timeout(timeout: Duration) -> reqwest::ClientBuilder {
    builder().timeout(timeout)
}

/// Without system certificates only https fails: a local Ollama needs none.
fn with_tls(
    builder: reqwest::ClientBuilder,
    tls: Result<rustls::ClientConfig, rustls::Error>,
) -> reqwest::ClientBuilder {
    match tls {
        Ok(config) => builder.use_preconfigured_tls(config),
        Err(error) => {
            static WARNED: Once = Once::new();
            WARNED.call_once(
                || tracing::warn!(%error, "no system certificates; https requests will fail"),
            );
            builder
        }
    }
}

/// Checks certificates with the operating system, so a store behind an
/// inspecting proxy works once its root certificate is installed.
// ring is deprecated only for lacking post-quantum key exchange; aws-lc-rs adds a C build.
#[allow(deprecated)]
fn tls_config() -> Result<rustls::ClientConfig, rustls::Error> {
    static CONFIG: OnceLock<rustls::ClientConfig> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config.clone());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(CONFIG.get_or_init(|| config).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[allow(clippy::disallowed_methods)]
    async fn plain_http_works_on_a_machine_without_certificates() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/", axum::routing::get(|| async { "ollama" }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let missing = Err(rustls::Error::General("no certificates".to_string()));
        let client = with_tls(reqwest::Client::builder(), missing)
            .build()
            .unwrap();
        let answer = client.get(url).send().await.unwrap().text().await.unwrap();
        assert_eq!(answer, "ollama");
    }
}
