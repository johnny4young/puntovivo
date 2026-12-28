//! Fixtures on the schema the Drizzle migrations build.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use pv_db::idempotency::{
    CommandIdentity, IdempotencyLookup, IdempotencyReservation, TxIdempotencyGuard,
    reserve_idempotency_key,
};
use rusqlite::{Connection, backup::Backup};
use serde_json::Value;

pub fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(relative)
}

fn run_migrations() -> Connection {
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

/// Running every migration takes seconds, so each test copies one migrated database.
pub fn migrated_db() -> Connection {
    static TEMPLATE: OnceLock<Mutex<Connection>> = OnceLock::new();
    let template = TEMPLATE
        .get_or_init(|| Mutex::new(run_migrations()))
        .lock()
        .unwrap();
    let mut conn = Connection::open_in_memory().unwrap();
    Backup::new(&template, &mut conn).unwrap().step(-1).unwrap();
    conn
}

/// A Colombian shop with one product, ten units in stock and an open drawer for `u`.
pub fn seeded_shop() -> Connection {
    let conn = migrated_db();
    conn.execute_batch(
        "INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('COP', 'Peso', 'Peso', '$', 2, 0);
         INSERT INTO country_catalog (code, name_en, name_es, default_locale, general_locale,
                                      default_currency_code, default_timezone, first_day_of_week,
                                      date_format_short, date_format_long)
           VALUES ('CO', 'Colombia', 'Colombia', 'es-CO', 'es', 'COP', 'America/Bogota', 0, '', ''),
                  ('MX', 'Mexico', 'México', 'es-MX', 'es', 'COP', 'America/Bogota', 0, '', '');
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
    conn
}

pub const CASHIER: CommandIdentity<'static> = CommandIdentity {
    user_id: "u",
    role: "cashier",
    session_version: 1,
    device_identity_version: 1,
};

pub fn lookup(operation_kind: &'static str) -> IdempotencyLookup<'static> {
    IdempotencyLookup {
        tenant_id: "t",
        device_id: "d",
        idempotency_key: "key-1",
        operation_kind,
    }
}

pub fn reserve(conn: &mut Connection, operation_kind: &'static str) -> String {
    let Ok(IdempotencyReservation::Reserved { reservation_id, .. }) =
        reserve_idempotency_key(conn, &lookup(operation_kind), "hash", 0)
    else {
        panic!("the first use of a key reserves it");
    };
    reservation_id
}

pub fn sale_guard(reservation_id: &str) -> TxIdempotencyGuard<'_> {
    TxIdempotencyGuard {
        device_id: "d",
        identity: CASHIER,
        idempotency_key: "key-1",
        operation_kind: "sales.create",
        reservation_id,
        request_hash: "hash",
    }
}
