const DEFAULT_SQLITE_BUSY_TIMEOUT_MS = 5000;

/** Busy timeout for harness connections that share the suite DB with the server. */
export function getSqliteBusyTimeoutMs(): number {
  const raw = process.env.PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS;
  if (!raw) {
    return DEFAULT_SQLITE_BUSY_TIMEOUT_MS;
  }
  const parsed = Number.parseInt(raw, 10);
  if (!Number.isInteger(parsed) || parsed < 0 || parsed > 60_000) {
    throw new Error('PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS must be an integer from 0 to 60000');
  }
  return parsed;
}
