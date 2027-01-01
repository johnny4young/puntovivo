//! Axum front-door server for Puntovivo's Rust Strangler Fig backend.

pub mod context;
pub mod edge;
pub mod envelope;
pub mod error;
pub mod first_run;
mod http_client;
pub mod procedures;
pub mod proxy;
pub mod security;
pub mod sse;
pub mod trpc;

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Method, Request, Response, header};
use axum::middleware::{self, Next};
use axum::routing::{any, get, post};
use base64::Engine as _;
use pv_db::audit::AuditAnchorKey;
use pv_db::audit_anchor::{AuditAnchorStore, AuditState};
use pv_db::installation::InstallationSetupController;
use pv_db::schema::{self, StartOptions};
use pv_db::{DatabaseConfig, DbError, DbPool};
use rand::RngCore;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::proxy::FastifyProxy;
use crate::sse::SseHub;
use crate::trpc::RouteTable;

/// Mirrors `SERVER_BODY_LIMIT_BYTES` (~14.3 MiB for 10 MB OCR base64 payloads).
pub const SERVER_BODY_LIMIT_BYTES: usize = 15 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub db_path: String,
    pub encryption_key: Option<String>,
    /// Allows a database in clear text and the default path, which depends on the folder.
    pub is_development: bool,
    pub busy_timeout_ms: u32,
    pub db_pool_size: usize,
    pub db_cache_size_kb: i32,
    pub db_mmap_size_bytes: u64,
    pub jwt_secret: String,
    pub authority_mode: String,
    pub app_version: String,
    pub upstream_fastify_url: Option<String>,
    pub cors_origins: Vec<String>,
    pub force_secure_cookies: bool,
    pub disabled_procedures: HashSet<String>,
    pub internal_publish_token: Option<String>,
    pub audit_anchor_key: Option<String>,
    /// Seals the secrets of external order connectors instead of the database key.
    pub external_order_key: Option<String>,
    /// The state of the audit chain that a desktop installation keeps outside the database.
    pub audit_state: Option<AuditState>,
    /// Refuses to start while another program has the database open.
    pub exclusive_database: bool,
    pub static_web_dir: Option<PathBuf>,
    pub global_rate_limit_max: u32,
}

/// Keep in step with `packages/server/src/server/jwt-secret.ts`.
const PLACEHOLDER_SECRETS: &[&str] = &[
    "admin",
    "changeme",
    "development",
    "devsecret",
    "jwtsecret",
    "localhost",
    "password",
    "puntovivo",
    "secret",
    "testsecret",
    "testsecretnonempty",
    "testsecretmustbenonempty",
    "12345678901234567890123456789012",
];

/// Ignores case and punctuation, and catches a placeholder repeated to reach the length.
fn is_placeholder_secret(secret: &str) -> bool {
    let normalized: String = secret
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    normalized.is_empty()
        || normalized.contains("devjwtsecret")
        || PLACEHOLDER_SECRETS.iter().any(|placeholder| {
            placeholder
                .chars()
                .cycle()
                .zip(normalized.chars())
                .all(|(expected, actual)| expected == actual)
        })
}

fn generate_ephemeral_jwt_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Validates JWT secret & LAN origin policy matching `packages/server/src/server/config.ts`.
pub fn validate_security_policy(
    authority_mode: &str,
    runtime_env: &str,
    explicit_jwt_secret: Option<&str>,
    allowed_lan_origins: &[String],
) -> Result<String, String> {
    let is_site_hub = authority_mode == "site_hub";
    let is_prod = runtime_env.eq_ignore_ascii_case("production");

    let check_strength = |secret: &str| -> Vec<&'static str> {
        let mut errs = Vec::new();
        if secret.len() < 32 {
            errs.push("at least 32 characters");
        }
        let unique: HashSet<char> = secret.chars().collect();
        if unique.len() < 8 {
            errs.push("at least 8 distinct characters");
        }
        if is_placeholder_secret(secret) {
            errs.push("non-placeholder value");
        }
        errs
    };

    if is_site_hub {
        let mut missing = Vec::new();
        match explicit_jwt_secret {
            None => {
                missing.push("JWT_SECRET (explicit, >=32 chars, >=8 distinct chars)".to_string())
            }
            Some(s) => {
                let failures = check_strength(s);
                if !failures.is_empty() {
                    missing.push(format!("JWT_SECRET ({})", failures.join(", ")));
                }
            }
        }
        if allowed_lan_origins.is_empty() {
            missing.push("PUNTOVIVO_ALLOWED_LAN_ORIGINS".to_string());
        }
        if !missing.is_empty() {
            return Err(format!(
                "[runtime-config] site_hub mode requires explicit {}",
                missing.join(" and ")
            ));
        }
        return Ok(explicit_jwt_secret.unwrap().to_string());
    }

    if is_prod {
        match explicit_jwt_secret {
            Some(s) if check_strength(s).is_empty() => return Ok(s.to_string()),
            Some(s) => {
                return Err(format!(
                    "[runtime-config] production mode requires strong JWT_SECRET ({})",
                    check_strength(s).join(", ")
                ));
            }
            None => {
                return Err(
                    "[runtime-config] production mode requires explicit JWT_SECRET".to_string(),
                );
            }
        }
    }

    Ok(explicit_jwt_secret
        .map(ToString::to_string)
        .unwrap_or_else(generate_ephemeral_jwt_secret))
}

/// Accepts what Node's `listen` does: a name, an IPv4 address, or IPv6 with or without brackets.
fn resolve_bind_addr(host: &str, port: u16) -> Option<SocketAddr> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    (host, port).to_socket_addrs().ok()?.next()
}

fn reaches(bound: IpAddr, target: IpAddr) -> bool {
    bound == target || (bound.is_unspecified() && target.is_loopback())
}

const DEFAULT_DB_PATH: &str = "packages/server/data/local.db";

/// Mirrors `isExplicitDevelopmentOrTestRuntime`. Without markers, only a debug build counts,
/// as `pnpm dev` does for Fastify.
fn is_development_runtime(markers: [Option<String>; 2], is_debug_build: bool) -> bool {
    let mut declared = markers.into_iter().flatten().peekable();
    if declared.peek().is_none() {
        return is_debug_build;
    }
    declared.all(|value| value == "development" || value == "test")
}

impl ServerConfig {
    /// Whether this process, and not a Fastify upstream, answers for the database file.
    fn owns_database(&self) -> bool {
        self.upstream_fastify_url.is_none() && self.db_path != ":memory:"
    }

    /// Whether the first business can be created here. A hub client's belongs to its hub.
    fn owns_first_run(&self) -> bool {
        self.upstream_fastify_url.is_none() && self.authority_mode != "hub_client"
    }

    fn assert_safe_database(&self) -> Result<(), DbError> {
        if self.is_development || !self.owns_database() {
            return Ok(());
        }
        if self.db_path == DEFAULT_DB_PATH {
            return Err(DbError::MissingDatabasePath(DEFAULT_DB_PATH));
        }
        if self.encryption_key.is_none() {
            return Err(DbError::MissingEncryptionKey);
        }
        Ok(())
    }

    fn open_audit_anchor(
        &self,
        database: &DatabaseConfig,
    ) -> Result<Option<AuditAnchorKey>, DbError> {
        let Some(source) = self.audit_anchor_key.as_deref() else {
            return Ok(None);
        };
        let key = AuditAnchorKey::from_source(source);
        Ok(Some(match &self.audit_state {
            Some(state) => key.with_store(AuditAnchorStore::open(state, source, database)?),
            None => key,
        }))
    }

    /// The built web app, when this process serves it instead of forwarding to Fastify.
    pub fn web_app_dir(&self) -> Option<&std::path::Path> {
        self.static_web_dir
            .as_deref()
            .filter(|dir| dir.join("index.html").is_file())
    }

    /// Whether the Fastify upstream is `addr` itself, which would forward requests in a loop.
    /// `localhost` counts even if Fastify listens on `::1`: once Fastify stops, the client
    /// falls back to 127.0.0.1.
    pub fn forwards_to(&self, addr: SocketAddr) -> bool {
        let Some(url) = self
            .upstream_fastify_url
            .as_deref()
            .and_then(|raw| url::Url::parse(raw).ok())
        else {
            return false;
        };
        let is_local = addr.ip().is_loopback() || addr.ip().is_unspecified();
        let same_host = match url.host() {
            Some(url::Host::Domain(name)) => is_local && name.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => reaches(addr.ip(), ip.into()),
            Some(url::Host::Ipv6(ip)) => reaches(addr.ip(), ip.into()),
            None => false,
        };
        same_host && url.port_or_known_default() == Some(addr.port())
    }

    pub fn from_env() -> Self {
        let host = std::env::var("PUNTOVIVO_RS_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("PUNTOVIVO_RS_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8091);
        let bind_addr =
            resolve_bind_addr(&host, port).expect("valid PUNTOVIVO_RS_HOST:PUNTOVIVO_RS_PORT");
        let db_path = std::env::var("PUNTOVIVO_DB_PATH")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| DEFAULT_DB_PATH.to_string());
        let encryption_key = std::env::var("PUNTOVIVO_DB_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        let is_development = is_development_runtime(
            ["NODE_ENV", "PUNTOVIVO_RUNTIME_ENV"].map(|name| {
                std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
            }),
            cfg!(debug_assertions),
        );
        let busy_timeout_ms = std::env::var("PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(pv_db::DEFAULT_SQLITE_BUSY_TIMEOUT_MS);
        let db_pool_size = std::env::var("PUNTOVIVO_DB_POOL_SIZE")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(pv_db::DEFAULT_POOL_SIZE);
        let db_cache_size_kb = std::env::var("PUNTOVIVO_SQLITE_CACHE_KB")
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(pv_db::DEFAULT_SQLITE_CACHE_KB);
        let db_mmap_size_bytes = std::env::var("PUNTOVIVO_SQLITE_MMAP_BYTES")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(pv_db::DEFAULT_SQLITE_MMAP_BYTES);
        let authority_mode = std::env::var("PUNTOVIVO_AUTHORITY_MODE")
            .unwrap_or_else(|_| "device_local".to_string());
        let runtime_env = std::env::var("PUNTOVIVO_RUNTIME_ENV")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("NODE_ENV")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "development".to_string());
        let explicit_jwt_secret = std::env::var("JWT_SECRET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("PUNTOVIVO_JWT_SECRET")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let allowed_lan_origins: Vec<String> = std::env::var("PUNTOVIVO_ALLOWED_LAN_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let jwt_secret = validate_security_policy(
            &authority_mode,
            &runtime_env,
            explicit_jwt_secret.as_deref(),
            &allowed_lan_origins,
        )
        .unwrap_or_else(|msg| panic!("{msg}"));
        let app_version =
            std::env::var("PUNTOVIVO_APP_VERSION").unwrap_or_else(|_| "0.1.0-rs".to_string());
        let upstream_fastify_url = std::env::var("PUNTOVIVO_FASTIFY_UPSTREAM")
            .ok()
            .filter(|s| !s.is_empty());
        let mut cors_origins: Vec<String> = std::env::var("CORS_ORIGIN")
            .unwrap_or_else(|_| {
                "http://localhost:3000,http://localhost:5173,http://127.0.0.1:3000,http://127.0.0.1:5173"
                    .to_string()
            })
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if authority_mode == "site_hub" {
            for origin in allowed_lan_origins {
                if !cors_origins.contains(&origin) {
                    cors_origins.push(origin);
                }
            }
        }
        let force_secure_cookies = std::env::var("PUNTOVIVO_SECURE_COOKIES")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let disabled_procedures = std::env::var("PUNTOVIVO_RS_DISABLED_PROCEDURES")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let internal_publish_token = std::env::var("PUNTOVIVO_INTERNAL_PUBLISH_TOKEN")
            .ok()
            .filter(|s| !s.is_empty());
        let audit_anchor_key = std::env::var("PUNTOVIVO_AUDIT_ANCHOR_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| encryption_key.clone());
        let external_order_key = std::env::var("PUNTOVIVO_EXTERNAL_ORDER_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        let static_web_dir = std::env::var("PUNTOVIVO_WEB_DIST_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let global_rate_limit_max = std::env::var("PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(edge::DEFAULT_GLOBAL_RATE_LIMIT);

        Self {
            bind_addr,
            db_path,
            encryption_key,
            is_development,
            busy_timeout_ms,
            db_pool_size,
            db_cache_size_kb,
            db_mmap_size_bytes,
            jwt_secret,
            authority_mode,
            app_version,
            upstream_fastify_url,
            cors_origins,
            force_secure_cookies,
            disabled_procedures,
            internal_publish_token,
            audit_anchor_key,
            external_order_key,
            audit_state: None,
            exclusive_database: false,
            static_web_dir,
            global_rate_limit_max,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: DbPool,
    pub config: ServerConfig,
    pub routes: RouteTable,
    pub proxy: Option<FastifyProxy>,
    pub sse: SseHub,
    pub audit_anchor: Option<AuditAnchorKey>,
    pub rate_limiter: edge::RateLimiter,
    pub installation_setup: Arc<InstallationSetupController>,
    pub(crate) catalog_runs: procedures::ai_call::CatalogRuns,
}

impl AppState {
    pub fn open(config: ServerConfig) -> Result<Self, DbError> {
        config.assert_safe_database()?;
        let db_cfg = DatabaseConfig::new(&config.db_path)
            .with_encryption_key(config.encryption_key.clone())
            .with_busy_timeout_ms(config.busy_timeout_ms)
            .with_pool_size(config.db_pool_size)
            .with_cache_size_kb(config.db_cache_size_kb)
            .with_mmap_size_bytes(config.db_mmap_size_bytes);
        let audit_anchor = config.open_audit_anchor(&db_cfg)?;
        // Behind an upstream, Fastify migrates the shared file.
        if config.owns_database() {
            let report = schema::prepare(
                &db_cfg,
                StartOptions {
                    app_version: &config.app_version,
                    can_create: config.owns_first_run(),
                    accepts_untracked: config.is_development,
                    exclusive: config.exclusive_database,
                    anchor_key: audit_anchor.as_ref(),
                },
            )?;
            if let Some(backup) = &report.backup {
                tracing::info!(migrations = report.migrated, backup = %backup.display(), "database upgraded");
            }
            if let Some(err) = &report.unfinished {
                tracing::error!(error = %err, "pending migration work failed; the next start retries it");
            }
        }
        let db = DbPool::open(&db_cfg)?;
        db.with_conn(pv_db::pharmacy::ensure_pharmacy_evidence_key)?;
        let installation_setup = Arc::new(if config.authority_mode == "hub_client" {
            InstallationSetupController::closed()
        } else {
            db.with_conn(|conn| InstallationSetupController::init(conn))?
        });
        let routes = RouteTable::wave1(&config.disabled_procedures);
        let proxy = config
            .upstream_fastify_url
            .as_ref()
            .map(|url| FastifyProxy::new(url.clone(), config.authority_mode.clone()));
        Ok(Self {
            db,
            config,
            routes,
            proxy,
            sse: SseHub::new(),
            audit_anchor,
            rate_limiter: edge::RateLimiter::default(),
            installation_setup,
            catalog_runs: procedures::ai_call::CatalogRuns::default(),
        })
    }

    /// The code that completes setup here, if this process can create the first business.
    pub fn setup_token(&self) -> Result<Option<String>, DbError> {
        if !self.config.owns_first_run() {
            return Ok(None);
        }
        self.db
            .with_conn(|conn| self.installation_setup.get_token(conn))
    }

    /// Whether this process can create the first business.
    pub fn awaits_first_run(&self) -> bool {
        matches!(self.setup_token(), Ok(Some(_)))
    }
}

async fn apply_security_headers(req: Request<Body>, next: Next) -> Response<Body> {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
    headers
        .entry(HeaderName::from_static("cross-origin-resource-policy"))
        .or_insert_with(|| HeaderValue::from_static("same-site"));
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert_with(|| {
            HeaderValue::from_static(
                "default-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'; object-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-src 'self' blob:",
            )
        });
    res
}

pub fn build_router(state: AppState) -> Router {
    let origins: Vec<HeaderValue> = state
        .config
        .cors_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o).ok())
        .collect();

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static("x-site-id"),
            HeaderName::from_static("x-csrf-token"),
            HeaderName::from_static("x-device-id"),
            HeaderName::from_static("x-puntovivo-envelope"),
            HeaderName::from_static("x-correlation-id"),
            HeaderName::from_static("last-event-id"),
        ])
        .expose_headers([header::RETRY_AFTER])
        .allow_credentials(true);

    let base = Router::new()
        .route("/api/health", get(procedures::health::http_health))
        .route("/api/realtime/subscribe", get(sse::subscribe))
        .route("/api/realtime/status", get(sse::status))
        .route(edge::INTERNAL_PUBLISH_PATH, post(sse::internal_publish))
        .route("/api/trpc/{*path}", any(trpc::handle_trpc))
        .route("/api/{*rest}", any(trpc::proxy_fallback));

    let routed = if let Some(dir) = state.config.web_app_dir() {
        let index_file = dir.join("index.html");
        base.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index_file)))
    } else {
        base.fallback(trpc::proxy_fallback)
    };

    routed
        .layer(RequestBodyLimitLayer::new(SERVER_BODY_LIMIT_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            edge::guard_edge,
        ))
        .layer(middleware::from_fn(apply_security_headers))
        .layer(cors)
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    #[test]
    fn only_explicit_markers_or_a_debug_build_mean_development() {
        let markers = |node: Option<&str>, runtime: Option<&str>| {
            [node.map(str::to_string), runtime.map(str::to_string)]
        };
        for debug in [true, false] {
            assert_eq!(is_development_runtime(markers(None, None), debug), debug);
            for (node, runtime, expected) in [
                (Some("development"), None, true),
                (None, Some("test"), true),
                (Some("development"), Some("production"), false),
                (Some("production"), None, false),
                (Some("staging"), None, false),
                (Some(""), None, false),
            ] {
                let actual = is_development_runtime(markers(node, runtime), debug);
                assert_eq!(actual, expected, "{node:?} {runtime:?}");
            }
        }
    }

    fn seed_test_db(pool: &DbPool) -> String {
        let password_hash = security::hash_password_blocking("CashierPass1!").expect("hash");
        pool.with_conn(|conn| -> Result<(), DbError> {
            conn.execute_batch(
                "CREATE TABLE __drizzle_migrations (id INTEGER, hash TEXT NOT NULL, created_at NUMERIC);
                 INSERT INTO __drizzle_migrations (hash, created_at) VALUES ('h1', 1), ('h2', 2);
                 CREATE TABLE tenants (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    slug TEXT NOT NULL,
                    is_active INTEGER DEFAULT 1,
                    settings TEXT DEFAULT '{}',
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE sites (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    company_id TEXT NOT NULL DEFAULT 'c1',
                    name TEXT NOT NULL,
                    address TEXT,
                    phone TEXT,
                    is_active INTEGER DEFAULT 1,
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE location_x_site (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    site_id TEXT NOT NULL,
                    location_id TEXT NOT NULL
                 );
                 CREATE TABLE users (
                    id TEXT PRIMARY KEY,
                    email TEXT NOT NULL,
                    name TEXT NOT NULL,
                    password_hash TEXT NOT NULL,
                    role TEXT NOT NULL DEFAULT 'cashier',
                    tenant_id TEXT NOT NULL,
                    is_active INTEGER DEFAULT 1,
                    session_version INTEGER NOT NULL DEFAULT 1,
                    staff_pin_hash TEXT,
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE devices (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'desktop',
                    authority_role TEXT,
                    paired_site_id TEXT,
                    active_user_id TEXT,
                    identity_version INTEGER NOT NULL DEFAULT 1,
                    is_active INTEGER NOT NULL DEFAULT 1,
                    registered_by_user_id TEXT NOT NULL DEFAULT 'u1',
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE auth_refresh_families (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    current_jti TEXT NOT NULL,
                    previous_jti TEXT,
                    issued_at TEXT NOT NULL,
                    last_rotated_at TEXT NOT NULL,
                    expires_at TEXT NOT NULL
                 );
                 CREATE TABLE device_sessions (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    device_id TEXT NOT NULL,
                    user_id TEXT NOT NULL,
                    refresh_family_id TEXT NOT NULL UNIQUE,
                    status TEXT NOT NULL DEFAULT 'active',
                    revoked_at TEXT,
                    revoked_by_user_id TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                 );
                 CREATE TABLE login_attempts (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    key TEXT NOT NULL,
                    count INTEGER NOT NULL DEFAULT 0,
                    first_at INTEGER NOT NULL,
                    expires_at INTEGER NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    UNIQUE(kind, key)
                 );
                 CREATE TABLE user_password_metadata (
                    user_id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    password_changed_at TEXT NOT NULL,
                    must_change_password INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE sales (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'draft',
                    suspended_at TEXT,
                    suspended_by TEXT,
                    suspended_label TEXT,
                    resumed_by TEXT,
                    resumed_device_id TEXT,
                    table_id TEXT,
                    sync_status TEXT DEFAULT 'pending',
                    sync_version INTEGER DEFAULT 0,
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE categories (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE locations (id TEXT PRIMARY KEY, code TEXT NOT NULL, name TEXT NOT NULL);
                 CREATE TABLE providers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE vat_rates (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE units (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    abbreviation TEXT NOT NULL,
                    dimension TEXT,
                    reference_factor REAL,
                    is_active INTEGER DEFAULT 1
                 );
                 CREATE TABLE products (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    name TEXT NOT NULL,
                    sku TEXT NOT NULL,
                    description TEXT,
                    category_id TEXT,
                    price REAL NOT NULL DEFAULT 0,
                    price2 REAL NOT NULL DEFAULT 0,
                    price3 REAL NOT NULL DEFAULT 0,
                    cost REAL NOT NULL DEFAULT 0,
                    margin_percent1 REAL NOT NULL DEFAULT 0,
                    margin_percent2 REAL NOT NULL DEFAULT 0,
                    margin_percent3 REAL NOT NULL DEFAULT 0,
                    margin_amount1 REAL NOT NULL DEFAULT 0,
                    margin_amount2 REAL NOT NULL DEFAULT 0,
                    margin_amount3 REAL NOT NULL DEFAULT 0,
                    tax_rate REAL NOT NULL DEFAULT 0,
                    tax_kind TEXT NOT NULL DEFAULT 'iva',
                    vat_rate_id TEXT,
                    provider_id TEXT,
                    location_id TEXT,
                    initial_cost REAL NOT NULL DEFAULT 0,
                    min_stock REAL NOT NULL DEFAULT 0,
                    sell_by_fraction INTEGER NOT NULL DEFAULT 0,
                    fraction_step REAL,
                    fraction_minimum REAL,
                    tracks_stock INTEGER NOT NULL DEFAULT 1,
                    tracks_lots INTEGER NOT NULL DEFAULT 0,
                    tracks_serials INTEGER NOT NULL DEFAULT 0,
                    is_returnable_container INTEGER NOT NULL DEFAULT 0,
                    returnable_deposit_amount REAL NOT NULL DEFAULT 0,
                    catalog_type TEXT NOT NULL DEFAULT 'standard',
                    variant_parent_id TEXT,
                    variant_axes TEXT,
                    variant_values TEXT,
                    variant_signature TEXT,
                    is_active INTEGER DEFAULT 1,
                    barcode TEXT,
                    image_url TEXT,
                    sync_status TEXT DEFAULT 'pending',
                    sync_version INTEGER DEFAULT 0,
                    version INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE unit_x_product (
                    id TEXT PRIMARY KEY,
                    product_id TEXT NOT NULL,
                    unit_id TEXT NOT NULL,
                    equivalence REAL NOT NULL DEFAULT 1,
                    price REAL NOT NULL DEFAULT 0,
                    price2 REAL NOT NULL DEFAULT 0,
                    price3 REAL NOT NULL DEFAULT 0,
                    is_base INTEGER NOT NULL DEFAULT 0,
                    barcode TEXT,
                    created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z',
                    updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE TABLE pharmacy_product_profiles (
                    product_id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    active_ingredient TEXT,
                    generic_name TEXT,
                    concentration TEXT,
                    dosage_form TEXT,
                    administration_route TEXT,
                    presentation TEXT,
                    doses_per_pack INTEGER,
                    cum_code TEXT,
                    manufacturer TEXT,
                    authorization_holder TEXT,
                    sanitary_registration TEXT,
                    sanitary_registration_normalized TEXT,
                    registration_expires_at TEXT,
                    classification TEXT NOT NULL DEFAULT 'otc',
                    storage_conditions TEXT,
                    requires_cold_chain INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE product_stock_totals (
                    product_id TEXT NOT NULL,
                    tenant_id TEXT NOT NULL,
                    total REAL NOT NULL DEFAULT 0,
                    PRIMARY KEY (tenant_id, product_id)
                 );
                 CREATE TABLE inventory_balances (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    site_id TEXT NOT NULL,
                    product_id TEXT NOT NULL,
                    on_hand REAL NOT NULL DEFAULT 0
                 );
                 CREATE TABLE inventory_lots (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    site_id TEXT NOT NULL,
                    product_id TEXT NOT NULL,
                    lot_number TEXT NOT NULL,
                    expires_at TEXT,
                    on_hand REAL NOT NULL DEFAULT 0,
                    status TEXT NOT NULL DEFAULT 'active',
                    received_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000Z'
                 );
                 CREATE VIRTUAL TABLE product_search_fts USING fts5(
                    product_id UNINDEXED,
                    tenant_id UNINDEXED,
                    tenant_scope,
                    name,
                    sku,
                    barcode,
                    description,
                    active_ingredient,
                    generic_name,
                    manufacturer,
                    sanitary_registration
                 );",
            )?;

            conn.execute(
                "INSERT INTO tenants (id, name, slug, is_active, settings) VALUES ('t1', 'Tienda Centro', 'tienda-centro', 1, '{\"taxRate\":19,\"payments\":{\"wompi\":{\"credentials\":{\"privateKey\":\"secret\"}}}}')",
                [],
            )?;
            conn.execute(
                "INSERT INTO tenants (id, name, slug, is_active) VALUES ('t2', 'Otra Tienda', 'otra', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO sites (id, tenant_id, name, is_active) VALUES ('s1', 't1', 'Sede Principal', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO sites (id, tenant_id, name, is_active) VALUES ('s2', 't2', 'Sede Ajena', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO users (id, email, name, password_hash, role, tenant_id, is_active, session_version)
                 VALUES ('u1', 'cashier@tienda.co', 'Cajero', ?1, 'cashier', 't1', 1, 1)",
                rusqlite::params![password_hash],
            )?;
            conn.execute(
                "INSERT INTO users (id, email, name, password_hash, role, tenant_id, is_active, session_version)
                 VALUES ('u2', 'admin@tienda.co', 'Admin', ?1, 'admin', 't1', 1, 1)",
                rusqlite::params![password_hash],
            )?;
            conn.execute(
                "INSERT INTO products (id, tenant_id, name, sku, price, cost, barcode)
                 VALUES ('p1', 't1', 'Café Molido 500g', 'CAF-500', 18000, 11000, '7701234567890')",
                [],
            )?;
            conn.execute(
                "INSERT INTO products (id, tenant_id, name, sku, price, cost, barcode)
                 VALUES ('p2', 't2', 'Café Ajeno 500g', 'CAF-500', 19000, 10000, '7701234567890')",
                [],
            )?;
            conn.execute(
                "INSERT INTO product_stock_totals (tenant_id, product_id, total) VALUES ('t1', 'p1', 15)",
                [],
            )?;
            conn.execute(
                "INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand) VALUES ('b1', 't1', 's1', 'p1', 15)",
                [],
            )?;
            let scope_t1 = pv_db::products::product_search_tenant_scope("t1");
            let scope_t2 = pv_db::products::product_search_tenant_scope("t2");
            conn.execute(
                "INSERT INTO product_search_fts (rowid, product_id, tenant_id, tenant_scope, name, sku, barcode, description, active_ingredient, generic_name, manufacturer, sanitary_registration)
                 SELECT rowid, id, tenant_id, ?1, name, sku, COALESCE(barcode,''), '', '', '', '', '' FROM products WHERE id = 'p1'",
                rusqlite::params![scope_t1],
            )?;
            conn.execute(
                "INSERT INTO product_search_fts (rowid, product_id, tenant_id, tenant_scope, name, sku, barcode, description, active_ingredient, generic_name, manufacturer, sanitary_registration)
                 SELECT rowid, id, tenant_id, ?1, name, sku, COALESCE(barcode,''), '', '', '', '', '' FROM products WHERE id = 'p2'",
                rusqlite::params![scope_t2],
            )?;
            Ok(())
        })
        .expect("seed test db");
        "CashierPass1!".to_string()
    }

    fn test_state(upstream: Option<String>) -> AppState {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: ":memory:".to_string(),
            encryption_key: None,
            is_development: true,
            busy_timeout_ms: 5_000,
            db_pool_size: 1,
            db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
            db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
            jwt_secret: "test-jwt-secret-32-bytes-minimum!".to_string(),
            authority_mode: "device_local".to_string(),
            app_version: "1.25.0-test".to_string(),
            upstream_fastify_url: upstream,
            cors_origins: vec!["http://localhost:3000".to_string()],
            force_secure_cookies: false,
            disabled_procedures: HashSet::new(),
            internal_publish_token: Some("test-internal-bridge-token".to_string()),
            audit_anchor_key: Some("0123456789abcdef".repeat(4)),
            external_order_key: None,
            audit_state: None,
            exclusive_database: false,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        let state = AppState::open(cfg).expect("open test state");
        seed_test_db(&state.db);
        state
    }

    async fn post_trpc(app: &Router, path: &str, token: Option<&str>, input: Value) -> Value {
        let mut req = Request::post(format!("/api/trpc/{path}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(input.to_string())).unwrap())
            .await
            .unwrap();
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }

    #[tokio::test]
    async fn identity_is_settled_before_the_input_is_read() {
        let app = build_router(test_state(None));
        let res = post_trpc(&app, "sites.create", None, json!({})).await;
        assert_eq!(res["error"]["data"]["code"], "UNAUTHORIZED");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_password_hashing_waits_for_a_hashing_slot() {
        let state = test_state(None);
        let app = build_router(state.clone());
        let login = json!({"email": "cashier@tienda.co", "password": "CashierPass1!"});
        let started = std::time::Instant::now();
        let res = post_trpc(&app, "auth.login", None, login).await;
        let token = res["result"]["data"]["token"].as_str().unwrap().to_string();
        let one_hash = started.elapsed();
        let blocked = json!({"email": "blocked@tienda.co", "password": "x"});
        state
            .db
            .with_conn(|conn| -> Result<(), DbError> {
                for _ in 0..50 {
                    pv_db::auth::register_login_failure(
                        conn,
                        "9.9.9.9",
                        "blocked@tienda.co",
                        pv_db::now_epoch_ms(),
                    )?;
                }
                Ok(())
            })
            .unwrap();

        let slots = tokio::task::spawn_blocking(|| {
            std::array::from_fn::<_, { security::MAX_ARGON2_JOBS }, _>(|_| {
                futures_executor::block_on(security::argon2_slot())
            })
        })
        .await
        .unwrap();
        let wait = std::time::Duration::from_secs(5);
        for (path, code) in [
            ("auth.me", Value::Null),
            ("auth.switchableCashiers", Value::Null),
            ("auth.login", json!("AUTH_RATE_LIMIT_EXCEEDED")),
        ] {
            let resp = if path == "auth.login" {
                let call = post_trpc(&app, path, None, blocked.clone());
                tokio::time::timeout(wait, call).await
            } else {
                let req = Request::get(format!("/api/trpc/{path}"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap();
                tokio::time::timeout(wait, async {
                    let resp = app.clone().oneshot(req).await.unwrap();
                    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
                    serde_json::from_slice::<Value>(&bytes).unwrap()
                })
                .await
            };
            let res = resp.unwrap_or_else(|_| panic!("{path} waited for a hashing slot"));
            assert_eq!(res["error"]["data"]["errorCode"], code, "{path}: {res}");
        }

        let hash =
            tokio::task::spawn_blocking(|| security::hash_password_blocking("CashierPass1!"));
        tokio::time::sleep(one_hash * 3).await;
        assert!(!hash.is_finished(), "a hash must wait for a free slot");
        drop(slots);
        assert!(hash.await.unwrap().is_ok());
    }

    #[test]
    fn bind_host_accepts_what_node_does() {
        for (host, addr) in [
            ("127.0.0.1", "127.0.0.1:80"),
            ("::1", "[::1]:80"),
            ("[::1]", "[::1]:80"),
        ] {
            assert_eq!(resolve_bind_addr(host, 80), Some(addr.parse().unwrap()));
        }
        assert!(
            resolve_bind_addr("localhost", 80)
                .unwrap()
                .ip()
                .is_loopback()
        );
    }

    #[test]
    fn an_upstream_on_the_listening_address_is_a_loop() {
        let mut config = test_state(None).config;
        for (upstream, bound, loops) in [
            ("http://127.0.0.1:8090", "127.0.0.1:8090", true),
            ("http://localhost:8090/", "127.0.0.1:8090", true),
            ("http://127.0.0.1:8090", "0.0.0.0:8090", true),
            ("http://[::1]:8090", "[::1]:8090", true),
            ("http://127.0.0.1", "127.0.0.1:80", true),
            ("http://127.0.0.1:8090", "127.0.0.1:52000", false),
            ("http://192.168.1.20:8090", "127.0.0.1:8090", false),
            ("http://hub.local:8090", "127.0.0.1:8090", false),
        ] {
            config.upstream_fastify_url = Some(upstream.to_string());
            let bound = bound.parse().unwrap();
            assert_eq!(config.forwards_to(bound), loops, "{upstream} on {bound}");
        }
        config.upstream_fastify_url = None;
        assert!(!config.forwards_to("127.0.0.1:8090".parse().unwrap()));
    }

    #[test]
    fn a_padded_placeholder_is_still_a_placeholder() {
        for secret in [
            "Test-Secret-Must-Be-Non-Empty-Test-Secret",
            "changeme-changeme-changeme-changeme",
            "12345678901234567890123456789012",
            "puntovivo-dev-jwt-secret-0123456789",
        ] {
            assert!(is_placeholder_secret(secret), "{secret}");
        }
        assert!(!is_placeholder_secret(&generate_ephemeral_jwt_secret()));
    }

    #[test]
    fn a_busy_database_is_a_conflict_only_for_a_command() {
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        let err = error::TrpcError::from(DbError::from(busy));
        assert_eq!(err.code.http_status(), StatusCode::INTERNAL_SERVER_ERROR);
        let err = err.for_command();
        assert_eq!(err.error_code.as_deref(), Some("COMMAND_DATABASE_BUSY"));
        assert_eq!(err.code.http_status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn clearing_a_nullable_field_needs_an_explicit_null() {
        let app = build_router(test_state(None));
        let login = json!({"email": "cashier@tienda.co", "password": "CashierPass1!"});
        let res = post_trpc(&app, "auth.login", None, login).await;
        let token = res["result"]["data"]["token"].as_str().unwrap();
        for (path, input, key) in [
            ("users.setStaffPin", json!({"id": "u"}), "pin"),
            ("companies.setLogo", json!({}), "logoId"),
        ] {
            let res = post_trpc(&app, path, Some(token), input).await;
            let message = res["error"]["message"].as_str().unwrap();
            assert!(
                message.contains(&format!("missing field `{key}`")),
                "{path}: {message}"
            );
        }
    }

    #[tokio::test]
    async fn health_auth_and_products_search_vertical_slice() {
        let state = test_state(None);
        let app = build_router(state);

        // 1. GET /api/health
        let resp = app
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("x-puntovivo-compat")
                .and_then(|v| v.to_str().ok()),
            Some("legacy-health")
        );
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["dbSchemaVersion"], 2);
        assert_eq!(body["dbPathFingerprint"], "memory");

        // 2. POST /api/trpc/auth.login?batch=1
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.login?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"0": {"email": "cashier@tienda.co", "password": "CashierPass1!"}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let set_cookies: Vec<String> = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(ToString::to_string))
            .collect();
        assert!(
            set_cookies
                .iter()
                .any(|c| c.starts_with("puntovivo_refresh="))
        );
        assert!(
            set_cookies
                .iter()
                .any(|c| c.starts_with("puntovivo_csrf=v1."))
        );
        let login_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let token = login_json[0]["result"]["data"]["token"]
            .as_str()
            .expect("jwt token")
            .to_string();

        // 3. GET /api/trpc/health.check,auth.me?batch=1 (batched query)
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/trpc/health.check,auth.me?batch=1&input=%7B%7D")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let batch_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(batch_json[0]["result"]["data"]["status"], "ok");
        assert_eq!(
            batch_json[1]["result"]["data"]["user"]["email"],
            "cashier@tienda.co"
        );
        // Verify allowlist projection strips payment secrets from tenant.settings.
        assert!(
            batch_json[1]["result"]["data"]["tenant"]["settings"]
                .get("payments")
                .is_none()
        );
        assert_eq!(
            batch_json[1]["result"]["data"]["tenant"]["settings"]["taxRate"],
            19
        );

        // 4. GET /api/trpc/products.search (tenant-scoped, FTS5 + cost masking for cashier)
        let input_enc = url::form_urlencoded::byte_serialize(
            r#"{"0":{"q":"Café","siteId":"s1","limit":10}}"#.as_bytes(),
        )
        .collect::<String>();
        let resp = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/trpc/products.search?batch=1&input={input_enc}"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let search_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let items = search_json[0]["result"]["data"]["items"]
            .as_array()
            .expect("items array");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "p1");
        assert_eq!(items[0]["siteStock"], 15.0);
        // Cashier must never see product cost.
        assert!(items[0]["cost"].is_null());

        // 5. Cross-tenant siteId must be rejected with FORBIDDEN / SITE_INVALID.
        let bad_site = url::form_urlencoded::byte_serialize(
            r#"{"0":{"q":"Café","siteId":"s2","limit":10}}"#.as_bytes(),
        )
        .collect::<String>();
        let resp = app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/trpc/products.search?batch=1&input={bad_site}"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let err_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(err_json[0]["error"]["data"]["errorCode"], "SITE_INVALID");
    }

    #[tokio::test]
    async fn mixed_batch_splits_between_rust_and_upstream_fastify() {
        // Spin up a mock Fastify upstream on an ephemeral port.
        let mock_fastify = Router::new().route(
            "/api/trpc/{*path}",
            get(|Path(path): Path<String>| async move {
                assert_eq!(path, "companies.list");
                axum::Json(json!([{"result": {"data": [{"id": "c1", "name": "From Fastify"}]}}]))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_fastify).await.unwrap();
        });

        let state = test_state(Some(format!("http://{addr}")));
        let app = build_router(state);

        let resp = app
            .oneshot(
                Request::get("/api/trpc/health.check,companies.list?batch=1&input=%7B%7D")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body[0]["result"]["data"]["status"], "ok");
        assert_eq!(body[1]["result"]["data"][0]["name"], "From Fastify");
    }

    #[tokio::test]
    async fn sse_subscribe_auth_internal_publish_and_bootstrap_reads() {
        let state = test_state(None);
        let app = build_router(state.clone());

        // Login as admin (can subscribe to `sales` without extra module flags).
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.login?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"0": {"email": "admin@tienda.co", "password": "CashierPass1!"}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let login_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let admin_token = login_json[0]["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string();

        // Native sites.list + modules.getEffective batch in Rust.
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/trpc/sites.list,modules.getEffective?batch=1&input=%7B%7D")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let boot_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(boot_json[0]["result"]["data"]["items"][0]["id"], "s1");
        assert_eq!(boot_json[0]["result"]["data"]["activeSiteId"], "s1");
        assert_eq!(
            boot_json[1]["result"]["data"]["modules"]["quotations"],
            true
        );
        assert_eq!(boot_json[1]["result"]["data"]["modules"]["kds"], false);

        // Subscribe to SSE `sales` stream as admin.
        let sub_resp = app
            .clone()
            .oneshot(
                Request::get("/api/realtime/subscribe?collections=sales")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sub_resp.status(), StatusCode::OK);
        assert_eq!(
            sub_resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        let mut body = sub_resp.into_body();
        let first_frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let first_text = String::from_utf8(first_frame.to_vec()).unwrap();
        assert!(first_text.contains("event: connected\n"));

        // Status endpoint reports 1 connected client for tenant t1.
        let status_resp = app
            .clone()
            .oneshot(
                Request::get("/api/realtime/status")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status_resp.status(), StatusCode::OK);
        let status_json: Value =
            serde_json::from_slice(&status_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(status_json["clients"], 1);

        // Internal publish without valid token is rejected (403).
        let bad_pub = app
            .clone()
            .oneshot(
                Request::post("/api/internal/realtime/publish")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-puntovivo-internal-token", "wrong")
                    .body(Body::from(
                        json!({"eventName":"sales.completed","data":{"id":"sale-1"},"tenantId":"t1"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_pub.status(), StatusCode::FORBIDDEN);

        // Internal publish without ConnectInfo fails closed (403).
        let no_peer_pub = app
            .clone()
            .oneshot(
                Request::post("/api/internal/realtime/publish")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-puntovivo-internal-token", "test-internal-bridge-token")
                    .body(Body::from(
                        json!({"eventName":"sales.completed","data":{"id":"sale-1"},"tenantId":"t1"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(no_peer_pub.status(), StatusCode::FORBIDDEN);

        // Internal publish with loopback ConnectInfo and valid token delivers to the live SSE subscriber.
        let mut ok_req = Request::post("/api/internal/realtime/publish")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-puntovivo-internal-token", "test-internal-bridge-token")
            .body(Body::from(
                json!({"eventName":"sales.completed","data":{"id":"sale-1"},"tenantId":"t1"})
                    .to_string(),
            ))
            .unwrap();
        ok_req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:43210".parse::<SocketAddr>().unwrap(),
        ));
        let ok_pub = app.clone().oneshot(ok_req).await.unwrap();
        assert_eq!(ok_pub.status(), StatusCode::ACCEPTED);
        let next_frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let next_text = String::from_utf8(next_frame.to_vec()).unwrap();
        assert!(next_text.contains("event: sales.completed\n"));
        assert!(next_text.contains("\"id\":\"sale-1\""));

        // Dropping the stream cleans up the client count immediately.
        drop(body);
        assert_eq!(state.sse.client_count("t1"), 0);
    }

    fn cookie_pair_from_headers(headers: &axum::http::HeaderMap, name: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|raw| {
                let first = raw.split(';').next()?.trim();
                let (k, v) = first.split_once('=')?;
                (k == name).then(|| v.to_string())
            })
            .unwrap_or_else(|| panic!("missing Set-Cookie {name}"))
    }

    #[tokio::test]
    async fn refresh_rotation_csrf_and_logout_invalidate_session() {
        let state = test_state(None);
        let app = build_router(state);

        // Login to acquire access token + refresh/csrf cookies.
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.login?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"0": {"email": "cashier@tienda.co", "password": "CashierPass1!"}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let refresh_cookie = cookie_pair_from_headers(resp.headers(), "puntovivo_refresh");
        let csrf_cookie = cookie_pair_from_headers(resp.headers(), "puntovivo_csrf");
        let cookie_hdr =
            format!("puntovivo_refresh={refresh_cookie}; puntovivo_csrf={csrf_cookie}");

        // Unsafe POST with refresh cookie but missing x-csrf-token is blocked (403).
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.refresh?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Valid CSRF + refresh cookie rotates the family and mints a fresh token.
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.refresh?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("x-csrf-token", &csrf_cookie)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let rotated_refresh = cookie_pair_from_headers(resp.headers(), "puntovivo_refresh");
        assert_ne!(rotated_refresh, refresh_cookie);
        let refresh_json: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let fresh_access = refresh_json[0]["result"]["data"]["token"]
            .as_str()
            .expect("fresh token")
            .to_string();

        // POST query override (allowMethodOverride: true) works for products.search.
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/products.search?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {fresh_access}"))
                    .body(Body::from(
                        json!({"0": {"q": "CAF-500", "limit": 5}}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let post_search: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(
            post_search[0]["result"]["data"]["items"][0]["sku"],
            "CAF-500"
        );

        // GET to a mutation is rejected with 405 Method Not Allowed.
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/trpc/auth.login?batch=1&input=%7B%7D")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

        // Logout bumps session_version and invalidates the access token immediately.
        let updated_cookie_hdr =
            format!("puntovivo_refresh={rotated_refresh}; puntovivo_csrf={csrf_cookie}");
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.logout?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {fresh_access}"))
                    .header(header::COOKIE, &updated_cookie_hdr)
                    .header("x-csrf-token", &csrf_cookie)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Subsequent auth.me with the pre-logout token fails with 401.
        let resp = app
            .oneshot(
                Request::get("/api/trpc/auth.me?batch=1&input=%7B%7D")
                    .header(header::AUTHORIZATION, format!("Bearer {fresh_access}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn security_policy_rejects_weak_secrets_in_site_hub_and_production() {
        assert!(validate_security_policy("site_hub", "development", None, &[]).is_err());
        assert!(
            validate_security_policy(
                "site_hub",
                "development",
                Some("puntovivo-dev-jwt-secret-long-enough-123456"),
                &["http://192.168.1.10:3000".into()],
            )
            .is_err()
        );
        assert!(
            validate_security_policy(
                "site_hub",
                "development",
                Some("a".repeat(40).as_str()),
                &["http://192.168.1.10:3000".into()],
            )
            .is_err()
        );
        assert!(
            validate_security_policy(
                "site_hub",
                "development",
                Some("S3cur3-Random-Production-Secret-Value-2026!"),
                &[],
            )
            .is_err()
        );
        assert!(
            validate_security_policy(
                "site_hub",
                "development",
                Some("S3cur3-Random-Production-Secret-Value-2026!"),
                &["http://192.168.1.10:3000".into()],
            )
            .is_ok()
        );
        assert!(validate_security_policy("device_local", "production", None, &[]).is_err());
        let ephemeral = validate_security_policy("device_local", "development", None, &[]).unwrap();
        assert_ne!(ephemeral, "puntovivo-dev-jwt-secret");
        assert!(ephemeral.len() >= 32);
    }

    #[tokio::test]
    async fn security_headers_multi_cookie_csrf_batch_validation_and_paired_confinement() {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: ":memory:".to_string(),
            encryption_key: None,
            is_development: true,
            busy_timeout_ms: 5000,
            db_pool_size: 1,
            db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
            db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
            jwt_secret: "test-secret-0123456789abcdef-strong-value".to_string(),
            authority_mode: "device_local".to_string(),
            app_version: "1.25.0-test".to_string(),
            upstream_fastify_url: None,
            cors_origins: vec!["http://localhost:3000".to_string()],
            force_secure_cookies: false,
            disabled_procedures: HashSet::new(),
            internal_publish_token: None,
            audit_anchor_key: None,
            external_order_key: None,
            audit_state: None,
            exclusive_database: false,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        let state = AppState::open(cfg).expect("open memory db");
        let _ = seed_test_db(&state.db);
        // Add second site, paired device on s1, and a sale on s2.
        state
            .db
            .with_conn(|conn| {
                conn.execute_batch(
                    "INSERT OR IGNORE INTO sites (id, tenant_id, name, is_active) VALUES ('s2', 't1', 'Sucursal 2', 1);
                     INSERT OR IGNORE INTO devices (id, tenant_id, name, authority_role, paired_site_id, is_active, identity_version)
                       VALUES ('dev-paired', 't1', 'Caja 1', 'hub_client', 's1', 1, 1);
                     CREATE TABLE IF NOT EXISTS cash_sessions (
                        id TEXT PRIMARY KEY,
                        tenant_id TEXT NOT NULL,
                        site_id TEXT NOT NULL
                     );
                     CREATE TABLE restaurant_checks (sale_id TEXT, service_id TEXT, tenant_id TEXT);
                     CREATE TABLE restaurant_services (id TEXT, site_id TEXT, tenant_id TEXT);
                     ALTER TABLE sales ADD COLUMN cash_session_id TEXT;
                     INSERT INTO cash_sessions (id, tenant_id, site_id) VALUES ('drawer-s2', 't1', 's2');
                     INSERT OR IGNORE INTO sales (id, tenant_id, cash_session_id, status) VALUES ('sale-s2', 't1', 'drawer-s2', 'completed');",
                )?;
                Ok::<_, pv_db::DbError>(())
            })
            .unwrap();
        let app = build_router(state);

        // 1. Security headers present on /api/health.
        let health = app
            .clone()
            .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        assert_eq!(
            health
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            health.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        assert!(
            health
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY)
        );

        // 2. Path traversal and unsupported methods rejected before dispatch/forwarding.
        let trav = app
            .clone()
            .oneshot(
                Request::get("/api/trpc/health.check,..%2Fhealth?batch=1&input=%7B%7D")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(trav.status(), StatusCode::BAD_REQUEST);

        let bad_method = app
            .clone()
            .oneshot(
                Request::delete("/api/trpc/health.check,companies.list?batch=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_method.status(), StatusCode::METHOD_NOT_ALLOWED);

        // 3. Login with spoofed X-Forwarded-Proto in device_local does NOT mark cookies Secure,
        // and pairs session to dev-paired (site s1).
        let login_resp = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.login?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-proto", "https")
                    .header("x-device-id", "dev-paired")
                    .body(Body::from(
                        json!({"0":{"email":"admin@tienda.co","password":"CashierPass1!"}})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_resp.status(), StatusCode::OK);
        let mut refresh_val = String::new();
        for cookie in login_resp.headers().get_all(header::SET_COOKIE) {
            let s = cookie.to_str().unwrap();
            assert!(
                !s.contains("; Secure"),
                "device_local must ignore X-Forwarded-Proto"
            );
            if let Some(rest) = s.strip_prefix("puntovivo_refresh=") {
                refresh_val = rest.split(';').next().unwrap().to_string();
            }
        }
        let login_json: Value =
            serde_json::from_slice(&login_resp.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let token = login_json[0]["result"]["data"]["token"]
            .as_str()
            .unwrap()
            .to_string();

        // 4. Multi-Cookie header CSRF check: refresh cookie in 2nd Cookie header MUST require CSRF.
        let csrf_bypass_attempt = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/auth.logout?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::COOKIE, "other=1")
                    .header(header::COOKIE, format!("puntovivo_refresh={refresh_val}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_bypass_attempt.status(), StatusCode::FORBIDDEN);

        // 5. Centralized paired-terminal confinement blocks Site B record/site mutations.
        let cross_site_update = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/sales.update?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header("x-device-id", "dev-paired")
                    .body(Body::from(
                        json!({"0":{"id":"sale-s2","notes":"tamper"}}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cross_site_update.status(), StatusCode::FORBIDDEN);
        let cross_body: Value = serde_json::from_slice(
            &cross_site_update
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
        )
        .unwrap();
        assert_eq!(
            cross_body[0]["error"]["data"]["errorCode"],
            "DEVICE_PAIRED_SITE_MISMATCH"
        );

        let cross_site_transfer = app
            .clone()
            .oneshot(
                Request::post("/api/trpc/transfers.create?batch=1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header("x-device-id", "dev-paired")
                    .body(Body::from(
                        json!({"0":{"fromSiteId":"s2","toSiteId":"s1","items":[]}}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cross_site_transfer.status(), StatusCode::FORBIDDEN);
    }
}
