import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { is, sql } from 'drizzle-orm';
import { getTableConfig, SQLiteTable } from 'drizzle-orm/sqlite-core';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import * as schema from '../db/schema.js';
import { createWebhookWorker } from '../services/events/webhook-worker.js';
import { createFiscalWorker } from '../services/fiscal/fiscal-worker.js';
import { createKitchenWorker } from '../services/kds/worker.js';
import { createOperationalAlertWorker } from '../services/operations/alert-worker.js';
import { createHardwareWorker } from '../services/peripherals/hardware-worker.js';

const DAY = 86_400_000;
const WAIT = 60_000;
const TENANT = 'clock-step';
const db = () => getDatabase();
const at = (ms: number) => new Date(ms).toISOString();

/** Starts the real worker that drains each queue and returns its cycle. */
const workers: Record<string, () => () => Promise<unknown>> = {
  fiscal_emission_intents: () => {
    const worker = createFiscalWorker({ db: db() });
    return () => worker.tickOnce(TENANT);
  },
  fiscal_outbox: () => {
    const worker = createFiscalWorker({ db: db() });
    return () => worker.tickOnce(TENANT);
  },
  hardware_outbox: () => {
    const worker = createHardwareWorker({ db: db() });
    return () => worker.tickOnce(TENANT);
  },
  webhook_outbox: () => createWebhookWorker({ db: db() }).tickAll,
  operational_alert_deliveries: () => createOperationalAlertWorker({ db: db() }).tickAll,
  kds_outbox: () =>
    createKitchenWorker({ db: db(), broadcaster: { broadcast: () => 0 } as never }).drainOnce,
};
// No server worker claims these two by next_retry_at.
const NOT_POLLED = ['payment_outbox', 'sync_outbox'];

const queues = Object.values(schema as Record<string, unknown>)
  .flatMap(table => (is(table, SQLiteTable) ? [getTableConfig(table)] : []))
  .filter(config => config.columns.some(column => column.name === 'next_retry_at'));

/** Inserts a row with only the columns that matter here; the worker never gets to read the rest. */
function seed(queue: string, id: string, values: Record<string, unknown>) {
  const row: Record<string, unknown> = { id, tenant_id: TENANT, ...values };
  for (const column of queues.find(config => config.name === queue)!.columns) {
    if (column.name in row || !column.notNull || column.hasDefault) continue;
    row[column.name] =
      column.enumValues?.[0] ??
      (column.dataType === 'json' ? '{}' : column.dataType === 'number' ? 1 : id);
  }
  const names = Object.keys(row).map(name => sql.identifier(name));
  db().run(
    sql`INSERT INTO ${sql.identifier(queue)} (${sql.join(names, sql`, `)})
        VALUES (${sql.join(
          Object.values(row).map(value => sql`${value}`),
          sql`, `
        )})`
  );
}
const read = (queue: string, id: string) =>
  db().get<{ status: string; nextRetryAt: string | null; lockedAt: string | null }>(
    sql`SELECT status, next_retry_at AS nextRetryAt, locked_at AS lockedAt
        FROM ${sql.identifier(queue)} WHERE id = ${id}`
  );
const waiting = (writtenMs: number) => ({
  status: 'retrying',
  next_retry_at: at(writtenMs + WAIT),
  created_at: at(writtenMs),
  updated_at: at(writtenMs),
});

describe('las colas reales tras corregir un reloj adelantado un día', () => {
  let server: PuntovivoServer;
  const start = Date.now();

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db().run(sql`PRAGMA foreign_keys = OFF`);
    db().run(sql`PRAGMA ignore_check_constraints = ON`);
    // Seeded before the first cycle: this is what a restart finds.
    for (const queue of Object.keys(workers)) seed(queue, `restart-${queue}`, waiting(start + DAY));
    vi.useFakeTimers({ toFake: ['Date'], now: start });
  });
  afterEach(() => {
    vi.setSystemTime(start);
  });
  afterAll(async () => {
    vi.useRealTimers();
    await server.close();
  });

  it('esta prueba conoce todas las tablas con reintentos', () => {
    expect(queues.map(config => config.name).sort()).toEqual(
      [...Object.keys(workers), ...NOT_POLLED].sort()
    );
  });

  it.each(Object.keys(workers))('%s: conserva su espera después de reiniciar', async queue => {
    await workers[queue]!()();
    expect(read(queue, `restart-${queue}`)).toMatchObject({
      status: 'retrying',
      nextRetryAt: at(start + WAIT),
    });
  });

  it.each(Object.keys(workers))('%s: conserva su espera sin reiniciar', async queue => {
    const cycle = workers[queue]!();
    vi.setSystemTime(start + DAY);
    seed(queue, `live-${queue}`, waiting(start + DAY));
    await cycle();
    vi.setSystemTime(start);
    await cycle();
    expect(read(queue, `live-${queue}`)).toMatchObject({
      status: 'retrying',
      nextRetryAt: at(start + WAIT),
    });
  });

  it('un webhook interrumpido vuelve a la cola aunque sea la única fila', async () => {
    const cycle = workers.webhook_outbox!();
    db().run(sql`DELETE FROM webhook_outbox`);
    vi.setSystemTime(start + DAY);
    seed('webhook_outbox', 'warm-up', waiting(start + DAY));
    await cycle();
    db().run(sql`DELETE FROM webhook_outbox`);
    seed('webhook_outbox', 'interrupted', {
      status: 'submitting',
      claim_token: 'dead-process',
      locked_at: at(start + DAY),
      created_at: at(start + DAY),
      updated_at: at(start + DAY),
    });
    vi.setSystemTime(start);
    await cycle();
    expect(read('webhook_outbox', 'interrupted')).toMatchObject({
      status: 'submitting',
      lockedAt: at(start),
    });
    vi.setSystemTime(start + 5 * 60_000);
    await cycle();
    expect(read('webhook_outbox', 'interrupted').status).not.toBe('submitting');
  });

  it('una alerta operativa interrumpida vuelve a la cola aunque sea la única fila', async () => {
    const cycle = workers.operational_alert_deliveries!();
    db().run(sql`DELETE FROM operational_alert_deliveries`);
    vi.setSystemTime(start + DAY);
    seed('operational_alert_deliveries', 'warm-up-alert', waiting(start + DAY));
    await cycle();
    db().run(sql`DELETE FROM operational_alert_deliveries`);
    seed('operational_alert_deliveries', 'interrupted-alert', {
      status: 'submitting',
      claim_token: 'dead-process',
      locked_at: at(start + DAY),
      created_at: at(start + DAY),
      updated_at: at(start + DAY),
    });
    vi.setSystemTime(start);
    await cycle();
    expect(read('operational_alert_deliveries', 'interrupted-alert')).toMatchObject({
      status: 'submitting',
      lockedAt: at(start),
    });
    vi.setSystemTime(start + 5 * 60_000);
    await cycle();
    expect(read('operational_alert_deliveries', 'interrupted-alert').status).not.toBe('submitting');
  });
});
