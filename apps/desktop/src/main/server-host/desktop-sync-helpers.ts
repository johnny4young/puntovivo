/**
 * Database helpers of the desktop bridge.
 * Electron-free; runs next to the embedded server.
 * @module main/server-host/desktop-sync-helpers
 */
import { appSettings } from '@puntovivo/server';
import type { PuntovivoServer } from '@puntovivo/server';

/** The server database the sync bridge works on. */
export type SyncDatabase = PuntovivoServer['db'];

export function sqliteOf(database: SyncDatabase): import('better-sqlite3').Database {
  return (database as SyncDatabase & { $client: import('better-sqlite3').Database }).$client;
}

/** One statement, so concurrent writers of the same key never race a select. */
export async function upsertAppSetting(
  database: SyncDatabase,
  key: string,
  value: unknown,
  updatedAt: string = new Date().toISOString()
): Promise<void> {
  await database
    .insert(appSettings)
    .values({ key, value, updatedAt })
    .onConflictDoUpdate({ target: appSettings.key, set: { value, updatedAt } })
    .run();
}
