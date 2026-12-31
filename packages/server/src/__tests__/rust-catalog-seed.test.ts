import { readFileSync } from 'node:fs';
import type Database from 'better-sqlite3';
import { afterEach, describe, expect, it } from 'vitest';
import { closeDatabase, initDatabase } from '../db/index.js';

const RUST_SEEDS = ['catalog_seed_locale.sql', 'catalog_seed_fiscal.sql'].map(
  file => new URL(`../../../../rust/crates/pv-db/src/${file}`, import.meta.url)
);
const TABLES = ['currency_catalog', 'country_catalog', 'fiscal_identification_types'];

describe('Rust catalog seed', () => {
  afterEach(() => closeDatabase());

  it('writes the same catalogs as seedCatalogs', async () => {
    const db = await initDatabase({ dbPath: ':memory:', runMigrations: true, seedData: false });
    const client = (db as unknown as { $client: Database.Database }).$client;
    const read = () => TABLES.map(table => client.prepare(`SELECT * FROM ${table}`).all());

    const expected = read();
    for (const table of [...TABLES].reverse()) client.prepare(`DELETE FROM ${table}`).run();
    for (const seed of RUST_SEEDS) client.exec(readFileSync(seed, 'utf8'));

    expect(expected.every(rows => rows.length > 0)).toBe(true);
    expect(read()).toEqual(expected);
  });
});
