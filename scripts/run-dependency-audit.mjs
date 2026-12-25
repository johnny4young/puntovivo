#!/usr/bin/env node
import { readFile } from 'node:fs/promises';
import { realpathSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  classifyAuditAdvisories,
  createRuntimeReachabilityIndex,
  extractAuditAdvisories,
  formatRuntimePath,
} from './lib/runtime-dependency-reachability.mjs';
import {
  applyAuditDispositions,
  validateAuditDispositions,
} from './lib/audit-disposition-policy.mjs';
import {
  auditPinnedPnpm,
  queryPnpmAdvisories,
  readPinnedPnpmVersion,
} from './lib/package-manager-advisories.mjs';
import { resolvePnpmInvocation } from './lib/pnpm-command.mjs';

/**
 * A registry timeout is failed evidence, never a clean advisory report. Only
 * exact pnpm diagnostics are recognised, and each maps to a fixed summary, so
 * arbitrary registry text (which may contain credentials, terminal escapes or
 * an unbounded response body) is never echoed.
 *
 * @returns {string | null} null when the error is not a known network failure.
 */
function summarizeKnownNetworkFailure(error) {
  if (error === null || typeof error !== 'object' || typeof error.message !== 'string') return null;
  if (
    (error.code === 23 || error.code === '23') &&
    /^The operation was aborted due to timeout\.?$/.test(error.message)
  ) {
    return 'the registry timed out (code 23)';
  }
  // pnpm 11.29.1 reports timeouts and dropped connections with the same text.
  if (error.code === 'pnpm' && ['fetch failed', 'terminated'].includes(error.message)) {
    return 'the registry timed out or dropped the connection';
  }
  return null;
}

export function extractRunnerAuditAdvisories(report) {
  if (report && typeof report === 'object' && Object.hasOwn(report, 'error')) {
    const summary = summarizeKnownNetworkFailure(report.error);
    if (summary) throw new Error(`pnpm audit failed - ${summary}`);
    throw new Error('pnpm audit returned an unsupported error report');
  }
  return extractAuditAdvisories(report);
}

/**
 * Classify a transport envelope for the retry loop, with a BOUNDED summary.
 *
 * `readAuditTransportError` interpolates the registry's own message, which may
 * carry credentials, terminal escapes or an unbounded response body, so retry
 * diagnostics must not reuse it. Only a recognised network failure is worth
 * another attempt; any other envelope is an answer we cannot interpret, and
 * retrying it just delays the same fail-closed result.
 *
 * @param {unknown} report
 * @returns {{retryable: boolean, summary: string} | null} null when the report
 *   is a real answer rather than a transport envelope.
 */
export function describeAuditTransportError(report) {
  if (!report || typeof report !== 'object' || !Object.hasOwn(report, 'error')) return null;
  const summary = summarizeKnownNetworkFailure(report.error);
  if (summary) return { retryable: true, summary };
  return { retryable: false, summary: 'the registry returned an unsupported error report' };
}

/**
 * Decide the audit outcome from already-gathered evidence.
 *
 * Extracted from the runner so the fail-closed contract is testable without a
 * registry, a child process, or an installed dependency graph: everything the
 * decision needs arrives as plain data. Returns the exact lines to print
 * rather than printing them, so a test can assert the operator-visible
 * explanation and not just the exit code.
 *
 * @param {{advisories: Array<object>, reachability: object,
 *   dispositions: {byAdvisoryId: Map<string, object>}, auditStatus: number,
 *   auditDiagnostics?: string}} args
 * @returns {{exitCode: number, out: string[], err: string[]}}
 */
export function decideAuditOutcome({
  advisories,
  reachability,
  dispositions,
  auditStatus,
  auditDiagnostics = '',
}) {
  const out = [];
  const err = [];
  const counts = [...reachability.artifactPackageCounts]
    .map(([artifact, count]) => `${artifact}=${count}`)
    .join(', ');

  if (advisories.length === 0) {
    if (auditStatus !== 0) {
      throw new Error(`pnpm audit failed without advisories: ${auditDiagnostics}`);
    }
    // A disposition whose advisory has left the report is stale by the same
    // bidirectional-closure rule the exact-override policy applies: upstream
    // shipped the fix, so the acceptance must not be inherited.
    if (dispositions.byAdvisoryId.size > 0) {
      for (const disposition of dispositions.byAdvisoryId.values()) {
        err.push(
          `Audit disposition ${disposition.advisoryId} (${disposition.packageName}) no longer matches any advisory; remove it from config/audit-dispositions.json.`
        );
      }
      return { exitCode: 1, out, err };
    }
    out.push(`No known vulnerabilities found. Runtime reachability passed: ${counts}.`);
    return { exitCode: 0, out, err };
  }

  const classified = classifyAuditAdvisories(advisories, reachability);
  const { accepted, blocking, stale } = applyAuditDispositions({ classified, dispositions });

  for (const { advisory, disposition } of accepted) {
    out.push(
      `[${advisory.severity}] ${advisory.packageName} ${advisory.id}: ${advisory.title} (accepted until ${disposition.reviewBy})`
    );
    out.push(`  ${disposition.category}: ${disposition.reason}`);
    out.push(`  removal: ${disposition.removalCriteria}`);
  }

  for (const { advisory, refusal } of blocking) {
    err.push(
      `[${advisory.severity}] ${advisory.packageName} ${advisory.id}: ${advisory.title} (${advisory.classification})`
    );
    for (const path of advisory.runtimePaths) err.push(`  ${formatRuntimePath(path)}`);
    if (refusal) {
      err.push(`  Disposition refused: ${refusal}.`);
    } else if (advisory.classification === 'not-runtime-reachable') {
      err.push(
        '  No vulnerable version is reachable from a configured production manifest; this does not authorize an exclusion.'
      );
    } else if (advisory.classification === 'unknown') {
      err.push('  Advisory findings did not identify vulnerable installed versions.');
    }
  }

  for (const disposition of stale) {
    err.push(
      `Audit disposition ${disposition.advisoryId} (${disposition.packageName}) no longer matches any advisory; remove it from config/audit-dispositions.json.`
    );
  }

  if (blocking.length > 0 || stale.length > 0) {
    err.push('Full dependency audit remains fail-closed for every undisposed advisory.');
    return { exitCode: 1, out, err };
  }

  out.push(
    `No blocking vulnerabilities. ${accepted.length} advisory disposition(s) in force; runtime reachability passed: ${counts}.`
  );
  return { exitCode: 0, out, err };
}

/**
 * Direct invocation guard — when imported by the test suite the CLI must NOT
 * execute. Both sides are canonicalised because `import.meta.url` is already
 * realpath-resolved while `process.argv[1]` is not: comparing them raw makes a
 * symlinked invocation look like an import, which would silently skip the
 * whole audit and exit 0. This gate is fail-closed by design, so it must never
 * no-op quietly.
 */
/**
 * A registry timeout is transient, but without a retry a single blip reds
 * every workspace gate in the repository at once. Retry a bounded number of
 * times, then fail closed: no advisory report means no evidence the
 * dependency tree is clean, and this gate never passes on absent evidence.
 */
export const AUDIT_ATTEMPTS = 3;

const DEFAULT_AUDIT_BACKOFF_MS = [5_000, 15_000];

/**
 * Wait before attempt 2 and attempt 3. Length is `AUDIT_ATTEMPTS - 1`.
 *
 * Overridable because the exhaustion path is only reachable end-to-end through
 * a spawned runner, where the injected `sleep` seam is out of reach; a test (or
 * an operator on a constrained runner) would otherwise wait the real schedule.
 * A malformed override is ignored rather than trusted, so the gate cannot be
 * silently stripped of its retries by a bad environment value.
 */
export const AUDIT_BACKOFF_MS = parseBackoffOverride(process.env.PUNTOVIVO_AUDIT_BACKOFF_MS);

function parseBackoffOverride(raw) {
  if (typeof raw !== 'string' || raw.trim() === '') return DEFAULT_AUDIT_BACKOFF_MS;
  const parsed = raw.split(',').map(part => Number(part.trim()));
  const usable =
    parsed.length === AUDIT_ATTEMPTS - 1 &&
    parsed.every(ms => Number.isFinite(ms) && ms >= 0 && ms <= 60_000);
  return usable ? parsed : DEFAULT_AUDIT_BACKOFF_MS;
}

/**
 * Run the advisory audit, retrying only transport failures.
 *
 * Extracted from the runner for the same reason as `decideAuditOutcome`: the
 * retry contract is the part most likely to regress silently -- an off-by-one
 * in the attempt count, a backoff read from the wrong index, or an early
 * `return` that swallows exhaustion would all still produce a green gate. The
 * audit invocation and the clock arrive as injected functions so a test can
 * drive success-after-retry and full exhaustion without a registry, a child
 * process, or real elapsed time.
 *
 * A report that parses but carries a transport error is a failed attempt, not
 * a result: only a report with no transport error is returned. Exhausting the
 * attempts throws, so the caller fails closed. `label` and `describeFailure`
 * let the pinned pnpm check share this policy with its own envelope.
 *
 * @param {{runAudit: () => {result: object, report: unknown} | Promise<{result?: object, report: unknown}>,
 *   label?: string,
 *   describeFailure?: (report: unknown) => {retryable: boolean, summary: string} | null,
 *   sleep?: (ms: number) => Promise<void>,
 *   log?: (line: string) => void}} args
 * @returns {Promise<{result?: object, report: unknown}>}
 */
export async function runAuditWithRetries({
  runAudit,
  label = 'pnpm audit',
  describeFailure = describeAuditTransportError,
  sleep = ms => new Promise(done => setTimeout(done, ms)),
  log = line => console.error(line),
}) {
  let lastSummary = '';
  for (let attempt = 1; attempt <= AUDIT_ATTEMPTS; attempt += 1) {
    const { result, report } = await runAudit();
    const transport = describeFailure(report);
    if (!transport) return { result, report };
    if (!transport.retryable) {
      throw new Error(`${label} failed - ${transport.summary}. The gate stays fail-closed.`);
    }
    lastSummary = transport.summary;
    if (attempt < AUDIT_ATTEMPTS) {
      const waitMs = AUDIT_BACKOFF_MS[attempt - 1];
      log(
        `${label} attempt ${attempt}/${AUDIT_ATTEMPTS} could not reach the advisory registry - ${transport.summary}; retrying in ${waitMs / 1000}s`
      );
      await sleep(waitMs);
    }
  }
  throw new Error(
    `${label} could not reach the advisory registry after ${AUDIT_ATTEMPTS} attempts - ${lastSummary}. The gate stays fail-closed.`
  );
}

function isInvokedDirectly(argvPath) {
  if (!argvPath) return false;
  const modulePath = fileURLToPath(import.meta.url);
  try {
    return realpathSync(resolve(argvPath)) === realpathSync(modulePath);
  } catch {
    // argv[1] does not exist on disk (for example `node --eval`); fall back to
    // the plain comparison rather than assuming a direct run.
    return resolve(argvPath) === modulePath;
  }
}

const isDirectInvocation = isInvokedDirectly(process.argv[1]);

if (isDirectInvocation) {
  const pnpmEntry = process.env.npm_execpath;
  if (!pnpmEntry) {
    console.error('Run the dependency audit through pnpm so its verified runtime can be reused.');
    process.exit(1);
  }
  const pnpmInvocation = resolvePnpmInvocation(pnpmEntry);

  const runPnpm = args =>
    spawnSync(pnpmInvocation.command, [...pnpmInvocation.argsPrefix, ...args], {
      cwd: new URL('../', import.meta.url),
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
      env: { ...process.env, NO_COLOR: '1', FORCE_COLOR: '0' },
      shell: pnpmInvocation.shell,
    });

  const parseJsonOutput = (result, label) => {
    if (result.error) throw result.error;
    try {
      return JSON.parse(result.stdout);
    } catch {
      throw new Error(`${label} did not return valid JSON: ${result.stderr || result.stdout}`);
    }
  };

  try {
    const { result: auditResult, report: auditReport } = await runAuditWithRetries({
      runAudit: () => {
        const result = runPnpm(['audit', '--audit-level', 'low', '--json']);
        return { result, report: parseJsonOutput(result, 'pnpm audit') };
      },
    });
    const advisories = extractRunnerAuditAdvisories(auditReport);

    const graphResult = runPnpm(['list', '--prod', '--recursive', '--json', '--depth', 'Infinity']);
    if (graphResult.status !== 0) {
      throw new Error(`pnpm production graph failed: ${graphResult.stderr || graphResult.stdout}`);
    }
    const roots = parseJsonOutput(graphResult, 'pnpm production graph');
    const contract = JSON.parse(
      await readFile(
        new URL('../config/runtime-dependency-reachability.json', import.meta.url),
        'utf8'
      )
    );
    const reachability = createRuntimeReachabilityIndex({ roots, contract });
    const dispositions = validateAuditDispositions({
      policy: JSON.parse(
        await readFile(new URL('../config/audit-dispositions.json', import.meta.url), 'utf8')
      ),
    });

    const outcome = decideAuditOutcome({
      advisories,
      reachability,
      dispositions,
      auditStatus: auditResult.status,
      auditDiagnostics: auditResult.stderr || auditResult.stdout,
    });
    for (const line of outcome.out) console.log(line);
    for (const line of outcome.err) console.error(line);
    process.exitCode = outcome.exitCode;

    const pin = await auditPinnedPnpm({
      version: readPinnedPnpmVersion(
        JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'))
      ),
      query: async version => {
        const { report } = await runAuditWithRetries({
          label: 'pnpm pin audit',
          describeFailure: answer => answer.error ?? null,
          runAudit: () => queryPnpmAdvisories(version),
        });
        return report.advisories;
      },
    });
    for (const line of pin.out) console.log(line);
    for (const line of pin.err) console.error(line);
    if (pin.exitCode !== 0) process.exitCode = pin.exitCode;
  } catch (error) {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
  }
}
