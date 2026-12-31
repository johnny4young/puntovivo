//! Builds the database of a new installation, and upgrades an existing one, when no Fastify is
//! there to do it. Mirrors `packages/server/src/db/connection.ts`.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, assert_heads_trusted, check_heads};
use crate::migration_finish::finish_pending_work;
use crate::pre_migration_backup::{self, latest_compatible};
use crate::{DatabaseConfig, DbError, open_connection, open_exclusive};

/// `(when, tag, sql)`, in journal order.
type Migration = (i64, &'static str, &'static str);

const MIGRATIONS: &[Migration] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// Creates the schema in a database that has no tables, and returns whether it did. Drizzle's
/// history table alone does not count, unless it records something. Never touches another one.
pub fn create_if_empty(conn: &mut Connection) -> Result<bool, DbError> {
    // Table rebuilds need enforcement off, and SQLite ignores the change inside a transaction.
    conn.pragma_update(None, "foreign_keys", false)?;
    let created = create_in_tx(conn);
    conn.pragma_update(None, "foreign_keys", true)?;
    created
}

fn create_in_tx(conn: &mut Connection) -> Result<bool, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_empty(&tx)? {
        return Ok(false);
    }
    // Drizzle's own bookkeeping, so its migrator continues from here.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS __drizzle_migrations (
            id SERIAL PRIMARY KEY,
            hash text NOT NULL,
            created_at numeric
         )",
    )?;
    for migration in MIGRATIONS {
        let (_, tag, sql) = migration;
        tx.execute_batch(sql)
            .map_err(|source| DbError::Migration { tag, source })?;
        record(&tx, migration)?;
    }
    tx.commit()?;
    Ok(true)
}

fn is_empty(conn: &Connection) -> Result<bool, DbError> {
    let has_objects: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_%' AND name <> '__drizzle_migrations')",
        [],
        |row| row.get(0),
    )?;
    Ok(!has_objects && applied_migrations(conn)?.is_empty())
}

fn hash(sql: &str) -> String {
    hex::encode(Sha256::digest(sql))
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, DbError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// `(hash, created_at)` of each recorded migration.
fn applied_migrations(conn: &Connection) -> Result<Vec<(String, i64)>, DbError> {
    if !table_exists(conn, "__drizzle_migrations")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT coalesce(hash, ''), CAST(coalesce(created_at, 0) AS INTEGER)
         FROM __drizzle_migrations",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// How a start may treat the database file.
#[derive(Debug, Clone, Copy)]
pub struct StartOptions<'a> {
    pub app_version: &'a str,
    /// Creates the schema of a database with no tables.
    pub can_create: bool,
    /// Accepts tables with no migration history, which only old development databases have.
    pub accepts_untracked: bool,
    /// Checks on every start, and not only before a change, that no other program has the file.
    pub exclusive: bool,
    pub anchor_key: Option<&'a AuditAnchorKey>,
}

/// What a start did to the database.
#[derive(Debug, Default)]
pub struct StartReport {
    pub migrated: usize,
    pub backup: Option<PathBuf>,
    /// The next start retries it, so it does not stop this one.
    pub unfinished: Option<DbError>,
}

/// Leaves the database ready for this version, in the order Fastify follows. Changes the
/// schema only with the file to itself.
pub fn prepare(config: &DatabaseConfig, options: StartOptions) -> Result<StartReport, DbError> {
    let mut conn = if options.exclusive {
        open_exclusive(config)?
    } else {
        let conn = open_connection(config)?;
        let applied = applied_migrations(&conn)?;
        if options.can_create && is_empty(&conn)? || !pending(&applied).is_empty() {
            drop(conn);
            open_exclusive(config)?
        } else {
            conn
        }
    };
    if options.can_create {
        create_if_empty(&mut conn)?;
    }
    let mut report = migrate(&mut conn, config, options)?;
    seed_catalogs(&mut conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    align_numbering_environment(&tx)?;
    assert_heads_trusted(&tx, options.anchor_key)?;
    tx.commit()?;
    report.unfinished = finish(&mut conn, options.anchor_key).err();
    Ok(report)
}

fn finish(conn: &mut Connection, anchor_key: Option<&AuditAnchorKey>) -> Result<(), DbError> {
    if !table_exists(conn, "pending_audit_chain_rows")? {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    finish_pending_work(&tx, anchor_key)?;
    tx.commit()?;
    Ok(())
}

/// Whether this version already upgraded the database, so older ones can no longer open it.
pub fn is_current(conn: &Connection) -> Result<bool, DbError> {
    Ok(pending(&applied_migrations(conn)?).is_empty())
}

fn journal_times() -> HashMap<String, i64> {
    MIGRATIONS
        .iter()
        .map(|(when, _, sql)| (hash(sql), *when))
        .collect()
}

/// Drizzle looks only at the newest timestamp, once each one is corrected by its hash.
fn pending(applied: &[(String, i64)]) -> &'static [Migration] {
    let times = journal_times();
    let newest = applied
        .iter()
        .map(|(hash, created_at)| *times.get(hash).unwrap_or(created_at))
        .max();
    match newest {
        Some(newest) => {
            let first = MIGRATIONS.partition_point(|(when, _, _)| *when <= newest);
            &MIGRATIONS[first..]
        }
        None => &[],
    }
}

/// Applies what is pending in one transaction, after a checked copy. A failure leaves the
/// database as it was.
fn migrate(
    conn: &mut Connection,
    config: &DatabaseConfig,
    options: StartOptions,
) -> Result<StartReport, DbError> {
    let applied = applied_migrations(conn)?;
    let bundled = MIGRATIONS.len();
    if applied.len() > bundled {
        return Err(DbError::SchemaNewer {
            applied: applied.len(),
            bundled,
            backup: latest_compatible(config, bundled),
        });
    }
    if applied.is_empty() {
        return if options.accepts_untracked || is_empty(conn)? {
            Ok(StartReport::default())
        } else {
            Err(DbError::SchemaUntracked)
        };
    }
    let pending = pending(&applied);
    if pending.is_empty() {
        align_history(conn, &applied)?;
        return Ok(StartReport::default());
    }
    // A chain nobody can trust would stop the start after the upgrade, when the previous
    // version can no longer open the file. Nothing that version reads changes before the commit.
    check_heads(
        &conn.transaction_with_behavior(TransactionBehavior::Immediate)?,
        options.anchor_key,
    )?;
    let backup = pre_migration_backup::create(conn, config, applied.len(), options.app_version)?;

    // Rebuilding a table with enforcement on would delete the rows that point at it.
    conn.pragma_update(None, "foreign_keys", false)?;
    let result = apply(conn, &applied, pending);
    conn.pragma_update(None, "foreign_keys", true)?;
    result?;
    Ok(StartReport {
        migrated: pending.len(),
        backup: Some(backup),
        unfinished: None,
    })
}

fn apply(
    conn: &mut Connection,
    applied: &[(String, i64)],
    pending: &'static [Migration],
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    align_history(&tx, applied)?;
    let orphans_before = count_orphans(&tx)?;
    for (index, migration) in pending.iter().enumerate() {
        let (_, tag, sql) = migration;
        let is_materialized = index == 0 && recover_checkout_timing(&tx, applied, migration)?;
        if !is_materialized {
            tx.execute_batch(sql)
                .map_err(|source| DbError::Migration { tag, source })?;
        }
        record(&tx, migration)?;
    }
    // Orphans that were already there are not a reason to keep the business closed.
    let introduced = count_orphans(&tx)?
        .into_iter()
        .any(|(table, count)| count > orphans_before.get(&table).copied().unwrap_or(0));
    if introduced {
        return Err(DbError::MigrationOrphans);
    }
    tx.commit()?;
    Ok(())
}

fn record(conn: &Connection, (when, _, sql): &Migration) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO __drizzle_migrations (hash, created_at) VALUES (?1, ?2)",
        (hash(sql), when),
    )?;
    Ok(())
}

/// Rows that point at a missing one, per table and parent.
fn count_orphans(conn: &Connection) -> Result<HashMap<(String, String), usize>, DbError> {
    let mut counts = HashMap::new();
    let mut stmt = conn.prepare("SELECT \"table\", parent FROM pragma_foreign_key_check")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for row in rows {
        *counts.entry(row?).or_default() += 1;
    }
    Ok(counts)
}

/// Corrects the recorded timestamps to the journal's, by the hash of each migration.
fn align_history(conn: &Connection, applied: &[(String, i64)]) -> Result<(), DbError> {
    let times = journal_times();
    for (hash, created_at) in applied {
        if let Some(when) = times.get(hash).filter(|when| *when != created_at) {
            conn.execute(
                "UPDATE __drizzle_migrations SET created_at = ?1 WHERE hash = ?2",
                (when, hash),
            )?;
        }
    }
    Ok(())
}

/// Some 1.7.0 databases have the checkout timing columns without the record of their migration.
/// Fills them as `recoverMaterializedCheckoutTimingMigration` does and returns true for those.
fn recover_checkout_timing(
    conn: &Connection,
    applied: &[(String, i64)],
    migration: &Migration,
) -> Result<bool, DbError> {
    let (_, tag, sql) = migration;
    if !tag.starts_with("0011_")
        || !applied
            .iter()
            .map(|(hash, _)| hash.clone())
            .eq(MIGRATIONS[..11].iter().map(|(_, _, sql)| hash(sql)))
    {
        return Ok(false);
    }
    let present: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('cash_sessions')
                 WHERE name = 'pace_items_per_minute')
              + (SELECT count(*) FROM pragma_table_info('sales')
                 WHERE name IN ('checkout_started_at', 'checkout_completed_at'))",
        [],
        |r| r.get(0),
    )?;
    // With only some of them, the migration itself fails and nothing changes.
    if present < 3 {
        return Ok(false);
    }
    let update = sql
        .split("--> statement-breakpoint")
        .find(|statement| statement.contains("UPDATE"));
    if let Some(update) = update {
        let missing_only = format!(
            "{} AND pace_items_per_minute IS NULL",
            update.trim_end().trim_end_matches(';')
        );
        conn.execute_batch(&missing_only)
            .map_err(|source| DbError::Migration { tag, source })?;
    }
    Ok(true)
}

/// Numbering ranges registered before they carried an environment take the one of their
/// business. Mirrors `alignLegacyNumberingEnvironment`.
fn align_numbering_environment(conn: &Connection) -> Result<(), DbError> {
    let has_columns: i64 = conn.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('fiscal_numbering_resolutions')
                 WHERE name = 'created_by')
              + (SELECT count(*) FROM pragma_table_info('tenants') WHERE name = 'settings')",
        [],
        |r| r.get(0),
    )?;
    if has_columns == 2 {
        conn.execute(
            "UPDATE fiscal_numbering_resolutions
             SET environment = 'produccion'
             WHERE environment = 'habilitacion'
               AND created_by IS NULL
               AND resolution_date IS NULL
               AND tenant_id IN (
                 SELECT id FROM tenants
                 WHERE json_valid(settings)
                   AND json_extract(settings, '$.fiscal.co.environment') = 'produccion'
               )",
            [],
        )?;
    }
    Ok(())
}

/// Adds the fixed catalog rows that are missing, as Fastify does on every start.
pub fn seed_catalogs(conn: &mut Connection) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if table_exists(&tx, "currency_catalog")? && table_exists(&tx, "country_catalog")? {
        tx.execute_batch(include_str!("catalog_seed_locale.sql"))?;
    }
    if table_exists(&tx, "fiscal_identification_types")? {
        tx.execute_batch(include_str!("catalog_seed_fiscal.sql"))?;
    }
    tx.commit()?;
    Ok(())
}
