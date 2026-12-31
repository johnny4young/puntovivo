//! Builds the database of a new installation when no Fastify is there to do it.

use rusqlite::{Connection, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::DbError;

/// `(when, tag, sql)` of every migration, in journal order.
const MIGRATIONS: &[(i64, &str, &str)] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));

/// Creates the schema and the fixed catalogs in a database that has no tables, and returns
/// whether it did. Any other database is left alone: this never upgrades one.
pub fn create_if_empty(conn: &mut Connection) -> Result<bool, DbError> {
    // Table rebuilds need enforcement off, and SQLite ignores the change inside a transaction.
    conn.pragma_update(None, "foreign_keys", false)?;
    let created = create_in_tx(conn);
    conn.pragma_update(None, "foreign_keys", true)?;
    created
}

fn create_in_tx(conn: &mut Connection) -> Result<bool, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_objects: bool =
        tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master)", [], |row| {
            row.get(0)
        })?;
    if has_objects {
        return Ok(false);
    }
    // Drizzle's own bookkeeping, so its migrator continues from here.
    tx.execute_batch(
        "CREATE TABLE __drizzle_migrations (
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
            (hex::encode(Sha256::digest(sql)), when),
        )?;
    }
    tx.execute_batch(include_str!("catalog_seed.sql"))?;
    tx.commit()?;
    Ok(true)
}
