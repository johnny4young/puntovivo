import { spawnSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';

import { formatGhFailure } from './github-cli-utils.mjs';

const FEEDS = [
  'https://releases.electronjs.org/releases.json',
  'https://releases.electronjs.org/schedule.json',
  'https://nodejs.org/dist/index.json',
];
const MARKER = '<!-- electron-freshness -->';
const TITLE = 'Actualizar Electron: la versión fijada necesita revisión';
const MAX_BEHIND_DAYS = 30;
const EOL_NOTICE_DAYS = 60;
const MAX_EXCEPTION_DAYS = 30;
const DAY_MS = 86_400_000;

function requireThat(condition, message) {
  if (!condition) throw new Error(message);
}

// Only exact stable versions parse; prereleases and ranges give null.
function parseVersion(value) {
  const match = /^v?(\d+)\.(\d+)\.(\d+)$/u.exec(value);
  return match && match.slice(1).map(Number);
}

const compare = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];

const stableNewestFirst = entries =>
  entries
    .map(entry => ({ ...entry, parsed: parseVersion(entry.version) }))
    .filter(entry => entry.parsed)
    .sort((a, b) => compare(b.parsed, a.parsed));

// Whole UTC days: feed dates carry no time, so milliseconds would shift the limits.
function dayOf(value, label) {
  const time = Date.parse(`${value}T00:00:00Z`);
  requireThat(
    Number.isFinite(time) && new Date(time).toISOString().startsWith(`${value}T`),
    `${label}: fecha inválida`
  );
  return time / DAY_MS;
}

// A frozen or partly unreadable feed would hide newer versions and read as up to date.
function requireUsableFeed(entries, maxDays, today, label) {
  requireThat(Array.isArray(entries) && entries.length > 0, `${label}: respuesta vacía`);
  requireThat(
    entries.every(entry => /^v?\d+\.\d+\.\d+(?:-[\w.-]+)?$/u.test(entry?.version)),
    `${label}: hay entradas sin una versión válida`
  );
  const newest = Math.max(...entries.map(entry => Date.parse(entry.date) / DAY_MS || 0));
  requireThat(Math.abs(today - newest) <= maxDays, `${label}: la lista no está vigente`);
}

export function activeExceptions(exceptions, today) {
  requireThat(Array.isArray(exceptions), 'Excepciones: formato inválido');
  return exceptions.filter(({ id, reason, expiresOn }) => {
    const daysLeft = dayOf(expiresOn, `Excepción ${id}`) - today;
    requireThat(reason?.trim?.().length >= 20, `Excepción ${id}: falta un motivo claro`);
    requireThat(daysLeft <= MAX_EXCEPTION_DAYS, `Excepción ${id}: vence en más de 30 días`);
    return daysLeft >= 0;
  });
}

export function evaluate({ pinned, releases, schedule, nodeIndex, exceptions, now }) {
  const today = Math.floor(now.getTime() / DAY_MS);
  requireUsableFeed(releases, 30, today, 'Versiones de Electron');
  requireUsableFeed(nodeIndex, 90, today, 'Versiones de Node');
  requireThat(Array.isArray(schedule), 'Calendario de Electron: respuesta inválida');

  const pin = parseVersion(pinned);
  requireThat(pin, `La versión fijada de Electron no es exacta: ${pinned}`);
  const major = pin[0];
  const knownNodes = new Set(nodeIndex.map(entry => entry.version));
  const line = stableNewestFirst(releases).filter(entry => entry.parsed[0] === major);
  for (const entry of line) {
    entry.day = dayOf(entry.date, `Electron ${entry.version}`);
    entry.nodeParsed = parseVersion(entry.node);
    requireThat(entry.nodeParsed, `Electron ${entry.version}: falta su versión de Node`);
    // An outdated Node index would close a real alert.
    requireThat(knownNodes.has(`v${entry.node}`), `Versiones de Node: falta la ${entry.node}`);
  }
  const current = line.find(entry => compare(entry.parsed, pin) === 0);
  requireThat(current, `Electron ${pinned} no aparece en la lista de versiones`);

  const nodeLine = stableNewestFirst(nodeIndex).filter(
    entry => entry.parsed[0] === current.nodeParsed[0]
  );
  requireThat(
    nodeLine.every(entry => typeof entry.security === 'boolean'),
    'Versiones de Node: falta la marca de seguridad'
  );
  const support = schedule.find(entry => entry?.version === `${major}.0.0`);
  requireThat(support, `Electron ${major} no aparece en el calendario`);
  const eolDay = dayOf(support.eolDate, `Fin de soporte de Electron ${major}`);

  const findings = [];
  const newer = line.filter(entry => compare(entry.parsed, pin) > 0);
  const [oldestNewer] = newer.toSorted((a, b) => a.day - b.day);
  if (oldestNewer && today - oldestNewer.day > MAX_BEHIND_DAYS) {
    findings.push({
      id: `behind:${pinned}`,
      text: `Hay versiones más nuevas de la línea ${major} desde el ${oldestNewer.date}.`,
    });
  }

  const safeNode = nodeLine.find(entry => entry.security);
  if (safeNode && compare(current.nodeParsed, safeNode.parsed) < 0) {
    const shipped = compare(line[0].nodeParsed, safeNode.parsed) >= 0;
    findings.push({
      id: `node-security:${pinned}:${safeNode.version}`,
      text:
        `Incluye Node ${current.node}, anterior a la versión de seguridad ${safeNode.version}.` +
        (shipped ? '' : ` Ninguna versión estable de la línea ${major} la incluye todavía.`),
    });
  }

  if (eolDay - today <= EOL_NOTICE_DAYS) {
    const next = stableNewestFirst(schedule).find(
      entry => entry.status === 'stable' && entry.parsed[0] > major
    );
    findings.push({
      id: `end-of-support:${pinned}`,
      text:
        `Fin de soporte de la línea ${major}: ${support.eolDate}. ` +
        (next ? `Evalúe la línea ${next.parsed[0]}.` : 'Aún no hay una línea estable más nueva.'),
    });
  }

  const accepted = activeExceptions(exceptions, today);
  for (const finding of findings) {
    finding.exception = accepted.find(entry => entry.id === finding.id);
  }
  return { pinned, node: current.node, latest: newer[0], findings };
}

// Dates instead of day counts, so an unchanged situation gives the same text every day.
export function render({ pinned, node, latest, findings }) {
  const lines = [MARKER, `Versión fijada: Electron ${pinned}, con Node ${node}.`];
  if (findings.length === 0) return [...lines, 'Al día: no hay nada pendiente.'].join('\n\n');
  for (const { id, text, exception } of findings) {
    const note = exception ? ` Aceptado hasta el ${exception.expiresOn}: ${exception.reason}` : '';
    lines.push(`- ${text} (\`${id}\`)${note}`);
  }
  if (latest) {
    lines.push(
      `Versión recomendada: Electron ${latest.version} (${latest.date}), con Node ${latest.node}.`
    );
  }
  lines.push('La actualización es manual y requiere probar los instaladores.');
  return lines.join('\n\n');
}

function syncIssue({ findings, body, repo, run }) {
  const api = (args, payload) => {
    const input = payload && JSON.stringify(payload);
    const result = run('gh', ['api', ...args], { encoding: 'utf8', input });
    requireThat(result.status === 0, formatGhFailure('GitHub', result));
    return JSON.parse(result.stdout);
  };
  const issues = `repos/${repo}/issues`;
  const query = 'state=open&creator=github-actions%5Bbot%5D&per_page=100';
  const pages = api([`${issues}?${query}`, '--paginate', '--slurp']);
  requireThat(Array.isArray(pages) && pages.every(Array.isArray), 'GitHub: listado inválido');
  // Anyone can paste the marker in a public repository, so the author must match too.
  const [issue] = pages
    .flat()
    .filter(
      entry =>
        !entry.pull_request &&
        entry.user?.login === 'github-actions[bot]' &&
        entry.body?.startsWith(MARKER)
    )
    .sort((a, b) => a.number - b.number);

  if (!issue) {
    if (findings.every(finding => finding.exception)) return;
    const payload = { title: TITLE, body, labels: ['dependencies'] };
    api([issues, '--method', 'POST', '--input', '-'], payload);
    return;
  }
  const state = findings.length > 0 ? 'open' : 'closed';
  if (state === 'open' && issue.title === TITLE && issue.body === body) return;
  api([`${issues}/${issue.number}`, '--method', 'PATCH', '--input', '-'], {
    title: TITLE,
    body,
    state,
  });
}

async function fetchJson(url, fetchImpl) {
  try {
    const response = await fetchImpl(url, { signal: AbortSignal.timeout(30_000) });
    requireThat(response.ok, `HTTP ${response.status}`);
    return await response.json();
  } catch (error) {
    throw new Error(`${url}: ${error.cause?.message ?? error.message}`, { cause: error });
  }
}

const readJson = url => JSON.parse(readFileSync(url, 'utf8'));

export async function main({
  pinned,
  policyUrl = new URL('../config/electron-freshness-policy.json', import.meta.url),
  fetchImpl = fetch,
  run = spawnSync,
  now = new Date(),
  publish = false,
  env = process.env,
  log = console.log,
} = {}) {
  let code = 0;
  let report = '';
  try {
    pinned ??= readJson(new URL('../apps/desktop/package.json', import.meta.url)).devDependencies
      .electron;
    const { exceptions } = readJson(policyUrl);
    const [releases, schedule, nodeIndex] = await Promise.all(
      FEEDS.map(url => fetchJson(url, fetchImpl))
    );
    const result = evaluate({ pinned, releases, schedule, nodeIndex, exceptions, now });
    report = render(result);
    if (publish) {
      syncIssue({ findings: result.findings, body: report, repo: env.GITHUB_REPOSITORY, run });
    }
  } catch (error) {
    code = 1;
    // Findings already computed stay visible when only the GitHub step fails.
    report = `No comprobado: ${error.message}\n\n${report}`.trim();
  }
  log(report);
  if (env.GITHUB_STEP_SUMMARY) appendFileSync(env.GITHUB_STEP_SUMMARY, `${report}\n`);
  return code;
}

if (import.meta.main) {
  process.exitCode = await main({ publish: process.argv.includes('--publish') });
}
