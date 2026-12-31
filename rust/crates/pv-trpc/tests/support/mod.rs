use std::collections::HashSet;
use std::path::Path;

use pv_trpc::{ServerConfig, edge};

/// A standalone device over the database at `path`, as the contract suites start it.
pub fn server_config(path: &Path) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        db_path: path.to_string_lossy().into_owned(),
        encryption_key: None,
        is_development: true,
        busy_timeout_ms: 5_000,
        db_pool_size: 1,
        db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
        db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
        jwt_secret: "test-jwt-secret-32-bytes-minimum!".to_string(),
        authority_mode: "device_local".to_string(),
        app_version: "test".to_string(),
        upstream_fastify_url: None,
        cors_origins: vec![],
        force_secure_cookies: false,
        disabled_procedures: HashSet::new(),
        internal_publish_token: None,
        audit_anchor_key: None,
        external_order_key: None,
        audit_state: None,
        exclusive_database: false,
        static_web_dir: None,
        global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
    }
}
