import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const script = readFileSync(new URL('../src/setup_bridge.js', import.meta.url), 'utf8');

function loadPage() {
  const sent = [];
  const window = { ipc: { postMessage: message => sent.push(JSON.parse(message)) } };
  window.top = window;
  vm.runInNewContext(script, { window, crypto, Uint32Array });
  return { window, sent };
}

test('a reply to the page before a reload does not answer the new page', async () => {
  const before = loadPage();
  void before.window.api.session.completeSetup({});
  const after = loadPage();
  const claim = after.window.api.session.completeSetup({});

  const [{ id }] = after.sent;
  assert.ok(Number.isSafeInteger(id) && id > 0);
  after.window.__puntovivoSetupReply(before.sent[0].id, 'late');
  after.window.__puntovivoSetupReply(id, 'own');
  assert.equal(await claim, 'own');
});
