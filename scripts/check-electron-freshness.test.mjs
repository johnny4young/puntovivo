import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';
import { pathToFileURL } from 'node:url';

import { activeExceptions, evaluate, main } from './check-electron-freshness.mjs';

const MARKER = '<!-- electron-freshness -->';
const BOT = { login: 'github-actions[bot]' };
const DAY_MS = 86_400_000;
const at = day => new Date(`${day}T10:41:00Z`);

const temporary = mkdtempSync(path.join(tmpdir(), 'electron-freshness-'));
after(() => rmSync(temporary, { recursive: true, force: true }));

// Published history up to the given day, plus entries that keep both feeds recent.
function feeds(today) {
  const published = entry => entry.date <= today;
  return {
    releases: [
      { version: '47.0.0-nightly.1', date: today, node: '26.15.1' },
      { version: '46.0.0-beta.3', date: today, node: '26.15.1' },
      ...[
        { version: '45.8.2', date: '2026-12-18', node: '24.24.0' },
        { version: '45.5.0', date: '2026-11-24', node: '24.22.3' },
        { version: '45.2.3', date: '2026-11-04', node: '24.22.2' },
        { version: '45.2.2', date: '2026-11-03', node: '24.22.2' },
        { version: '44.9.0', date: '2026-11-02', node: '24.22.1' },
      ].filter(published),
    ],
    schedule: [
      { version: '46.0.0', eolDate: '2027-06-22', status: 'prerelease' },
      { version: '45.0.0', eolDate: '2027-04-27', status: 'stable' },
      { version: '44.0.0', eolDate: '2027-01-05', status: 'stable' },
    ],
    nodeIndex: [
      { version: 'v26.15.1', date: today, security: false },
      ...[
        { version: 'v24.24.0', date: '2026-12-07', security: true },
        { version: 'v24.22.3', date: '2026-11-10', security: true },
        { version: 'v24.22.2', date: '2026-10-27', security: false },
        { version: 'v24.22.1', date: '2026-10-20', security: true },
      ].filter(published),
    ],
  };
}

function check(pinned, today, change = () => {}, exceptions = []) {
  const data = feeds(today);
  change(data);
  return evaluate({ pinned, ...data, exceptions, now: at(today) });
}

const BEHIND = 'behind:45.2.2';
const NODE = 'node-security:45.2.2:v24.24.0';
const END = 'end-of-support:45.8.2';

for (const { name, pinned = '45.8.2', today, change, ids, latest = null, text } of [
  { name: 'versión al día', today: '2026-12-24', ids: [] },
  {
    name: 'versión atrasada y Node sin el parche',
    pinned: '45.2.2',
    today: '2026-12-22',
    ids: [BEHIND, NODE],
    latest: '45.8.2',
  },
  {
    name: '30 días de atraso no avisan',
    pinned: '45.2.2',
    today: '2026-12-04',
    ids: ['node-security:45.2.2:v24.22.3'],
    latest: '45.5.0',
  },
  {
    name: '31 días de atraso avisan',
    pinned: '45.2.2',
    today: '2026-12-05',
    ids: [BEHIND, 'node-security:45.2.2:v24.22.3'],
    latest: '45.5.0',
  },
  { name: 'fin de soporte a 61 días no avisa', today: '2027-02-25', ids: [] },
  {
    name: 'fin de soporte a 60 días sin otra línea',
    today: '2027-02-26',
    ids: [END],
    text: /Aún no hay/,
  },
  { name: 'soporte terminado', today: '2027-05-10', ids: [END], text: /2027-04-27/ },
  {
    name: 'fin de soporte con otra línea estable',
    today: '2027-03-01',
    change: data => (data.schedule[0].status = 'stable'),
    ids: [END],
    text: /Evalúe la línea 46\./,
  },
  {
    name: 'Node corregido que ninguna versión de la línea incluye',
    pinned: '45.2.2',
    today: '2026-11-12',
    ids: ['node-security:45.2.2:v24.22.3'],
    latest: '45.2.3',
    text: /Ninguna versión estable de la línea 45/,
  },
  {
    name: 'línea de Node sin versiones de seguridad',
    today: '2026-12-24',
    change: data => data.nodeIndex.forEach(entry => (entry.security = false)),
    ids: [],
  },
  {
    name: '45.10.0 es más nueva que 45.9.0',
    pinned: '45.2.2',
    today: '2026-12-22',
    change: data =>
      data.releases.push(
        { version: '45.10.0', date: '2026-12-21', node: '24.24.0' },
        { version: '45.9.0', date: '2026-12-20', node: '24.24.0' }
      ),
    ids: [BEHIND, NODE],
    latest: '45.10.0',
  },
  {
    name: 'no recomienda beta, nightly ni otra línea',
    pinned: '45.2.2',
    today: '2026-12-22',
    change: data =>
      data.releases.unshift(
        { version: '46.0.0', date: '2026-12-21', node: '26.15.1' },
        { version: '45.9.0-beta.1', date: '2026-12-21', node: '24.24.0' }
      ),
    ids: [BEHIND, NODE],
    latest: '45.8.2',
  },
]) {
  test(`regla: ${name}`, () => {
    const result = check(pinned, today, change);
    assert.deepEqual(
      result.findings.map(finding => finding.id),
      ids
    );
    assert.equal(result.latest?.version ?? null, latest);
    if (text) assert.match(result.findings.at(-1).text, text);
  });
}

test('regla: el orden de las respuestas no cambia el resultado', () => {
  const reversed = data => Object.values(data).forEach(feed => feed.reverse());
  assert.deepEqual(check('45.2.2', '2026-12-22', reversed), check('45.2.2', '2026-12-22'));
});

function fakeGitHub(issues = [], failure = null) {
  const calls = [];
  const run = (command, args, { input }) => {
    assert.equal(command, 'gh');
    const method = args.includes('--method') ? args[args.indexOf('--method') + 1] : 'GET';
    calls.push(method);
    if (failure) return failure;
    if (method === 'GET') {
      const open = issues.filter(issue => issue.state === 'open');
      return { status: 0, stdout: JSON.stringify([open.slice(0, 1), open.slice(1)]) };
    }
    const payload = JSON.parse(input);
    if (method === 'POST') {
      issues.push({ number: issues.length + 1, state: 'open', user: BOT, ...payload });
    } else {
      const number = Number(args[1].split('/').at(-1));
      Object.assign(
        issues.find(issue => issue.number === number),
        payload
      );
    }
    return { status: 0, stdout: '{}' };
  };
  return { issues, calls, run };
}

async function execute({
  pinned = '45.2.2',
  today = '2026-12-22',
  change = () => {},
  respond = body => ({ ok: true, json: async () => body }),
  exceptions = [],
  policyUrl,
  github = fakeGitHub(),
  publish = true,
}) {
  const data = feeds(today);
  change(data);
  const policyFile = path.join(temporary, 'policy.json');
  writeFileSync(policyFile, JSON.stringify({ exceptions }));
  let output = '';
  const code = await main({
    pinned,
    policyUrl: policyUrl ?? pathToFileURL(policyFile),
    fetchImpl: async (url, { signal }) => {
      assert.ok(signal instanceof AbortSignal);
      if (url.includes('nodejs.org')) return respond(data.nodeIndex);
      return respond(url.includes('schedule') ? data.schedule : data.releases);
    },
    run: github.run,
    now: at(today),
    publish,
    env: { GITHUB_REPOSITORY: 'owner/repo' },
    log: text => (output += text),
  });
  return { code, output, github };
}

const release = (data, version) => data.releases.find(entry => entry.version === version);
const freeze = data => data.releases.forEach(entry => (entry.date = '2026-11-03'));

for (const [name, options] of Object.entries({
  'versiones de Electron vacías': { change: data => (data.releases = []) },
  'versiones de Electron que no son una lista': { change: data => (data.releases = {}) },
  'calendario vacío': { change: data => (data.schedule = []) },
  'calendario que no es una lista': { change: data => (data.schedule = {}) },
  'versiones de Node vacías': { change: data => (data.nodeIndex = []) },
  'versiones de Node que no son una lista': { change: data => (data.nodeIndex = {}) },
  'versión fijada ausente': { pinned: '45.2.9' },
  'versión fijada no exacta': { pinned: '^45.2.2' },
  'versión sin Node': { change: data => delete release(data, '45.5.0').node },
  'versión sin fecha': { change: data => delete release(data, '45.5.0').date },
  'entrada de Electron sin versión': { change: data => data.releases.push({}) },
  'entrada nula': { change: data => data.releases.push(null) },
  'versión de Electron mal formada': {
    change: data => (release(data, '45.8.2').version = '45.8.2 '),
  },
  'versión de Node mal formada': { change: data => (data.nodeIndex[1].version = 'v24.24') },
  'línea sin fecha de fin de soporte': { change: data => delete data.schedule[1].eolDate },
  'marca de seguridad que no es booleana': {
    change: data => (data.nodeIndex[1].security = 'true'),
  },
  'lista de Electron congelada': { change: freeze },
  'lista de Electron congelada con una fecha de 2099': {
    change: data => {
      freeze(data);
      data.releases[0].date = '2099-01-01';
    },
  },
  'lista de Node congelada': {
    change: data => data.nodeIndex.forEach(entry => (entry.date = '2026-09-01')),
  },
  'lista de Node más antigua que la línea de Electron': {
    change: data =>
      (data.nodeIndex = data.nodeIndex.filter(
        entry => !['v24.24.0', 'v24.22.3'].includes(entry.version)
      )),
  },
  'lista de Node sin una versión que usa la línea': {
    change: data => (data.nodeIndex = data.nodeIndex.filter(entry => entry.version !== 'v24.22.3')),
  },
  'HTTP 500 con datos': {
    respond: body => ({ ok: false, status: 500, json: async () => body }),
  },
  'JSON inválido': {
    respond: () => ({ ok: true, json: async () => JSON.parse('<html>') }),
  },
  'tiempo agotado': {
    respond: () => {
      throw new DOMException('The operation was aborted due to timeout', 'TimeoutError');
    },
  },
  'archivo de excepciones ilegible': {
    policyUrl: pathToFileURL(path.join(temporary, 'missing.json')),
  },
})) {
  test(`respuesta no válida: ${name}`, async () => {
    const { code, output, github } = await execute(options);
    assert.match(output, /^No comprobado: ./);
    assert.equal(code, 1);
    assert.deepEqual(github.calls, []);
  });
}

test('un error de red nombra la fuente y su causa', async () => {
  const { output } = await execute({
    respond: () => {
      throw new TypeError('fetch failed', { cause: new Error('getaddrinfo ENOTFOUND') });
    },
  });
  assert.match(output, /releases\.electronjs\.org.*ENOTFOUND/);
});

const reason = 'Esperamos la prueba de los instaladores';
const accept = (id, expiresOn = '2026-12-30') => ({ id, reason, expiresOn });

test('una excepción vigente silencia solo su hallazgo', () => {
  const { findings } = check('45.2.2', '2026-12-22', undefined, [accept(BEHIND)]);
  assert.deepEqual(
    findings.map(finding => [finding.id, finding.exception?.expiresOn]),
    [
      [BEHIND, '2026-12-30'],
      [NODE, undefined],
    ]
  );
});

test('una excepción de Node no cubre una versión de seguridad posterior', () => {
  const { findings } = check('45.2.2', '2026-12-22', undefined, [
    accept('node-security:45.2.2:v24.22.3'),
  ]);
  assert.ok(findings.every(finding => !finding.exception));
});

test('una excepción vale en su último día y no después', () => {
  const exceptions = [accept(BEHIND, '2026-12-22')];
  assert.ok(check('45.2.2', '2026-12-22', undefined, exceptions).findings[0].exception);
  assert.ok(!check('45.2.2', '2026-12-23', undefined, exceptions).findings[0].exception);
});

for (const [name, exception] of Object.entries({
  'vence en más de 30 días': accept(BEHIND, '2027-01-22'),
  'tiene un motivo corto': { ...accept(BEHIND), reason: 'luego' },
  'tiene una fecha inexistente': accept(BEHIND, '2026-12-32'),
})) {
  test(`no comprobado si una excepción ${name}`, async () => {
    const { code, output, github } = await execute({ exceptions: [exception] });
    assert.match(output, /^No comprobado: Excepción/);
    assert.equal(code, 1);
    assert.deepEqual(github.calls, []);
  });
}

test('el archivo de excepciones del repositorio es válido', () => {
  const policy = JSON.parse(
    readFileSync(new URL('../config/electron-freshness-policy.json', import.meta.url), 'utf8')
  );
  assert.ok(Array.isArray(activeExceptions(policy.exceptions, Math.floor(Date.now() / DAY_MS))));
});

test('dos ejecuciones crean un solo issue y no lo editan sin cambios', async () => {
  const github = fakeGitHub();
  assert.equal((await execute({ github })).code, 0);
  assert.equal((await execute({ github, today: '2026-12-23' })).code, 0);
  assert.deepEqual(github.calls, ['GET', 'POST', 'GET']);
  assert.equal(github.issues.length, 1);
  assert.ok(github.issues[0].body.startsWith(MARKER));
  assert.match(github.issues[0].body, /Electron 45\.8\.2 \(2026-12-18\), con Node 24\.24\.0/);
  assert.deepEqual(github.issues[0].labels, ['dependencies']);
});

test('un hallazgo nuevo actualiza el issue abierto', async () => {
  const github = fakeGitHub();
  await execute({ github, today: '2026-12-04' });
  await execute({ github, today: '2026-12-05' });
  assert.deepEqual(github.calls, ['GET', 'POST', 'GET', 'PATCH']);
  assert.match(github.issues[0].body, /behind:45\.2\.2/);
});

test('el issue se cierra en una sola edición cuando la versión queda al día', async () => {
  const github = fakeGitHub();
  await execute({ github });
  await execute({ github, pinned: '45.8.2' });
  await execute({ github, pinned: '45.8.2' });
  assert.deepEqual(github.calls, ['GET', 'POST', 'GET', 'PATCH', 'GET']);
  assert.equal(github.issues[0].state, 'closed');
  assert.match(github.issues[0].body, /Al día/);
});

test('con todo aceptado no crea un issue, y el que está abierto sigue abierto', async () => {
  const exceptions = [accept(BEHIND), accept(NODE)];
  const github = fakeGitHub();
  await execute({ github, exceptions });
  assert.deepEqual(github.calls, ['GET']);
  await execute({ github });
  await execute({ github, exceptions });
  assert.equal(github.issues[0].state, 'open');
  assert.match(github.issues[0].body, /Aceptado hasta el 2026-12-30/);
});

test('ignora issues ajenos con el marcador y los PR del bot', async () => {
  const foreign = [
    { number: 1, state: 'open', user: { login: 'someone' }, body: MARKER },
    { number: 2, state: 'open', user: BOT, body: MARKER, pull_request: {} },
    { number: 3, state: 'open', user: BOT, body: null },
  ];
  const github = fakeGitHub(structuredClone(foreign));
  await execute({ github });
  assert.deepEqual(github.calls, ['GET', 'POST']);
  assert.deepEqual(github.issues.slice(0, 3), foreign);
});

for (const [name, failure] of Object.entries({
  'falla el listado': { status: 1, stderr: 'HTTP 403' },
  'el listado no es una lista de páginas': { status: 0, stdout: '{}' },
  'el listado no es JSON': { status: 0, stdout: '' },
})) {
  test(`si ${name}, no crea nada y conserva los hallazgos`, async () => {
    const { code, output, github } = await execute({ github: fakeGitHub([], failure) });
    assert.equal(code, 1);
    assert.deepEqual(github.calls, ['GET']);
    assert.match(output, /^No comprobado: [\s\S]*behind:45\.2\.2/);
  });
}

test('sin --publish no llama a GitHub', async () => {
  const { code, github } = await execute({ publish: false });
  assert.equal(code, 0);
  assert.deepEqual(github.calls, []);
});

test('el workflow corre cada día, con permisos mínimos, y publica solo desde main', () => {
  const workflow = readFileSync(
    new URL('../.github/workflows/electron-freshness.yml', import.meta.url),
    'utf8'
  );
  assert.match(
    workflow,
    /^on:\n {2}schedule:\n {4}- cron: '\d+ \d+ \* \* \*'\n {2}workflow_dispatch:\n\n/m
  );
  assert.match(workflow, /^permissions: \{\}$/m);
  assert.match(workflow, /^ {4}permissions:\n {6}contents: read\n {6}issues: write\n {4}\w/m);
  assert.equal(workflow.match(/permissions:/g).length, 2);
  assert.match(workflow, /cancel-in-progress: false/);
  assert.match(workflow, /persist-credentials: false/);
  assert.match(
    workflow,
    /run: node scripts\/check-electron-freshness\.mjs \$\{\{ github\.ref == 'refs\/heads\/main' && '--publish' \|\| '' \}\}$/m
  );
});
