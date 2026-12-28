//! Native desktop shell spike for Puntovivo:
//! embeds `pv-trpc` (Axum + SQLCipher + 54 native procedures) in the same
//! OS process and renders `apps/web/dist` inside the platform WebView
//! (WKWebView on macOS, WebView2 on Windows, WebKitGTK on Linux) via `tao` + `wry`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use pv_trpc::{AppState, ServerConfig, build_router};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tracing_subscriber::EnvFilter;
use wry::{PageLoadEvent, WebViewBuilder};

#[derive(Debug)]
enum UserEvent {
    PageLoaded(String),
    SmokeExit,
}

fn resolve_web_dist_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("PUNTOVIVO_WEB_DIST_DIR")
        && !explicit.is_empty()
    {
        let p = PathBuf::from(explicit);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    for candidate in ["apps/web/dist", "../apps/web/dist", "../../apps/web/dist"] {
        let p = PathBuf::from(candidate);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    None
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let smoke_exit_ms: Option<u64> = std::env::var("PUNTOVIVO_DESKTOP_SMOKE_MS")
        .ok()
        .and_then(|s| s.parse().ok());

    let mut cfg = ServerConfig::from_env();
    // Default to ephemeral loopback port and 2-connection SQLCipher pool in desktop mode.
    if std::env::var("PUNTOVIVO_RS_PORT").is_err() {
        cfg.bind_addr = "127.0.0.1:0".parse().expect("valid loopback addr");
    }
    if std::env::var("PUNTOVIVO_DB_POOL_SIZE").is_err() {
        cfg.db_pool_size = 2;
    }
    if cfg.static_web_dir.is_none() {
        cfg.static_web_dir = resolve_web_dist_dir();
    }
    let has_static_web = cfg
        .static_web_dir
        .as_ref()
        .is_some_and(|d| d.join("index.html").is_file());
    if !has_static_web {
        tracing::warn!(
            "apps/web/dist not found; set PUNTOVIVO_WEB_DIST_DIR or build @puntovivo/web first"
        );
    }

    // Boot embedded pv-trpc HTTP server on a background Tokio runtime inside this same process.
    let (ready_tx, ready_rx) = mpsc::channel::<Result<SocketAddr, String>>();
    let server_cfg = cfg.clone();
    std::thread::Builder::new()
        .name("pv-embedded-server".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("tokio runtime: {e}")));
                    return;
                }
            };

            rt.block_on(async move {
                let listener = match tokio::net::TcpListener::bind(server_cfg.bind_addr).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("bind failed: {e}")));
                        return;
                    }
                };
                let local_addr = match listener.local_addr() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("local_addr failed: {e}")));
                        return;
                    }
                };
                let origin = format!("http://{local_addr}");
                let mut runtime_cfg = server_cfg;
                if !runtime_cfg.cors_origins.iter().any(|o| o == &origin) {
                    runtime_cfg.cors_origins.push(origin);
                }

                let state = match AppState::open(runtime_cfg) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("database open failed: {e}")));
                        return;
                    }
                };
                let app = build_router(state);
                let _ = ready_tx.send(Ok(local_addr));

                if let Err(e) = axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                {
                    tracing::error!(error = %e, "embedded pv-trpc server exited with error");
                }
            });
        })
        .expect("spawn embedded server thread");

    let addr = match ready_rx.recv() {
        Ok(Ok(addr)) => addr,
        Ok(Err(msg)) => {
            eprintln!("pv-desktop failed to start embedded backend: {msg}");
            std::process::exit(1);
        }
        Err(_) => {
            eprintln!("pv-desktop embedded backend thread terminated unexpectedly");
            std::process::exit(1);
        }
    };

    let app_url = std::env::var("PUNTOVIVO_DESKTOP_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("http://{addr}/"));

    tracing::info!(
        pid = std::process::id(),
        url = %app_url,
        static_web = has_static_web,
        "pv-desktop embedded server ready"
    );

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy_for_load = event_loop.create_proxy();
    let proxy_for_smoke = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("Puntovivo (Rust Native WebView)")
        .with_inner_size(LogicalSize::new(1280.0, 800.0))
        .build(&event_loop)
        .expect("build native window");

    let _webview = WebViewBuilder::new()
        .with_url(&app_url)
        .with_devtools(cfg!(debug_assertions))
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = proxy_for_load.send_event(UserEvent::PageLoaded(url));
            }
        })
        .build(&window)
        .expect("build native platform webview");

    if let Some(ms) = smoke_exit_ms {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            let _ = proxy_for_smoke.send_event(UserEvent::SmokeExit);
        });
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::PageLoaded(loaded_url)) => {
                tracing::info!(url = %loaded_url, "pv-desktop webview page finished loading");
            }
            Event::UserEvent(UserEvent::SmokeExit) => {
                tracing::info!("pv-desktop smoke timer elapsed; exiting cleanly");
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
