import { sql } from 'drizzle-orm';
import type { SQLiteColumn, SQLiteTable } from 'drizzle-orm/sqlite-core';
import type { DatabaseInstance } from '../../db/index.js';

type QueueTable = SQLiteTable & {
  nextRetryAt: SQLiteColumn;
  lockedAt: SQLiteColumn;
  updatedAt: SQLiteColumn;
};

/**
 * Re-dates waiting and leased rows written while the local clock was ahead. Corrected back, that
 * clock leaves them waiting for hours; each row waits its own delay again, counted from now.
 * Runs on the first call of the process and whenever the clock moved back since the last one.
 * A clock older than the newest migration is wrong itself, so nothing is re-dated from it.
 */
export function createClockStepRealigner(table: QueueTable) {
  const lastSeen = new WeakMap<DatabaseInstance, string>();
  return (db: DatabaseInstance, nowIso = new Date().toISOString()): void => {
    const last = lastSeen.get(db);
    if (last === undefined || nowIso < last) {
      const { newest } = db.get<{ newest: number | null }>(
        sql`SELECT max(created_at) AS newest FROM __drizzle_migrations`
      );
      if (Date.parse(nowIso) < (newest ?? 0)) return;
      const { nextRetryAt, lockedAt, updatedAt } = table;
      const values = {
        nextRetryAt: sql`CASE WHEN ${updatedAt} > ${nowIso} THEN strftime('%Y-%m-%dT%H:%M:%fZ', julianday(${nowIso}) + max(0, julianday(${nextRetryAt}) - julianday(${updatedAt}))) ELSE ${nextRetryAt} END`,
        lockedAt: sql`min(${lockedAt}, ${nowIso})`,
        updatedAt: nowIso,
      };
      // eslint-disable-next-line @typescript-eslint/no-explicit-any -- reason: Drizzle rejects a parametric SQLiteTable, as in the kernel.
      (db.update(table) as any)
        .set(values)
        // Finished rows have neither a wait nor a lease, so they keep their real dates.
        .where(
          sql`(${nextRetryAt} IS NOT NULL AND ${updatedAt} > ${nowIso}) OR ${lockedAt} > ${nowIso}`
        )
        .run();
    }
    lastSeen.set(db, nowIso);
  };
}
