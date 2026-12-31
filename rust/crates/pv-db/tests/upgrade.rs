//! Upgrading a database with data must end like Drizzle and Fastify leave it, or not start.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use common::{migrated_db, repo_path};
use pv_db::audit::{AuditAnchorKey, WriteAuditLogArgs, verify_audit_chain, write_audit_log_in_tx};
use pv_db::audit_anchor::AuditAnchorStore;
use pv_db::schema::{StartOptions, StartReport, prepare};
use pv_db::{DatabaseConfig, DbError, open_connection};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SECRET: &str = "abababababababababababababababababababababababababababababababab";

struct Install {
    dir: PathBuf,
    config: DatabaseConfig,
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn journal() -> Vec<Value> {
    let path = repo_path("packages/server/src/db/migrations/meta/_journal.json");
    let journal: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    journal["entries"].as_array().unwrap().clone()
}

fn install(key: Option<&str>) -> Install {
    let dir = std::env::temp_dir().join(format!("pv-upgrade-{}", pv_db::nanoid_21()));
    fs::create_dir_all(&dir).unwrap();
    let config = DatabaseConfig::new(dir.join("local.db").to_str().unwrap())
        .with_encryption_key(key.map(str::to_string));
    Install { dir, config }
}

/// A shop with a sale whose database stopped at the first `applied` migrations.
fn old_shop(applied: usize, key: Option<&str>) -> Install {
    type Files = Mutex<HashMap<(usize, bool), Vec<u8>>>;
    static BUILT: OnceLock<Files> = OnceLock::new();
    let mut built = BUILT.get_or_init(Files::default).lock().unwrap();
    let file = built.entry((applied, key.is_some())).or_insert_with(|| {
        let install = install(key);
        build_old_shop(applied, &install.config);
        fs::read(&install.config.db_path).unwrap()
    });
    let install = install(key);
    fs::write(&install.config.db_path, file).unwrap();
    install
}

fn build_old_shop(applied: usize, config: &DatabaseConfig) {
    let conn = open_connection(config).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         BEGIN;
         CREATE TABLE __drizzle_migrations
           (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at numeric);",
    )
    .unwrap();
    for entry in &journal()[..applied] {
        let tag = entry["tag"].as_str().unwrap();
        let path = repo_path("packages/server/src/db/migrations").join(format!("{tag}.sql"));
        let sql = fs::read_to_string(path).unwrap();
        conn.execute_batch(&sql).unwrap();
        conn.execute(
            "INSERT INTO __drizzle_migrations (hash, created_at) VALUES (?1, ?2)",
            (
                hex::encode(Sha256::digest(&sql)),
                entry["when"].as_i64().unwrap(),
            ),
        )
        .unwrap();
    }
    conn.execute_batch(include_str!("../src/catalog_seed_locale.sql"))
        .unwrap();
    conn.execute_batch(
        "INSERT INTO tenants (id, name, slug, settings)
           VALUES ('t', 'T', 't', '{\"fiscal\":{\"co\":{\"environment\":\"produccion\"}}}');
         INSERT INTO companies (id, tenant_id, name) VALUES ('co', 't', 'C');
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s', 't', 'co', 'S');
         INSERT INTO users (id, tenant_id, email, name, password_hash, role)
           VALUES ('u', 't', 'u@t.co', 'U', 'x', 'admin');
         INSERT INTO units (id, tenant_id, name, abbreviation) VALUES ('un', 't', 'Unit', 'u');
         INSERT INTO products (id, tenant_id, name, sku, price, barcode)
           VALUES ('p1', 't', 'One', '1', 1000, '770'), ('p2', 't', 'Two', '2', 2000, '770');
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('ux', 'p2', 'un', 1, 2000, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
           VALUES ('b', 't', 's', 'p1', 10);
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
           VALUES ('cs', 't', 's', 'u', 'R', 500, 500, '[]');
         INSERT INTO sales (id, tenant_id, cash_session_id, sale_number, subtotal, total,
                            status, created_by)
           VALUES ('sale', 't', 'cs', 'V-1', 1000, 1000, 'completed', 'u');
         INSERT INTO sale_items (id, sale_id, product_id, quantity, unit_price, total)
           VALUES ('item', 'sale', 'p1', 1, 1000, 1000);
         COMMIT;",
    )
    .unwrap();
    assert_eq!(orphans(&conn), 0);
}

fn orphans(conn: &Connection) -> i64 {
    text(conn, "SELECT count(*) FROM pragma_foreign_key_check")
        .parse()
        .unwrap()
}

fn text(conn: &Connection, sql: &str) -> String {
    conn.query_row(sql, [], |r| r.get::<_, rusqlite::types::Value>(0))
        .map(|value| match value {
            rusqlite::types::Value::Integer(n) => n.to_string(),
            rusqlite::types::Value::Text(s) => s,
            other => format!("{other:?}"),
        })
        .unwrap()
}

fn structure(conn: &Connection) -> Vec<(String, String, Option<String>)> {
    conn.prepare(
        "SELECT type, name, sql FROM sqlite_master
         WHERE tbl_name <> '__drizzle_migrations' ORDER BY type, name",
    )
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn anchor(install: &Install) -> AuditAnchorKey {
    AuditAnchorKey::from_source(SECRET)
        .with_store(AuditAnchorStore::new(&install.dir, SECRET, &install.config).unwrap())
}

fn start(install: &Install) -> Result<StartReport, DbError> {
    let key = anchor(install);
    prepare(
        &install.config,
        StartOptions {
            app_version: "9.9.9",
            can_create: true,
            accepts_untracked: false,
            exclusive: true,
            anchor_key: Some(&key),
        },
    )
}

fn copies(install: &Install) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(install.dir.join("pre-migration"))
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
}

#[test]
fn an_old_database_with_data_is_upgraded_once_and_keeps_its_data() {
    for (applied, key) in [(80, None), (80, Some(KEY)), (125, Some(KEY))] {
        let install = old_shop(applied, key);
        let report = start(&install).unwrap();
        assert_eq!(report.migrated, journal().len() - applied);
        assert!(report.unfinished.is_none(), "{:?}", report.unfinished);

        let conn = open_connection(&install.config).unwrap();
        assert_eq!(structure(&conn), structure(&migrated_db()));
        assert_eq!(orphans(&conn), 0);
        let history = "SELECT count(*) || ':' || max(created_at) FROM __drizzle_migrations";
        let last = journal().last().unwrap()["when"].as_i64().unwrap();
        assert_eq!(text(&conn, history), format!("{}:{last}", journal().len()));
        for (sql, expected) in [
            ("SELECT total FROM sales WHERE id = 'sale'", "Real(1000.0)"),
            ("SELECT sale_id FROM sale_items WHERE id = 'item'", "sale"),
            ("SELECT barcode FROM products WHERE id = 'p1'", "770"),
            ("SELECT count(*) FROM country_catalog", "21"),
            ("SELECT count(*) FROM pending_audit_chain_rows", "0"),
            ("SELECT count(*) FROM pending_product_sync", "0"),
            (
                "SELECT json_type(value) FROM app_settings WHERE key LIKE 'migration:0125%'",
                "text",
            ),
            (
                "SELECT group_concat(action, ',') FROM (SELECT action FROM audit_logs ORDER BY rowid)",
                "product.update,data_migration.finished",
            ),
        ] {
            assert_eq!(text(&conn, sql), expected, "{sql}");
        }

        // The product that lost a repeated code reaches the other devices.
        let payload: Value = serde_json::from_str(&text(
            &conn,
            "SELECT payload FROM sync_outbox WHERE entity_type = 'products'",
        ))
        .unwrap();
        assert_eq!(payload["id"], "p2");
        assert_eq!(payload["barcode"], Value::Null);
        assert_eq!(payload["price"], json!(2000));
        assert_eq!(payload["unitAssignments"][0]["unitId"], "un");

        let chain = verify_audit_chain(&conn, Some(&anchor(&install)), "t").unwrap();
        assert!(chain.valid && chain.freshness_anchored, "{chain:?}");
        drop(conn);

        // The copy opens with the same key and still is the old database.
        let [copy] = &copies(&install)[..] else {
            panic!("one copy");
        };
        assert_eq!(Some(copy), report.backup.as_ref());
        let name = copy.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(&format!("puntovivo-pre-migration-m{applied}-v9.9.9-2")));
        let old = DatabaseConfig::new(copy.to_str().unwrap());
        assert_eq!(open_connection(&old).is_err(), key.is_some());
        let old = open_connection(&old.with_encryption_key(key.map(str::to_string))).unwrap();
        assert_eq!(
            text(&old, "SELECT count(*) FROM products WHERE barcode = '770'"),
            "2"
        );
        drop(old);

        let again = start(&install).unwrap();
        assert_eq!((again.migrated, again.backup), (0, None));
        let conn = open_connection(&install.config).unwrap();
        assert_eq!(text(&conn, "SELECT count(*) FROM audit_logs"), "2");
    }
}

#[test]
fn a_failed_upgrade_leaves_the_database_as_it_was() {
    let install = old_shop(125, Some(KEY));
    let conn = open_connection(&install.config).unwrap();
    // The last migration adds this column, so the ones before it have to be undone too.
    conn.execute_batch("ALTER TABLE cash_sessions ADD cashier_closing_note_at text")
        .unwrap();
    let before = structure(&conn);
    drop(conn);

    assert!(
        matches!(start(&install), Err(DbError::Migration { tag, .. }) if tag.starts_with("0127"))
    );
    let conn = open_connection(&install.config).unwrap();
    assert_eq!(structure(&conn), before);
    assert_eq!(
        text(&conn, "SELECT count(*) FROM __drizzle_migrations"),
        "125"
    );
    assert_eq!(copies(&install).len(), 1);
}

#[test]
fn nothing_changes_while_another_program_has_the_database_or_the_copy_fails() {
    let install = old_shop(125, Some(KEY));
    let other = open_connection(&install.config).unwrap();
    assert!(matches!(start(&install), Err(DbError::InUse)));
    assert!(copies(&install).is_empty());
    drop(other);

    fs::write(install.dir.join("pre-migration"), "in the way").unwrap();
    assert!(matches!(
        start(&install),
        Err(DbError::PreMigrationBackup(_))
    ));
    let conn = open_connection(&install.config).unwrap();
    let history = "SELECT count(*) FROM __drizzle_migrations";
    assert_eq!(text(&conn, history), "125");
}

#[test]
fn a_newer_or_untracked_database_is_refused() {
    let install = old_shop(125, Some(KEY));
    start(&install).unwrap();
    let conn = open_connection(&install.config).unwrap();
    conn.execute_batch("INSERT INTO __drizzle_migrations (hash, created_at) VALUES ('next', 9e15)")
        .unwrap();
    drop(conn);
    let Err(DbError::SchemaNewer { backup, .. }) = start(&install) else {
        panic!("a newer database must not open");
    };
    assert_eq!(backup.as_ref(), copies(&install).first());

    let conn = open_connection(&install.config).unwrap();
    conn.execute_batch("DELETE FROM __drizzle_migrations")
        .unwrap();
    drop(conn);
    assert!(matches!(start(&install), Err(DbError::SchemaUntracked)));
}

#[test]
fn only_three_copies_are_kept_and_never_one_of_another_key() {
    let install = old_shop(125, Some(KEY));
    let dir = install.dir.join("pre-migration");
    fs::create_dir(&dir).unwrap();
    let conn = open_connection(&install.config).unwrap();
    for n in 1..=3 {
        let path = dir.join(format!("puntovivo-pre-migration-m{n}-v1-2026-01-01T0.db"));
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
    }
    drop(conn);
    fs::write(
        dir.join("puntovivo-pre-migration-m0-v1-2026-01-01T0.db"),
        "x".repeat(4096),
    )
    .unwrap();
    fs::write(dir.join("puntovivo-pre-migration-m9.db.tmp"), "x").unwrap();
    start(&install).unwrap();
    let names: Vec<String> = copies(&install)
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.trim_start_matches("puntovivo-pre-migration-")
                .split('-')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(names, ["m0", "m125", "m2", "m3"]);
}

#[test]
fn a_database_rewound_outside_the_app_is_refused() {
    let install = old_shop(125, Some(KEY));
    start(&install).unwrap();
    let rewound = install.dir.join("rewound.db");
    fs::copy(&install.config.db_path, &rewound).unwrap();

    let mut conn = open_connection(&install.config).unwrap();
    let key = anchor(&install);
    // Enough of them to drop the reservations that are already committed.
    for n in 0..70 {
        let tx = conn.transaction().unwrap();
        audit(&tx, &key);
        if n % 10 == 0 {
            tx.rollback().unwrap();
        } else {
            tx.commit().unwrap();
        }
    }
    let chain = verify_audit_chain(&conn, Some(&key), "t").unwrap();
    assert!(chain.valid && chain.freshness_anchored, "{chain:?}");
    drop(conn);
    start(&install).unwrap();

    for suffix in ["-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", install.config.db_path));
    }
    fs::copy(&rewound, &install.config.db_path).unwrap();
    assert!(matches!(start(&install), Err(DbError::AuditAnchor(_))));
}

fn audit(tx: &rusqlite::Transaction<'_>, key: &AuditAnchorKey) {
    let row = WriteAuditLogArgs {
        tenant_id: "t",
        actor_id: "u",
        action: "sale.void",
        resource_type: "sale",
        resource_id: "sale",
        before: None,
        after: None,
        metadata: None,
        operation_id: None,
        id: None,
        created_at: None,
    };
    write_audit_log_in_tx(tx, Some(key), &row).unwrap();
}

#[test]
fn an_orphan_that_was_already_there_does_not_stop_the_upgrade() {
    let install = old_shop(125, Some(KEY));
    let conn = open_connection(&install.config).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM sales")
        .unwrap();
    drop(conn);
    start(&install).unwrap();
    let conn = open_connection(&install.config).unwrap();
    assert_eq!(orphans(&conn), 1);
}

#[test]
fn checkout_timing_columns_without_their_record_are_adopted() {
    let columns = [
        "ALTER TABLE cash_sessions ADD pace_items_per_minute real;",
        "ALTER TABLE sales ADD checkout_started_at text;",
        "ALTER TABLE sales ADD checkout_completed_at text;",
    ];
    for present in [2, 3] {
        let install = old_shop(11, None);
        let conn = open_connection(&install.config).unwrap();
        conn.execute_batch(&columns[..present].concat()).unwrap();
        drop(conn);
        let result = start(&install);
        if present == 3 {
            assert_eq!(result.unwrap().migrated, journal().len() - 11);
        } else {
            assert!(matches!(result, Err(DbError::Migration { .. })));
        }
    }
}
