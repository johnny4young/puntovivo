//! SQLite / SQLCipher database layer for Puntovivo's Rust backend.
//!
//! Opens the shared SQLCipher v4 WAL database using the same key format and
//! PRAGMA cluster as `packages/server/src/db/connection.ts`, and groups SQL
//! queries into domain repository modules (`health`, `auth`, `products`) so a
//! future cloud deployment can introduce an alternative storage backend cleanly.

pub mod ai;
pub mod ai_anomalies;
pub mod ai_copilot;
pub mod audit;
pub mod audit_anchor;
pub mod auth;
pub mod auth_recovery;
pub mod authority;
pub mod cash_handoffs;
pub mod cash_session_reports;
pub mod cash_sessions;
pub mod catalog;
pub mod companies;
pub mod companion;
mod currency_format;
pub mod customer_catalogs;
pub mod customer_ledger;
pub mod customer_privacy;
pub mod customers;
pub mod dashboard;
pub mod data_retention;
pub mod delivery_orders;
pub mod employee_attendance;
pub mod employee_availability;
pub mod employee_breaks;
pub mod employee_schedule_plans;
pub mod employee_schedules;
pub mod employee_shift_swaps;
pub mod employee_shifts;
pub mod employee_time_off;
pub mod employment_contracts;
pub mod events;
pub mod external_orders;
pub mod fiscal_numbering;
pub mod fiscal_settings;
pub mod geography;
pub mod health;
pub mod idempotency;
pub mod installation;
pub mod inventory;
pub mod inventory_counts;
pub mod inventory_lots;
pub mod inventory_transformations;
pub mod inventory_write;
pub mod kds;
pub mod labor_policy;
pub mod launch_migration;
mod launch_migration_cash_fiscal;
pub mod locale;
pub mod logos;
pub mod loss_prevention;
pub mod loyalty;
pub mod manager_approvals;
mod migration_finish;
pub mod modules;
pub mod money;
pub mod observability;
pub mod operations;
pub mod owner_push;
pub mod password_policy;
pub mod payment_settings;
pub mod payments;
pub mod payments_reconciliation;
pub mod peripherals;
pub mod pharmacy;
pub mod pharmacy_compliance;
pub mod pharmacy_custody;
mod pre_migration_backup;
pub mod product_semantic;
pub mod product_serials;
pub mod product_variants;
pub mod products;
pub mod products_write;
pub mod promotion_quote;
pub mod promotions;
pub mod provider_payables;
pub mod providers;
pub mod purchase_documents;
pub mod purchasing;
pub mod purchasing_write;
pub mod quotations;
pub mod receipt_renderer;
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
pub mod restaurant_ordering;
pub mod restaurant_services;
pub mod restaurant_settings;
pub mod restaurant_split;
pub mod restaurant_tables;
pub mod sales;
pub mod sales_create;
pub mod sales_draft_lifecycle;
pub mod sales_drafts;
pub mod sales_read;
pub mod sales_returns;
pub mod sales_void;
pub mod schema;
pub mod sequentials;
pub mod setup_readiness;
pub mod sites;
pub mod surfaces;
pub mod sync;
pub mod sync_ops;
pub mod transfer_destinations;
pub mod transfers;
pub mod upload;
pub mod users;
pub mod whats_new;
pub mod workforce_payroll;
pub mod workforce_payroll_calc;

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};

use chrono::{SecondsFormat, Utc};
use rand::Rng;
pub use rusqlite::Connection;
use rusqlite::{OpenFlags, TransactionBehavior};
use thiserror::Error;

pub const DEFAULT_SQLITE_BUSY_TIMEOUT_MS: u32 = 5_000;
pub const MAX_SQLITE_BUSY_TIMEOUT_MS: u32 = 60_000;
/// Enough for another copy of the app that is closing.
const EXCLUSIVE_BUSY_TIMEOUT_MS: u32 = 2_000;
pub const DEFAULT_POOL_SIZE: usize = 2;
pub const DEFAULT_SQLITE_CACHE_KB: i32 = -4_000;
pub const DEFAULT_SQLITE_MMAP_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_STMT_CACHE_CAPACITY: usize = 64;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("encryptionKey must be a 64-character hex string (32 raw bytes)")]
    InvalidEncryptionKey,
    #[error("sqliteBusyTimeoutMs must be an integer from 0 to {MAX_SQLITE_BUSY_TIMEOUT_MS} ms")]
    InvalidBusyTimeout,
    #[error("failed to create database directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database migration {tag} failed: {source}")]
    Migration {
        tag: &'static str,
        source: rusqlite::Error,
    },
    #[error(
        "PUNTOVIVO_DB_KEY is required outside development and test: set a 64-character hexadecimal key; refusing to create or open a database in clear text"
    )]
    MissingEncryptionKey,
    #[error(
        "no database file was chosen: set PUNTOVIVO_DB_PATH to its full path; the default {0} depends on the folder the program starts from"
    )]
    MissingDatabasePath(&'static str),
    #[error(
        "the database is newer than this version of Puntovivo: {applied} migrations applied and only {bundled} known, so startup was refused; update the app{}",
        backup.as_ref().map_or_else(String::new, |path| format!(" or restore the copy made before that update: {}", path.display()))
    )]
    SchemaNewer {
        applied: usize,
        bundled: usize,
        backup: Option<std::path::PathBuf>,
    },
    #[error("the database has tables but no record of its migrations, so it cannot be upgraded")]
    SchemaUntracked,
    #[error("the copy made before the upgrade failed, so nothing was changed: {0}")]
    PreMigrationBackup(String),
    #[error(
        "the upgrade needs {needed_mb} MiB free and only {free_mb} MiB are, so nothing was changed"
    )]
    InsufficientDiskSpace { needed_mb: u64, free_mb: u64 },
    #[error("the upgrade would leave records without the one they belong to, so it was undone")]
    MigrationOrphans,
    #[error("another program has the database open")]
    InUse,
    #[error("the audit history cannot be trusted: {0}")]
    AuditAnchor(&'static str),
    #[error("tenant settings are not valid JSON: {0}")]
    InvalidTenantSettings(#[source] serde_json::Error),
    #[error("database pool poisoned")]
    PoolPoisoned,
    #[error("the authenticated user or device changed while the command was running")]
    AuthIdentityChanged,
    #[error("the command reservation changed before the transaction could commit")]
    CommandLeaseLost,
}

impl DbError {
    /// The key is wrong, or the file is not a database.
    pub fn is_unreadable(&self) -> bool {
        matches!(self, Self::Sqlite(err)
            if err.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase))
    }

    /// Another writer held the lock past the busy timeout, so a retry is safe.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Sqlite(err) if matches!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        ))
    }
}

#[derive(Debug, Clone)]
pub struct DatabaseConfig {
    pub db_path: String,
    pub encryption_key: Option<String>,
    pub busy_timeout_ms: u32,
    pub pool_size: usize,
    pub cache_size_kb: i32,
    pub mmap_size_bytes: u64,
}

impl DatabaseConfig {
    pub fn new(db_path: impl Into<String>) -> Self {
        Self {
            db_path: db_path.into(),
            encryption_key: None,
            busy_timeout_ms: DEFAULT_SQLITE_BUSY_TIMEOUT_MS,
            pool_size: DEFAULT_POOL_SIZE,
            cache_size_kb: DEFAULT_SQLITE_CACHE_KB,
            mmap_size_bytes: DEFAULT_SQLITE_MMAP_BYTES,
        }
    }

    pub fn with_encryption_key(mut self, key: Option<String>) -> Self {
        self.encryption_key = key;
        self
    }

    pub fn with_busy_timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.busy_timeout_ms = timeout_ms;
        self
    }

    pub fn with_pool_size(mut self, pool_size: usize) -> Self {
        self.pool_size = pool_size.max(1);
        self
    }

    pub fn with_cache_size_kb(mut self, cache_size_kb: i32) -> Self {
        self.cache_size_kb = cache_size_kb;
        self
    }

    pub fn with_mmap_size_bytes(mut self, mmap_size_bytes: u64) -> Self {
        self.mmap_size_bytes = mmap_size_bytes;
        self
    }
}

/// Validates the raw 32-byte (64 hex char) SQLCipher key before touching SQLite.
pub fn assert_encryption_key_shape(key: &str) -> Result<(), DbError> {
    if key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(DbError::InvalidEncryptionKey)
    }
}

pub fn normalize_busy_timeout_ms(value: u32) -> Result<u32, DbError> {
    if value > MAX_SQLITE_BUSY_TIMEOUT_MS {
        return Err(DbError::InvalidBusyTimeout);
    }
    Ok(value)
}

/// Opens a single SQLite/SQLCipher connection configured with Puntovivo's PRAGMA cluster.
pub fn open_connection(config: &DatabaseConfig) -> Result<Connection, DbError> {
    open_with(config, false)
}

/// Opens the file only if no other connection has it, and keeps the others out while it lives.
pub fn open_exclusive(config: &DatabaseConfig) -> Result<Connection, DbError> {
    let config = config
        .clone()
        .with_busy_timeout_ms(EXCLUSIVE_BUSY_TIMEOUT_MS);
    let in_use = |err: DbError| if err.is_busy() { DbError::InUse } else { err };
    let conn = open_with(&config, true).map_err(in_use)?;
    conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
        .map_err(|err| in_use(err.into()))?;
    Ok(conn)
}

fn open_with(config: &DatabaseConfig, is_exclusive: bool) -> Result<Connection, DbError> {
    let busy_timeout_ms = normalize_busy_timeout_ms(config.busy_timeout_ms)?;
    let is_memory = config.db_path == ":memory:";

    if !is_memory {
        if let Some(key) = config.encryption_key.as_deref() {
            assert_encryption_key_shape(key)?;
        }
        if let Some(parent) = Path::new(&config.db_path).parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent)?;
        }
    }

    let conn = if is_memory {
        Connection::open_in_memory()?
    } else {
        Connection::open_with_flags(
            &config.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?
    };

    // Apply SQLCipher raw key before any page-reading PRAGMA so wrong keys fail fast,
    // and set busy_timeout first so concurrent WAL locks never fail connection open.
    if !is_memory && let Some(key) = config.encryption_key.as_deref() {
        conn.pragma_update(None, "key", format!("x'{key}'"))?;
    }

    conn.execute_batch(&format!("PRAGMA busy_timeout = {busy_timeout_ms};"))?;
    // Every connection to a WAL file holds a shared lock, which this mode does not accept.
    if is_exclusive {
        let _: String = conn.query_row("PRAGMA locking_mode = EXCLUSIVE", [], |row| row.get(0))?;
    }

    if !is_memory && config.encryption_key.is_some() {
        let _: i64 = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
    }

    if !is_memory {
        let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        }
    }

    conn.set_prepared_statement_cache_capacity(DEFAULT_STMT_CACHE_CAPACITY);

    let cache_size_kb = config.cache_size_kb;
    let mmap_size_bytes = config.mmap_size_bytes;
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON;
         PRAGMA cache_size = {cache_size_kb};
         PRAGMA temp_store = MEMORY;
         PRAGMA analysis_limit = 400;"
    ))?;

    if !is_memory {
        conn.execute_batch(&format!(
            "PRAGMA mmap_size = {mmap_size_bytes};
             PRAGMA wal_autocheckpoint = 1000;
             PRAGMA synchronous = NORMAL;
             PRAGMA journal_size_limit = 67108864;"
        ))?;
    }

    Ok(conn)
}

/// Lightweight lazy RAII connection pool over `rusqlite::Connection`.
///
/// Opens one connection eagerly to validate path/key/WAL at startup, then grows
/// lazily on demand up to `pool_size` so idle single-terminal POS machines keep
/// minimal RSS while Store Hub concurrent traffic avoids head-of-line queuing.
/// In-memory databases stay pinned to a single shared connection.
#[derive(Clone)]
pub struct DbPool {
    inner: Arc<PoolInner>,
    db_path: String,
    fingerprint: String,
}

struct PoolState {
    conns: Vec<Connection>,
    created: usize,
}

struct PoolInner {
    state: Mutex<PoolState>,
    available: Condvar,
    config: DatabaseConfig,
    max_size: usize,
}

pub struct PooledConnection {
    inner: Arc<PoolInner>,
    conn: Option<Connection>,
}

impl std::ops::Deref for PooledConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("connection present until drop")
    }
}

impl std::ops::DerefMut for PooledConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("connection present until drop")
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK;");
            }
            if let Ok(mut guard) = self.inner.state.lock() {
                if conn.is_autocommit() {
                    guard.conns.push(conn);
                } else {
                    guard.created = guard.created.saturating_sub(1);
                }
                self.inner.available.notify_one();
            }
        }
    }
}

impl DbPool {
    pub fn open(config: &DatabaseConfig) -> Result<Self, DbError> {
        let max_size = if config.db_path == ":memory:" {
            1
        } else {
            config.pool_size.max(1)
        };
        let first = open_connection(config)?;
        let mut conns = Vec::with_capacity(max_size);
        conns.push(first);
        let fingerprint = health::fingerprint_db_path(&config.db_path);
        Ok(Self {
            inner: Arc::new(PoolInner {
                state: Mutex::new(PoolState { conns, created: 1 }),
                available: Condvar::new(),
                config: config.clone(),
                max_size,
            }),
            db_path: config.db_path.clone(),
            fingerprint,
        })
    }

    pub fn db_path(&self) -> &str {
        &self.db_path
    }

    pub fn db_path_fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn open_connections(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|g| g.created)
            .unwrap_or_default()
    }

    pub fn get(&self) -> Result<PooledConnection, DbError> {
        let mut guard = self.inner.state.lock().map_err(|_| DbError::PoolPoisoned)?;
        loop {
            if let Some(conn) = guard.conns.pop() {
                return Ok(PooledConnection {
                    inner: Arc::clone(&self.inner),
                    conn: Some(conn),
                });
            }
            if guard.created < self.inner.max_size {
                guard.created += 1;
                drop(guard);
                match open_connection(&self.inner.config) {
                    Ok(conn) => {
                        return Ok(PooledConnection {
                            inner: Arc::clone(&self.inner),
                            conn: Some(conn),
                        });
                    }
                    Err(err) => {
                        if let Ok(mut g) = self.inner.state.lock() {
                            g.created = g.created.saturating_sub(1);
                            self.inner.available.notify_one();
                        }
                        return Err(err);
                    }
                }
            }
            guard = self
                .inner
                .available
                .wait(guard)
                .map_err(|_| DbError::PoolPoisoned)?;
        }
    }

    pub fn with_conn<T, E, F>(&self, f: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&mut Connection) -> Result<T, E>,
    {
        let mut conn = self.get()?;
        f(&mut conn)
    }

    /// Runs `f` inside a `BEGIN IMMEDIATE` transaction so SQLite acquires the
    /// writer lock upfront and never deadlocks upgrading a read lock.
    pub fn with_immediate_tx<T, E, F>(&self, f: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, E>,
    {
        let mut conn = self.get()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;
        let out = f(&tx)?;
        tx.commit().map_err(DbError::from)?;
        Ok(out)
    }
}

/// Whether `site_id` belongs to `tenant_id`. A closed site counts, so its history stays readable.
#[must_use = "check the returned bool and return Site not found when false"]
pub fn ensure_tenant_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1")?
        .exists(rusqlite::params![site_id, tenant_id])?)
}

/// Whether a request may work at `site_id`: it belongs to `tenant_id` and is still open.
pub fn is_active_tenant_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<bool, DbError> {
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
        )?
        .exists(rusqlite::params![site_id, tenant_id])?)
}

/// Length as JavaScript counts it, which is what the Zod `.min()` and `.max()` limits use.
pub fn js_string_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// Generates a 21-character URL-safe ID matching Node's `nanoid()`.
pub fn nanoid_21() -> String {
    const ALPHABET: &[u8; 64] = b"useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(21);
    for _ in 0..21 {
        let idx = (rng.r#gen::<u8>() & 63) as usize;
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Current UTC timestamp formatted like JavaScript `new Date().toISOString()`.
pub fn now_iso_utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn epoch_ms_to_iso_utc(ms: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn now_epoch_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_encryption_key_shape() {
        let good = "a".repeat(64);
        assert!(assert_encryption_key_shape(&good).is_ok());
        assert!(assert_encryption_key_shape("short").is_err());
        assert!(assert_encryption_key_shape(&"z".repeat(64)).is_err());
    }

    #[test]
    fn opens_in_memory_and_enforces_tenant_site() {
        let pool = DbPool::open(&DatabaseConfig::new(":memory:")).expect("open memory db");
        assert_eq!(pool.db_path_fingerprint(), "memory");
        pool.with_conn(|conn| -> Result<(), DbError> {
            conn.execute_batch(
                "CREATE TABLE sites (
                    id TEXT PRIMARY KEY,
                    tenant_id TEXT NOT NULL,
                    name TEXT NOT NULL,
                    is_active INTEGER DEFAULT 1
                );
                INSERT INTO sites (id, tenant_id, name, is_active) VALUES ('s1', 't1', 'Main', 1);
                INSERT INTO sites (id, tenant_id, name, is_active) VALUES ('s2', 't2', 'Other', 1);
                INSERT INTO sites (id, tenant_id, name, is_active) VALUES ('s3', 't1', 'Closed', 0);",
            )?;
            assert!(ensure_tenant_site(conn, "t1", "s1")?);
            assert!(!ensure_tenant_site(conn, "t1", "s2")?);
            assert!(ensure_tenant_site(conn, "t1", "s3")?);
            assert!(is_active_tenant_site(conn, "t1", "s1")?);
            assert!(!is_active_tenant_site(conn, "t1", "s3")?);
            Ok(())
        })
        .expect("site checks");
    }

    #[test]
    fn sqlcipher_roundtrip_and_wrong_key_rejection() {
        let dir = std::env::temp_dir().join(format!("pv-db-cipher-{}", nanoid_21()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("enc.db").to_string_lossy().to_string();
        let key_a = "0123456789abcdef".repeat(4);
        let key_b = "fedcba9876543210".repeat(4);

        {
            let cfg = DatabaseConfig::new(&db_path).with_encryption_key(Some(key_a.clone()));
            let pool = DbPool::open(&cfg).expect("create encrypted db");
            pool.with_immediate_tx(|tx| -> Result<(), DbError> {
                tx.execute_batch("CREATE TABLE k (v TEXT); INSERT INTO k VALUES ('ok');")?;
                Ok(())
            })
            .unwrap();
        }

        let bad_cfg = DatabaseConfig::new(&db_path).with_encryption_key(Some(key_b));
        assert!(DbPool::open(&bad_cfg).is_err());

        let good_cfg = DatabaseConfig::new(&db_path).with_encryption_key(Some(key_a));
        let pool = DbPool::open(&good_cfg).expect("reopen with right key");
        let val: String = pool
            .with_conn(|c| -> Result<String, DbError> {
                Ok(c.query_row("SELECT v FROM k", [], |r| r.get(0))?)
            })
            .unwrap();
        assert_eq!(val, "ok");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pool_grows_lazily_up_to_max_and_recycles() {
        let dir = std::env::temp_dir().join(format!("pv-db-lazy-{}", nanoid_21()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("lazy.db").to_string_lossy().to_string();

        let cfg = DatabaseConfig::new(&db_path).with_pool_size(3);
        let pool = DbPool::open(&cfg).expect("open lazy pool");
        assert_eq!(pool.open_connections(), 1);

        let c1 = pool.get().expect("first conn");
        assert_eq!(pool.open_connections(), 1);
        let c2 = pool.get().expect("second lazy conn");
        assert_eq!(pool.open_connections(), 2);
        drop(c2);
        let c2_reused = pool.get().expect("reused conn");
        assert_eq!(pool.open_connections(), 2);
        let c3 = pool.get().expect("third lazy conn");
        assert_eq!(pool.open_connections(), 3);
        drop((c1, c2_reused, c3));
        assert_eq!(pool.open_connections(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
