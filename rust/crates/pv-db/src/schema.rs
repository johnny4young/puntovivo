//! Builds the database of a new installation, and checks an existing one, when no Fastify is
//! there to do it.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::DbError;

/// `(when, tag, sql)` of every migration, in journal order.
const MIGRATIONS: &[(i64, &str, &str)] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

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
    let has_objects: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_%' AND name <> '__drizzle_migrations')",
        [],
        |row| row.get(0),
    )?;
    if has_objects || !applied_migrations(&tx)?.is_empty() {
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
    for (when, tag, sql) in MIGRATIONS {
        tx.execute_batch(sql)
            .map_err(|source| DbError::Migration { tag, source })?;
        tx.execute(
            "INSERT INTO __drizzle_migrations (hash, created_at) VALUES (?1, ?2)",
            (hash(sql), when),
        )?;
    }
    tx.commit()?;
    Ok(true)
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

/// Refuses a database whose history is behind or ahead of this binary. One with tables and no
/// history passes, because Fastify adopts it.
pub fn assert_current(conn: &Connection) -> Result<(), DbError> {
    let applied = applied_migrations(conn)?;
    let bundled = MIGRATIONS.len();
    if applied.len() > bundled {
        return Err(DbError::SchemaNewer {
            applied: applied.len(),
            bundled,
        });
    }
    // Drizzle looks only at the newest timestamp, after Fastify corrects them by hash.
    let journal: HashMap<String, i64> = MIGRATIONS
        .iter()
        .map(|(when, _, sql)| (hash(sql), *when))
        .collect();
    let Some(newest) = applied
        .iter()
        .map(|(hash, created_at)| *journal.get(hash).unwrap_or(created_at))
        .max()
    else {
        return Ok(());
    };
    let pending = MIGRATIONS
        .iter()
        .filter(|(when, _, _)| *when > newest)
        .count();
    if pending > 0 {
        return Err(DbError::SchemaOutdated { pending, bundled });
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
