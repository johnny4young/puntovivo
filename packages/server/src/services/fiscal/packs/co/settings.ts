/**
 * Read/write of the Colombia fiscal config over the
 * `tenants.settings` JSON blob, plus a presence-only readiness probe.
 *
 * Namespace nuance (deliberate, non-obvious): Colombia is the LEGACY
 * fiscal pack. Its master kill-switch has always lived at the
 * top-level `tenants.settings.fiscal_dian_enabled` (read by the fiscal
 * orchestrator's emission gate AND by `setupReadiness`). The MX/CL
 * packs instead nest `enabled` under `fiscal.<country>.enabled`.
 * does NOT migrate CO to that nested flag (the rename is
 * 's job) — it keeps writing the legacy top-level flag so the
 * config card and the emission path never disagree. The CO-specific
 * issuer fields live under `tenants.settings.fiscal.co.*`, mirroring
 * where MX/CL keep theirs.
 *
 * Numbering resolutions live only in `fiscal_numbering_resolutions`; the
 * blob no longer carries a resolution, prefix or range, and keys left by
 * older builds are ignored on read and dropped on the next write.
 *
 * Real DIAN transmission, certificate and CUFE/CUDE validation stay
 * mock / gated; `validateCoEmissionConfig` is a presence check, never a
 * cryptographic one.
 *
 * @module services/fiscal/packs/co/settings
 */

import type { FiscalAdapterValidationIssue, FiscalAdapterValidationResult } from '../../adapter.js';
import {
  DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
  MAX_CLOCK_SKEW_THRESHOLD_SECONDS,
  MIN_CLOCK_SKEW_THRESHOLD_SECONDS,
} from '@puntovivo/shared/fiscal-clock-skew';
import { validateNit } from './nit.js';

/** `03` and `04` belong to invoices; `08` is the DIAN outage code of the POS document. */
export type DianContingencyTypeCode = '03' | '04' | '08';
export type DianContingencyCause = 'issuer_outage' | 'dian_outage';
/** DIAN Table 13.2.2 / Tipo de Organización Jurídica: `'1'` Jurídica, `'2'` Natural. */
export type DianOrganizationType = '1' | '2';

/** DIAN TaxLevelCode listName (Régimen fiscal): `'48'` Responsable IVA, `'49'` No responsable IVA. */
export type DianTaxRegimeCode = '48' | '49';

/** Official DIAN Table 13.2.6.1 fiscal responsibility codes allowed in `cbc:TaxLevelCode`. */
export const DIAN_TAX_LEVEL_CODES = ['O-13', 'O-15', 'O-23', 'O-47', 'R-99-PN'] as const;

/** Canonical `O-13;O-15` form, or null when any code is outside the DIAN list. */
export function normalizeDianTaxLevelCode(value: string): string | null {
  const parts = [...new Set(value.split(';').map(part => part.trim()))].filter(Boolean);
  const known = parts.every(part => (DIAN_TAX_LEVEL_CODES as readonly string[]).includes(part));
  return parts.length > 0 && known ? parts.join(';') : null;
}

/**
 * Resolved Colombia fiscal config. `enabled` mirrors the legacy
 * top-level `fiscal_dian_enabled` flag; the issuer fields come from
 * `tenants.settings.fiscal.co.*`. Every field carries an explicit
 * default so callers read without nested null-checks. `null` on a
 * string/number field means "not captured yet".
 */
export interface CoFiscalSettings {
  /** DIAN electronic-invoicing master switch (legacy `fiscal_dian_enabled`). */
  enabled: boolean;
  /** Issuer NIT (9-10 digits, optional verification digit). `null` until captured. */
  nit: string | null;
  /**
   * DIAN environment. `habilitacion` = the DIAN test/enablement set
   * (hash TipoAmbiente `2`); `produccion` = live (TipoAmbiente `1`).
   */
  environment: 'habilitacion' | 'produccion';
  /** Software identifier registered with DIAN. `null` until captured. */
  softwareId: string | null;
  /**
   * Software PIN registered with DIAN; the CUDE security code. Restricted
   * value: never return it to a client. `null` until captured.
   */
  softwarePin: string | null;
  /** Admin-declared DIAN service outage; routes emissions to contingency. */
  dianOutageDeclared: boolean;
  /** ISO timestamp recorded when an admin declares a DIAN outage. */
  dianOutageStartedAt: string | null;
  /** ISO timestamp recorded when DIAN service is declared restored (48h clock). */
  dianOutageRestoredAt: string | null;
  /** Optional DIAN resolution number authorized for contingency type 03. */
  contingencyResolutionNumber: string | null;
  /** Optional prefix for contingency type 03 numbering range. */
  contingencyPrefix: string | null;
  /** Optional start consecutive for contingency type 03 numbering range. */
  contingencyRangeFrom: number | null;
  /** Optional end consecutive for contingency type 03 numbering range. */
  contingencyRangeTo: number | null;
  /** Last issued consecutive within the contingency type 03 numbering range. */
  contingencyCurrentNumber: number | null;
  /** DIAN AdditionalAccountID: `'1'` Persona Jurídica, `'2'` Persona Natural. */
  organizationType: DianOrganizationType | null;
  /** DIAN TaxLevelCode (e.g. `'O-47'`, `'R-99-PN'`, semicolon-separated). */
  taxLevelCode: string | null;
  /** DIAN TaxLevelCode listName: `'48'` IVA responsable, `'49'` No responsable. */
  taxRegimeCode: DianTaxRegimeCode | null;
  /** 5-digit DANE municipality code (e.g. `'11001'` Bogotá). */
  municipalityCode: string | null;
  /** Municipality name (e.g. `'Bogotá, D.C.'`). */
  municipalityName: string | null;
  /** 2-digit DANE department code (e.g. `'11'`). */
  departmentCode: string | null;
  /** Department name (e.g. `'Bogotá'`). */
  departmentName: string | null;
  /** Issuer physical/fiscal street address line. */
  addressLine: string | null;
  /** Optional 6-digit Colombian postal zone. */
  postalZone: string | null;
  /** Commercial registration (Matrícula mercantil) for `PartyLegalEntity`. */
  merchantRegistration: string | null;
  /** Issuer fiscal contact email. */
  fiscalEmail: string | null;
  /** Maximum allowed local-vs-DIAN clock skew in seconds before blocking signing. */
  clockSkewThresholdSeconds: number;
  /** Server-measured local minus DIAN time in milliseconds (`null` until measured). */
  lastClockSkewMs: number | null;
  /** ISO timestamp when `lastClockSkewMs` was last measured (`null` until measured). */
  lastClockSkewMeasuredAt: string | null;
}

const DEFAULT_CO_SETTINGS: CoFiscalSettings = {
  enabled: false,
  nit: null,
  environment: 'habilitacion',
  softwareId: null,
  softwarePin: null,
  dianOutageDeclared: false,
  dianOutageStartedAt: null,
  dianOutageRestoredAt: null,
  contingencyResolutionNumber: null,
  contingencyPrefix: null,
  contingencyRangeFrom: null,
  contingencyRangeTo: null,
  contingencyCurrentNumber: null,
  organizationType: null,
  taxLevelCode: null,
  taxRegimeCode: null,
  municipalityCode: null,
  municipalityName: null,
  departmentCode: null,
  departmentName: null,
  addressLine: null,
  postalZone: null,
  merchantRegistration: null,
  fiscalEmail: null,
  clockSkewThresholdSeconds: DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
  lastClockSkewMs: null,
  lastClockSkewMeasuredAt: null,
};

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readString(value: unknown): string | null {
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
}

function readPositiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : null;
}

function readFiniteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function readClockSkewThresholdSeconds(value: unknown): number {
  return typeof value === 'number' &&
    Number.isInteger(value) &&
    value >= MIN_CLOCK_SKEW_THRESHOLD_SECONDS &&
    value <= MAX_CLOCK_SKEW_THRESHOLD_SECONDS
    ? value
    : DEFAULT_CO_SETTINGS.clockSkewThresholdSeconds;
}

/** Blob keys from builds that stored numbering outside the resolutions table. */
const RETIRED_NUMBERING_KEYS = ['dianResolutionNumber', 'prefix', 'rangeFrom', 'rangeTo'] as const;

/**
 * Read the Colombia fiscal config from a `tenants.settings` blob.
 * Tolerates `null` / `undefined` / malformed shapes and returns the
 * defaults — never throws. `enabled` reads the top-level legacy flag;
 * issuer fields read the `fiscal.co` branch.
 */
export function readCoFiscalSettings(
  tenantSettings: Record<string, unknown> | null | undefined
): CoFiscalSettings {
  if (!isPlainRecord(tenantSettings)) return { ...DEFAULT_CO_SETTINGS };

  const enabled = tenantSettings.fiscal_dian_enabled === true;

  const fiscal = tenantSettings.fiscal;
  const co = isPlainRecord(fiscal) && isPlainRecord(fiscal.co) ? fiscal.co : null;
  if (!co) {
    return { ...DEFAULT_CO_SETTINGS, enabled };
  }

  const environment = co.environment === 'produccion' ? 'produccion' : 'habilitacion';

  return {
    enabled,
    nit: readString(co.nit),
    environment,
    softwareId: readString(co.softwareId),
    softwarePin: readString(co.softwarePin),
    dianOutageDeclared: co.dianOutageDeclared === true,
    dianOutageStartedAt: readString(co.dianOutageStartedAt),
    dianOutageRestoredAt: readString(co.dianOutageRestoredAt),
    contingencyResolutionNumber: readString(co.contingencyResolutionNumber),
    contingencyPrefix: readString(co.contingencyPrefix),
    contingencyRangeFrom: readPositiveInt(co.contingencyRangeFrom),
    contingencyRangeTo: readPositiveInt(co.contingencyRangeTo),
    contingencyCurrentNumber: readPositiveInt(co.contingencyCurrentNumber),
    organizationType:
      co.organizationType === '1' || co.organizationType === '2' ? co.organizationType : null,
    taxLevelCode: readString(co.taxLevelCode),
    taxRegimeCode: co.taxRegimeCode === '48' || co.taxRegimeCode === '49' ? co.taxRegimeCode : null,
    municipalityCode: readString(co.municipalityCode),
    municipalityName: readString(co.municipalityName),
    departmentCode: readString(co.departmentCode),
    departmentName: readString(co.departmentName),
    addressLine: readString(co.addressLine),
    postalZone: readString(co.postalZone),
    merchantRegistration: readString(co.merchantRegistration),
    fiscalEmail: readString(co.fiscalEmail),
    clockSkewThresholdSeconds: readClockSkewThresholdSeconds(co.clockSkewThresholdSeconds),
    lastClockSkewMs: readFiniteNumber(co.lastClockSkewMs),
    lastClockSkewMeasuredAt: readString(co.lastClockSkewMeasuredAt),
  };
}

/** Client-safe view: the software PIN is reduced to a presence flag. */
export type CoFiscalSettingsView = Omit<CoFiscalSettings, 'softwarePin'> & {
  softwarePinConfigured: boolean;
};

export function toCoFiscalSettingsView(settings: CoFiscalSettings): CoFiscalSettingsView {
  const { softwarePin, ...rest } = settings;
  return { ...rest, softwarePinConfigured: softwarePin !== null };
}

/**
 * Partial patch the caller can pass to the merge helper. Only keys
 * present here are written; absent keys preserve the prior value. The
 * `enabled` key is handled specially by the merge (top-level flag).
 */
export type CoFiscalSettingsPatch = Partial<CoFiscalSettings>;

/**
 * Immutable merge: returns a new `tenants.settings` blob with the
 * legacy `fiscal_dian_enabled` flag and the `fiscal.co` branch updated
 * per the patch. Preserves every other namespace (fiscal.mx, fiscal.cl,
 * ai, modules, locale, ...) untouched.
 */
export function mergeCoFiscalSettingsIntoTenantSettings(
  existing: Record<string, unknown> | null | undefined,
  patch: CoFiscalSettingsPatch
): Record<string, unknown> {
  const base = isPlainRecord(existing) ? { ...existing } : {};

  // Legacy top-level master flag (kept in lockstep with the card toggle
  // so the emission gate and readiness never diverge).
  if (patch.enabled !== undefined) {
    base.fiscal_dian_enabled = patch.enabled;
  }

  const fiscalBranch = isPlainRecord(base.fiscal) ? { ...base.fiscal } : {};
  const coBranch = isPlainRecord(fiscalBranch.co) ? { ...fiscalBranch.co } : {};

  for (const key of RETIRED_NUMBERING_KEYS) delete coBranch[key];
  if (patch.nit !== undefined) coBranch.nit = patch.nit;
  if (patch.environment !== undefined) coBranch.environment = patch.environment;
  if (patch.softwareId !== undefined) coBranch.softwareId = patch.softwareId;
  if (patch.softwarePin !== undefined) coBranch.softwarePin = patch.softwarePin;
  if (patch.dianOutageDeclared !== undefined) {
    coBranch.dianOutageDeclared = patch.dianOutageDeclared;
  }
  if (patch.dianOutageStartedAt !== undefined) {
    coBranch.dianOutageStartedAt = patch.dianOutageStartedAt;
  }
  if (patch.dianOutageRestoredAt !== undefined) {
    coBranch.dianOutageRestoredAt = patch.dianOutageRestoredAt;
  }
  if (patch.contingencyResolutionNumber !== undefined) {
    coBranch.contingencyResolutionNumber = patch.contingencyResolutionNumber;
  }
  if (patch.contingencyPrefix !== undefined) {
    coBranch.contingencyPrefix = patch.contingencyPrefix;
  }
  if (patch.contingencyRangeFrom !== undefined) {
    coBranch.contingencyRangeFrom = patch.contingencyRangeFrom;
  }
  if (patch.contingencyRangeTo !== undefined) {
    coBranch.contingencyRangeTo = patch.contingencyRangeTo;
  }
  if (patch.contingencyCurrentNumber !== undefined) {
    coBranch.contingencyCurrentNumber = patch.contingencyCurrentNumber;
  }
  if (patch.organizationType !== undefined) coBranch.organizationType = patch.organizationType;
  if (patch.taxLevelCode !== undefined) coBranch.taxLevelCode = patch.taxLevelCode;
  if (patch.taxRegimeCode !== undefined) coBranch.taxRegimeCode = patch.taxRegimeCode;
  if (patch.municipalityCode !== undefined) coBranch.municipalityCode = patch.municipalityCode;
  if (patch.municipalityName !== undefined) coBranch.municipalityName = patch.municipalityName;
  if (patch.departmentCode !== undefined) coBranch.departmentCode = patch.departmentCode;
  if (patch.departmentName !== undefined) coBranch.departmentName = patch.departmentName;
  if (patch.addressLine !== undefined) coBranch.addressLine = patch.addressLine;
  if (patch.postalZone !== undefined) coBranch.postalZone = patch.postalZone;
  if (patch.merchantRegistration !== undefined) {
    coBranch.merchantRegistration = patch.merchantRegistration;
  }
  if (patch.fiscalEmail !== undefined) coBranch.fiscalEmail = patch.fiscalEmail;
  if (patch.clockSkewThresholdSeconds !== undefined) {
    coBranch.clockSkewThresholdSeconds = patch.clockSkewThresholdSeconds;
  }
  if (patch.lastClockSkewMs !== undefined) coBranch.lastClockSkewMs = patch.lastClockSkewMs;
  if (patch.lastClockSkewMeasuredAt !== undefined) {
    coBranch.lastClockSkewMeasuredAt = patch.lastClockSkewMeasuredAt;
  }

  base.fiscal = { ...fiscalBranch, co: coBranch };
  return base;
}

/**
 * What emission itself needs: a valid issuer NIT (hashed as NitOFE) and
 * the DIAN software ID + PIN (the CUDE security code). Missing either
 * blocks the intent instead of minting an identifier DIAN cannot verify.
 */
export function validateCoEmissionConfig(
  settings: CoFiscalSettings
): FiscalAdapterValidationResult {
  const issues: FiscalAdapterValidationIssue[] = [];
  if (!settings.nit || !validateNit(settings.nit).valid) {
    issues.push({
      code: 'MISSING_NIT',
      message: 'Issuer NIT is missing or invalid',
      field: 'fiscal.co.nit',
    });
  }
  const software = missingSoftwareIssue(settings);
  if (software) issues.push(software);

  // Production emission requires mandatory DIAN issuer UBL groups (Anexo Técnico FE 1.9).
  if (settings.environment === 'produccion') {
    if (!settings.organizationType) {
      issues.push({
        code: 'MISSING_ORGANIZATION_TYPE',
        message: 'Issuer person type (AdditionalAccountID: 1 Jurídica or 2 Natural) is required',
        field: 'fiscal.co.organizationType',
      });
    }
    if (
      !settings.taxLevelCode ||
      !normalizeDianTaxLevelCode(settings.taxLevelCode) ||
      !settings.taxRegimeCode
    ) {
      issues.push({
        code: 'MISSING_TAX_LEVEL_CODE',
        message:
          'Issuer DIAN tax responsibilities (TaxLevelCode) and VAT regime (48/49) are required',
        field: settings.taxLevelCode ? 'fiscal.co.taxRegimeCode' : 'fiscal.co.taxLevelCode',
      });
    }
    const validDaneMunicipality =
      settings.municipalityCode !== null && /^\d{5}$/u.test(settings.municipalityCode);
    const validDaneDepartment =
      settings.departmentCode !== null && /^\d{2}$/u.test(settings.departmentCode);
    const daneConsistent =
      validDaneMunicipality &&
      validDaneDepartment &&
      settings.municipalityCode!.startsWith(settings.departmentCode!);
    if (
      !daneConsistent ||
      !settings.municipalityName ||
      !settings.departmentName ||
      !settings.addressLine
    ) {
      issues.push({
        code: 'MISSING_ISSUER_ADDRESS',
        message:
          'Issuer fiscal address with consistent DANE municipality/department codes and names is required',
        field: 'fiscal.co.municipalityCode',
      });
    }
  }
  return { ok: issues.length === 0, issues };
}

/**
 * The whole issuer profile DIAN reads, whatever the environment. Emission in
 * habilitación tolerates a partial one, but nobody is ready with it.
 */
export function validateCoIssuerProfile(settings: CoFiscalSettings): FiscalAdapterValidationResult {
  return validateCoEmissionConfig({ ...settings, environment: 'produccion' });
}

function missingSoftwareIssue(settings: CoFiscalSettings): FiscalAdapterValidationIssue | null {
  if (settings.softwareId && settings.softwarePin) return null;
  return {
    code: 'MISSING_SOFTWARE',
    message: 'DIAN software ID or PIN is missing',
    field: settings.softwareId ? 'fiscal.co.softwarePin' : 'fiscal.co.softwareId',
  };
}
