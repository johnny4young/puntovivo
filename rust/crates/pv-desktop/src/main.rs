#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Native desktop shell spike for Puntovivo:
//! embeds `pv-trpc` (Axum + SQLCipher + native tRPC procedures) in the same
//! OS process and renders `apps/web/dist` inside the platform WebView
//! (WKWebView on macOS, WebView2 on Windows, WebKitGTK on Linux) via `tao` + `wry`.

mod installation;
mod setup_bridge;

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use pv_db::DbError;
use pv_db::audit::confirm_heads;
use pv_keystore::KeyError;
use pv_trpc::first_run::claim_installation;
use pv_trpc::{AppState, ServerConfig, build_router};
use serde_json::Value;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tracing_subscriber::EnvFilter;
use wry::{NewWindowResponse, PageLoadEvent, WebViewBuilder};

use crate::installation::Installation;
use crate::setup_bridge::{SetupBridge, reply_script, trusts_page};

enum UserEvent {
    PageLoaded(String),
    SetupClaimed { id: u64, result: Value },
    SmokeExit,
}

fn extract_http_origin(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("http://{authority}"))
}

fn is_loopback_http_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        match after_bracket.split_once(']') {
            Some((ipv6, port_part))
                if port_part.is_empty()
                    || (port_part.starts_with(':')
                        && port_part[1..].bytes().all(|b| b.is_ascii_digit())) =>
            {
                ipv6
            }
            _ => return false,
        }
    } else {
        match authority.split_once(':') {
            Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
            None => authority,
            _ => return false,
        }
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn is_url_within_origin(url: &str, allowed_origin: &str) -> bool {
    extract_http_origin(url).is_some_and(|origin| origin == allowed_origin)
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

struct EmbeddedServer {
    addr: SocketAddr,
    state: AppState,
    runtime: tokio::runtime::Handle,
}

/// A failure that ends the process. `Display` is the log line; `user_message` is the dialog.
#[derive(Debug)]
enum StartupError {
    PortTaken(SocketAddr),
    UpstreamIsSelf(SocketAddr),
    ExternalUrl,
    Key(KeyError),
    Database(DbError),
    Backend(String),
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PortTaken(addr) => write!(f, "{addr} is already in use by another program"),
            Self::UpstreamIsSelf(addr) => write!(
                f,
                "PUNTOVIVO_FASTIFY_UPSTREAM points at {addr}, the address of this app; start Fastify on another port and point the variable at it"
            ),
            Self::ExternalUrl => write!(
                f,
                "refused non-loopback PUNTOVIVO_DESKTOP_URL; only http:// loopback origins are allowed"
            ),
            Self::Key(err) => write!(f, "the secrets could not be read: {err}"),
            Self::Database(err) => write!(f, "database open failed: {err}"),
            Self::Backend(detail) => f.write_str(detail),
        }
    }
}

impl StartupError {
    fn user_message(&self) -> String {
        match self {
            Self::PortTaken(addr) => format!(
                "Otro programa está usando el puerto {}, que Puntovivo necesita. Cierre ese programa u otra ventana de Puntovivo y vuelva a intentarlo.",
                addr.port()
            ),
            Self::UpstreamIsSelf(addr) => format!(
                "Fastify está configurado en el puerto {}, el mismo que usa Puntovivo. Inicie Fastify en otro puerto y actualice PUNTOVIVO_FASTIFY_UPSTREAM.",
                addr.port()
            ),
            Self::ExternalUrl => "PUNTOVIVO_DESKTOP_URL debe ser una dirección http:// de este equipo. Corríjala o quítela y vuelva a intentarlo.".to_string(),
            Self::Key(err) => key_message(err),
            Self::Database(err) => database_message(err),
            Self::Backend(detail) => support_message(detail),
        }
    }
}

/// Only for what a version with Electron left: it cannot open the data of a business made here.
const USE_PREVIOUS_VERSION: &str = "Sus datos no cambiaron. Abra una vez la versión de Puntovivo que usaba antes, ciérrela y vuelva a intentarlo.";
const KEEP_FOLDER: &str = "No borre la carpeta de datos ni la abra con otra versión de Puntovivo";

fn key_message(err: &KeyError) -> String {
    match err {
        KeyError::StoreUnavailable(_) => "El sistema no dio acceso al lugar donde se guarda la clave de sus datos. Desbloquee el llavero o inicie sesión de nuevo, acepte el permiso si aparece y vuelva a intentarlo. No se creó ni se cambió nada.".to_string(),
        KeyError::PreviousKeyUnreadable(detail) => format!(
            "No se pudo leer la clave que guardó la versión de Puntovivo que usaba antes. Sus datos no cambiaron: no borre la carpeta de datos. Si el sistema pide permiso para usar la clave, acéptelo. Si continúa, envíe este detalle a soporte. Si esta versión todavía no ha abierto sus datos, puede seguir con la que usaba antes:\n\n{detail}"
        ),
        KeyError::Missing | KeyError::Wrong => format!(
            "Este equipo tiene datos de Puntovivo, pero no la clave que los abre. Sus datos no cambiaron. Entre con el usuario del sistema que instaló Puntovivo. Si no lo tiene, escriba a soporte. {KEEP_FOLDER}."
        ),
        KeyError::HistoryNotSigned => history_message(&err.to_string()),
        KeyError::AuditStateUnreadable { detail, is_upgraded: true } => format!(
            "No se pudo leer el control de su historial de auditoría. Si el sistema pide permiso, acéptelo. Esta versión ya actualizó sus datos: {KEEP_FOLDER}. Si continúa, envíe este detalle a soporte:\n\n{detail}"
        ),
        KeyError::AuditStateUnreadable { detail, is_upgraded: false } => format!(
            "Una versión de Puntovivo anterior a la 1.16 guardó el control de su historial de auditoría y no se pudo leer aquí. Sus datos no cambiaron. Si el sistema pide permiso, acéptelo. Si continúa, instale Puntovivo 1.16, ábralo una vez, ciérrelo y vuelva a instalar esta versión.\n\n{detail}"
        ),
        KeyError::Unfinished(_) => format!(
            "La versión anterior de Puntovivo no terminó una operación con la base de datos. {USE_PREVIOUS_VERSION}"
        ),
        KeyError::ClearText => format!("La base de datos todavía no tiene protección. {USE_PREVIOUS_VERSION}"),
        KeyError::Database(detail) => support_message(detail),
    }
}

fn database_message(err: &DbError) -> String {
    match err {
        DbError::MissingEncryptionKey => "Falta la clave que protege la base de datos (PUNTOVIVO_DB_KEY). Puntovivo no guarda datos sin protección.".to_string(),
        DbError::MissingDatabasePath(_) => "Falta indicar el archivo de la base de datos. Escriba la ruta completa en PUNTOVIVO_DB_PATH.".to_string(),
        DbError::InUse => "Otro programa tiene abierta la base de datos. Cierre las otras ventanas de Puntovivo, también la versión anterior, y vuelva a intentarlo.".to_string(),
        DbError::SchemaNewer { .. } => "Una versión más reciente de Puntovivo ya actualizó la base de datos. Instale la última versión para continuar.".to_string(),
        DbError::SchemaUntracked => format!("La base de datos es de una versión muy antigua. {USE_PREVIOUS_VERSION}"),
        DbError::InsufficientDiskSpace { needed_mb, free_mb } => format!(
            "Falta espacio para actualizar la base de datos: se necesitan {needed_mb} MB y hay {free_mb} MB libres. Libere espacio y vuelva a intentarlo. Sus datos no cambiaron."
        ),
        DbError::PreMigrationBackup(_) | DbError::Migration { .. } | DbError::MigrationOrphans => format!(
            "No se pudo actualizar la base de datos. Sus datos no cambiaron y puede seguir con la versión que usaba antes de actualizar. Envíe este detalle a soporte:\n\n{err}"
        ),
        DbError::AuditAnchor(_) => history_message(&err.to_string()),
        err if err.is_unreadable() => "La clave no abre la base de datos, o el archivo está dañado. Sus datos no cambiaron.".to_string(),
        err => support_message(&err.to_string()),
    }
}

fn history_message(detail: &str) -> String {
    format!(
        "El historial de auditoría no coincide con el que guardó este equipo. Sus datos no se borraron. Si restauró o copió la base de datos a mano, vuelva a poner la original. {KEEP_FOLDER}. Envíe este detalle a soporte:\n\n{detail}"
    )
}

fn support_message(detail: &str) -> String {
    format!(
        "Reinicie el equipo y vuelva a intentarlo. Si el problema continúa, envíe este detalle a soporte:\n\n{detail}"
    )
}

/// Automated runs and sessions without a display have nobody to close a dialog.
fn can_show_dialog(is_set: impl Fn(&str) -> bool) -> bool {
    let has_display =
        cfg!(any(windows, target_os = "macos")) || is_set("DISPLAY") || is_set("WAYLAND_DISPLAY");
    has_display && !is_set("CI") && !is_set("PUNTOVIVO_DESKTOP_SMOKE_MS")
}

fn exit_with(err: &StartupError) -> ! {
    eprintln!("pv-desktop failed to start: {err}");
    if can_show_dialog(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty())) {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("No se pudo abrir Puntovivo")
            .set_description(err.user_message())
            .show();
    }
    std::process::exit(1);
}

/// The page opens at `localhost`, so a program on any loopback address has the port, even one
/// that would let 127.0.0.1 be bound next to it.
async fn is_port_taken(port: u16) -> bool {
    for ip in [
        IpAddr::from(Ipv4Addr::LOCALHOST),
        Ipv6Addr::LOCALHOST.into(),
    ] {
        let connect = tokio::net::TcpStream::connect((ip, port));
        if matches!(
            tokio::time::timeout(Duration::from_millis(200), connect).await,
            Ok(Ok(_))
        ) {
            return true;
        }
    }
    false
}

async fn listen(addr: SocketAddr) -> Result<tokio::net::TcpListener, StartupError> {
    if addr.port() != 0 && is_port_taken(addr.port()).await {
        return Err(StartupError::PortTaken(addr));
    }
    tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => StartupError::PortTaken(addr),
            _ => StartupError::Backend(format!("bind {addr} failed: {e}")),
        })
}

/// Points `cfg` at the data of the installed app when nobody chose a database.
fn find_installation(cfg: &mut ServerConfig) -> Result<Option<Installation>, StartupError> {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if cfg.upstream_fastify_url.is_some() || is_set("PUNTOVIVO_DB_PATH") {
        return Ok(None);
    }
    let found = Installation::find(
        cfg!(debug_assertions),
        std::env::consts::OS,
        std::env::home_dir(),
        |name| std::env::var_os(name),
    )
    .map_err(StartupError::Backend)?;
    if let Some(found) = &found {
        found.select(cfg).map_err(StartupError::Backend)?;
    }
    Ok(found)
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
    let explicit_port = std::env::var("PUNTOVIVO_RS_PORT")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    // The bundled web app calls the API at this port, so no other one can replace it.
    if !explicit_port {
        cfg.bind_addr = "127.0.0.1:8090".parse().expect("valid loopback addr");
    }
    // Checked before binding, so it fails the same way whether or not Fastify is already up.
    if cfg.forwards_to(cfg.bind_addr) {
        exit_with(&StartupError::UpstreamIsSelf(cfg.bind_addr));
    }
    // As in packaged Electron, inherited variables never make a release build a development one.
    cfg.is_development &= cfg!(debug_assertions);
    cfg.exclusive_database = true;
    let installation = find_installation(&mut cfg).unwrap_or_else(|err| exit_with(&err));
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
    let (ready_tx, ready_rx) = mpsc::channel::<Result<EmbeddedServer, StartupError>>();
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
                    let _ =
                        ready_tx.send(Err(StartupError::Backend(format!("tokio runtime: {e}"))));
                    return;
                }
            };

            rt.block_on(async move {
                let listener = match listen(server_cfg.bind_addr).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let local_addr = match listener.local_addr() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = ready_tx.send(Err(StartupError::Backend(format!(
                            "local_addr failed: {e}"
                        ))));
                        return;
                    }
                };
                let mut runtime_cfg = server_cfg;
                for origin in [
                    format!("http://{local_addr}"),
                    format!("http://localhost:{}", local_addr.port()),
                ] {
                    if !runtime_cfg.cors_origins.iter().any(|o| o == &origin) {
                        runtime_cfg.cors_origins.push(origin);
                    }
                }

                if let Some(installation) = installation
                    && let Err(e) = installation.unlock(&mut runtime_cfg)
                {
                    let _ = ready_tx.send(Err(StartupError::Key(e)));
                    return;
                }
                let state = match AppState::open(runtime_cfg) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(StartupError::Database(e)));
                        return;
                    }
                };
                let app = build_router(state.clone());
                let _ = ready_tx.send(Ok(EmbeddedServer {
                    addr: local_addr,
                    state,
                    runtime: tokio::runtime::Handle::current(),
                }));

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

    let EmbeddedServer {
        addr,
        state,
        runtime,
    } = match ready_rx.recv() {
        Ok(Ok(server)) => server,
        Ok(Err(err)) => exit_with(&err),
        Err(_) => exit_with(&StartupError::Backend(
            "embedded backend thread terminated unexpectedly".to_string(),
        )),
    };

    let default_origin = if addr.ip().is_loopback() {
        format!("http://localhost:{}", addr.port())
    } else {
        format!("http://{addr}")
    };
    let app_url = match std::env::var("PUNTOVIVO_DESKTOP_URL")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(custom) => {
            if extract_http_origin(&custom).is_some_and(|o| is_loopback_http_origin(&o)) {
                custom
            } else {
                exit_with(&StartupError::ExternalUrl);
            }
        }
        None => format!("{default_origin}/"),
    };
    let allowed_origin = extract_http_origin(&app_url).unwrap_or_else(|| default_origin.clone());

    tracing::info!(
        pid = std::process::id(),
        url = %app_url,
        static_web = has_static_web,
        "pv-desktop embedded server ready"
    );

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy_for_load = event_loop.create_proxy();
    let proxy_for_smoke = event_loop.create_proxy();

    // Build hidden first so calling set_visible(true) after WebView creation
    // issues ShowWindow(SW_SHOW) rather than inheriting SW_HIDE from a hidden
    // launcher via SW_SHOWDEFAULT, and avoids a white flash before WebView2 attaches.
    let window = WindowBuilder::new()
        .with_title("Puntovivo (Rust Native WebView)")
        .with_inner_size(LogicalSize::new(1280.0, 800.0))
        .with_visible(false)
        .build(&event_loop)
        .expect("build native window");

    let nav_origin = allowed_origin.clone();
    let mut webview_builder = WebViewBuilder::new()
        .with_url(&app_url)
        .with_devtools(cfg!(debug_assertions))
        .with_navigation_handler(move |url| {
            let allowed = is_url_within_origin(&url, &nav_origin);
            if !allowed {
                tracing::warn!(url = %url, "pv-desktop blocked external navigation");
            }
            allowed
        })
        .with_new_window_req_handler(|url, _features| {
            tracing::warn!(url = %url, "pv-desktop blocked popup/new-window request");
            NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = proxy_for_load.send_event(UserEvent::PageLoaded(url));
            }
        });

    let open_state = state.clone();
    let own_origins = [default_origin, format!("http://{addr}")];
    if state.awaits_first_run()
        && trusts_page(&allowed_origin, &own_origins, cfg!(debug_assertions))
    {
        let bridge = SetupBridge::new(allowed_origin);
        let proxy_for_setup = event_loop.create_proxy();
        webview_builder = webview_builder
            .with_initialization_script(bridge.script())
            .with_ipc_handler(move |message| {
                let sender = message.uri().to_string();
                let Some(claim) = bridge.accept(&sender, message.body()) else {
                    tracing::warn!("pv-desktop refused a setup message from an untrusted page");
                    return;
                };
                let (state, proxy) = (state.clone(), proxy_for_setup.clone());
                runtime.spawn(async move {
                    let result = claim_installation(&state, claim.input).await;
                    let _ = proxy.send_event(UserEvent::SetupClaimed {
                        id: claim.id,
                        result,
                    });
                });
            });
    }
    let webview = webview_builder
        .build(&window)
        .expect("build native platform webview");

    window.set_visible(true);
    window.set_focus();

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
            Event::UserEvent(UserEvent::SetupClaimed { id, result }) => {
                if webview.evaluate_script(&reply_script(id, &result)).is_err() {
                    tracing::error!("pv-desktop could not deliver the setup result to the page");
                }
            }
            Event::UserEvent(UserEvent::SmokeExit) => {
                tracing::info!("pv-desktop smoke timer elapsed; exiting cleanly");
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                let anchor_key = open_state.audit_anchor.as_ref();
                if let Err(err) = open_state
                    .db
                    .with_conn(|conn| confirm_heads(conn, anchor_key))
                {
                    tracing::error!(error = %err, "the audit history was not confirmed on exit");
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_port_held_on_any_loopback_address_is_taken() {
        for holder in ["127.0.0.1:0", "[::1]:0", "[::]:0", "0.0.0.0:0"] {
            let held = tokio::net::TcpListener::bind(holder).await.unwrap();
            let port = held.local_addr().unwrap().port();
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let refused = listen(addr).await;
            assert!(
                matches!(refused, Err(StartupError::PortTaken(taken)) if taken == addr),
                "{holder}: {refused:?}"
            );
            drop(held);
            assert_eq!(listen(addr).await.unwrap().local_addr().unwrap(), addr);
        }
    }

    #[test]
    fn dialogs_stay_out_of_automated_runs() {
        let with = |vars: &'static [&str]| can_show_dialog(|name| vars.contains(&name));
        assert!(with(&["DISPLAY"]));
        assert!(!with(&["DISPLAY", "CI"]));
        assert!(!with(&["DISPLAY", "PUNTOVIVO_DESKTOP_SMOKE_MS"]));
    }

    #[test]
    fn validates_loopback_origins_and_blocks_external_navigation() {
        assert!(is_loopback_http_origin("http://127.0.0.1:8090"));
        assert!(is_loopback_http_origin("http://localhost:3000"));
        assert!(is_loopback_http_origin("http://[::1]:8090"));
        assert!(!is_loopback_http_origin("https://evil.example"));
        assert!(!is_loopback_http_origin("file:///etc/passwd"));
        assert!(!is_loopback_http_origin("http://127.0.0.1@evil.example"));

        assert!(is_url_within_origin(
            "http://127.0.0.1:8090/sales",
            "http://127.0.0.1:8090"
        ));
        assert!(!is_url_within_origin(
            "http://127.0.0.1:9999/sales",
            "http://127.0.0.1:8090"
        ));
        assert!(!is_url_within_origin(
            "https://example.com/",
            "http://127.0.0.1:8090"
        ));
    }
}
