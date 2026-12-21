/**
 * Router administrativo de `fiscal.settings.*`.
 *
 * Tres procedures:
 *
 * - `getByCountry({ countryCode })` — devuelve la lectura
 *   normalizada del namespace `tenants.settings.fiscal.<country>`
 *   más el resultado de `validateConfig` del adapter activo. La
 *   shape del campo de settings depende del país: para MX trae
 *   `{ enabled, rfc, regimenFiscalCode, lugarExpedicion,
 *   environment }`; para CL trae `{ enabled, rut, giroCode,
 *   comunaCode, casaMatriz, environment }`; para CO trae
 *   `{ enabled, nit, dianResolutionNumber, prefix, rangeFrom,
 *   rangeTo, environment }` con readiness de presencia.
 * - `updateMx(...)` — patch parcial sobre
 *   `tenants.settings.fiscal.mx`. Valida RFC + régimen contra el
 *   catálogo SAT.
 * - `updateCl(...)` — patch parcial sobre
 *   `tenants.settings.fiscal.cl`. Valida RUT (algoritmo SII) +
 *   giro contra catálogo CIIU.cl.
 *
 * Los updates re-corren su readiness post-write para que la respuesta
 * lleve el estado fresco — la card del frontend evita un round-trip
 * extra.
 *
 * Multi-tenant: las procedures usan `adminProcedure` y
 * scopean por `ctx.tenantId`. Cero queries que escapen el scope.
 *
 * @module trpc/routers/fiscal-settings
 */

import { eq } from 'drizzle-orm';
import { router } from '../init.js';
import { adminProcedure } from '../middleware/roles.js';
import { tenants } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { getFiscalAdapter } from '../../services/fiscal/registry.js';
import { restoreContingencyDocuments } from '../../services/fiscal/contingency-restoration.js';
import {
  rearmClockSkewBlockedIntents,
  rearmConfigurationBlockedIntents,
} from '../../services/fiscal/orchestrator.js';
import { findRegimenFiscal } from '../../services/fiscal/packs/mx/catalogs/index.js';
import { validateRfc } from '../../services/fiscal/packs/mx/rfc.js';
import { validateNit } from '../../services/fiscal/packs/co/nit.js';
import {
  buildMxFiscalSettingsPatch,
  mergeMxFiscalSettingsIntoTenantSettings,
  readMxFiscalSettings,
  type MxFiscalSettings,
} from '../../services/fiscal/packs/mx/settings.js';
import { findGiroComercial } from '../../services/fiscal/packs/cl/catalogs/index.js';
import { validateRut } from '../../services/fiscal/packs/cl/rut.js';
import {
  buildClFiscalSettingsPatch,
  mergeClFiscalSettingsIntoTenantSettings,
  readClFiscalSettings,
  type ClFiscalSettings,
} from '../../services/fiscal/packs/cl/settings.js';
import { peekActiveCaf } from '../../services/fiscal/packs/cl/caf-allocator.js';
import {
  normalizeDianTaxLevelCode,
  mergeCoFiscalSettingsIntoTenantSettings,
  readCoFiscalSettings,
  toCoFiscalSettingsView,
  validateCoEmissionConfig,
  validateCoIssuerProfile,
  type CoFiscalSettingsPatch,
} from '../../services/fiscal/packs/co/settings.js';
import {
  DEFAULT_CLOCK_SKEW_WARN_SECONDS,
  evaluateFiscalClockSkew,
  recordCoClockSkewMeasurement,
} from '../../services/fiscal/packs/co/clock-skew.js';
import {
  DIAN_SOAP_ENDPOINTS,
  probeDianServerClock,
} from '../../services/fiscal/packs/co/dian-soap-client.js';
import { resolveTenantLocale } from '../../services/tenant-locale.js';
import { getDefaultFiscalWorker } from '../../services/fiscal/fiscal-worker.js';
import { assertContingencyRangeFree } from '../../services/fiscal/numbering/ranges.js';
import {
  getActiveCafInput,
  getFiscalSettingsInput,
  updateClFiscalSettingsInput,
  updateCoFiscalSettingsInput,
  updateMxFiscalSettingsInput,
} from '../schemas/fiscalSettings.js';
import type { DatabaseInstance } from '../../db/index.js';

/**
 * Lee `tenants.settings` como un blob plano (record). Centralizado
 * acá para evitar que cada procedure repita el cast.
 */
async function readTenantSettings(
  db: DatabaseInstance,
  tenantId: string
): Promise<Record<string, unknown>> {
  const row = await db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  return (row?.settings ?? {}) as Record<string, unknown>;
}

const CONTINGENCY_RANGE_FIELDS = [
  'contingencyResolutionNumber',
  'contingencyPrefix',
  'contingencyRangeFrom',
  'contingencyRangeTo',
] as const;

export const fiscalSettingsRouter = router({
  /**
   * Lectura por país. La shape del campo `settings` cambia según
   * `countryCode` — discriminada por la propia constante para que
   * el frontend pueda hacer narrowing.
   */
  getByCountry: adminProcedure.input(getFiscalSettingsInput).query(async ({ ctx, input }) => {
    const tenantSettings = await readTenantSettings(ctx.db, ctx.tenantId);
    const adapter = getFiscalAdapter(input.countryCode);
    const validation = await adapter.validateConfig({
      tenantId: ctx.tenantId,
      countryCode: input.countryCode,
      settings: tenantSettings,
    });

    if (input.countryCode === 'MX') {
      const mx = readMxFiscalSettings(tenantSettings);
      return {
        countryCode: 'MX' as const,
        settings: mx,
        validation,
        providerId: adapter.providerId,
        maturity: adapter.maturity,
      };
    }

    if (input.countryCode === 'CL') {
      // desempaca settings CL del namespace
      // `tenants.settings.fiscal.cl.*` para que el frontend
      // hidrate el form sin un segundo round-trip.
      const cl = readClFiscalSettings(tenantSettings);
      return {
        countryCode: 'CL' as const,
        settings: cl,
        validation,
        providerId: adapter.providerId,
        maturity: adapter.maturity,
      };
    }

    // CO: the card validates the issuer data emission needs. Numbering ranges
    // live in their own table and are reported by setupReadiness.
    const co = readCoFiscalSettings(tenantSettings);
    return {
      countryCode: 'CO' as const,
      settings: toCoFiscalSettingsView(co),
      validation: validateCoIssuerProfile(co),
      providerId: adapter.providerId,
      maturity: adapter.maturity,
    };
  }),

  /**
   * Patch parcial sobre `tenants.settings.fiscal.mx`. Sólo persiste
   * los campos que el caller especifica; el resto del blob se
   * preserva. RFC y régimen se validan server-side antes del write
   * para no dejar configs inválidas persistidas.
   */
  updateMx: adminProcedure.input(updateMxFiscalSettingsInput).mutation(async ({ ctx, input }) => {
    // Validación de RFC: si vino en el patch y NO es null, debe
    // pasar el validador SAT. `null` significa "borrar" y se
    // permite (el operador puede limpiar el campo).
    if (input.rfc !== undefined && input.rfc !== null) {
      const result = validateRfc(input.rfc);
      if (!result.ok) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'FISCAL_RFC_INVALID',
          message: result.message,
          details: { code: result.code, field: 'fiscal.mx.rfc' },
        });
      }
    }

    // Validación de régimen: si vino en el patch y NO es null,
    // debe existir en el catálogo SAT del pack.
    if (
      input.regimenFiscalCode !== undefined &&
      input.regimenFiscalCode !== null &&
      !findRegimenFiscal(input.regimenFiscalCode)
    ) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'FISCAL_REGIMEN_INVALID',
        message: `El régimen fiscal ${input.regimenFiscalCode} no existe en el catálogo SAT.`,
        details: { code: input.regimenFiscalCode, field: 'fiscal.mx.regimenFiscalCode' },
      });
    }

    // Persistencia: lee el blob actual, aplica el patch en la
    // rama fiscal.mx, y reescribe el blob completo (Drizzle no
    // tiene JSON_PATCH nativo en SQLite). El merge es inmutable
    // y respeta otras ramas (fiscal.co, fiscal.cl, ai, etc.).
    const tenantSettings = await readTenantSettings(ctx.db, ctx.tenantId);
    const partial: Partial<MxFiscalSettings> = {};
    if (input.enabled !== undefined) partial.enabled = input.enabled;
    if (input.rfc !== undefined) {
      partial.rfc =
        input.rfc === null
          ? null
          : validateRfc(input.rfc).ok && input.rfc
            ? // Normalizamos a uppercase antes de persistir — el
              // validador ya hizo trim + uppercase en la check.
              (validateRfc(input.rfc) as { normalized: string }).normalized
            : input.rfc;
    }
    if (input.regimenFiscalCode !== undefined) {
      partial.regimenFiscalCode = input.regimenFiscalCode;
    }
    if (input.lugarExpedicion !== undefined) {
      partial.lugarExpedicion = input.lugarExpedicion;
    }
    if (input.environment !== undefined) {
      partial.environment = input.environment;
    }

    const patch = buildMxFiscalSettingsPatch(partial);
    const beforeMx = readMxFiscalSettings(tenantSettings);
    const nextSettings = mergeMxFiscalSettingsIntoTenantSettings(tenantSettings, patch);
    const afterMx = readMxFiscalSettings(nextSettings);

    ctx.db.transaction(tx => {
      tx.update(tenants)
        .set({ settings: nextSettings, updatedAt: new Date().toISOString() })
        .where(eq(tenants.id, ctx.tenantId))
        .run();
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user!.id,
        action: 'fiscal.settings.update',
        resourceType: 'tenant',
        resourceId: ctx.tenantId,
        before: { countryCode: 'MX', ...beforeMx },
        after: { countryCode: 'MX', ...afterMx },
      });
    });

    // Re-correr validateConfig contra el blob recién persistido
    // para que la respuesta lleve el readiness fresco — la card
    // del frontend usa esto para pintar el badge sin segundo
    // round-trip.
    const adapter = getFiscalAdapter('MX');
    const validation = await adapter.validateConfig({
      tenantId: ctx.tenantId,
      countryCode: 'MX',
      settings: nextSettings,
    });

    return {
      ok: true as const,
      settings: readMxFiscalSettings(nextSettings),
      validation,
    };
  }),

  /**
   * Patch parcial sobre `tenants.settings.fiscal.cl`.
   * Espejo de `updateMx`: valida server-side el RUT (algoritmo
   * SII) + el giro contra el catálogo CIIU.cl, persiste, y
   * re-corre `validateConfig` para que la respuesta lleve el
   * readiness fresco.
   */
  updateCl: adminProcedure.input(updateClFiscalSettingsInput).mutation(async ({ ctx, input }) => {
    // Validación de RUT: si vino en el patch y NO es null, debe
    // pasar el validador SII. `null` significa "borrar" y se
    // permite (el operador puede limpiar el campo).
    if (input.rut !== undefined && input.rut !== null) {
      const result = validateRut(input.rut);
      if (!result.ok) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'FISCAL_RUT_INVALID',
          message: result.message,
          details: { code: result.code, field: 'fiscal.cl.rut' },
        });
      }
    }

    // Validación de giro: si vino en el patch y NO es null, debe
    // existir en el catálogo CIIU.cl curado. Reusamos el code
    // FISCAL_REGIMEN_INVALID porque cubre semánticamente "el
    // catálogo rechazó el código de actividad económica del
    // emisor" (mismo concepto que régimen en MX).
    if (
      input.giroCode !== undefined &&
      input.giroCode !== null &&
      !findGiroComercial(input.giroCode)
    ) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'FISCAL_REGIMEN_INVALID',
        message: `El giro ${input.giroCode} no existe en el catálogo CIIU.cl.`,
        details: { code: input.giroCode, field: 'fiscal.cl.giroCode' },
      });
    }

    // Persistencia: lee el blob actual, aplica el patch en la
    // rama fiscal.cl, y reescribe el blob completo (preserva
    // fiscal.mx, fiscal_dian_enabled, ai, etc.).
    const tenantSettings = await readTenantSettings(ctx.db, ctx.tenantId);
    const partial: Partial<ClFiscalSettings> = {};
    if (input.enabled !== undefined) partial.enabled = input.enabled;
    if (input.rut !== undefined) {
      partial.rut =
        input.rut === null ? null : (validateRut(input.rut) as { normalized: string }).normalized;
    }
    if (input.giroCode !== undefined) partial.giroCode = input.giroCode;
    if (input.comunaCode !== undefined) partial.comunaCode = input.comunaCode;
    if (input.casaMatriz !== undefined) {
      partial.casaMatriz = input.casaMatriz === null ? null : input.casaMatriz.trim();
    }
    if (input.environment !== undefined) {
      partial.environment = input.environment;
    }

    const patch = buildClFiscalSettingsPatch(partial);
    const beforeCl = readClFiscalSettings(tenantSettings);
    const nextSettings = mergeClFiscalSettingsIntoTenantSettings(tenantSettings, patch);
    const afterCl = readClFiscalSettings(nextSettings);

    ctx.db.transaction(tx => {
      tx.update(tenants)
        .set({ settings: nextSettings, updatedAt: new Date().toISOString() })
        .where(eq(tenants.id, ctx.tenantId))
        .run();
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user!.id,
        action: 'fiscal.settings.update',
        resourceType: 'tenant',
        resourceId: ctx.tenantId,
        before: { countryCode: 'CL', ...beforeCl },
        after: { countryCode: 'CL', ...afterCl },
      });
    });

    // Re-corre validateConfig contra el blob recién persistido.
    const adapter = getFiscalAdapter('CL');
    const validation = await adapter.validateConfig({
      tenantId: ctx.tenantId,
      countryCode: 'CL',
      settings: nextSettings,
    });

    return {
      ok: true as const,
      settings: readClFiscalSettings(nextSettings),
      validation,
    };
  }),

  /**
   * Patch parcial sobre la config fiscal de Colombia. El
   * switch maestro `enabled` se persiste en el flag legacy
   * `tenants.settings.fiscal_dian_enabled` (leído por el orchestrator
   * de emisión + readiness); los campos del emisor van a
   * `tenants.settings.fiscal.co.*`. Valida el NIT antes de escribir y
   * devuelve un readiness de presencia fresco (sin firma criptográfica ni
   * transmisión real).
   */
  updateCo: adminProcedure.input(updateCoFiscalSettingsInput).mutation(async ({ ctx, input }) => {
    // A-33 — NIT: valida el DÍGITO DE VERIFICACIÓN DIAN, no solo el
    // formato. Antes un NIT con formato correcto pero DV equivocado
    // (900373115-9) se guardaba y reventaba recién al emitir. `null`
    // = borrar (permitido); `undefined` = no tocar.
    if (input.nit !== undefined && input.nit !== null) {
      const result = validateNit(input.nit);
      if (!result.valid) {
        const message =
          result.reason === 'dv_mismatch'
            ? `El dígito de verificación del NIT es incorrecto. Para ${result.nit} el DV correcto es ${result.verificationDigit}.`
            : `El NIT ${input.nit} no tiene un formato válido (9-10 dígitos con dígito de verificación opcional).`;
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'FISCAL_NIT_INVALID',
          message,
          details: { field: 'fiscal.co.nit' },
        });
      }
    }

    if (
      input.taxLevelCode !== undefined &&
      input.taxLevelCode !== null &&
      !normalizeDianTaxLevelCode(input.taxLevelCode)
    ) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'FISCAL_REGIMEN_INVALID',
        message: `El código de responsabilidad fiscal DIAN ${input.taxLevelCode} no es válido (use O-13, O-15, O-23, O-47 o R-99-PN).`,
        details: { field: 'fiscal.co.taxLevelCode' },
      });
    }

    // Persistencia: lee el blob actual, aplica el patch en la rama
    // fiscal.co + el flag legacy, y reescribe el blob completo
    // (preserva fiscal.mx, fiscal.cl, ai, modules, etc.).
    const nowIso = new Date().toISOString();
    let nextCo = readCoFiscalSettings(null);
    const restoredDocIds: string[] = [];
    let validation = validateCoIssuerProfile(nextCo);

    const rearmed = ctx.db.transaction(tx => {
      const tenantRow = tx
        .select({ settings: tenants.settings })
        .from(tenants)
        .where(eq(tenants.id, ctx.tenantId))
        .get();
      const tenantSettings = (tenantRow?.settings ?? {}) as Record<string, unknown>;
      const currentCo = readCoFiscalSettings(tenantSettings);

      const partial: CoFiscalSettingsPatch = {};
      if (input.enabled !== undefined) partial.enabled = input.enabled;
      if (input.nit !== undefined) {
        partial.nit = input.nit === null ? null : input.nit.trim();
      }
      if (input.environment !== undefined) partial.environment = input.environment;
      if (input.softwareId !== undefined) partial.softwareId = input.softwareId;
      if (input.softwarePin !== undefined) partial.softwarePin = input.softwarePin;
      if (input.organizationType !== undefined) partial.organizationType = input.organizationType;
      if (input.taxLevelCode !== undefined) {
        partial.taxLevelCode = input.taxLevelCode && normalizeDianTaxLevelCode(input.taxLevelCode);
      }
      if (input.taxRegimeCode !== undefined) partial.taxRegimeCode = input.taxRegimeCode;
      if (input.municipalityCode !== undefined) partial.municipalityCode = input.municipalityCode;
      if (input.municipalityName !== undefined) partial.municipalityName = input.municipalityName;
      if (input.departmentCode !== undefined) partial.departmentCode = input.departmentCode;
      if (input.departmentName !== undefined) partial.departmentName = input.departmentName;
      if (input.addressLine !== undefined) partial.addressLine = input.addressLine;
      if (input.postalZone !== undefined) partial.postalZone = input.postalZone;
      if (input.merchantRegistration !== undefined) {
        partial.merchantRegistration = input.merchantRegistration;
      }
      if (input.fiscalEmail !== undefined) partial.fiscalEmail = input.fiscalEmail;
      if (input.contingencyResolutionNumber !== undefined) {
        partial.contingencyResolutionNumber = input.contingencyResolutionNumber;
      }
      if (input.contingencyPrefix !== undefined) {
        partial.contingencyPrefix = input.contingencyPrefix;
      }
      if (input.contingencyRangeFrom !== undefined) {
        partial.contingencyRangeFrom = input.contingencyRangeFrom;
      }
      if (input.contingencyRangeTo !== undefined) {
        partial.contingencyRangeTo = input.contingencyRangeTo;
      }

      const range = {
        contingencyResolutionNumber: currentCo.contingencyResolutionNumber,
        contingencyPrefix: currentCo.contingencyPrefix,
        contingencyRangeFrom: currentCo.contingencyRangeFrom,
        contingencyRangeTo: currentCo.contingencyRangeTo,
        ...partial,
      };
      const { contingencyRangeFrom: from, contingencyRangeTo: to } = range;
      const missing = CONTINGENCY_RANGE_FIELDS.filter(field => range[field] === null);
      if (
        (missing.length > 0 && missing.length < CONTINGENCY_RANGE_FIELDS.length) ||
        (from !== null && to !== null && from > to)
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'FISCAL_CONTINGENCY_RANGE_INVALID',
          message: 'Contingency range needs a resolution, a prefix and a valid start and end',
          details: { field: `fiscal.co.${missing[0] ?? 'contingencyRangeTo'}`, from, to },
        });
      }

      // A longer range keeps counting; only another authorization starts over.
      if (
        range.contingencyResolutionNumber !== currentCo.contingencyResolutionNumber ||
        range.contingencyPrefix !== currentCo.contingencyPrefix
      ) {
        partial.contingencyCurrentNumber = null;
      }

      const outageRestoredNow =
        input.dianOutageDeclared === false && currentCo.dianOutageDeclared === true;
      if (input.dianOutageDeclared !== undefined) {
        partial.dianOutageDeclared = input.dianOutageDeclared;
        if (input.dianOutageDeclared && !currentCo.dianOutageDeclared) {
          partial.dianOutageStartedAt = nowIso;
          partial.dianOutageRestoredAt = null;
        } else if (outageRestoredNow) {
          partial.dianOutageRestoredAt = nowIso;
        }
      }
      if (input.clockSkewThresholdSeconds !== undefined) {
        partial.clockSkewThresholdSeconds = input.clockSkewThresholdSeconds;
      }

      const beforeCo = toCoFiscalSettingsView(currentCo);
      const nextSettings = mergeCoFiscalSettingsIntoTenantSettings(tenantSettings, partial);
      nextCo = readCoFiscalSettings(nextSettings);
      if (CONTINGENCY_RANGE_FIELDS.some(field => input[field] !== undefined)) {
        assertContingencyRangeFree(tx, ctx.tenantId, nextCo);
      }
      if (
        nextCo.municipalityCode &&
        nextCo.departmentCode &&
        !nextCo.municipalityCode.startsWith(nextCo.departmentCode)
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'FISCAL_DANE_CODE_MISMATCH',
          message: `El código DANE de municipio (${nextCo.municipalityCode}) no coincide con el departamento (${nextCo.departmentCode}).`,
          details: { field: 'fiscal.co.municipalityCode' },
        });
      }
      validation = validateCoIssuerProfile(nextCo);
      const afterCo = toCoFiscalSettingsView(nextCo);

      tx.update(tenants)
        .set({ settings: nextSettings, updatedAt: nowIso })
        .where(eq(tenants.id, ctx.tenantId))
        .run();

      // The 48 hours start when DIAN is back, and only for the documents its outage produced.
      if (outageRestoredNow) {
        restoredDocIds.push(
          ...restoreContingencyDocuments(tx, ctx.tenantId, nowIso, { liftedByAdmin: true })
        );
      }

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user!.id,
        action: 'fiscal.settings.update',
        resourceType: 'tenant',
        resourceId: ctx.tenantId,
        before: { countryCode: 'CO', ...beforeCo },
        after: { countryCode: 'CO', ...afterCo },
        ...(restoredDocIds.length > 0
          ? {
              metadata: {
                restoredContingencyCount: restoredDocIds.length,
                restoredContingencyDocumentIds: restoredDocIds.slice(0, 50),
              },
            }
          : {}),
      });
      if (!nextCo.enabled || !validateCoEmissionConfig(nextCo).ok) return 0;
      let totalRearmed = rearmConfigurationBlockedIntents(tx, {
        tenantId: ctx.tenantId,
        actorId: ctx.user!.id,
        countryCode: 'CO',
        liveSettings: nextSettings,
      });
      if (input.clockSkewThresholdSeconds !== undefined) {
        const skewAfter = evaluateFiscalClockSkew({
          lastClockSkewMs: nextCo.lastClockSkewMs,
          lastClockSkewMeasuredAt: nextCo.lastClockSkewMeasuredAt,
          thresholdSeconds: nextCo.clockSkewThresholdSeconds,
        });
        if (skewAfter.state !== 'blocked') {
          totalRearmed += rearmClockSkewBlockedIntents(tx, {
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            countryCode: 'CO',
            // Admin raised threshold without recalibrating clock: keep original timestamps.
            restampTimestamps: false,
          });
        }
      }
      return totalRearmed;
    });
    if (rearmed > 0 || restoredDocIds.length > 0) {
      const worker = getDefaultFiscalWorker();
      worker?.allowProbeNow(ctx.tenantId);
      worker?.tickOnce(ctx.tenantId).catch(() => {
        /* worker owns diagnostics and the queued intents stay recoverable */
      });
    }

    return {
      ok: true as const,
      settings: toCoFiscalSettingsView(nextCo),
      validation,
    };
  }),

  /**
   * Credential-free DIAN HTTP clock probe. Measures local-vs-DIAN clock skew,
   * persists telemetry on `tenants.settings.fiscal.co`, and re-arms clock-skew
   * blocked intents (re-stamping timestamps when now within warning bounds).
   */
  checkDianClock: adminProcedure.mutation(async ({ ctx }) => {
    const currentSettings = await readTenantSettings(ctx.db, ctx.tenantId);
    const currentCo = readCoFiscalSettings(currentSettings);
    const env = currentCo.environment === 'produccion' ? '1' : '2';
    const endpoint = DIAN_SOAP_ENDPOINTS[env];
    const sample = await probeDianServerClock(endpoint);

    if (!sample) {
      const evaluation = evaluateFiscalClockSkew({
        lastClockSkewMs: currentCo.lastClockSkewMs,
        lastClockSkewMeasuredAt: currentCo.lastClockSkewMeasuredAt,
        thresholdSeconds: currentCo.clockSkewThresholdSeconds,
      });
      return {
        reachable: false as const,
        sample: null,
        evaluation,
        rearmedIntents: 0,
        settings: toCoFiscalSettingsView(currentCo),
      };
    }

    recordCoClockSkewMeasurement(ctx.db, ctx.tenantId, sample, { force: true });
    const updatedSettings = await readTenantSettings(ctx.db, ctx.tenantId);
    const updatedCo = readCoFiscalSettings(updatedSettings);
    const evaluation = evaluateFiscalClockSkew({
      lastClockSkewMs: updatedCo.lastClockSkewMs,
      lastClockSkewMeasuredAt: updatedCo.lastClockSkewMeasuredAt,
      thresholdSeconds: updatedCo.clockSkewThresholdSeconds,
    });

    let rearmedIntents = 0;
    if (evaluation.state !== 'blocked') {
      const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
      const restampTimestamps =
        Math.abs(sample.clockSkewMs) <= DEFAULT_CLOCK_SKEW_WARN_SECONDS * 1_000;
      rearmedIntents = ctx.db.transaction(
        tx =>
          rearmClockSkewBlockedIntents(tx, {
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            countryCode: 'CO',
            restampTimestamps,
            timezone: locale.timezone,
          }),
        { behavior: 'immediate' }
      );
      const worker = getDefaultFiscalWorker();
      worker?.allowProbeNow(ctx.tenantId);
      worker?.tickOnce(ctx.tenantId).catch(() => {
        /* worker owns diagnostics and queued work stays recoverable */
      });
    }

    return {
      reachable: true as const,
      sample,
      evaluation,
      rearmedIntents,
      settings: toCoFiscalSettingsView(updatedCo),
    };
  }),

  /**
   * Read-only CAF lookup. Surface the admin tab consumes
   * to render "folios disponibles" without mutating cursor state.
   * Returns null when the country is not CL (or the country has no
   * CAF concept) — keeps the response shape stable across countries.
   */
  getActiveCaf: adminProcedure.input(getActiveCafInput).query(({ ctx, input }) => {
    if (input.countryCode !== 'CL') {
      return { caf: null };
    }
    const caf = peekActiveCaf(ctx.db, ctx.tenantId, input.tipoDte);
    return { caf };
  }),
});
