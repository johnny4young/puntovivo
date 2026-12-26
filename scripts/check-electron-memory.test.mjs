/**
 * The Electron budget gates hand measurement to @electron-stagewright/plugin-budget;
 * these tests pin what Puntovivo still owns: the budget translation, the CLI
 * invocation and the warn-first / strict exit codes.
 */
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs';
import { test } from 'node:test';

import { createRun, parseBudget } from '@electron-stagewright/plugin-budget/check';
import {
  BUDGET_PATH,
  DEFAULT_ROUNDS,
  ELECTRON_MAIN_ENTRY,
  buildKitBudget,
  buildMeasureInvocation,
  extensionRoundsNeeded,
  formatRoundDiagnostics,
  gateExitCode,
  judgeRun,
  resolveBudgetCli,
  resolveGateMode,
  runBudgetGate,
} from './lib/electron-budget.mjs';

const perfBudget = JSON.parse(readFileSync(BUDGET_PATH, 'utf8'));

test('the memory budget keeps working set, gates GPU and the total, and names its phase', () => {
  const budget = buildKitBudget(perfBudget, 'memory', 'win32');
  const memory = budget.memory.win32;
  const source = perfBudget.electronMemoryMb;
  assert.equal(memory.metric, 'workingSet');
  assert.equal(memory.phase, 'cold');
  assert.equal(memory.thresholdPercent, source.thresholdPercent);
  assert.deepEqual(memory.perTypeMb, {
    main: source.perProcessMb.main,
    renderer: source.perProcessMb.renderer,
    gpu: source.perProcessMb.gpu,
    utility: source.perProcessMb.utility,
  });
  assert.equal(memory.totalMb, source.perProcessMb.total);
  assert.equal(
    budget.startup.maxFirstWindowMs,
    perfBudget.operationalProfile.desktopLaunchElapsedMs
  );
  assert.equal(budget.startup.thresholdPercent, perfBudget.operationalProfile.thresholdPercent);
  assert.doesNotThrow(() => parseBudget(budget));
});

test('the main-thread budget keeps exact limits and the get-app-version IPC probe', () => {
  const budget = buildKitBudget(perfBudget, 'main-thread');
  const source = perfBudget.electronMainThread;
  assert.deepEqual(budget.mainThread, {
    thresholdPercent: 0,
    windowMs: source.windowMs,
    maxBlockedPercent: source.maxBlockedPercent,
    maxStallMs: source.maxStallMs,
  });
  assert.equal(budget.ipc.probe, 'window.electron.getAppVersion()');
  assert.equal(budget.ipc.maxP99Ms, source.maxIpcP99Ms);
  assert.equal(budget.ipc.thresholdPercent, 0);
  assert.doesNotThrow(() => parseBudget(budget));
});

test('a malformed perf-budget.json or an unknown check fails loudly', () => {
  assert.throws(() => buildKitBudget({}, 'memory'), /electronMemoryMb/);
  assert.throws(() => buildKitBudget({}, 'main-thread'), /electronMainThread/);
  assert.throws(() => buildKitBudget(perfBudget, 'gpu'), /unknown budget check/);
  assert.throws(() => buildKitBudget(perfBudget, 'memory', 'aix'), /unsupported platform/);
});

test('strict fails the build but never drops the threshold', () => {
  assert.deepEqual(resolveGateMode({ argv: [], env: {} }), {
    enforce: false,
    requireMeasurement: false,
    rounds: DEFAULT_ROUNDS,
  });
  const strict = resolveGateMode({
    argv: ['--strict', '--require-measurement'],
    env: { PUNTOVIVO_BUDGET_ROUNDS: '5' },
  });
  assert.deepEqual(strict, { enforce: true, requireMeasurement: true, rounds: 5 });
  assert.equal(
    resolveGateMode({ argv: [], env: { PUNTOVIVO_MAIN_THREAD_STRICT: '1' }, check: 'main-thread' })
      .enforce,
    true
  );
  assert.equal(gateExitCode(true, { enforce: true }), 0);
  assert.equal(gateExitCode(false, { enforce: false }), 0);
  assert.equal(gateExitCode(false, { enforce: true }), 1);
  assert.equal(gateExitCode(false, { enforce: false, requireMeasurement: true }, true), 1);
  assert.equal(gateExitCode(false, { enforce: false, requireMeasurement: true }, false), 0);
});

test('one cold kit run skips failed launches and passes the workload, round module and env', () => {
  const invocation = buildMeasureInvocation({
    cli: '/kit/cli.js',
    budgetPath: '/tmp/budget.json',
    outPath: '/tmp/run.json',
    env: { PUNTOVIVO_E2E: '1' },
    rounds: 3,
    workload: '/repo/workload.mjs',
    beforeRound: '/repo/round.mjs',
    platform: 'win32',
    nodePath: '/bin/node',
  });
  assert.equal(invocation.command, '/bin/node');
  assert.deepEqual(invocation.args, [
    '/kit/cli.js',
    'measure',
    '--main',
    ELECTRON_MAIN_ENTRY,
    '--budget',
    '/tmp/budget.json',
    '--rounds',
    '3',
    '--phases',
    'cold',
    '--skip-failed-rounds',
    '--out',
    '/tmp/run.json',
    '--workload',
    '/repo/workload.mjs',
    '--before-round',
    '/repo/round.mjs',
    '--env',
    'PUNTOVIVO_E2E=1',
  ]);
  assert.ok(!invocation.args.includes('--strict'));
});

test('Linux runs under xvfb-run and leaves the sandbox switch to Playwright', () => {
  const invocation = buildMeasureInvocation({
    cli: '/kit/cli.js',
    budgetPath: '/b',
    outPath: '/o',
    env: {},
    rounds: 3,
    platform: 'linux',
    nodePath: '/bin/node',
  });
  assert.equal(invocation.command, 'xvfb-run');
  assert.deepEqual(invocation.args.slice(0, 3), ['-a', '/bin/node', '/kit/cli.js']);
  assert.ok(!invocation.args.includes('--no-sandbox'));
});

const mainThreadBudget = buildKitBudget(perfBudget, 'main-thread');

function round(maxStallMs, index = 1) {
  return {
    round: index,
    phase: 'cold',
    measurement: {
      mainThread: {
        windowMs: 15000,
        blockedMs: maxStallMs,
        blockedPercent: 0.2,
        maxStallMs,
        stallsOver50Ms: maxStallMs > 50 ? 1 : 0,
        stallsOver100Ms: maxStallMs > 100 ? 1 : 0,
      },
      ipc: { count: 500, p50: 0.2, p95: 0.4, p99: 0.6, max: 2 },
    },
  };
}

/** A run with one measured launch per stall value. */
function launches(...stalls) {
  return createRun({ rounds: stalls.map((stall, index) => round(stall, index + 1)) });
}

test('one stalled launch of three passes; a stall in two of three fails', () => {
  const options = { rounds: 3, requireMeasurement: true };
  assert.equal(judgeRun(launches(12, 487, 14), mainThreadBudget, options).passed, true);
  assert.equal(judgeRun(launches(12, 487, 108.7), mainThreadBudget, options).passed, false);
});

test('a majority of launches must measure under --require-measurement', () => {
  const options = { rounds: 3, requireMeasurement: true };
  const one = judgeRun(launches(12), mainThreadBudget, options);
  assert.equal(one.enough, false);
  assert.equal(one.passed, false);
  assert.equal(judgeRun(launches(12, 13), mainThreadBudget, options).passed, true);
  assert.equal(judgeRun(null, mainThreadBudget, options).report.reason, 'NO_MEASUREMENTS');
  const even = { rounds: 4, requireMeasurement: true };
  assert.equal(judgeRun(launches(12, 13), mainThreadBudget, even).enough, false);
});

test('a launch with no GPU process counts GPU as 0 MB, not unmeasured', () => {
  const budget = buildKitBudget(perfBudget, 'memory');
  const headless = createRun({
    rounds: [1, 2, 3].map(index => ({
      round: index,
      phase: 'cold',
      measurement: {
        startup: { firstWindowMs: 300 },
        memory: {
          metric: 'workingSet',
          processes: [
            { pid: 1, type: 'main', mb: 300, workingSetMb: 300 },
            { pid: 2, type: 'renderer', mb: 120, workingSetMb: 120 },
            { pid: 3, type: 'utility', mb: 50, workingSetMb: 50 },
          ],
        },
      },
    })),
  });
  const verdict = judgeRun(headless, budget, {
    rounds: 3,
    requireMeasurement: true,
  });
  assert.equal(verdict.report.summary.unmeasured, 0);
  assert.equal(verdict.passed, true);
});

test('the kit CLI resolves through its package export', () => {
  assert.match(resolveBudgetCli(), /plugin-budget[\\/]dist[\\/]cli\.js$/);
});

/** A spawn that writes `run` to the --out path (or nothing) and exits with `exitCode`. */
function fakeSpawn(exitCode, run, calls) {
  return (command, args) => {
    calls.push({ command, args });
    const out = args[args.indexOf('--out') + 1];
    if (run) writeFileSync(out, JSON.stringify(run));
    const child = new EventEmitter();
    setImmediate(() => child.emit('exit', exitCode));
    return child;
  };
}

const quiet = { error() {}, warn() {}, log() {} };

test('launches that measure nothing fail under --require-measurement', async () => {
  const calls = [];
  const code = await runBudgetGate({
    check: 'memory',
    label: 'test',
    env: {},
    argv: ['--strict', '--require-measurement'],
    processEnv: {},
    spawnImpl: fakeSpawn(2, null, calls),
    output: quiet,
  });
  assert.equal(code, 1);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].args[calls[0].args.indexOf('--rounds') + 1], String(DEFAULT_ROUNDS));
});

test('the before-round module and its work directory reach the CLI', async () => {
  const calls = [];
  await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: { A: '1' },
    argv: [],
    processEnv: { B: '2' },
    beforeRound: '/repo/round.mjs',
    spawnImpl: (command, args, options) => {
      calls.push({ args, env: options.env });
      return fakeSpawn(0, launches(12, 13, 14), [])(command, args);
    },
    output: quiet,
  });
  const [{ args, env }] = calls;
  assert.equal(args[args.indexOf('--before-round') + 1], '/repo/round.mjs');
  assert.ok(args.includes('A=1'));
  assert.equal(env.B, '2');
  assert.match(env.PUNTOVIVO_BUDGET_WORK_DIR, /puntovivo-budget-main-thread-/);
});

test('three good launches pass strict; a local over-budget run only warns', async () => {
  const strict = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: ['--strict', '--require-measurement'],
    processEnv: {},
    spawnImpl: fakeSpawn(0, launches(12, 13, 14), []),
    output: quiet,
  });
  assert.equal(strict, 0);
  const warnings = [];
  const local = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: [],
    processEnv: {},
    spawnImpl: fakeSpawn(0, launches(300, 300, 300), []),
    output: { ...quiet, warn: message => warnings.push(message) },
  });
  assert.equal(local, 0);
  assert.match(warnings.at(-1), /WARN over budget or unmeasured/);
});

test('--require-measurement alone fails launches that measure nothing', async () => {
  const code = await runBudgetGate({
    check: 'memory',
    label: 'test',
    env: {},
    argv: ['--require-measurement'],
    processEnv: {},
    spawnImpl: fakeSpawn(2, null, []),
    output: quiet,
  });
  assert.equal(code, 1);
});

test('one workload-rejected launch of three passes strict when the other two pass', async () => {
  const spawnImpl = (command, args, options) => {
    // The kit skips the failed launch; a strict majority (2/3) still measured full load.
    appendFileSync(options.env.PUNTOVIVO_BUDGET_REJECT_FILE, 'only 85 sales in the window\n');
    return fakeSpawn(0, launches(12, 13), [])(command, args);
  };
  const warnings = [];
  const code = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: ['--strict', '--require-measurement'],
    processEnv: {},
    spawnImpl,
    output: { ...quiet, warn: message => warnings.push(message) },
  });
  assert.equal(code, 0);
  assert.match(warnings.join('\n'), /a launch failed: only 85 sales/);
});

test('two workload-rejected launches of three fail strict even when the third passes', async () => {
  const spawnImpl = (command, args, options) => {
    appendFileSync(
      options.env.PUNTOVIVO_BUDGET_REJECT_FILE,
      'only 73 sales in the window\nonly 72 sales in the window\n'
    );
    return fakeSpawn(0, launches(12), [])(command, args);
  };
  const errors = [];
  const code = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: ['--strict'],
    processEnv: {},
    spawnImpl,
    output: { ...quiet, error: message => errors.push(message) },
  });
  assert.equal(code, 1);
  assert.match(errors.join('\n'), /a launch failed: only 73 sales/);
});

test('a CLI that cannot start is a usage error, not a pass', async () => {
  const code = await runBudgetGate({
    check: 'memory',
    label: 'test',
    env: {},
    argv: [],
    processEnv: {},
    spawnImpl: () => {
      const child = new EventEmitter();
      setImmediate(() => child.emit('error', new Error('ENOENT')));
      return child;
    },
    output: quiet,
  });
  assert.equal(code, 2);
});

test('an even surviving main-thread run straddling maxStallMs extends by one launch to restore an odd median', async () => {
  const calls = [];
  const spawnImpl = (command, args, options) => {
    calls.push({ args, workDir: options.env.PUNTOVIVO_BUDGET_WORK_DIR });
    if (calls.length === 1) {
      appendFileSync(options.env.PUNTOVIVO_BUDGET_REJECT_FILE, 'only 90 sales in the window\n');
      return fakeSpawn(0, launches(14, 219.4), [])(command, args);
    }
    return fakeSpawn(0, launches(15), [])(command, args);
  };
  const logs = [];
  const warnings = [];
  const code = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: ['--strict', '--require-measurement'],
    processEnv: {},
    spawnImpl,
    output: {
      ...quiet,
      log: message => logs.push(message),
      warn: message => warnings.push(message),
    },
  });
  assert.equal(code, 0);
  assert.equal(calls.length, 2);
  assert.equal(calls[1].args[calls[1].args.indexOf('--rounds') + 1], '1');
  assert.notEqual(calls[0].workDir, calls[1].workDir);
  assert.match(warnings.join('\n'), /extending by 1 launch/);
  assert.match(logs.join('\n'), /round 1 \(cold\): blocked 0\.2%.*maxStall 14 ms/);
  assert.match(logs.join('\n'), /round 3 \(cold\): blocked 0\.2%.*maxStall 15 ms/);
});

test('an extended run still fails when the replenishment launch also stalls or fails workload', async () => {
  let attempt = 0;
  const stallingSpawn = (command, args, options) => {
    attempt += 1;
    if (attempt === 1) {
      appendFileSync(options.env.PUNTOVIVO_BUDGET_REJECT_FILE, 'only 90 sales in the window\n');
      return fakeSpawn(0, launches(14, 219.4), [])(command, args);
    }
    return fakeSpawn(0, launches(180), [])(command, args);
  };
  assert.equal(
    await runBudgetGate({
      check: 'main-thread',
      label: 'test',
      env: {},
      argv: ['--strict', '--require-measurement'],
      processEnv: {},
      spawnImpl: stallingSpawn,
      output: quiet,
    }),
    1
  );

  let rejectAttempt = 0;
  const rejectedSpawn = (command, args, options) => {
    rejectAttempt += 1;
    if (rejectAttempt === 1) {
      appendFileSync(options.env.PUNTOVIVO_BUDGET_REJECT_FILE, 'only 90 sales in the window\n');
      return fakeSpawn(0, launches(14, 219.4), [])(command, args);
    }
    appendFileSync(options.env.PUNTOVIVO_BUDGET_REJECT_FILE, 'only 80 sales in the window\n');
    return fakeSpawn(1, null, [])(command, args);
  };
  assert.equal(
    await runBudgetGate({
      check: 'main-thread',
      label: 'test',
      env: {},
      argv: ['--strict', '--require-measurement'],
      processEnv: {},
      spawnImpl: rejectedSpawn,
      output: quiet,
    }),
    1
  );
});

test('three rounds straddling maxStallMs extend by two launches for a five-sample median', async () => {
  const calls = [];
  const spawnImpl = (command, args) => {
    calls.push(args);
    if (calls.length === 1) return fakeSpawn(0, launches(14, 110, 120), [])(command, args);
    return fakeSpawn(0, launches(15, 16), [])(command, args);
  };
  const code = await runBudgetGate({
    check: 'main-thread',
    label: 'test',
    env: {},
    argv: ['--strict', '--require-measurement'],
    processEnv: {},
    spawnImpl,
    output: quiet,
  });
  assert.equal(code, 0);
  assert.equal(calls.length, 2);
  assert.equal(calls[1][calls[1].indexOf('--rounds') + 1], '2');
});

test('unambiguous regressions never trigger extension rounds', async () => {
  const mode = { rounds: 3, requireMeasurement: true };

  // Every launch stalled above ceiling.
  const allStalled = launches(300, 300, 300);
  assert.equal(
    extensionRoundsNeeded(
      allStalled,
      judgeRun(allStalled, mainThreadBudget, mode),
      mainThreadBudget,
      mode
    ),
    0
  );

  // blockedPercent also failed.
  const blockedRun = createRun({
    rounds: [
      {
        ...round(14, 1),
        measurement: {
          ...round(14, 1).measurement,
          mainThread: { ...round(14, 1).measurement.mainThread, blockedPercent: 12 },
        },
      },
      {
        ...round(150, 2),
        measurement: {
          ...round(150, 2).measurement,
          mainThread: { ...round(150, 2).measurement.mainThread, blockedPercent: 14 },
        },
      },
      {
        ...round(160, 3),
        measurement: {
          ...round(160, 3).measurement,
          mainThread: { ...round(160, 3).measurement.mainThread, blockedPercent: 16 },
        },
      },
    ],
  });
  assert.equal(
    extensionRoundsNeeded(
      blockedRun,
      judgeRun(blockedRun, mainThreadBudget, mode),
      mainThreadBudget,
      mode
    ),
    0
  );

  // Diagnostic formatter stays empty for memory-only runs and formats main-thread rounds.
  assert.deepEqual(formatRoundDiagnostics(null), []);
  assert.equal(formatRoundDiagnostics(launches(14, 219.4)).length, 2);
});
