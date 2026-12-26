/** Raw data and sync-config writes are absent even for administrators. */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createDataBridgeHandlers } from '../ipc/data-bridge-handlers.ts';

const drained = {
  success: true,
  synced: 0,
  errors: [],
  hasMore: false,
  isOnline: true,
  lastSync: null,
  pendingItems: 0,
  conflicts: 0,
};

for (const role of ['admin', 'manager', 'cashier', 'viewer']) {
  test(`${role} has only authenticated sync operations, not raw data access`, async () => {
    const calls: string[] = [];
    const handlers = createDataBridgeHandlers({
      session: {
        requireTenantId: () => {
          calls.push('session');
          return 'tenant-main';
        },
        requireOneOfRoles: allowed => {
          if (!allowed.includes(role)) throw new Error('FORBIDDEN');
          return role;
        },
      },
      log: { warn: () => {} },
      operations: {
        getSyncStatus: async tenant => {
          calls.push(tenant);
          return { pendingItems: 0 };
        },
        triggerSync: async tenant => {
          calls.push(tenant);
          return drained;
        },
      },
    });
    assert.deepEqual(Object.keys(handlers).sort(), ['getSyncStatus', 'triggerSync']);
    assert.equal('setSyncConfig' in handlers, false);
    assert.deepEqual(await handlers.getSyncStatus(), { pendingItems: 0 });
    if (role === 'viewer') {
      assert.throws(() => handlers.triggerSync(), { message: 'FORBIDDEN' });
      assert.deepEqual(calls, ['session', 'tenant-main', 'session']);
      return;
    }
    assert.deepEqual(await handlers.triggerSync(), drained);
    assert.deepEqual(calls, ['session', 'tenant-main', 'session', 'tenant-main']);
  });
}
