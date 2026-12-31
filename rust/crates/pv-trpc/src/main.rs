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

    let opened = AppState::open(config).and_then(|state| {
        let setup_token = state.setup_token()?;
        Ok((state, setup_token))
    });
    let (state, setup_token) = opened.unwrap_or_else(|err| {
        eprintln!("pv-trpc failed to start: {err}");
        std::process::exit(1);
    });
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .expect("failed to bind TCP listener");
    let local_addr = listener.local_addr().expect("local addr");
    if let Some(token) = setup_token {
        // A secret for the operator's terminal: stdout only, never the log.
        println!("  First use: open Puntovivo on this computer to create your business.");
        println!("  Installation code: {token}");
        println!("  Keep this code private. It expires on setup completion or server restart.");
    }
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
