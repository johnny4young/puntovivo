//! Checks this crate against the schema the Drizzle migrations build, so a column that
//! only exists in a hand-written test fixture cannot reach a query.

use std::fs;
use std::path::{Path, PathBuf};

use pv_db::idempotency::{
    IdempotencyLookup, IdempotencyReservation, TxIdempotencyGuard, reserve_idempotency_key,
};
use pv_db::sales_create::{CreateSaleInput, create_retail_sale_tx};
use rusqlite::Connection;
use serde_json::{Value, json};

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(relative)
}

fn migrated_db() -> Connection {
    let dir = repo_path("packages/server/src/db/migrations");
    let journal: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("meta/_journal.json")).unwrap()).unwrap();
    let conn = Connection::open_in_memory().unwrap();
    // Bookkeeping table the Drizzle migrator owns; no migration file declares it.
    conn.execute_batch(
        "CREATE TABLE __drizzle_migrations (id INTEGER PRIMARY KEY, hash TEXT, created_at NUMERIC)",
    )
    .unwrap();
    for entry in journal["entries"].as_array().unwrap() {
        let tag = entry["tag"].as_str().unwrap();
        let sql = fs::read_to_string(dir.join(format!("{tag}.sql"))).unwrap();
        conn.execute_batch(&sql.replace("--> statement-breakpoint", ""))
            .unwrap_or_else(|e| panic!("migration {tag}: {e}"));
    }
    conn
}

/// String literals of the non-test part of a source file, with their line numbers.
fn string_literals(source: &str) -> Vec<(usize, String)> {
    let source = source.split("#[cfg(test)]\nmod ").next().unwrap();
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find(['"', '/', '\'']) {
        let tail = &rest[at..];
        if tail.starts_with("//") {
            rest = tail.split_once('\n').map_or("", |(_, after)| after);
            continue;
        }
        if tail.starts_with("'\"'") || tail.starts_with("'\\\"'") {
            rest = &tail[tail[1..].find('\'').unwrap() + 2..];
            continue;
        }
        if !tail.starts_with('"') {
            rest = &tail[1..];
            continue;
        }
        let line = source[..source.len() - tail.len()].matches('\n').count() + 1;
        let body = &tail[1..];
        if rest[..at].ends_with("r#") {
            let (raw, after) = body.split_once("\"#").unwrap();
            found.push((line, raw.to_string()));
            rest = after;
            continue;
        }
        let mut text = String::new();
        let mut chars = body.char_indices().peekable();
        let mut end = body.len();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    end = i + 1;
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, '\n')) => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                    Some((_, 'n')) => text.push('\n'),
                    Some((_, other)) => text.push(other),
                    None => {}
                },
                _ => text.push(c),
            }
        }
        found.push((line, text));
        rest = &body[end..];
    }
    found
}

fn is_statement(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or_default();
    // `{` marks a `format!` template, whose fragments are only known at run time.
    words.next().is_some()
        && !text.contains('{')
        && ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH"].contains(&first)
}

#[test]
fn literal_sql_matches_the_migrated_schema() {
    let conn = migrated_db();
    let mut checked = 0;
    let mut broken = Vec::new();
    for entry in fs::read_dir(repo_path("rust/crates/pv-db/src")).unwrap() {
        let path = entry.unwrap().path();
        for (line, sql) in string_literals(&fs::read_to_string(&path).unwrap()) {
            if !is_statement(&sql) {
                continue;
            }
            checked += 1;
            if let Err(e) = conn.prepare(&sql) {
                let file = path.file_name().unwrap().to_string_lossy();
                broken.push(format!("{file}:{line}: {e}"));
            }
        }
    }
    assert!(checked > 400, "only {checked} statements were found");
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

#[test]
fn cash_sale_moves_stock_and_drawer_and_keeps_its_command_key() {
    let mut conn = migrated_db();
    conn.execute_batch(
        "INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('COP', 'Peso', 'Peso', '$', 2, 0);
         INSERT INTO tenants (id, name, slug) VALUES ('t', 'T', 't');
         INSERT INTO companies (id, tenant_id, name) VALUES ('co', 't', 'C');
         INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s', 't', 'co', 'S');
         INSERT INTO users (id, tenant_id, email, name, password_hash, role)
           VALUES ('u', 't', 'u@t.co', 'U', 'x', 'cashier');
         INSERT INTO devices (id, tenant_id, kind, name, registered_by_user_id, active_user_id,
                              identity_version, created_at, updated_at)
           VALUES ('d', 't', 'web', 'D', 'u', 'u', 1, '2026-01-01', '2026-01-01');
         INSERT INTO units (id, tenant_id, name, abbreviation) VALUES ('un', 't', 'Unit', 'u');
         INSERT INTO products (id, tenant_id, name, sku, price) VALUES ('p', 't', 'P', 'P', 1000);
         INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base)
           VALUES ('ux', 'p', 'un', 1, 1000, 1);
         INSERT INTO inventory_balances (id, tenant_id, site_id, product_id, on_hand)
           VALUES ('b', 't', 's', 'p', 10);
         INSERT INTO sequentials (id, tenant_id, site_id, document_type, prefix, current_value)
           VALUES ('q', 't', 's', 'sale', 'V-', 0);
         INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name,
                                    opening_float, expected_balance, opening_count_denominations)
           VALUES ('cs', 't', 's', 'u', 'R', 500, 500, '[]');",
    )
    .unwrap();
    let lookup = IdempotencyLookup {
        tenant_id: "t",
        device_id: "d",
        idempotency_key: "key-1",
        operation_kind: "sales.create",
    };
    let Ok(IdempotencyReservation::Reserved { reservation_id, .. }) =
        reserve_idempotency_key(&mut conn, &lookup, "hash", 0)
    else {
        panic!("the first use of a key reserves it");
    };
    let guard = TxIdempotencyGuard {
        device_id: "d",
        device_identity_version: 1,
        idempotency_key: "key-1",
        operation_kind: "sales.create",
        reservation_id: &reservation_id,
        request_hash: "hash",
    };
    let input: CreateSaleInput = serde_json::from_value(json!({
        "items": [{ "productId": "p", "unitId": "un", "quantity": 2, "unitPrice": 1000 }],
        "amountReceived": 5000,
    }))
    .unwrap();

    let sale = create_retail_sale_tx(
        &mut conn,
        "t",
        "s",
        "u",
        Some("d"),
        None,
        Some(&guard),
        &input,
    )
    .unwrap_or_else(|e| panic!("{e:?}"));

    assert_eq!(sale.change, 3000.0);
    let state: (f64, f64, String) = conn
        .query_row(
            "SELECT (SELECT on_hand FROM inventory_balances WHERE id = 'b'),
                    (SELECT expected_balance FROM cash_sessions WHERE id = 'cs'),
                    (SELECT idempotency_key FROM sync_outbox WHERE entity_type = 'sales')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, (8.0, 2500.0, "key-1".to_string()));
}
