import { afterEach, beforeEach, describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { CreateBackupBundleArgs } from '../backup/backup-bundle.ts';
import {
  backupTenantPathSegment,
  computeNextBackupRunAt,
  createBackupScheduler,
  type BackupScheduleRecord,
} from '../backup/scheduler.ts';

const ENCRYPTION_KEY = 'a'.repeat(64);
let scratch: string;

beforeEach(async () => {
  scratch = await mkdtemp(join(tmpdir(), 'puntovivo-scheduler-test-'));
});

afterEach(async () => {
  await rm(scratch, { recursive: true, force: true });
});

function makeScheduler(
  options: {
    now?: () => Date;
    createBundle?: (args: CreateBackupBundleArgs) => Promise<{
      zipPath: string;
      zipBytes: number;
      manifest: {
        schemaVersion: number;
        generatedAt: string;
        dbBytes: number;
        tenantSlug?: string;
      };
    }>;
    lifecycleEvents?: string[];
    statePath?: () => string;
    getLastSaleAt?: () => number | null;
    tickIntervalMs?: number;
    publishStatus?: (schedules: Record<string, BackupScheduleRecord>) => Promise<void>;
    replicateSnapshot?: (input: {
      tenantId: string;
      zipPath: string;
    }) => Promise<{ success: boolean; skipped?: boolean; error?: string }>;
  } = {}
) {
  const lifecycleEvents = options.lifecycleEvents ?? [];
  return createBackupScheduler({
    dbPath: join(scratch, 'local.db'),
    getStatePath: options.statePath ?? (() => join(scratch, 'state', 'backup-schedules.v1.json')),
    getManagedDirectory: tenantId => join(scratch, 'managed', tenantId),
    getDeviceIdPath: () => join(scratch, 'device-id.txt'),
    getAppVersion: () => '1.5.1',
    resolveDatabaseEncryptionKey: async () => ENCRYPTION_KEY,
    runExclusive: async operation => {
      lifecycleEvents.push('exclusive:start');
      const result = await operation();
      lifecycleEvents.push('exclusive:end');
      return result;
    },
    ...(options.replicateSnapshot ? { replicateSnapshot: options.replicateSnapshot } : {}),
    ...(options.getLastSaleAt ? { getLastSaleAt: options.getLastSaleAt } : {}),
    ...(options.publishStatus ? { publishStatus: options.publishStatus } : {}),
    createBundle:
      options.createBundle ??
      (async args => ({
        zipPath: args.outZipPath,
        zipBytes: 42,
        manifest: {
          schemaVersion: 1,
          generatedAt: (options.now?.() ?? new Date()).toISOString(),
          dbBytes: 24,
          ...(args.manifest?.tenantSlug ? { tenantSlug: args.manifest.tenantSlug } : {}),
        },
      })),
    ...(options.now ? { now: options.now } : {}),
    tickIntervalMs: options.tickIntervalMs ?? 60 * 60 * 1_000,
    log: {
      info: () => {},
      warn: () => {},
      error: () => {},
    },
  });
}

describe('backup scheduler time policy', () => {
  it('computes daily and weekly next runs and disables off schedules', () => {
    const anchor = new Date('2026-07-14T12:00:00.000Z');
    assert.equal(computeNextBackupRunAt('off', anchor), null);
    assert.equal(computeNextBackupRunAt('daily', anchor), '2026-07-15T12:00:00.000Z');
    assert.equal(computeNextBackupRunAt('weekly', anchor), '2026-07-21T12:00:00.000Z');
  });

  it('keeps tenant ids inside one portable path segment', () => {
    assert.equal(backupTenantPathSegment('tenant/a b?c'), 'tenant-a-b-c');
    assert.equal(backupTenantPathSegment('../../'), 'tenant');
  });
});

describe('backup scheduler persistence and execution', () => {
  it('returns a managed, disabled default when no state exists', async () => {
    const scheduler = makeScheduler({ now: () => new Date('2026-07-14T12:00:00.000Z') });
    const status = await scheduler.getStatus('tenant-a');

    assert.equal(status.frequency, 'off');
    assert.equal(status.destinationMode, 'managed');
    assert.equal(status.destinationDirectory, join(scratch, 'managed', 'tenant-a'));
    assert.equal(status.nextRunAt, null);
    assert.equal(status.inProgress, false);
  });

  it('ignores a corrupted state file instead of trusting arbitrary paths', async () => {
    const statePath = join(scratch, 'state', 'backup-schedules.v1.json');
    await writeFile(statePath, '{not-json', 'utf8').catch(async error => {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
      const { mkdir } = await import('node:fs/promises');
      await mkdir(join(scratch, 'state'), { recursive: true });
      await writeFile(statePath, '{not-json', 'utf8');
    });
    const scheduler = makeScheduler();

    const status = await scheduler.getStatus('tenant-a');
    assert.equal(status.frequency, 'off');
    assert.equal(status.destinationMode, 'managed');
  });

  it('persists frequency and custom destination per tenant', async () => {
    const fixed = new Date('2026-07-14T12:00:00.000Z');
    const scheduler = makeScheduler({ now: () => fixed });
    const custom = join(scratch, 'custom');

    await scheduler.setCustomDestination('tenant-a', custom);
    const updated = await scheduler.updateSchedule('tenant-a', { frequency: 'weekly' });

    assert.equal(updated.destinationMode, 'custom');
    assert.equal(updated.destinationDirectory, custom);
    assert.equal(updated.nextRunAt, '2026-07-21T12:00:00.000Z');
    assert.equal((await scheduler.getStatus('tenant-b')).frequency, 'off');

    const persisted = JSON.parse(
      await readFile(join(scratch, 'state', 'backup-schedules.v1.json'), 'utf8')
    ) as { schedules: Record<string, { tenantId: string }> };
    assert.equal(persisted.schedules['tenant-a']?.tenantId, 'tenant-a');
    assert.equal(persisted.schedules['tenant-b'], undefined);
  });

  it('creates an encrypted tenant-labelled snapshot without restarting the server', async () => {
    let current = new Date('2026-07-14T12:00:00.000Z');
    const lifecycleEvents: string[] = [];
    let captured: CreateBackupBundleArgs | undefined;
    const scheduler = makeScheduler({
      now: () => current,
      lifecycleEvents,
      createBundle: async args => {
        captured = args;
        current = new Date('2026-07-14T12:00:02.000Z');
        return {
          zipPath: args.outZipPath,
          zipBytes: 128,
          manifest: {
            schemaVersion: 1,
            generatedAt: current.toISOString(),
            dbBytes: 64,
            ...(args.manifest?.tenantSlug ? { tenantSlug: args.manifest.tenantSlug } : {}),
          },
        };
      },
    });
    await scheduler.updateSchedule('tenant-a', { frequency: 'daily' });

    const result = await scheduler.runNow('tenant-a');

    assert.equal(result.success, true);
    assert.equal(captured?.encryptionKey, ENCRYPTION_KEY);
    assert.equal(captured?.manifest?.tenantSlug, 'tenant-a');
    assert.match(captured?.outZipPath ?? '', /puntovivo-backup-tenant-a-.*\.zip$/);
    assert.deepEqual(lifecycleEvents, ['exclusive:start', 'exclusive:end']);
    assert.equal(result.status.lastSuccessAt, '2026-07-14T12:00:02.000Z');
    assert.equal(result.status.lastSizeBytes, 128);
    assert.equal(result.status.nextRunAt, '2026-07-15T12:00:02.000Z');
    assert.equal(result.status.inProgress, false);
  });

  it('replicates a completed snapshot with the scheduler-derived tenant and path', async () => {
    const replications: Array<{ tenantId: string; zipPath: string }> = [];
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      replicateSnapshot: async input => {
        replications.push(input);
        return { success: true };
      },
    });

    const result = await scheduler.runNow('tenant-a');

    assert.equal(result.success, true);
    assert.equal(replications.length, 1);
    assert.equal(replications[0]?.tenantId, 'tenant-a');
    assert.equal(replications[0]?.zipPath, result.status.lastPath);
  });

  it('keeps local snapshot success when optional cloud replication fails', async () => {
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      replicateSnapshot: async () => {
        throw new Error('provider failed with secret diagnostics');
      },
    });

    const result = await scheduler.runNow('tenant-a');

    assert.equal(result.success, true);
    assert.equal(result.status.lastError, null);
    assert.match(result.status.lastPath ?? '', /puntovivo-backup-tenant-a-.*\.zip$/);
    assert.doesNotMatch(JSON.stringify(result), /provider|secret/);
  });

  it('persists a safe failure code without exposing provider diagnostics', async () => {
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      createBundle: async () => {
        throw new Error('/secret/path failed with key abc123');
      },
    });

    const result = await scheduler.runNow('tenant-a');

    assert.deepEqual(result.error, 'snapshot_failed');
    assert.equal(result.status.lastError, 'snapshot_failed');
    assert.doesNotMatch(JSON.stringify(result), /secret|abc123/);
  });

  it('clears in-progress state when the schedule store cannot be written', async () => {
    const scheduler = makeScheduler({ statePath: () => scratch });

    const result = await scheduler.runNow('tenant-a');

    assert.equal(result.success, false);
    assert.equal(result.error, 'snapshot_failed');
    assert.equal(result.status.inProgress, false);
    assert.equal((await scheduler.getStatus('tenant-a')).inProgress, false);
    assert.doesNotMatch(JSON.stringify(result), /EISDIR|ENOTEMPTY|operation not permitted/i);
  });
});

describe('backup scheduler quiet till', () => {
  it('waits for two quiet minutes after a sale, but never more than two hours', async () => {
    let clock = Date.parse('2026-07-14T12:00:00.000Z');
    let lastSaleAt: number | null = null;
    let bundles = 0;
    const scheduler = makeScheduler({
      now: () => new Date(clock),
      getLastSaleAt: () => lastSaleAt,
      createBundle: async args => {
        bundles += 1;
        return {
          zipPath: args.outZipPath,
          zipBytes: 1,
          manifest: { schemaVersion: 2, generatedAt: new Date(clock).toISOString(), dbBytes: 1 },
        };
      },
    });
    await scheduler.start();
    const status = await scheduler.updateSchedule('tenant-quiet', { frequency: 'daily' });
    const dueAt = Date.parse(status.nextRunAt ?? '');

    clock = dueAt + 60_000;
    lastSaleAt = clock - 30_000;
    await scheduler.tick();
    // tick() does not await snapshots; stop() drains them before the assertion.
    await scheduler.stop();
    assert.equal(bundles, 0, 'a sale 30 s ago defers the snapshot');

    lastSaleAt = clock - 3 * 60_000;
    await scheduler.start();
    await scheduler.stop();
    assert.equal(bundles, 1, 'a quiet till runs it');
  });

  it('runs a snapshot deferred for two hours even while sales continue', async () => {
    let clock = Date.parse('2026-07-14T12:00:00.000Z');
    let bundles = 0;
    const scheduler = makeScheduler({
      now: () => new Date(clock),
      getLastSaleAt: () => clock - 1_000,
      createBundle: async args => {
        bundles += 1;
        return {
          zipPath: args.outZipPath,
          zipBytes: 1,
          manifest: { schemaVersion: 2, generatedAt: new Date(clock).toISOString(), dbBytes: 1 },
        };
      },
    });
    await scheduler.start();
    const status = await scheduler.updateSchedule('tenant-busy', { frequency: 'daily' });
    clock = Date.parse(status.nextRunAt ?? '') + 2 * 60 * 60_000;
    await scheduler.tick();
    await scheduler.stop();
    assert.equal(bundles, 1);
  });

  it('publishes every saved outcome and keeps the snapshot when publishing fails', async () => {
    const published: Array<Record<string, BackupScheduleRecord>> = [];
    let failPublish = false;
    const publishStatus = async (schedules: Record<string, BackupScheduleRecord>) => {
      if (failPublish) throw new Error('server not ready');
      published.push(schedules);
    };
    const first = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      publishStatus,
    });
    await first.updateSchedule('tenant-a', { frequency: 'daily' });
    await first.updateSchedule('tenant-b', { frequency: 'weekly' });
    const result = await first.runNow('tenant-a');
    assert.equal(result.success, true);
    const latest = published.at(-1)!;
    assert.deepEqual(Object.keys(latest).sort(), ['tenant-a', 'tenant-b']);
    assert.equal(latest['tenant-a']?.lastSuccessAt, '2026-07-14T12:00:00.000Z');

    failPublish = true;
    assert.equal((await first.runNow('tenant-a')).success, true);

    failPublish = false;
    published.length = 0;
    // Not due yet, so start only republishes what is saved.
    const restarted = makeScheduler({
      now: () => new Date('2026-07-14T13:00:00.000Z'),
      publishStatus,
    });
    await restarted.start();
    await restarted.stop();
    assert.equal(published.length, 1);
    assert.deepEqual(Object.keys(published[0]!).sort(), ['tenant-a', 'tenant-b']);
  });

  it('keeps a previous failure published until the next attempt ends', async () => {
    const published: Array<Record<string, BackupScheduleRecord>> = [];
    let fail = true;
    let seenDuringAttempt: BackupScheduleRecord | undefined;
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      publishStatus: async schedules => {
        published.push(schedules);
      },
      createBundle: async args => {
        seenDuringAttempt = published.at(-1)?.['tenant-a'];
        if (fail) throw new Error('disk full');
        return {
          zipPath: args.outZipPath,
          zipBytes: 1,
          manifest: { schemaVersion: 2, generatedAt: '2026-07-14T12:00:00.000Z', dbBytes: 1 },
        };
      },
    });
    await scheduler.updateSchedule('tenant-a', { frequency: 'daily' });
    assert.equal((await scheduler.runNow('tenant-a')).success, false);

    fail = false;
    assert.equal((await scheduler.runNow('tenant-a')).success, true);
    assert.equal(seenDuringAttempt?.lastError, 'snapshot_failed');
    assert.equal(published.at(-1)?.['tenant-a']?.lastError, null);
  });

  it('republishes the saved state on demand, as after a restore', async () => {
    const published: Array<Record<string, BackupScheduleRecord>> = [];
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      publishStatus: async schedules => {
        published.push(schedules);
      },
    });
    await scheduler.updateSchedule('tenant-a', { frequency: 'weekly' });
    published.length = 0;
    await scheduler.republishStatus();
    assert.equal(published.length, 1);
    assert.equal(published[0]?.['tenant-a']?.frequency, 'weekly');
  });

  it('no crea un temporizador huérfano cuando stop() corre mientras start() espera', async () => {
    let blockPublish = false;
    let releasePublish!: () => void;
    const publishStarted = new Promise<void>(resolve => {
      releasePublish = resolve;
    });
    let allowPublishContinue!: () => void;
    const publishGate = new Promise<void>(resolve => {
      allowPublishContinue = resolve;
    });
    let ticks = 0;
    const scheduler = makeScheduler({
      now: () => new Date('2026-07-14T12:00:00.000Z'),
      tickIntervalMs: 25,
      publishStatus: async () => {
        if (!blockPublish) return;
        releasePublish();
        await publishGate;
      },
      getLastSaleAt: () => {
        ticks += 1;
        return null;
      },
    });
    await scheduler.updateSchedule('tenant-a', { frequency: 'daily' });

    blockPublish = true;
    const startPromise = scheduler.start();
    await publishStarted;
    const stopPromise = scheduler.stop();
    allowPublishContinue();
    await Promise.all([startPromise, stopPromise]);

    const ticksAfterStop = ticks;
    await new Promise(resolve => setTimeout(resolve, 90));
    assert.equal(ticks, ticksAfterStop);
  });
});
