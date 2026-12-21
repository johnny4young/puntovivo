/**
 * Per-country issuer facts the fiscal hash and documents read from
 * `tenants.settings`, plus the secret fields that must never be frozen
 * into a persisted payload.
 *
 * @module services/fiscal/issuer-context
 */

import type { FiscalEnvironment } from './cufe.js';
import { readClFiscalSettings } from './packs/cl/settings.js';
import { validateNit } from './packs/co/nit.js';
import { readCoFiscalSettings } from './packs/co/settings.js';
import { readMxFiscalSettings } from './packs/mx/settings.js';

type TenantSettings = Record<string, unknown> | null | undefined;

/**
 * Issuer tax id for the country pack. Colombia hashes the NIT digits
 * without the verification digit; a missing or invalid NIT falls back.
 */
export function resolveFiscalIssuerTaxId(
  countryCode: string,
  settings: TenantSettings,
  fallback: string
): string {
  switch (countryCode.toUpperCase()) {
    case 'CO': {
      const nit = readCoFiscalSettings(settings).nit;
      if (!nit) return fallback;
      const parsed = validateNit(nit);
      return parsed.valid ? parsed.nit : fallback;
    }
    case 'MX':
      return readMxFiscalSettings(settings).rfc ?? fallback;
    case 'CL':
      return readClFiscalSettings(settings).rut ?? fallback;
    default:
      return fallback;
  }
}

/** DIAN TipoAmbiente: '1' production, '2' test. Other packs keep '2'. */
export function resolveFiscalHashEnvironment(
  countryCode: string,
  settings: TenantSettings
): FiscalEnvironment {
  if (countryCode.toUpperCase() !== 'CO') return '2';
  return readCoFiscalSettings(settings).environment === 'produccion' ? '1' : '2';
}

const FISCAL_SECRET_FIELDS: ReadonlyArray<readonly [country: string, field: string]> = [
  ['co', 'softwarePin'],
];

/**
 * Operational CO flags/counters that must be read live at emission time rather
 * than frozen when the sale intent was created (e.g., an admin declaring or
 * lifting a DIAN outage, or advancing the type 03 contingency consecutive).
 */
const FISCAL_LIVE_OPERATIONAL_FIELDS: ReadonlyArray<readonly [country: string, field: string]> = [
  ['co', 'dianOutageDeclared'],
  ['co', 'dianOutageStartedAt'],
  ['co', 'dianOutageRestoredAt'],
  ['co', 'contingencyResolutionNumber'],
  ['co', 'contingencyPrefix'],
  ['co', 'contingencyRangeFrom'],
  ['co', 'contingencyRangeTo'],
  ['co', 'contingencyCurrentNumber'],
  ['co', 'clockSkewThresholdSeconds'],
  ['co', 'lastClockSkewMs'],
  ['co', 'lastClockSkewMeasuredAt'],
];

/**
 * CO issuer profile groups, outside the document hash, read live when a frozen
 * payload predates them. A group is taken whole so two addresses never mix.
 */
const LIVE_CO_ISSUER_PROFILE_GROUPS: ReadonlyArray<readonly string[]> = [
  ['organizationType'],
  ['taxLevelCode', 'taxRegimeCode'],
  [
    'municipalityCode',
    'municipalityName',
    'departmentCode',
    'departmentName',
    'addressLine',
    'postalZone',
  ],
  ['merchantRegistration'],
  ['fiscalEmail'],
];

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/**
 * The part of `tenants.settings` an emission payload freezes: the DIAN
 * master flag and the country's fiscal branch, minus its secrets. Payment
 * credentials and every other namespace stay out of persisted payloads.
 */
export function freezeFiscalSettings(
  settings: Record<string, unknown>,
  countryCode: string
): Record<string, unknown> {
  const countryKey = countryCode.toLowerCase();
  const countrySettings = asRecord(settings.fiscal)?.[countryKey];
  const snapshot: Record<string, unknown> = {};
  if (settings.fiscal_dian_enabled !== undefined) {
    snapshot.fiscal_dian_enabled = settings.fiscal_dian_enabled;
  }
  if (settings.fiscalDianEnabled !== undefined) {
    snapshot.fiscalDianEnabled = settings.fiscalDianEnabled;
  }
  if (countrySettings !== undefined) {
    snapshot.fiscal = { [countryKey]: countrySettings };
  }
  return withoutFiscalSecrets(snapshot);
}

/** Copy of the settings blob without fiscal secrets, safe to persist. */
export function withoutFiscalSecrets(settings: Record<string, unknown>): Record<string, unknown> {
  const fiscal = asRecord(settings.fiscal);
  if (!fiscal) return settings;
  let nextFiscal: Record<string, unknown> | null = null;
  for (const [country, field] of FISCAL_SECRET_FIELDS) {
    const branch = asRecord(fiscal[country]);
    if (!branch || !(field in branch)) continue;
    const rest = { ...branch };
    delete rest[field];
    nextFiscal = { ...(nextFiscal ?? fiscal), [country]: rest };
  }
  return nextFiscal ? { ...settings, fiscal: nextFiscal } : settings;
}

/**
 * Re-attach to a frozen settings snapshot what emission reads live: the fiscal
 * secrets, plus any CO issuer profile group the snapshot never had.
 */
export function withLiveFiscalSecrets(
  frozen: Record<string, unknown> | undefined,
  live: TenantSettings
): Record<string, unknown> | undefined {
  const frozenFiscal = asRecord(frozen?.fiscal);
  const liveFiscal = asRecord(live?.fiscal);
  if (!frozen || !frozenFiscal || !liveFiscal) return frozen;
  let nextFiscal: Record<string, unknown> | null = null;
  for (const [country, field] of [...FISCAL_SECRET_FIELDS, ...FISCAL_LIVE_OPERATIONAL_FIELDS]) {
    const frozenBranch = asRecord((nextFiscal ?? frozenFiscal)[country]);
    const liveBranch = asRecord(liveFiscal[country]);
    if (!frozenBranch || !liveBranch) continue;
    if (field in liveBranch) {
      const liveValue = liveBranch[field];
      if (liveValue !== undefined) {
        nextFiscal = {
          ...(nextFiscal ?? frozenFiscal),
          [country]: { ...frozenBranch, [field]: liveValue },
        };
      }
    } else if (
      (field === 'lastClockSkewMs' || field === 'lastClockSkewMeasuredAt') &&
      field in frozenBranch
    ) {
      nextFiscal = {
        ...(nextFiscal ?? frozenFiscal),
        [country]: { ...frozenBranch, [field]: null },
      };
    }
  }
  const frozenCo = asRecord((nextFiscal ?? frozenFiscal).co);
  const liveCo = asRecord(liveFiscal.co);
  if (frozenCo && liveCo) {
    let coPatched: Record<string, unknown> | null = null;
    for (const group of LIVE_CO_ISSUER_PROFILE_GROUPS) {
      if (group.some(field => (frozenCo[field] ?? null) !== null)) continue;
      for (const field of group) {
        if (liveCo[field] === undefined) continue;
        coPatched = { ...(coPatched ?? frozenCo), [field]: liveCo[field] };
      }
    }
    if (coPatched) {
      nextFiscal = { ...(nextFiscal ?? frozenFiscal), co: coPatched };
    }
  }
  return nextFiscal ? { ...frozen, fiscal: nextFiscal } : frozen;
}
