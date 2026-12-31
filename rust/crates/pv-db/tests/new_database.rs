//! A database built here must be the one Drizzle would build, so either can open it next.

mod common;

use std::fs;

use common::{migrated_db, repo_path};
use pv_db::schema::create_if_empty;
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn objects(conn: &Connection) -> Vec<(String, String, Option<String>)> {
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

#[test]
fn an_empty_database_gets_the_whole_schema_and_its_history() {
    let mut conn = Connection::open_in_memory().unwrap();
    assert!(create_if_empty(&mut conn).unwrap());
    assert_eq!(objects(&conn), objects(&migrated_db()));

    let dir = repo_path("packages/server/src/db/migrations");
    let journal: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("meta/_journal.json")).unwrap()).unwrap();
    let expected: Vec<(String, i64)> = journal["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let sql = fs::read(dir.join(format!("{}.sql", entry["tag"].as_str().unwrap())));
            (
                hex::encode(Sha256::digest(sql.unwrap())),
                entry["when"].as_i64().unwrap(),
            )
        })
        .collect();
    let applied: Vec<(String, i64)> = conn
        .prepare("SELECT hash, created_at FROM __drizzle_migrations ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(applied, expected);

    let enforced: bool = conn
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert!(enforced);
    assert!(!create_if_empty(&mut conn).unwrap());
}

#[test]
fn a_database_with_any_table_is_left_alone() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE tenants (id TEXT)")
        .unwrap();
    assert!(!create_if_empty(&mut conn).unwrap());
    assert_eq!(objects(&conn).len(), 1);
}
