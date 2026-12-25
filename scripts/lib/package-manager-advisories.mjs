const BULK_ADVISORIES_URL = 'https://registry.npmjs.org/-/npm/v1/security/advisories/bulk';
const REQUEST_TIMEOUT_MS = 30_000;
// The registry answers `{}` for a clean version and also for a query it did not
// understand, so every run first asks about a release known to be vulnerable.
const CANARY_VERSION = '11.7.0';

export function readPinnedPnpmVersion(manifest) {
  const match = /^pnpm@(\d+\.\d+\.\d+)$/u.exec(manifest?.packageManager ?? '');
  if (!match) throw new Error('package.json must pin packageManager to an exact pnpm version');
  return match[1];
}

function parseAdvisories(body) {
  const unsupported = () => new Error('the registry returned an unsupported advisory report');
  if (!body || typeof body !== 'object' || Array.isArray(body)) throw unsupported();
  const keys = Object.keys(body);
  if (keys.length === 0) return [];
  if (keys.length !== 1 || !Array.isArray(body.pnpm) || body.pnpm.length === 0) throw unsupported();
  return body.pnpm.map(entry => {
    const id = /\/(GHSA(?:-[0-9a-z]{4}){3})$/u.exec(entry?.url ?? '')?.[1];
    const severity = ['info', 'low', 'moderate', 'high', 'critical'].find(
      level => level === entry?.severity
    );
    if (!id || !severity) throw unsupported();
    return { id, severity };
  });
}

/** Resolves to `{ report }`; a report with `error` is a failed attempt, never a clean answer. */
export async function queryPnpmAdvisories(version, { fetchImpl = fetch } = {}) {
  let response;
  let text;
  try {
    response = await fetchImpl(BULK_ADVISORIES_URL, {
      method: 'POST',
      redirect: 'manual',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ pnpm: [version] }),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    text = await response.text();
  } catch {
    return { report: { error: { retryable: true, summary: 'the registry could not be reached' } } };
  }
  if (response.status !== 200) {
    const retryable = response.status === 429 || response.status >= 500;
    return {
      report: { error: { retryable, summary: `the registry answered HTTP ${response.status}` } },
    };
  }
  let body;
  try {
    body = JSON.parse(text);
  } catch {
    throw new Error('the registry returned an advisory report that is not JSON');
  }
  return { report: { advisories: parseAdvisories(body) } };
}

/** @param {{version: string, query: (version: string) => Promise<Array<object>>}} args */
export async function auditPinnedPnpm({ version, query }) {
  if ((await query(CANARY_VERSION)).length === 0) {
    throw new Error(
      `The advisory registry reports nothing for pnpm ${CANARY_VERSION}, a known vulnerable release, so its answer proves nothing. The gate stays fail-closed.`
    );
  }
  const advisories = await query(version);
  if (advisories.length === 0) {
    return {
      exitCode: 0,
      out: [`No known vulnerabilities in the pinned pnpm ${version}.`],
      err: [],
    };
  }
  return {
    exitCode: 1,
    out: [],
    err: [
      ...advisories.map(
        ({ id, severity }) =>
          `[${severity}] pnpm@${version} ${id}: https://github.com/advisories/${id}`
      ),
      'Raise packageManager in package.json to a patched pnpm release.',
    ],
  };
}
