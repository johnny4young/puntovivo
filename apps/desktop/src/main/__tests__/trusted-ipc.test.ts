import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import type { IpcMainEvent, IpcMainInvokeEvent } from 'electron';
import {
  ScriptKind,
  isElementAccessExpression,
  isIdentifier,
  isPropertyAccessExpression,
  isStringLiteralLike,
  withTsApi,
  type Node,
  type TsAstSession,
} from '../../../../../scripts/lib/ts-ast.mjs';
import {
  createTrustedIpcRegistrar,
  IPC_UNTRUSTED_SENDER_ERROR,
  isTrustedRendererEvent,
  type IpcMainLike,
  type RendererTrustConfig,
  type TrustedRendererEvent,
  type TrustedRendererWindow,
} from '../ipc/trusted-ipc.ts';

function makeMainWindow(url: string, destroyed = false): TrustedRendererWindow {
  const mainFrame = { url };
  return {
    isDestroyed: () => destroyed,
    webContents: {
      isDestroyed: () => destroyed,
      mainFrame,
    },
  };
}

function makeEvent(
  window: TrustedRendererWindow,
  overrides: Partial<TrustedRendererEvent> = {}
): TrustedRendererEvent {
  return {
    sender: window.webContents,
    senderFrame: window.webContents.mainFrame,
    ...overrides,
  };
}

function makeTrust(
  window: TrustedRendererWindow | null,
  overrides: Partial<RendererTrustConfig> = {}
): RendererTrustConfig {
  return {
    getMainWindow: () => window,
    isHubClient: false,
    isDev: false,
    webDevServerUrl: 'http://127.0.0.1:4173',
    ...overrides,
  };
}

test('isTrustedRendererEvent accepts every packaged URL that serves the app document', () => {
  for (const url of [
    'puntovivo-app://app/index.html#/sales',
    'puntovivo-app://app/',
    'puntovivo-app://app/?close=2026-12-20',
  ]) {
    const win = makeMainWindow(url);
    assert.equal(isTrustedRendererEvent(makeEvent(win), makeTrust(win)), true, url);
  }
});

test('isTrustedRendererEvent accepts dev main window top frame on exact loopback origin', () => {
  const win = makeMainWindow('http://127.0.0.1:4173/sales?tab=pos');
  assert.equal(isTrustedRendererEvent(makeEvent(win), makeTrust(win, { isDev: true })), true);
});

test('isTrustedRendererEvent rejects untrusted frames, windows, and origins', () => {
  const win = makeMainWindow('puntovivo-app://app/index.html');
  const trust = makeTrust(win);

  assert.equal(isTrustedRendererEvent(makeEvent(win, { senderFrame: null }), trust), false);
  assert.equal(
    isTrustedRendererEvent(
      makeEvent(win, { senderFrame: { url: 'puntovivo-app://app/index.html' } }),
      trust
    ),
    false,
    'subframe with identical URL must not pass mainFrame identity check'
  );

  const customerDisplay = makeMainWindow('puntovivo-app://app/index.html#/customer-display');
  assert.equal(
    isTrustedRendererEvent(makeEvent(customerDisplay), trust),
    false,
    'secondary BrowserWindow webContents must be rejected'
  );

  const destroyed = makeMainWindow('puntovivo-app://app/index.html', true);
  assert.equal(isTrustedRendererEvent(makeEvent(destroyed), makeTrust(destroyed)), false);
  assert.equal(isTrustedRendererEvent(makeEvent(win), makeTrust(null)), false);

  for (const badUrl of [
    'file:///Users/pos/index.html',
    'https://evil.example/index.html',
    'puntovivo-app://other/index.html',
    'puntovivo-app://app/other.html',
    'puntovivo-app://app/sales',
    'puntovivo-app://app.evil.example/',
    'https://app/',
    'puntovivo-app://user:pass@app/index.html',
    'puntovivo-app://app:8080/index.html',
    'about:blank',
  ]) {
    const badWin = makeMainWindow(badUrl);
    assert.equal(
      isTrustedRendererEvent(makeEvent(badWin), makeTrust(badWin)),
      false,
      `packaged mode must reject ${badUrl}`
    );
  }

  for (const badDevUrl of [
    'http://127.0.0.1:5173/sales',
    'https://evil.example/',
    'http://user:pass@127.0.0.1:4173/sales',
  ]) {
    const badWin = makeMainWindow(badDevUrl);
    assert.equal(
      isTrustedRendererEvent(makeEvent(badWin), makeTrust(badWin, { isDev: true })),
      false,
      `dev mode must reject ${badDevUrl}`
    );
  }
});

test('isTrustedRendererEvent allows hub_client by default and blocks when requireLocalAuthority is set', () => {
  const win = makeMainWindow('puntovivo-app://app/index.html#/pos');
  const hubTrust = makeTrust(win, { isHubClient: true });
  assert.equal(isTrustedRendererEvent(makeEvent(win), hubTrust), true);
  assert.equal(
    isTrustedRendererEvent(makeEvent(win), hubTrust, { requireLocalAuthority: true }),
    false
  );
});

test('createTrustedIpcRegistrar enforces trust for handleTrusted, onTrusted, and sensitive handlers', async () => {
  const handles = new Map<string, (event: IpcMainInvokeEvent, ...args: unknown[]) => unknown>();
  const syncHandlers = new Map<string, (event: IpcMainEvent, ...args: unknown[]) => void>();
  const warnings: Array<{ channel: unknown; msg: string }> = [];

  const mockIpcMain: IpcMainLike = {
    handle: (channel, listener) => {
      handles.set(channel, listener);
    },
    on: (channel, listener) => {
      syncHandlers.set(channel, listener);
    },
  };

  const mainWin = makeMainWindow('puntovivo-app://app/index.html');
  const secondaryWin = makeMainWindow('puntovivo-app://app/index.html#/customer-display');
  let isHubClient = false;
  const registrar = createTrustedIpcRegistrar({
    ipcMain: mockIpcMain,
    trust: {
      getMainWindow: () => mainWin,
      get isHubClient() {
        return isHubClient;
      },
      isDev: false,
      webDevServerUrl: 'http://127.0.0.1:4173',
    },
    log: {
      warn: (obj, msg) => warnings.push({ channel: obj.channel, msg }),
    },
  });

  let keyResolverCalls = 0;
  registrar.handleTrusted('get-backup-encryption-key', async () => {
    keyResolverCalls += 1;
    return { success: true, key: 'deadbeef' };
  });
  registrar.handleTrusted('session:complete-setup', async () => ({ ok: true as const }), {
    requireLocalAuthority: true,
    onReject: () => ({ ok: false as const, errorCode: 'SETUP_LOCAL_ACCESS_REQUIRED' }),
  });
  registrar.onTrusted('runtime:get-config', event => {
    event.returnValue = { authorityMode: 'local_only' };
  });

  const untrustedEvent = makeEvent(secondaryWin) as unknown as IpcMainInvokeEvent;
  const trustedEvent = makeEvent(mainWin) as unknown as IpcMainInvokeEvent;

  assert.throws(
    () => handles.get('get-backup-encryption-key')!(untrustedEvent),
    new RegExp(IPC_UNTRUSTED_SENDER_ERROR)
  );
  assert.equal(keyResolverCalls, 0, 'untrusted caller must never reach key resolver');

  assert.deepEqual(await handles.get('get-backup-encryption-key')!(trustedEvent), {
    success: true,
    key: 'deadbeef',
  });
  assert.equal(keyResolverCalls, 1);

  isHubClient = true;
  assert.deepEqual(handles.get('session:complete-setup')!(trustedEvent), {
    ok: false,
    errorCode: 'SETUP_LOCAL_ACCESS_REQUIRED',
  });
  assert.deepEqual(await handles.get('get-backup-encryption-key')!(trustedEvent), {
    success: true,
    key: 'deadbeef',
  });

  const untrustedSync = {
    ...makeEvent(secondaryWin),
    returnValue: 'sentinel' as unknown,
  } as unknown as IpcMainEvent;
  syncHandlers.get('runtime:get-config')!(untrustedSync);
  assert.equal(untrustedSync.returnValue, null);

  const trustedSync = {
    ...makeEvent(mainWin),
    returnValue: null as unknown,
  } as unknown as IpcMainEvent;
  syncHandlers.get('runtime:get-config')!(trustedSync);
  assert.deepEqual(trustedSync.returnValue, { authorityMode: 'local_only' });

  assert.ok(warnings.some(entry => entry.channel === 'get-backup-encryption-key'));
  assert.ok(warnings.some(entry => entry.channel === 'runtime:get-config'));
});

function walkTsFiles(dir: string): string[] {
  const results: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === '__tests__') continue;
      results.push(...walkTsFiles(full));
    } else if (entry.name.endsWith('.ts') && !entry.name.endsWith('.d.ts')) {
      results.push(full);
    }
  }
  return results;
}

const LISTENER_METHODS = new Set(['handle', 'handleOnce', 'on', 'once', 'addListener']);

/** Uses of `ipcMain` under any alias or access style, and listeners added on a `*.ipc` object. */
function findIpcUses(session: TsAstSession, fileName: string, source: string) {
  const file = session.parseFile(fileName, source, ScriptKind.TS);
  let ipcMainUses = 0;
  const scopedListeners: string[] = [];
  const visit = (node: Node): void => {
    if ((isIdentifier(node) || isStringLiteralLike(node)) && node.text === 'ipcMain') {
      ipcMainUses += 1;
    }
    if (isPropertyAccessExpression(node) || isElementAccessExpression(node)) {
      const method = isPropertyAccessExpression(node)
        ? node.name.text
        : node.argumentExpression.getText(file).slice(1, -1);
      if (LISTENER_METHODS.has(method) && /\bipc$/.test(node.expression.getText(file))) {
        scopedListeners.push(node.getText(file));
      }
    }
    node.forEachChild(visit);
  };
  visit(file);
  return { ipcMainUses, scopedListeners };
}

test('static guard: all main-process IPC registrations flow through trusted-ipc', () => {
  const mainRoot = fileURLToPath(new URL('..', import.meta.url));
  withTsApi(session => {
    for (const file of walkTsFiles(mainRoot)) {
      const rel = relative(mainRoot, file).replaceAll('\\', '/');
      if (rel === 'ipc/trusted-ipc.ts') continue;
      const uses = findIpcUses(session, rel, readFileSync(file, 'utf8'));
      // index.ts imports ipcMain once and hands it to createTrustedIpcRegistrar once.
      assert.equal(uses.ipcMainUses, rel === 'index.ts' ? 2 : 0, `${rel}: use trusted-ipc`);
      assert.deepEqual(uses.scopedListeners, [], `${rel}: use trusted-ipc`);
    }
  });
});

test('static guard recognizes aliased, computed and per-window IPC registration', () => {
  withTsApi(session => {
    for (const source of [
      "import { ipcMain as bus } from 'electron'; bus.handle('x', f);",
      "import * as electron from 'electron'; electron.ipcMain['handle']('x', f);",
      "import * as electron from 'electron'; electron['ipcMain'].on('x', f);",
    ]) {
      assert.equal(findIpcUses(session, 'probe.ts', source).ipcMainUses, 1, source);
    }
    for (const source of [
      "window.webContents.ipc.handle('x', f);",
      "contents.mainFrame.ipc.on('x', f);",
      "const { ipc } = contents; ipc['handle']('x', f);",
    ]) {
      assert.equal(findIpcUses(session, 'probe.ts', source).scopedListeners.length, 1, source);
    }
  });
});
