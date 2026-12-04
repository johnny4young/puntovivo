/**
 * Pure account-recovery constants, normalization and recovery-file helpers
 * shared between backend, desktop and web.
 */

// Crockford base32 without I, L, O or U so handwritten codes survive retyping.
export const RECOVERY_CODE_ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
export const RECOVERY_CODE_GROUPS = 4;
export const RECOVERY_CODE_GROUP_LENGTH = 5;
export const RECOVERY_CODE_CANONICAL_LENGTH = RECOVERY_CODE_GROUPS * RECOVERY_CODE_GROUP_LENGTH;
export const RECOVERY_CODE_BATCH_SIZE = 5;
export const RECOVERY_CODE_LOW_THRESHOLD = 1;
export const RECOVERY_CODE_FILE_MAX_BYTES = 64 * 1024;
export const EMERGENCY_RECOVERY_TTL_MINUTES = 15;

export interface AccountRecoveryPolicy {
  /** Opt-in Touch ID / Windows Hello recovery on Puntovivo Desktop (off by default). */
  allowOsAuth: boolean;
}

export const DEFAULT_ACCOUNT_RECOVERY_POLICY: Readonly<AccountRecoveryPolicy> = Object.freeze({
  allowOsAuth: false,
});

export function normalizeAccountRecoveryPolicy(raw: unknown): AccountRecoveryPolicy {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    return { ...DEFAULT_ACCOUNT_RECOVERY_POLICY };
  }
  const record = raw as Record<string, unknown>;
  return {
    allowOsAuth: record.allowOsAuth === true,
  };
}

export interface RecoveryGuardrailState {
  activeUserCount: number;
  activeAdminCount: number;
  hasConfirmedCode: boolean;
}

/**
 * True when a tenant would end up with staff next to a single active admin that holds no
 * confirmed recovery code. Counts describe the state after the change being checked.
 */
export function recoveryGuardrailBlocks(state: RecoveryGuardrailState): boolean {
  return state.activeUserCount > 1 && state.activeAdminCount === 1 && !state.hasConfirmedCode;
}

/**
 * Creating the first active staff account next to a lone admin. Counts describe the state
 * before the account exists; tenants that already have staff are not re-gated on creation.
 */
export function recoveryGuardrailBlocksFirstStaff(state: RecoveryGuardrailState): boolean {
  return (
    state.activeUserCount === 1 &&
    recoveryGuardrailBlocks({
      ...state,
      activeUserCount: state.activeUserCount + 1,
    })
  );
}

const CANONICAL_CODE_PATTERN = new RegExp(
  `^[${RECOVERY_CODE_ALPHABET}]{${RECOVERY_CODE_CANONICAL_LENGTH}}$`
);
// Matches 4 groups of 5 alphanumeric characters separated by hyphens on one line.
const HYPHEN_CODE_PATTERN = /\b([0-9A-Za-z]{5}(?:-[0-9A-Za-z]{5}){3})\b/g;
// Space/tab-separated 4x5 tokens on one line (requires at least one digit to reject 4-word prose).
const SPACED_CODE_PATTERN = /\b([0-9A-Za-z]{5}(?:[ \t]+[0-9A-Za-z]{5}){3})\b/g;
// Matches a standalone 20-character ungrouped token on a line.
const COMPACT_CODE_PATTERN = /(?:^|[ \t:.,;])([0-9A-Za-z]{20})(?=$|[ \t:.,;])/g;

/** Canonical form that is hashed and verified: separators dropped, look-alikes folded. */
export function normalizeRecoveryCode(input: string): string {
  return input
    .toUpperCase()
    .replace(/[^0-9A-Z]/g, '')
    .replace(/O/g, '0')
    .replace(/[IL]/g, '1');
}

/** Formats a canonical 20-character recovery code as XXXXX-XXXXX-XXXXX-XXXXX. */
export function formatRecoveryCode(input: string): string {
  const canonical = normalizeRecoveryCode(input);
  if (!CANONICAL_CODE_PATTERN.test(canonical)) return input.trim();
  const groups: string[] = [];
  for (
    let offset = 0;
    offset < RECOVERY_CODE_CANONICAL_LENGTH;
    offset += RECOVERY_CODE_GROUP_LENGTH
  ) {
    groups.push(canonical.slice(offset, offset + RECOVERY_CODE_GROUP_LENGTH));
  }
  return groups.join('-');
}

export function isValidRecoveryCode(input: string): boolean {
  return CANONICAL_CODE_PATTERN.test(normalizeRecoveryCode(input));
}

/**
 * Extracts unique, formatted recovery codes from a downloaded `.txt` file or
 * pasted text. Bounds scanned input size so malformed drops cannot stall UI.
 */
export function extractRecoveryCodesFromText(raw: string, maxCodes = 20): string[] {
  if (!raw) return [];
  const text =
    raw.length > RECOVERY_CODE_FILE_MAX_BYTES ? raw.slice(0, RECOVERY_CODE_FILE_MAX_BYTES) : raw;
  const seen = new Set<string>();
  const results: string[] = [];

  const collect = (candidate: string, requireDigit = false) => {
    if (results.length >= maxCodes) return;
    const normalized = normalizeRecoveryCode(candidate);
    if (!CANONICAL_CODE_PATTERN.test(normalized) || seen.has(normalized)) return;
    if (requireDigit && !/\d/.test(candidate)) return;
    seen.add(normalized);
    results.push(formatRecoveryCode(normalized));
  };

  for (const line of text.split(/\r?\n/)) {
    for (const match of line.matchAll(HYPHEN_CODE_PATTERN)) {
      if (match[1]) collect(match[1]);
    }
    for (const match of line.matchAll(COMPACT_CODE_PATTERN)) {
      if (match[1]) collect(match[1]);
    }
    for (const match of line.matchAll(SPACED_CODE_PATTERN)) {
      if (match[1]) collect(match[1], true);
    }
  }

  return results;
}

export interface RecoveryCodesFileArgs {
  heading: string;
  codes: readonly string[];
  email: string;
  date: string;
  note?: string;
}

/** Builds a plain-text UTF-8 backup sheet for saving or printing recovery codes. */
export function formatRecoveryCodesFile(args: RecoveryCodesFileArgs): string {
  const lines = [args.heading, ''];
  args.codes.forEach((code, index) => {
    lines.push(`${index + 1}. ${code}`);
  });
  lines.push('');
  if (args.note) {
    lines.push(args.note, '');
  }
  if (args.email) lines.push(args.email);
  lines.push(args.date);
  return `${lines.join('\n')}\n`;
}
