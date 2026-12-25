import { describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import {
  createDataBridgeHandlers,
  resolveActiveTenantId,
  type DataBridgeOperations,
} from '../ipc/data-bridge-handlers.ts';

const silentLog = { warn: () => {} };
const unexpectedAsyncOperation = async (): Promise<never> => {
  throw new Error('UNEXPECTED_OPERATION');
};
const operations: DataBridgeOperations = {
  getSyncStatus: unexpectedAsyncOperation,
  triggerSync: unexpectedAsyncOperation,
};

describe('authenticated data-bridge handler core', () => {
  it('rejects every retained sync channel before domain code when the session is absent', async () => {
    const handlers = createDataBridgeHandlers({
      session: {
        requireTenantId: () => {
          throw new Error('SESSION_NOT_REGISTERED');
        },
        requireOneOfRoles: () => 'admin',
      },
      log: silentLog,
      operations,
    });

    const invocations: Array<[string, () => unknown]> = [
      ['sync:getStatus', () => handlers.getSyncStatus('tenant-renderer')],
      ['sync:triggerSync', () => handlers.triggerSync('tenant-renderer')],
    ];

    for (const [channel, invoke] of invocations) {
      await assert.rejects(
        async () => invoke(),
        {
          message: 'SESSION_NOT_REGISTERED',
        },
        channel
      );
    }
    assert.equal(invocations.length, 2);
  });

  it('ignores a renderer tenant mismatch and records it without exposing control', () => {
    const warnings: Array<{ bindings: Record<string, unknown>; message: string }> = [];
    const log = {
      warn: (bindings: Record<string, unknown>, message: string) => {
        warnings.push({ bindings, message });
      },
    };

    assert.equal(resolveActiveTenantId('tenant-main', 'tenant-renderer', log), 'tenant-main');
    assert.deepEqual(warnings, [
      {
        bindings: {
          sessionTenantId: 'tenant-main',
          rendererTenantId: 'tenant-renderer',
        },
        message: 'ignored renderer-supplied tenantId — desktop session wins',
      },
    ]);
  });

  for (const method of ['getSyncStatus', 'triggerSync'] as const) {
    it(`${method} passes only the verified tenant and preserves its result`, async () => {
      const calls: string[] = [];
      const result = { pendingItems: 2 };
      const handlers = createDataBridgeHandlers({
        session: { requireTenantId: () => 'tenant-main', requireOneOfRoles: () => 'admin' },
        log: silentLog,
        operations: {
          ...operations,
          [method]: async (tenantId: string) => {
            calls.push(tenantId);
            return result;
          },
        },
      });
      assert.equal(await handlers[method]('tenant-renderer'), result);
      assert.deepEqual(calls, ['tenant-main']);
    });
  }

  it('triggerSync repite las pasadas hasta terminar y suma sus resultados', async () => {
    const status = { isOnline: true, lastSync: null, conflicts: 1 };
    const passes = [
      { ...status, success: false, synced: 3, errors: ['a'], pendingItems: 9, hasMore: true },
      { ...status, success: true, synced: 4, errors: [], pendingItems: 5, hasMore: true },
      { ...status, success: false, synced: 0, errors: ['b'], pendingItems: 2, hasMore: false },
    ];
    let calls = 0;
    const handlers = createDataBridgeHandlers({
      session: { requireTenantId: () => 'tenant-main', requireOneOfRoles: () => 'admin' },
      log: silentLog,
      operations: { ...operations, triggerSync: async () => passes[calls++]! },
    });

    const result = await handlers.triggerSync();

    assert.equal(calls, 3);
    assert.deepEqual(result, {
      ...status,
      success: false,
      synced: 7,
      errors: ['a', 'b'],
      pendingItems: 2,
      hasMore: false,
    });
  });

  describe('triggerSync cuando la sesión cambia entre dos pasadas', () => {
    const start = { tenantId: 'tenant-a', role: 'cashier' };
    async function syncWithSessionChange(next: typeof start | null) {
      let session: typeof start | null = start;
      const calls: string[] = [];
      const active = () => {
        if (!session) throw new Error('SESSION_NOT_REGISTERED');
        return session;
      };
      const handlers = createDataBridgeHandlers({
        session: {
          requireTenantId: () => active().tenantId,
          requireOneOfRoles: allowed => {
            if (!allowed.includes(active().role)) throw new Error('SESSION_ROLE_FORBIDDEN');
            return active().role;
          },
        },
        log: silentLog,
        operations: {
          ...operations,
          triggerSync: async tenantId => {
            calls.push(tenantId);
            session = next;
            return {
              isOnline: true,
              lastSync: null,
              conflicts: 0,
              pendingItems: 0,
              success: true,
              synced: 1,
              errors: [],
              hasMore: calls.length < 3,
            };
          },
        },
      });
      const outcome = await handlers.triggerSync().then(
        result => result.synced,
        (error: Error) => error.message
      );
      return { outcome, calls: calls.length };
    }

    for (const [name, next, expected] of [
      ['se detiene al cerrar sesión', null, 'SESSION_NOT_REGISTERED'],
      [
        'se detiene al entrar otra empresa',
        { tenantId: 'tenant-b', role: 'admin' },
        'SESSION_NOT_REGISTERED',
      ],
      [
        'se detiene si el nuevo rol no puede sincronizar',
        { ...start, role: 'viewer' },
        'SESSION_ROLE_FORBIDDEN',
      ],
    ] as const) {
      it(name, async () => {
        assert.deepEqual(await syncWithSessionChange(next), { outcome: expected, calls: 1 });
      });
    }

    it('continúa cuando la misma sesión solo renueva su token', async () => {
      assert.deepEqual(await syncWithSessionChange({ ...start }), { outcome: 3, calls: 3 });
    });
  });

  it('does not warn for absent or matching compatibility hints', () => {
    let warnings = 0;
    const log = { warn: () => warnings++ };

    assert.equal(resolveActiveTenantId('tenant-main', undefined, log), 'tenant-main');
    assert.equal(resolveActiveTenantId('tenant-main', 'tenant-main', log), 'tenant-main');
    assert.equal(warnings, 0);
  });
});
