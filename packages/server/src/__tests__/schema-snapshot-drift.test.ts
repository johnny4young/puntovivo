/**
 * `schema.ts` must match `meta/latest_snapshot.json`.
 *
 * With a single canonical snapshot there is no prevId chain left to catch a
 * stale or hand-merged snapshot, so this gate diffs the two with drizzle-kit's
 * own engine and requires zero statements. Together with
 * schema-vs-effective-db.test.ts it pins schema.ts, the snapshot and the SQL
 * replay to one shape.
 *
 * @module __tests__/schema-snapshot-drift.test
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { generateSQLiteDrizzleJson, generateSQLiteMigration } from 'drizzle-kit/api';
import { describe, expect, it } from 'vitest';

import { renameAmbiguities } from '../../scripts/snapshot-diff.mjs';
import * as schema from '../db/schema.js';

const SNAPSHOT = resolve(import.meta.dirname, '../db/migrations/meta/latest_snapshot.json');
const FIX = 'pnpm --filter @puntovivo/server run db:generate -- --name=<name>';

type Snapshot = Parameters<typeof generateSQLiteMigration>[0];
describe('schema.ts and latest_snapshot.json', () => {
  it('describe the same schema', async () => {
    const latest = JSON.parse(readFileSync(SNAPSHOT, 'utf8')) as Snapshot;
    const current = await generateSQLiteDrizzleJson(schema as Record<string, unknown>, latest.id);

    const ambiguities = renameAmbiguities(
      latest.tables,
      current.tables,
      latest.views,
      current.views
    );
    expect(ambiguities, `schema.ts drifted from the snapshot. Run ${FIX}`).toEqual([]);

    const pending = await generateSQLiteMigration(latest, current);
    expect(
      pending.slice(0, 5),
      `schema.ts has ${pending.length} change(s) without a migration. Run ${FIX}`
    ).toEqual([]);
  });
});
