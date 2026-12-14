import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import Database from 'better-sqlite3';
import { afterEach, describe, expect, it } from 'vitest';

const MIGRATIONS_DIR = resolve(import.meta.dirname, '../db/migrations');
const TARGET_TAG = '0125_migrate_retired_ai_models';

function runMigrationSql(sqlite: Database.Database, tag: string) {
  const raw = readFileSync(join(MIGRATIONS_DIR, `${tag}.sql`), 'utf8');
  for (const statement of raw.split('--> statement-breakpoint')) {
    const trimmed = statement.trim();
    if (trimmed.length > 0) sqlite.exec(trimmed);
  }
}

describe('0125_migrate_retired_ai_models migration', () => {
  const tempDirs: string[] = [];

  afterEach(() => {
    for (const dir of tempDirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('migrates retired Anthropic model IDs back to null and records retiredModelMigratedFrom', () => {
    const dir = mkdtempSync(join(tmpdir(), 'pv-ai-retire-mig-'));
    tempDirs.push(dir);
    const sqlite = new Database(join(dir, 'n-minus-1.db'));
    sqlite.pragma('foreign_keys = ON');

    try {
      const { entries } = JSON.parse(
        readFileSync(join(MIGRATIONS_DIR, 'meta/_journal.json'), 'utf8')
      ) as { entries: Array<{ tag: string }> };
      const targetIndex = entries.findIndex(entry => entry.tag === TARGET_TAG);
      expect(targetIndex).toBeGreaterThan(0);

      for (const entry of entries.slice(0, targetIndex)) {
        runMigrationSql(sqlite, entry.tag);
      }

      const now = '2026-12-14T12:00:00.000Z';
      sqlite
        .prepare(
          `INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('COP', 'Colombian Peso', 'Peso colombiano', '$', 2, 0)
           ON CONFLICT DO NOTHING`
        )
        .run();
      const insertTenant = sqlite.prepare(
        `INSERT INTO tenants (id, name, slug, settings, is_active, created_at, updated_at)
         VALUES (?, ?, ?, ?, 1, ?, ?)`
      );
      insertTenant.run(
        't-retired-sonnet',
        'Retired Sonnet',
        'retired-sonnet',
        JSON.stringify({ ai: { enabled: true, modelId: 'claude-sonnet-4-5-20250929' } }),
        now,
        now
      );
      insertTenant.run(
        't-retired-opus',
        'Retired Opus',
        'retired-opus',
        JSON.stringify({
          ai: { enabled: true, providerId: 'anthropic', modelId: 'claude-opus-4-1-20250805' },
        }),
        now,
        now
      );
      insertTenant.run(
        't-active-opus',
        'Active Opus',
        'active-opus',
        JSON.stringify({
          ai: { enabled: true, providerId: 'anthropic', modelId: 'claude-opus-4-7' },
        }),
        now,
        now
      );
      insertTenant.run(
        't-openai',
        'OpenAI',
        'openai',
        JSON.stringify({ ai: { enabled: true, providerId: 'openai', modelId: 'gpt-4o' } }),
        now,
        now
      );

      runMigrationSql(sqlite, TARGET_TAG);

      expect(sqlite.pragma('foreign_key_check')).toEqual([]);

      const rows = sqlite.prepare('SELECT id, settings FROM tenants ORDER BY id').all() as Array<{
        id: string;
        settings: string;
      }>;
      const parsed = Object.fromEntries(rows.map(r => [r.id, JSON.parse(r.settings)]));

      expect(parsed['t-retired-sonnet'].ai.modelId).toBeNull();
      expect(parsed['t-retired-sonnet'].ai.retiredModelMigratedFrom).toBe(
        'claude-sonnet-4-5-20250929'
      );
      expect(parsed['t-retired-opus'].ai.modelId).toBeNull();
      expect(parsed['t-retired-opus'].ai.retiredModelMigratedFrom).toBe('claude-opus-4-1-20250805');
      expect(parsed['t-active-opus'].ai.modelId).toBe('claude-opus-4-7');
      expect(parsed['t-active-opus'].ai.retiredModelMigratedFrom).toBeUndefined();
      expect(parsed['t-openai'].ai.modelId).toBe('gpt-4o');
    } finally {
      sqlite.close();
    }
  });
});
