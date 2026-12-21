/**
 * Schemas de input para `fiscal.settings.*` admin router.
 *
 * Las validaciones de dominio fiscal (RFC válido, régimen presente
 * en catálogo SAT, lugar de expedición de 5 dígitos) viven en el
 * router — el schema sólo tipa la forma del payload y deja al
 * router elegir cuándo levantar `FISCAL_RFC_INVALID` vs
 * `FISCAL_REGIMEN_INVALID`.
 *
 * @module trpc/schemas/fiscalSettings
 */

import { z } from 'zod';
import {
  MAX_CLOCK_SKEW_THRESHOLD_SECONDS,
  MIN_CLOCK_SKEW_THRESHOLD_SECONDS,
} from '@puntovivo/shared/fiscal-clock-skew';

/** Códigos de país soportados por el registry fiscal (). */
export const fiscalCountryCodeEnum = z.enum(['CO', 'MX', 'CL']);

export const getFiscalSettingsInput = z.object({
  countryCode: fiscalCountryCodeEnum,
});

/**
 * Input parcial de `fiscal.settings.updateMx`. Sólo los campos
 * presentes se persisten; los ausentes mantienen el valor previo
 * del blob `tenants.settings.fiscal.mx`.
 */
export const updateMxFiscalSettingsInput = z.object({
  enabled: z.boolean().optional(),
  rfc: z.string().trim().min(1).max(13).optional().nullable(),
  regimenFiscalCode: z
    .string()
    .trim()
    .regex(/^\d{3}$/u, 'El régimen fiscal debe ser un código de 3 dígitos')
    .optional()
    .nullable(),
  lugarExpedicion: z
    .string()
    .trim()
    .regex(/^\d{5}$/u, 'El lugar de expedición debe ser un código postal de 5 dígitos')
    .optional()
    .nullable(),
  environment: z.enum(['sandbox', 'production']).optional(),
});

/**
 * Input parcial de `fiscal.settings.updateCl`. Mismo
 * shape que el de México pero con los campos del SII (RUT, giro
 * CIIU.cl, comuna SUBDERE, casa matriz, ambiente
 * certificacion/produccion).
 */
export const updateClFiscalSettingsInput = z.object({
  enabled: z.boolean().optional(),
  // El validador semántico vive en el router (validateRut). Aquí
  // sólo limitamos longitud razonable: RUT chileno máximo es
  // 99999999-K (10 chars + guión = 11), pero damos margen para
  // formatos con puntos al ingresar (15).
  rut: z.string().trim().min(1).max(15).optional().nullable(),
  giroCode: z.string().trim().min(2).max(10).optional().nullable(),
  comunaCode: z.number().int().positive().optional().nullable(),
  casaMatriz: z.string().trim().min(1).max(200).optional().nullable(),
  environment: z.enum(['certificacion', 'produccion']).optional(),
});

/**
 * Input parcial de `fiscal.settings.updateCo`. Captura la
 * config básica de DIAN de Colombia: NIT del emisor, software y
 * ambiente. La numeración vive en `fiscal_numbering_resolutions`.
 * La validación del NIT vive en el router; el switch maestro `enabled` se persiste en el flag legacy
 * `tenants.settings.fiscal_dian_enabled`. La transmisión real + el
 * certificado siguen mock / gated en .
 */
export const updateCoFiscalSettingsInput = z
  .object({
    enabled: z.boolean().optional(),
    nit: z.string().trim().min(1).max(20).optional().nullable(),
    environment: z.enum(['habilitacion', 'produccion']).optional(),
    softwareId: z.string().trim().min(1).max(100).optional().nullable(),
    /** Write-only: reads expose only `softwarePinConfigured`. */
    softwarePin: z.string().trim().min(1).max(100).optional().nullable(),
    organizationType: z.enum(['1', '2']).optional().nullable(),
    taxLevelCode: z.string().trim().min(1).max(60).optional().nullable(),
    taxRegimeCode: z.enum(['48', '49']).optional().nullable(),
    municipalityCode: z
      .string()
      .trim()
      .regex(/^\d{5}$/u, 'DANE municipality code must be 5 digits')
      .optional()
      .nullable(),
    municipalityName: z.string().trim().min(1).max(100).optional().nullable(),
    departmentCode: z
      .string()
      .trim()
      .regex(/^\d{2}$/u, 'DANE department code must be 2 digits')
      .optional()
      .nullable(),
    departmentName: z.string().trim().min(1).max(100).optional().nullable(),
    addressLine: z.string().trim().min(1).max(200).optional().nullable(),
    postalZone: z.string().trim().min(1).max(12).optional().nullable(),
    merchantRegistration: z.string().trim().min(1).max(40).optional().nullable(),
    fiscalEmail: z.string().trim().email().max(150).optional().nullable(),
    /** Admin manual declaration of DIAN service outage (forces contingency type 04). */
    dianOutageDeclared: z.boolean().optional(),
    /** Optional contingency type 03 resolution number. */
    contingencyResolutionNumber: z.string().trim().min(1).max(60).optional().nullable(),
    /** Optional contingency type 03 prefix. */
    contingencyPrefix: z.string().trim().min(1).max(20).optional().nullable(),
    /** Optional contingency type 03 range start consecutive. */
    contingencyRangeFrom: z.number().int().min(1).optional().nullable(),
    /** Optional contingency type 03 range end consecutive. */
    contingencyRangeTo: z.number().int().min(1).optional().nullable(),
    /** Maximum allowed local-vs-DIAN clock skew in seconds before blocking signing. */
    clockSkewThresholdSeconds: z
      .number()
      .int()
      .min(MIN_CLOCK_SKEW_THRESHOLD_SECONDS)
      .max(MAX_CLOCK_SKEW_THRESHOLD_SECONDS)
      .optional(),
  })
  .refine(
    data =>
      data.contingencyRangeFrom === undefined ||
      data.contingencyRangeFrom === null ||
      data.contingencyRangeTo === undefined ||
      data.contingencyRangeTo === null ||
      data.contingencyRangeFrom <= data.contingencyRangeTo,
    {
      message: 'Contingency range start must be less than or equal to range end',
      path: ['contingencyRangeTo'],
    }
  );

/**
 * Input para `fiscal.settings.getActiveCaf`. Surface
 * read-only que la admin tab consume para mostrar el estado del CAF
 * activo (folios disponibles, rango). El countryCode debe ser 'CL';
 * si llega otro código el router responde con null para mantener la
 * forma estable.
 */
export const getActiveCafInput = z.object({
  countryCode: fiscalCountryCodeEnum,
  /** SII TipoDTE — '33' factura, '39' boleta, etc. */
  tipoDte: z.string().min(2).max(3),
});

export type GetFiscalSettingsInput = z.infer<typeof getFiscalSettingsInput>;
export type UpdateMxFiscalSettingsInput = z.infer<typeof updateMxFiscalSettingsInput>;
export type UpdateClFiscalSettingsInput = z.infer<typeof updateClFiscalSettingsInput>;
export type UpdateCoFiscalSettingsInput = z.infer<typeof updateCoFiscalSettingsInput>;
export type GetActiveCafInput = z.infer<typeof getActiveCafInput>;
