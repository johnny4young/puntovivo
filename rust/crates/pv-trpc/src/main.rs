//! Entry point for `pv-trpc`, Puntovivo's Rust Strangler Fig front-door.

use std::net::SocketAddr;

use pv_trpc::{AppState, ServerConfig, build_router};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = ServerConfig::from_env();
    let bind_addr = config.bind_addr;
    let upstream = config
        .upstream_fastify_url
        .clone()
        .unwrap_or_else(|| "(standalone)".to_string());

    let state = AppState::open(config).expect("failed to initialize pv-trpc database state");
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .expect("failed to bind TCP listener");
    let local_addr = listener.local_addr().expect("local addr");
    tracing::info!(
        address = %local_addr,
        upstream = %upstream,
        "pv-trpc front-door listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("axum server exited with error");
}
