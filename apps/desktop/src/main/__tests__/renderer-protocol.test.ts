import assert from 'node:assert/strict';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { test } from 'node:test';
import {
  PACKAGED_RENDERER_ENTRY_URL,
  PACKAGED_RENDERER_SCHEME,
  installPackagedRendererProtocol,
  isPackagedEntryDocumentUrl,
  isPackagedRendererUrl,
  registerPackagedRendererScheme,
  resolveCustomerDisplayRendererUrl,
  resolvePackagedRendererPath,
  stripStaticMetaCsp,
} from '../renderer-protocol.ts';

test('resolves the Customer Display route for dev and packaged navigation', () => {
  assert.equal(
    resolveCustomerDisplayRendererUrl({
      isDev: true,
      webDevServerUrl: 'http://127.0.0.1:3000/app/start',
      accessId: '11111111-1111-4111-8111-111111111111',
    }),
    'http://127.0.0.1:3000/customer-display?access=11111111-1111-4111-8111-111111111111'
  );
  const packaged = resolveCustomerDisplayRendererUrl({
    isDev: false,
    webDevServerUrl: 'http://untrusted.invalid',
    accessId: '11111111-1111-4111-8111-111111111111',
  });
  assert.equal(
    packaged,
    'puntovivo-app://app/index.html#/customer-display?access=11111111-1111-4111-8111-111111111111'
  );
  assert.doesNotMatch(packaged, /untrusted/);
  assert.throws(
    () =>
      resolveCustomerDisplayRendererUrl({
        isDev: true,
        webDevServerUrl: 'http://127.0.0.1:3000',
        accessId: 'tenant-1',
      }),
    /pairing is invalid/
  );
});

test('registers a secure standard renderer scheme before app readiness', () => {
  let registered: unknown;

  registerPackagedRendererScheme({
    registerSchemesAsPrivileged: schemes => {
      registered = schemes;
    },
  });

  assert.deepEqual(registered, [
    {
      scheme: PACKAGED_RENDERER_SCHEME,
      privileges: {
        standard: true,
        secure: true,
        supportFetchAPI: true,
        corsEnabled: true,
        codeCache: true,
      },
    },
  ]);
});

test('resolves only assets inside the packaged renderer root', () => {
  const root = resolve('/Applications/Puntovivo.app/Contents/Resources/dist');
  assert.equal(
    resolvePackagedRendererPath(root, PACKAGED_RENDERER_ENTRY_URL),
    join(root, 'index.html')
  );
  assert.equal(
    resolvePackagedRendererPath(root, 'puntovivo-app://app/assets/index.js'),
    join(root, 'assets', 'index.js')
  );
  assert.equal(resolvePackagedRendererPath(root, 'puntovivo-app://other/index.html'), null);
  assert.equal(resolvePackagedRendererPath(root, 'puntovivo-app://app/..%2F..%2Fsecret'), null);
  assert.equal(isPackagedRendererUrl('https://example.com'), false);
});

test('the entry document check matches what the protocol serves as index.html', () => {
  const root = resolve('/Applications/Puntovivo.app/Contents/Resources/dist');
  for (const url of [
    PACKAGED_RENDERER_ENTRY_URL,
    'puntovivo-app://app/',
    'puntovivo-app://app/?close=2026-12-20',
  ]) {
    assert.equal(isPackagedEntryDocumentUrl(url), true, url);
    assert.equal(resolvePackagedRendererPath(root, url), join(root, 'index.html'), url);
  }
  for (const url of [
    'puntovivo-app://app/sales',
    'puntovivo-app://app/assets/index.js',
    'puntovivo-app://app.evil.example/',
    'https://app/',
  ]) {
    assert.equal(isPackagedEntryDocumentUrl(url), false, url);
  }
});

test('serves packaged assets through net.fetch and rejects foreign hosts', async () => {
  let handler: ((request: Request) => Promise<Response> | Response) | undefined;
  let fetched = '';
  const rendererRoot = resolve('/opt/puntovivo/dist');

  await installPackagedRendererProtocol({
    rendererRoot,
    protocol: {
      handle: async (scheme, nextHandler) => {
        assert.equal(scheme, PACKAGED_RENDERER_SCHEME);
        handler = nextHandler;
      },
    },
    net: {
      fetch: async input => {
        fetched = input;
        return new Response('asset');
      },
    },
  });

  assert.ok(handler);
  const response = await handler(new Request('puntovivo-app://app/assets/index.js'));
  assert.equal(await response.text(), 'asset');
  assert.equal(fetched, pathToFileURL(join(rendererRoot, 'assets', 'index.js')).href);

  const rejected = await handler(new Request('puntovivo-app://foreign/index.html'));
  assert.equal(rejected.status, 404);
});

test('removes the static web CSP only from the packaged index response', async () => {
  let handler: ((request: Request) => Promise<Response> | Response) | undefined;
  const indexHtml = `<!doctype html><meta
    http-equiv="Content-Security-Policy"
    content="connect-src 'self' http://localhost:8090;"
  /><main>Puntovivo</main>`;

  installPackagedRendererProtocol({
    rendererRoot: '/opt/puntovivo/dist',
    protocol: {
      handle: (_scheme, nextHandler) => {
        handler = nextHandler;
      },
    },
    net: {
      fetch: async () =>
        new Response(indexHtml, {
          headers: { 'content-type': 'text/html; charset=utf-8', 'content-length': '200' },
        }),
    },
  });

  assert.ok(handler);
  const response = await handler(new Request(PACKAGED_RENDERER_ENTRY_URL));
  const html = await response.text();
  assert.doesNotMatch(html, /Content-Security-Policy/i);
  assert.match(html, /<main>Puntovivo<\/main>/);
  assert.equal(response.headers.get('content-type'), 'text/html; charset=utf-8');
  assert.equal(response.headers.has('content-length'), false);
});

test('stripStaticMetaCsp leaves unrelated metadata untouched', () => {
  const html =
    '<meta charset="UTF-8"><meta http-equiv="Content-Security-Policy" content="default-src self;" />';
  assert.equal(stripStaticMetaCsp(html), '<meta charset="UTF-8">');
});
