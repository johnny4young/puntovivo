/**
 * Invocation contract for the dependency audit runner.
 *
 * The runner exports a pure decision (covered by
 * audit-disposition-policy.test.mjs) behind a direct-invocation guard. The
 * guard is security-relevant in a way the decision is not: if it mistakes a
 * real invocation for an import, the whole audit silently does nothing and
 * reports success. This suite pins that it does not, including through a
 * symlinked path, where a naive path comparison fails open.
 *
 * @module scripts/run-dependency-audit.test
 */
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import {
  auditPinnedPnpm,
  queryPnpmAdvisories,
  readPinnedPnpmVersion,
} from './lib/package-manager-advisories.mjs';
import { extractRunnerAuditAdvisories } from './run-dependency-audit.mjs';

import {
  AUDIT_ATTEMPTS,
  AUDIT_BACKOFF_MS,
  runAuditWithRetries,
} from './run-dependency-audit.mjs';

const RUNNER = fileURLToPath(new URL('./run-dependency-audit.mjs', import.meta.url));

/**
 * Run the audit entry point with the pnpm preflight deliberately unsatisfied.
 * A runner that executed prints the preflight refusal and exits 1; a runner
 * that skipped itself prints nothing and exits 0, which is the failure this
 * suite exists to catch.
 */
function runWithoutPnpmEnv(scriptPath) {
  const env = { ...process.env };
  delete env.npm_execpath;
  return spawnSync(process.execPath, [scriptPath], { encoding: 'utf8', env });
}

test('the runner executes when invoked directly', () => {
  const result = runWithoutPnpmEnv(RUNNER);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Run the dependency audit through pnpm/);
});

test('the runner still executes when reached through a symlink', () => {
  // import.meta.url is realpath-resolved while argv[1] is not, so comparing
  // them raw makes this invocation look like an import and skips the audit.
  const dir = mkdtempSync(join(tmpdir(), 'puntovivo-audit-guard-'));
  const link = join(dir, 'audit-link.mjs');
  try {
    symlinkSync(RUNNER, link);
    const result = runWithoutPnpmEnv(link);
    assert.equal(result.status, 1, 'a symlinked invocation must not silently skip the audit');
    assert.match(result.stderr, /Run the dependency audit through pnpm/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('importing the runner does not execute the audit', async () => {
  const module = await import('./run-dependency-audit.mjs');
  assert.equal(typeof module.decideAuditOutcome, 'function');
});

/**
 * Retry contract.
 *
 * The classifier that recognises a transport envelope is covered in
 * runtime-dependency-reachability.test.mjs. What is asserted here is the
 * policy built on top of it, which the classifier tests cannot reach: how
 * many attempts happen, which backoff each retry waits, that a later success
 * is returned rather than discarded, and that exhaustion throws instead of
 * returning a report the gate would read as clean. The audit call and the
 * clock are injected, so none of this touches a registry or real time.
 */

/** The shape pnpm 11.7.0 emits when the advisory endpoint times out. */
const TRANSPORT_FAILURE = { error: { code: 23, message: 'The operation was aborted due to timeout' } };
/** The shapes pnpm 11.29.1 emits for no response and for a response cut off midway. */
const FETCH_FAILURES = ['fetch failed', 'terminated'].map(message => ({
  error: { code: 'pnpm', message },
}));
/** A parseable report with no transport envelope: a real answer. */
const CLEAN_REPORT = { advisories: {}, metadata: {} };

/**
 * Drive `runAuditWithRetries` over a scripted sequence of reports, recording
 * every slept interval so the backoff schedule is observable.
 */
function driveRetries(reports) {
  const slept = [];
  const logged = [];
  let calls = 0;
  const promise = runAuditWithRetries({
    runAudit: () => {
      const report = reports[calls];
      calls += 1;
      return { result: { status: 0, attempt: calls }, report };
    },
    sleep: async ms => {
      slept.push(ms);
    },
    log: line => logged.push(line),
  });
  return { promise, slept, logged, attempts: () => calls };
}

test('a first-attempt success neither retries nor waits', async () => {
  const run = driveRetries([CLEAN_REPORT]);
  const { report } = await run.promise;
  assert.equal(report, CLEAN_REPORT);
  assert.equal(run.attempts(), 1);
  assert.deepEqual(run.slept, [], 'a successful audit must not sleep');
  assert.deepEqual(run.logged, []);
});

test('a transport blip is retried and the later success is returned', async () => {
  const run = driveRetries([TRANSPORT_FAILURE, CLEAN_REPORT]);
  const { report, result } = await run.promise;
  assert.equal(report, CLEAN_REPORT, 'the recovered report must be returned, not the failure');
  assert.equal(result.attempt, 2);
  assert.equal(run.attempts(), 2);
  assert.deepEqual(run.slept, [AUDIT_BACKOFF_MS[0]], 'the first retry waits the first backoff');
  assert.equal(run.logged.length, 1);
  assert.match(run.logged[0], /attempt 1\/3 could not reach the advisory registry/);
});

test('exhausting every attempt fails closed instead of reporting a clean tree', async () => {
  const run = driveRetries(Array.from({ length: AUDIT_ATTEMPTS }, () => TRANSPORT_FAILURE));
  await assert.rejects(run.promise, error => {
    assert.match(error.message, /could not reach the advisory registry after 3 attempts/);
    assert.match(error.message, /the registry timed out \(code 23\)/);
    assert.doesNotMatch(
      error.message,
      /The operation was aborted due to timeout/,
      'the registry message is summarised, never reproduced'
    );
    assert.match(error.message, /The gate stays fail-closed\./);
    return true;
  });
  assert.equal(run.attempts(), AUDIT_ATTEMPTS, 'every configured attempt must be spent');
  assert.deepEqual(
    run.slept,
    AUDIT_BACKOFF_MS,
    'each retry waits its own backoff, and the final attempt is not followed by a wait'
  );
});

test('the backoff schedule covers exactly the retries the attempt count allows', () => {
  // An extra entry would be dead configuration; a missing one would make the
  // last retry wait `undefined` milliseconds, which setTimeout treats as 0.
  assert.equal(AUDIT_BACKOFF_MS.length, AUDIT_ATTEMPTS - 1);
  for (const waitMs of AUDIT_BACKOFF_MS) {
    assert.equal(
      Number.isInteger(waitMs) && waitMs > 0,
      true,
      `backoff ${waitMs} must be a positive integer`
    );
  }
});

test('a transport envelope that is not the known timeout is not retried', async () => {
  // Retrying an answer we cannot interpret only delays the same fail-closed
  // result, and its text is never safe to reproduce.
  const run = driveRetries([{ error: { code: 999, message: 'secret' } }]);
  await assert.rejects(run.promise, error => {
    assert.match(error.message, /unsupported error report/);
    assert.doesNotMatch(error.message, /secret/, 'registry text must never be echoed');
    return true;
  });
  assert.equal(run.attempts(), 1, 'a non-transient envelope must not spend further attempts');
  assert.deepEqual(run.slept, []);
});

test('los cortes de red que informa pnpm 11.29.1 se reintentan y luego fallan cerrados', async () => {
  for (const failure of FETCH_FAILURES) {
    const recovered = driveRetries([failure, CLEAN_REPORT]);
    assert.equal((await recovered.promise).report, CLEAN_REPORT);
    assert.deepEqual(recovered.slept, [AUDIT_BACKOFF_MS[0]]);

    const exhausted = driveRetries(Array.from({ length: AUDIT_ATTEMPTS }, () => failure));
    await assert.rejects(exhausted.promise, {
      message:
        'pnpm audit could not reach the advisory registry after 3 attempts - the registry timed out or dropped the connection. The gate stays fail-closed.',
    });
    assert.deepEqual(exhausted.slept, AUDIT_BACKOFF_MS);
    assert.throws(() => extractRunnerAuditAdvisories(failure), {
      message: 'pnpm audit failed - the registry timed out or dropped the connection',
    });
  }
});

test('un error de pnpm que solo se parece a un corte de red no se reintenta ni se reproduce', async () => {
  for (const error of [
    { code: 'pnpm', message: 'secret' },
    { code: 'pnpm', message: 'fetch failed: secret' },
    { code: 'pnpm', message: 'terminated\nsecret' },
    { code: 'secret', message: 'fetch failed' },
    { code: 'ERR_PNPM_AUDIT_BAD_RESPONSE', message: 'responded with 403: secret' },
  ]) {
    const run = driveRetries([{ error }]);
    await assert.rejects(run.promise, rejection => {
      assert.match(rejection.message, /unsupported error report/);
      assert.doesNotMatch(rejection.message, /secret/);
      return true;
    });
    assert.equal(run.attempts(), 1);
  }
});

test('known pnpm timeout envelopes remain failed evidence with bounded diagnostics', () => {
  for (const code of [23, '23']) {
    assert.throws(
      () =>
        extractRunnerAuditAdvisories({
          error: { code, message: 'The operation was aborted due to timeout' },
        }),
      { message: 'pnpm audit failed - the registry timed out (code 23)' }
    );
  }
});

test('unknown or sensitive error envelopes cannot be treated as clean or echoed', () => {
  for (const error of [
    null,
    'failure',
    { code: 999, message: 'secret' },
    { code: 23, message: '\u001b[31msecret'.repeat(10_000) },
  ]) {
    assert.throws(() => extractRunnerAuditAdvisories({ error, advisories: {} }), {
      message: 'pnpm audit returned an unsupported error report',
    });
  }
});

test('ordinary advisory reports retain their original extraction contract', () => {
  assert.deepEqual(extractRunnerAuditAdvisories({ advisories: {}, metadata: {} }), []);
  assert.throws(() => extractRunnerAuditAdvisories({}), /unsupported JSON report/);
});

/**
 * Spawn the real runner against a stub pnpm, with retries made instant.
 *
 * The exhaustion path only exists end to end in a spawned process, where the
 * injected sleep seam is out of reach, so the backoff override is what keeps
 * this from waiting the production schedule.
 */
function runCliAgainstStub(auditBody) {
  const dir = mkdtempSync(join(tmpdir(), 'puntovivo-audit-timeout-'));
  const pnpmEntry = join(dir, 'pnpm.cjs');
  try {
    writeFileSync(
      pnpmEntry,
      `
      if (process.argv[2] !== 'audit') throw new Error('Unexpected dependency graph request');
      ${auditBody}
      process.exitCode = 1;
    `
    );
    return spawnSync(process.execPath, [RUNNER], {
      encoding: 'utf8',
      env: { ...process.env, npm_execpath: pnpmEntry, PUNTOVIVO_AUDIT_BACKOFF_MS: '0,0' },
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('CLI retries a registry timeout, then fails closed without requesting the graph', () => {
  const result = runCliAgainstStub(
    `console.log(JSON.stringify({ error: { code: 23, message: 'The operation was aborted due to timeout' } }));`
  );
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '', 'a failed audit must not print a clean report');
  // Two retry notices imply all three attempts ran.
  assert.match(result.stderr, /attempt 1\/3 could not reach the advisory registry/);
  assert.match(result.stderr, /attempt 2\/3 could not reach the advisory registry/);
  assert.match(
    result.stderr,
    /pnpm audit could not reach the advisory registry after 3 attempts - the registry timed out \(code 23\)\. The gate stays fail-closed\./
  );
});

test('CLI reintenta los cortes de red de pnpm 11.29.1 antes de fallar cerrado', () => {
  for (const failure of FETCH_FAILURES) {
    const result = runCliAgainstStub(`console.log(${JSON.stringify(JSON.stringify(failure))});`);
    assert.equal(result.status, 1);
    assert.equal(result.stdout, '');
    assert.match(result.stderr, /attempt 2\/3 could not reach the advisory registry/);
    assert.match(result.stderr, /after 3 attempts - the registry timed out or dropped/);
  }
});

test('CLI does not retry an envelope it cannot interpret, and never echoes it', () => {
  // A long escape-laden body is what the bounded summary exists to keep out of
  // the log; it is also not the known timeout, so it must not be retried.
  const result = runCliAgainstStub(
    `console.log(JSON.stringify({ error: { code: 999, message: '\\u001b[31mnpm_secret_token_value'.repeat(2000) } }));`
  );
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '');
  assert.doesNotMatch(result.stderr, /npm_secret_token_value/, 'registry text must never be echoed');
  assert.doesNotMatch(result.stderr, /attempt \d+\/3/, 'an uninterpretable envelope is not retried');
  assert.match(result.stderr, /unsupported error report\. The gate stays fail-closed\./);
});

/**
 * Pinned package manager contract.
 *
 * `pnpm audit` never looks at pnpm itself. The registry answers `{}` for a
 * clean version and also for a query it did not understand, so these tests pin
 * that an empty answer only counts after a known vulnerable release was reported.
 */
const PINNED = '11.29.1';
const GHSA = 'GHSA-aaaa-bbbb-cccc';
const VULNERABLE_BODY = {
  pnpm: [{ url: `https://github.com/advisories/${GHSA}`, severity: 'high', title: 'secret' }],
};

test('el pin de pnpm acepta solo una versión exacta', () => {
  assert.equal(readPinnedPnpmVersion({ packageManager: `pnpm@${PINNED}` }), PINNED);
  for (const packageManager of [
    undefined,
    'npm@11.0.0',
    'pnpm@^11.29.1',
    'pnpm@latest-11',
    `pnpm@${PINNED}+sha512.abc123`,
    `pnpm@${PINNED}-rc.1`,
  ]) {
    assert.throws(
      () => readPinnedPnpmVersion({ packageManager }),
      /must pin packageManager to an exact pnpm version/,
      `${packageManager} debe rechazarse`
    );
  }
});

test('un pin vulnerable falla con su GHSA y un pin limpio pasa', async () => {
  const known = [{ id: GHSA, severity: 'high' }];
  const vulnerable = await auditPinnedPnpm({ version: PINNED, query: async () => known });
  assert.equal(vulnerable.exitCode, 1);
  assert.ok(vulnerable.err[0].startsWith(`[high] pnpm@${PINNED} ${GHSA}`));

  const clean = await auditPinnedPnpm({
    version: PINNED,
    query: async version => (version === PINNED ? [] : known),
  });
  assert.equal(clean.exitCode, 0);
  assert.deepEqual(clean.err, []);
});

test('una respuesta vacía para la versión vulnerable conocida no prueba que el pin esté limpio', async () => {
  await assert.rejects(
    auditPinnedPnpm({ version: PINNED, query: async () => [] }),
    /its answer proves nothing\. The gate stays fail-closed\./
  );
});

/** Drive the real query through the retry policy the runner uses. */
function driveQuery(respond) {
  const requests = [];
  const slept = [];
  const logged = [];
  const promise = runAuditWithRetries({
    label: 'pnpm pin audit',
    describeFailure: report => report.error ?? null,
    runAudit: () =>
      queryPnpmAdvisories(PINNED, {
        fetchImpl: async (url, init) => {
          requests.push({ url, init });
          return respond();
        },
      }),
    sleep: async ms => {
      slept.push(ms);
    },
    log: line => logged.push(line),
  });
  return { promise, requests, slept, logged };
}

test('la consulta del pin pregunta por pnpm y no sigue redirecciones', async () => {
  const run = driveQuery(() => Response.json(VULNERABLE_BODY));
  const { report } = await run.promise;
  assert.deepEqual(report.advisories, [{ id: GHSA, severity: 'high' }]);
  assert.equal(run.requests.length, 1);
  const [{ url, init }] = run.requests;
  assert.equal(url, 'https://registry.npmjs.org/-/npm/v1/security/advisories/bulk');
  assert.equal(init.redirect, 'manual');
  assert.deepEqual(JSON.parse(init.body), { pnpm: [PINNED] });
});

test('los fallos transitorios del registro se reintentan y luego fallan cerrados', async () => {
  for (const [respond, summary] of [
    [() => new Response('secret', { status: 503 }), /HTTP 503/],
    [() => new Response('secret', { status: 429 }), /HTTP 429/],
    [() => Promise.reject(new TypeError('secret')), /could not be reached/],
  ]) {
    const run = driveQuery(respond);
    await assert.rejects(run.promise, error => {
      assert.match(error.message, /after 3 attempts/);
      assert.match(error.message, summary);
      assert.doesNotMatch(error.message, /secret/);
      return true;
    });
    assert.equal(run.requests.length, AUDIT_ATTEMPTS);
    assert.deepEqual(run.slept, AUDIT_BACKOFF_MS);
    assert.doesNotMatch(run.logged.join('\n'), /secret/);
  }
});

test('un rechazo o una redirección del registro no se reintenta y muestra su estado', async () => {
  for (const status of [302, 400]) {
    const run = driveQuery(() => new Response('secret', { status }));
    await assert.rejects(run.promise, error => {
      assert.match(error.message, new RegExp(`HTTP ${status}\\. The gate stays fail-closed`));
      assert.doesNotMatch(error.message, /secret/);
      return true;
    });
    assert.equal(run.requests.length, 1);
  }
});

test('una respuesta 200 que no es un informe válido falla sin reproducir su texto', async () => {
  const entry = VULNERABLE_BODY.pnpm[0];
  for (const body of [
    '<html>secret</html>',
    'null',
    '[]',
    '{"error":"secret"}',
    '{"pnpm":[]}',
    JSON.stringify({ pnpm: [{ ...entry, url: 'https://example.com/secret' }] }),
    JSON.stringify({ pnpm: [{ ...entry, severity: 'secret' }] }),
    JSON.stringify({ ...VULNERABLE_BODY, secret: [] }),
  ]) {
    const run = driveQuery(() => new Response(body));
    await assert.rejects(run.promise, error => {
      assert.match(error.message, /the registry returned an (unsupported )?advisory report/);
      assert.doesNotMatch(error.message, /secret/);
      return true;
    });
    assert.equal(run.requests.length, 1);
  }
});

const CLEAN_AUDIT = { advisories: {}, metadata: {} };
const LOCKFILE_ADVISORY = {
  advisories: {
    1: {
      id: 1,
      module_name: 'js-yaml',
      severity: 'high',
      title: 'fixture',
      findings: [{ version: '4.0.0', paths: ['.>js-yaml'] }],
    },
  },
  metadata: {},
};
const PRODUCTION_GRAPH = [
  { name: '@puntovivo/web', version: '1.0.0' },
  { name: '@puntovivo/server', version: '1.0.0' },
  {
    name: '@puntovivo/desktop',
    version: '1.0.0',
    dependencies: {
      'electron-updater': {
        version: '6.0.0',
        dependencies: { 'js-yaml': { version: '4.0.0' } },
      },
    },
  },
];

/**
 * Spawn a copy of the runner with its own manifest and dispositions, so the
 * result never depends on the live pin, a stub pnpm and a stub registry.
 */
function runCliWithPin({ audit, pinResponse }) {
  const dir = mkdtempSync(join(tmpdir(), 'puntovivo-audit-pin-'));
  try {
    mkdirSync(join(dir, 'config'));
    cpSync(fileURLToPath(new URL('./lib/', import.meta.url)), join(dir, 'scripts', 'lib'), {
      recursive: true,
    });
    const runner = join(dir, 'scripts', 'run-dependency-audit.mjs');
    cpSync(RUNNER, runner);
    cpSync(
      fileURLToPath(new URL('../config/runtime-dependency-reachability.json', import.meta.url)),
      join(dir, 'config', 'runtime-dependency-reachability.json')
    );
    const dispositions = JSON.parse(
      readFileSync(new URL('../config/audit-dispositions.json', import.meta.url), 'utf8')
    );
    writeFileSync(
      join(dir, 'config', 'audit-dispositions.json'),
      JSON.stringify({ ...dispositions, dispositions: [] })
    );
    writeFileSync(join(dir, 'package.json'), JSON.stringify({ packageManager: `pnpm@${PINNED}` }));

    const pnpmEntry = join(dir, 'pnpm.cjs');
    writeFileSync(
      pnpmEntry,
      `const audit = ${JSON.stringify(audit)};
      const isAudit = process.argv[2] === 'audit';
      console.log(JSON.stringify(isAudit ? audit : ${JSON.stringify(PRODUCTION_GRAPH)}));
      if (isAudit && Object.keys(audit.advisories).length > 0) process.exitCode = 1;`
    );
    const registry = join(dir, 'registry.mjs');
    writeFileSync(
      registry,
      `const vulnerable = ${JSON.stringify(JSON.stringify(VULNERABLE_BODY))};
      globalThis.fetch = async (_url, { body }) =>
        body.includes('"${PINNED}"') ? ${pinResponse} : new Response(vulnerable);`
    );
    return spawnSync(process.execPath, ['--import', pathToFileURL(registry).href, runner], {
      encoding: 'utf8',
      env: { ...process.env, npm_execpath: pnpmEntry, PUNTOVIVO_AUDIT_BACKOFF_MS: '0,0' },
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('CLI pasa cuando el lockfile y el pin están limpios', () => {
  const result = runCliWithPin({ audit: CLEAN_AUDIT, pinResponse: `new Response('{}')` });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /No known vulnerabilities found/);
  assert.match(result.stdout, /No known vulnerabilities in the pinned pnpm 11\.29\.1/);
});

test('CLI falla por un pin vulnerable aunque el lockfile esté limpio', () => {
  const result = runCliWithPin({ audit: CLEAN_AUDIT, pinResponse: 'new Response(vulnerable)' });
  assert.equal(result.status, 1);
  assert.match(result.stdout, /No known vulnerabilities found/);
  assert.match(result.stderr, new RegExp(`pnpm@11\\.29\\.1 ${GHSA}`));
});

test('CLI falla cerrado cuando el registro no responde sobre el pin', () => {
  const result = runCliWithPin({
    audit: CLEAN_AUDIT,
    pinResponse: `new Response('secret', { status: 503 })`,
  });
  assert.equal(result.status, 1);
  assert.match(result.stdout, /No known vulnerabilities found/);
  assert.match(
    result.stderr,
    /pnpm pin audit could not reach the advisory registry after 3 attempts/
  );
  assert.doesNotMatch(result.stderr, /secret/);
});

test('CLI conserva el fallo del lockfile cuando el pin está limpio', () => {
  const result = runCliWithPin({ audit: LOCKFILE_ADVISORY, pinResponse: `new Response('{}')` });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /js-yaml/);
  assert.match(result.stdout, /No known vulnerabilities in the pinned pnpm 11\.29\.1/);
});
