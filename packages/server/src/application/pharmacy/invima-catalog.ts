import { and, asc, eq, inArray, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import type { DatabaseInstance } from '../../db/index.js';
import {
  pharmacyInvimaCatalog,
  pharmacyProductProfiles,
  products,
  type PharmacyClassification,
  type PharmacyInvimaStatus,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { normalizeSanitaryRegistration } from '../../services/pharmacy/product-profile.js';
import {
  invimaCatalogRowInput,
  type ImportPharmacyInvimaCatalogInput,
  type SearchPharmacyInvimaCatalogInput,
} from '../../trpc/schemas/pharmacy.js';
import { pharmacyEquivalenceKey, resolveDosesPerPack } from './generic-alternatives.js';
import { clampPharmacyPage } from './types.js';

const MAX_INVIMA_IMPORT_ROWS = 2_000;

function sanitizeCsvTextField(value: string, maxLen: number): string {
  return value
    .replace(/[\r\n\t]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^[=+\-@]+/, '')
    .trim()
    .slice(0, maxLen);
}

export interface ParsedInvimaEntry {
  cumCode: string;
  productName: string;
  activeIngredient: string;
  concentration: string | null;
  dosageForm: string | null;
  administrationRoute: string | null;
  presentation: string | null;
  dosesPerPack: number | null;
  manufacturer: string | null;
  authorizationHolder: string | null;
  sanitaryRegistration: string;
  registrationStatus: PharmacyInvimaStatus;
  registrationExpiresAt: string | null;
  classification: PharmacyClassification;
}

function normalizeHeader(header: string): string {
  return header
    .replace(/^\uFEFF/, '')
    .normalize('NFKD')
    .replace(/\p{M}/gu, '')
    .toLocaleLowerCase('en-US')
    .replace(/[^a-z0-9]/g, '');
}

export function normalizeCumCode(value: string): string {
  return value.normalize('NFKC').trim().replace(/\s+/g, '').toLocaleUpperCase('en-US');
}

function isValidIsoCalendarDate(candidate: string): boolean {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(candidate)) return false;
  const parsed = new Date(`${candidate}T00:00:00Z`);
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === candidate;
}

function normalizeInvimaDate(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
    return isValidIsoCalendarDate(trimmed) ? trimmed : null;
  }
  const isoPrefix = /^(\d{4}-\d{2}-\d{2})[T ]/.exec(trimmed);
  if (isoPrefix) {
    return isValidIsoCalendarDate(isoPrefix[1]!) ? isoPrefix[1]! : null;
  }
  const dmy = /^(\d{1,2})[/-](\d{1,2})[/-](\d{4})$/.exec(trimmed);
  if (dmy) {
    const day = dmy[1]!.padStart(2, '0');
    const month = dmy[2]!.padStart(2, '0');
    const year = dmy[3]!;
    const candidate = `${year}-${month}-${day}`;
    if (isValidIsoCalendarDate(candidate)) {
      return candidate;
    }
  }
  return null;
}

function normalizeInvimaStatus(raw: string | null | undefined): PharmacyInvimaStatus {
  if (!raw) return 'vigente';
  const key = normalizeHeader(raw);
  if (key.includes('tramite') || key.includes('renov')) return 'en_tramite_renovacion';
  if (key.includes('vencid') || key.includes('expir')) return 'vencido';
  if (key.includes('cancel') || key.includes('perdid')) return 'cancelado';
  if (key.includes('suspen')) return 'suspendido';
  return 'vigente';
}

function normalizeInvimaClassification(raw: string | null | undefined): PharmacyClassification {
  if (!raw) return 'otc';
  const key = normalizeHeader(raw);
  if (
    key.includes('control') ||
    key.includes('estupef') ||
    key.includes('violeta') ||
    key === 'fne'
  ) {
    return 'controlled';
  }
  if (
    key.includes('formula') ||
    key.includes('prescrip') ||
    key.includes('receta') ||
    key.includes('facultativa')
  ) {
    return 'prescription';
  }
  return 'otc';
}

function splitRfc4180Rows(text: string): string[] {
  const normalized = text.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const rows: string[] = [];
  let current = '';
  let inQuotes = false;
  for (let i = 0; i < normalized.length; i += 1) {
    const ch = normalized[i]!;
    if (ch === '"') {
      current += ch;
      if (inQuotes && normalized[i + 1] === '"') {
        current += '"';
        i += 1;
      } else {
        inQuotes = !inQuotes;
      }
    } else if (ch === '\n' && !inQuotes) {
      if (current.trim().length > 0) rows.push(current);
      current = '';
    } else {
      current += ch;
    }
  }
  if (inQuotes) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PHARMACY_INVIMA_IMPORT_INVALID',
      message: 'Malformed INVIMA CSV: unclosed double quote',
    });
  }
  if (current.trim().length > 0) rows.push(current);
  return rows;
}

function splitDelimitedLine(line: string, delimiter: string): string[] {
  const fields: string[] = [];
  let current = '';
  let inQuotes = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i]!;
    if (ch === '"') {
      if (inQuotes && line[i + 1] === '"') {
        current += '"';
        i += 1;
      } else {
        inQuotes = !inQuotes;
      }
    } else if (ch === delimiter && !inQuotes) {
      fields.push(current.trim());
      current = '';
    } else {
      current += ch;
    }
  }
  fields.push(current.trim());
  return fields;
}

/**
 * Parse official Colombia Datos Abiertos / INVIMA CUM CSV or semicolon-delimited text.
 */
export function parseInvimaCsv(csvText: string): ParsedInvimaEntry[] {
  return parseInvimaCsvWithSkipped(csvText).entries;
}

function parseInvimaCsvWithSkipped(csvText: string): {
  entries: ParsedInvimaEntry[];
  skipped: number;
} {
  const rawLines = splitRfc4180Rows(csvText);
  if (rawLines.length < 2) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PHARMACY_INVIMA_IMPORT_INVALID',
      message: 'INVIMA CSV must contain a header row and at least one medicine row',
    });
  }
  if (rawLines.length - 1 > MAX_INVIMA_IMPORT_ROWS) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PHARMACY_INVIMA_IMPORT_INVALID',
      message: `INVIMA CSV exceeds the ${MAX_INVIMA_IMPORT_ROWS}-row import limit per batch`,
    });
  }

  const headerLine = rawLines[0]!;
  const semicolonCount = (headerLine.match(/;/g) ?? []).length;
  const commaCount = (headerLine.match(/,/g) ?? []).length;
  const tabCount = (headerLine.match(/\t/g) ?? []).length;
  const delimiter =
    tabCount > commaCount && tabCount > semicolonCount
      ? '\t'
      : semicolonCount > commaCount
        ? ';'
        : ',';

  const headers = splitDelimitedLine(headerLine, delimiter).map(normalizeHeader);
  const colIndex = (...aliases: string[]) => {
    for (const alias of aliases) {
      const idx = headers.indexOf(alias);
      if (idx !== -1) return idx;
    }
    return -1;
  };

  const idxCum = colIndex('cum', 'codigocum', 'cumcode');
  const idxExpediente = colIndex('expediente', 'expedientecum');
  const idxConsecutivo = colIndex('consecutivocum', 'consecutivo');
  const idxProduct = colIndex('producto', 'nombreproducto', 'productname', 'medicamento');
  const idxIngredient = colIndex('principioactivo', 'activeingredient', 'dci', 'generico');
  const idxConcentration = colIndex('concentracion', 'concentration');
  const idxCantidad = colIndex('cantidad');
  const idxUnidad = colIndex('unidadmedida', 'unidadreferencia');
  const idxDosageForm = colIndex('formafarmaceutica', 'dosageform', 'forma');
  const idxRoute = colIndex('viaadministracion', 'administrationroute', 'via');
  const idxPresentation = colIndex(
    'descripcioncomercial',
    'presentacion',
    'presentation',
    'presentacioncomercial'
  );
  const idxDoses = colIndex('dosisporempaque', 'dosesperpack', 'unidadesporempaque');
  const idxHolder = colIndex('titular', 'authorizationholder');
  const idxManufacturer = colIndex('fabricante', 'laboratorio', 'manufacturer');
  const idxReg = colIndex('registrosanitario', 'sanitaryregistration', 'registro');
  const idxStatus = colIndex('estadoregistro', 'estadocum', 'status', 'estado');
  const idxExpiry = colIndex(
    'fechavencimiento',
    'registrationexpiresat',
    'vencimientoregistro',
    'vigencia'
  );
  const idxClass = colIndex(
    'condicionventa',
    'clasificacion',
    'classification',
    'tipoventa',
    'modalidadventa'
  );

  const entries: ParsedInvimaEntry[] = [];
  let skipped = 0;
  for (let i = 1; i < rawLines.length; i += 1) {
    if (rawLines[i]!.trim() === '') continue;
    const cols = splitDelimitedLine(rawLines[i]!, delimiter);
    const val = (idx: number) => (idx >= 0 ? (cols[idx]?.trim() ?? '') : '');

    let cumCode = sanitizeCsvTextField(val(idxCum), 80);
    if (!cumCode && idxExpediente >= 0) {
      const exp = sanitizeCsvTextField(val(idxExpediente), 60);
      const cons = sanitizeCsvTextField(val(idxConsecutivo), 16);
      if (exp) {
        cumCode = cons ? `${exp}-${cons.padStart(2, '0')}` : exp;
      }
    }
    const productName = sanitizeCsvTextField(val(idxProduct), 255);
    const activeIngredient = sanitizeCsvTextField(val(idxIngredient), 255);
    const sanitaryRegistration = sanitizeCsvTextField(val(idxReg), 160);
    if (!cumCode || !productName || !activeIngredient || !sanitaryRegistration) {
      skipped += 1;
      continue;
    }

    let concentration = sanitizeCsvTextField(val(idxConcentration), 160) || null;
    if (!concentration && idxCantidad >= 0 && val(idxCantidad)) {
      const qty = sanitizeCsvTextField(val(idxCantidad), 80);
      const unit = sanitizeCsvTextField(val(idxUnidad), 75);
      concentration = qty ? (unit ? `${qty} ${unit}` : qty) : null;
    }

    const presentation = sanitizeCsvTextField(val(idxPresentation), 160) || null;
    const explicitDosesRaw = Number(val(idxDoses));
    const explicitDoses =
      Number.isInteger(explicitDosesRaw) && explicitDosesRaw > 0 && explicitDosesRaw <= 10_000
        ? explicitDosesRaw
        : null;
    const dosesPerPack = resolveDosesPerPack(explicitDoses, presentation);

    const candidateRow = {
      cumCode,
      productName,
      activeIngredient,
      concentration,
      dosageForm: sanitizeCsvTextField(val(idxDosageForm), 120) || null,
      administrationRoute: sanitizeCsvTextField(val(idxRoute), 120) || null,
      presentation,
      dosesPerPack,
      manufacturer:
        sanitizeCsvTextField(val(idxManufacturer), 255) ||
        sanitizeCsvTextField(val(idxHolder), 255) ||
        null,
      authorizationHolder: sanitizeCsvTextField(val(idxHolder), 255) || null,
      sanitaryRegistration,
      registrationStatus: normalizeInvimaStatus(val(idxStatus)),
      registrationExpiresAt: normalizeInvimaDate(val(idxExpiry)),
      classification: normalizeInvimaClassification(val(idxClass)),
    };
    const checked = invimaCatalogRowInput.safeParse(candidateRow);
    if (!checked.success) {
      skipped += 1;
      continue;
    }
    entries.push(candidateRow);
  }

  if (entries.length === 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PHARMACY_INVIMA_IMPORT_INVALID',
      message:
        'No valid INVIMA rows found. Ensure CUM/expediente, product, active ingredient, and sanitary registration columns are present.',
    });
  }

  return { entries, skipped };
}

export function importPharmacyInvimaCatalog(
  db: DatabaseInstance,
  ctx: { tenantId: string; actorId: string },
  input: ImportPharmacyInvimaCatalogInput
) {
  const parsedCsv = input.csvText ? parseInvimaCsvWithSkipped(input.csvText) : null;
  const skipped = parsedCsv?.skipped ?? 0;
  const parsedRows: ParsedInvimaEntry[] = parsedCsv
    ? parsedCsv.entries
    : (input.rows ?? []).map(row => ({
        cumCode: row.cumCode,
        productName: row.productName,
        activeIngredient: row.activeIngredient,
        concentration: row.concentration ?? null,
        dosageForm: row.dosageForm ?? null,
        administrationRoute: row.administrationRoute ?? null,
        presentation: row.presentation ?? null,
        dosesPerPack: resolveDosesPerPack(row.dosesPerPack ?? null, row.presentation ?? null),
        manufacturer: row.manufacturer ?? null,
        authorizationHolder: row.authorizationHolder ?? null,
        sanitaryRegistration: row.sanitaryRegistration,
        registrationStatus: row.registrationStatus ?? 'vigente',
        registrationExpiresAt: row.registrationExpiresAt ?? null,
        classification: row.classification ?? 'otc',
      }));

  if (parsedRows.length === 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PHARMACY_INVIMA_IMPORT_INVALID',
      message: 'Provide at least one INVIMA catalog entry or CSV text to import',
    });
  }

  const now = new Date().toISOString();

  return db.transaction(
    tx => {
      let inserted = 0;
      let updated = 0;
      const linkedProductIds = new Set<string>();

      const normalizedRows = parsedRows.map(row => {
        const sanitizedProductName = sanitizeCsvTextField(row.productName, 255);
        const sanitizedIngredient = sanitizeCsvTextField(row.activeIngredient, 255);
        const cumCode = sanitizeCsvTextField(row.cumCode, 80);
        const cumNormalized = normalizeCumCode(cumCode);
        const sanitaryRegistration = sanitizeCsvTextField(row.sanitaryRegistration, 160);
        const sanitaryRegistrationNormalized = normalizeSanitaryRegistration(sanitaryRegistration);
        return {
          row,
          sanitizedProductName,
          sanitizedIngredient,
          cumCode,
          cumNormalized,
          sanitaryRegistration,
          sanitaryRegistrationNormalized,
        };
      });

      const existingIdByCum = new Map<string, string>();
      const uniqueCums = [...new Set(normalizedRows.map(entry => entry.cumNormalized))];
      for (const chunk of chunkArray(uniqueCums, SQLITE_IN_ARRAY_CHUNK_SIZE)) {
        const rows = tx
          .select({
            id: pharmacyInvimaCatalog.id,
            cumNormalized: pharmacyInvimaCatalog.cumNormalized,
          })
          .from(pharmacyInvimaCatalog)
          .where(
            and(
              eq(pharmacyInvimaCatalog.tenantId, ctx.tenantId),
              inArray(pharmacyInvimaCatalog.cumNormalized, chunk)
            )
          )
          .all();
        for (const row of rows) {
          existingIdByCum.set(row.cumNormalized, row.id);
        }
      }

      type ProfileCandidate = {
        productId: string;
        cumCode: string | null;
        presentation: string | null;
        dosesPerPack: number | null;
        registrationExpiresAt: string | null;
        sanitaryRegistrationNormalized: string | null;
      };
      const profilesByCumCode = new Map<string, ProfileCandidate[]>();
      const profilesByRegNorm = new Map<string, ProfileCandidate[]>();
      if (input.syncMatchingProducts) {
        const seenProfileIds = new Set<string>();
        const indexProfile = (profile: ProfileCandidate) => {
          if (seenProfileIds.has(profile.productId)) return;
          seenProfileIds.add(profile.productId);
          if (profile.cumCode) {
            const list = profilesByCumCode.get(profile.cumCode) ?? [];
            list.push(profile);
            profilesByCumCode.set(profile.cumCode, list);
          }
          if (profile.sanitaryRegistrationNormalized) {
            const list = profilesByRegNorm.get(profile.sanitaryRegistrationNormalized) ?? [];
            list.push(profile);
            profilesByRegNorm.set(profile.sanitaryRegistrationNormalized, list);
          }
        };
        const uniqueCumCodes = [...new Set(normalizedRows.map(entry => entry.cumCode))];
        for (const chunk of chunkArray(uniqueCumCodes, SQLITE_IN_ARRAY_CHUNK_SIZE)) {
          const rows = tx
            .select({
              productId: pharmacyProductProfiles.productId,
              cumCode: pharmacyProductProfiles.cumCode,
              presentation: pharmacyProductProfiles.presentation,
              dosesPerPack: pharmacyProductProfiles.dosesPerPack,
              registrationExpiresAt: pharmacyProductProfiles.registrationExpiresAt,
              sanitaryRegistrationNormalized:
                pharmacyProductProfiles.sanitaryRegistrationNormalized,
            })
            .from(pharmacyProductProfiles)
            .where(
              and(
                eq(pharmacyProductProfiles.tenantId, ctx.tenantId),
                inArray(pharmacyProductProfiles.cumCode, chunk)
              )
            )
            .all();
          for (const profile of rows) indexProfile(profile);
        }
        const uniqueRegNorms = [
          ...new Set(normalizedRows.map(entry => entry.sanitaryRegistrationNormalized)),
        ];
        for (const chunk of chunkArray(uniqueRegNorms, SQLITE_IN_ARRAY_CHUNK_SIZE)) {
          const rows = tx
            .select({
              productId: pharmacyProductProfiles.productId,
              cumCode: pharmacyProductProfiles.cumCode,
              presentation: pharmacyProductProfiles.presentation,
              dosesPerPack: pharmacyProductProfiles.dosesPerPack,
              registrationExpiresAt: pharmacyProductProfiles.registrationExpiresAt,
              sanitaryRegistrationNormalized:
                pharmacyProductProfiles.sanitaryRegistrationNormalized,
            })
            .from(pharmacyProductProfiles)
            .where(
              and(
                eq(pharmacyProductProfiles.tenantId, ctx.tenantId),
                inArray(pharmacyProductProfiles.sanitaryRegistrationNormalized, chunk)
              )
            )
            .all();
          for (const profile of rows) indexProfile(profile);
        }
      }

      for (const {
        row,
        sanitizedProductName,
        sanitizedIngredient,
        cumCode,
        cumNormalized,
        sanitaryRegistration,
        sanitaryRegistrationNormalized,
      } of normalizedRows) {
        const existingId = existingIdByCum.get(cumNormalized);

        if (existingId) {
          tx.update(pharmacyInvimaCatalog)
            .set({
              cumCode,
              productName: sanitizedProductName,
              activeIngredient: sanitizedIngredient,
              concentration: row.concentration,
              dosageForm: row.dosageForm,
              administrationRoute: row.administrationRoute,
              presentation: row.presentation,
              dosesPerPack: row.dosesPerPack,
              manufacturer: row.manufacturer,
              authorizationHolder: row.authorizationHolder,
              sanitaryRegistration,
              sanitaryRegistrationNormalized,
              registrationStatus: row.registrationStatus,
              registrationExpiresAt: row.registrationExpiresAt,
              classification: row.classification,
              updatedAt: now,
            })
            .where(
              and(
                eq(pharmacyInvimaCatalog.id, existingId),
                eq(pharmacyInvimaCatalog.tenantId, ctx.tenantId)
              )
            )
            .run();
          updated += 1;
        } else {
          const id = nanoid();
          tx.insert(pharmacyInvimaCatalog)
            .values({
              id,
              tenantId: ctx.tenantId,
              cumCode,
              cumNormalized,
              productName: sanitizedProductName,
              activeIngredient: sanitizedIngredient,
              concentration: row.concentration,
              dosageForm: row.dosageForm,
              administrationRoute: row.administrationRoute,
              presentation: row.presentation,
              dosesPerPack: row.dosesPerPack,
              manufacturer: row.manufacturer,
              authorizationHolder: row.authorizationHolder,
              sanitaryRegistration,
              sanitaryRegistrationNormalized,
              registrationStatus: row.registrationStatus,
              registrationExpiresAt: row.registrationExpiresAt,
              classification: row.classification,
              importedAt: now,
              updatedAt: now,
            })
            .run();
          existingIdByCum.set(cumNormalized, id);
          inserted += 1;
        }

        if (input.syncMatchingProducts) {
          const candidateMap = new Map<string, ProfileCandidate>();
          for (const candidate of profilesByCumCode.get(cumCode) ?? []) {
            candidateMap.set(candidate.productId, candidate);
          }
          for (const candidate of profilesByRegNorm.get(sanitaryRegistrationNormalized) ?? []) {
            candidateMap.set(candidate.productId, candidate);
          }
          const candidates = [...candidateMap.values()];

          const sameRegCount = candidates.filter(
            c => c.sanitaryRegistrationNormalized === sanitaryRegistrationNormalized
          ).length;
          const rowPresKey = pharmacyEquivalenceKey(row.presentation);

          for (const candidate of candidates) {
            const candidateCumNorm = candidate.cumCode ? normalizeCumCode(candidate.cumCode) : null;
            // Never overwrite a sibling SKU that already owns a different CUM code
            if (candidateCumNorm !== null && candidateCumNorm !== cumNormalized) {
              continue;
            }
            const exactCumMatch = candidateCumNorm === cumNormalized;
            const unambiguousRegMatch =
              candidateCumNorm === null &&
              (sameRegCount === 1 ||
                (rowPresKey !== null &&
                  pharmacyEquivalenceKey(candidate.presentation) === rowPresKey));

            if (!exactCumMatch && !unambiguousRegMatch) {
              continue;
            }

            const nextExpiresAt = row.registrationExpiresAt ?? candidate.registrationExpiresAt;
            const nextDosesPerPack = candidate.dosesPerPack ?? row.dosesPerPack;
            if (
              candidate.cumCode === cumCode &&
              candidate.registrationExpiresAt === nextExpiresAt &&
              candidate.dosesPerPack === nextDosesPerPack
            ) {
              linkedProductIds.add(candidate.productId);
              continue;
            }

            tx.update(pharmacyProductProfiles)
              .set({
                cumCode,
                ...(row.registrationExpiresAt !== null
                  ? { registrationExpiresAt: row.registrationExpiresAt }
                  : {}),
                ...(candidate.dosesPerPack === null && row.dosesPerPack !== null
                  ? { dosesPerPack: row.dosesPerPack }
                  : {}),
                updatedAt: now,
              })
              .where(
                and(
                  eq(pharmacyProductProfiles.productId, candidate.productId),
                  eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
                )
              )
              .run();
            // Keep preloaded candidate snapshot aligned if later rows match the same product.
            if (candidate.cumCode !== cumCode) {
              candidate.cumCode = cumCode;
              const list = profilesByCumCode.get(cumCode) ?? [];
              list.push(candidate);
              profilesByCumCode.set(cumCode, list);
            }
            candidate.registrationExpiresAt = nextExpiresAt;
            candidate.dosesPerPack = nextDosesPerPack;
            // Profile edits ride on the product version, so stale editors must get STALE_VERSION.
            tx.update(products)
              .set({
                version: sql`${products.version} + 1`,
                syncStatus: 'pending',
                syncVersion: sql`coalesce(${products.syncVersion}, 0) + 1`,
                updatedAt: now,
              })
              .where(and(eq(products.id, candidate.productId), eq(products.tenantId, ctx.tenantId)))
              .run();
            linkedProductIds.add(candidate.productId);
          }
        }
      }

      const linkedProducts = linkedProductIds.size;

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.actorId,
        action: 'pharmacy.invima.import',
        resourceType: 'pharmacy_invima_catalog',
        resourceId: ctx.tenantId,
        after: {
          imported: parsedRows.length,
          skipped,
          inserted,
          updated,
          linkedProducts,
        },
      });

      return {
        imported: parsedRows.length,
        skipped,
        inserted,
        updated,
        linkedProducts,
      };
    },
    { behavior: 'immediate' }
  );
}

const SQLITE_IN_ARRAY_CHUNK_SIZE = 500;

function chunkArray<T>(items: readonly T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let index = 0; index < items.length; index += size) {
    chunks.push(items.slice(index, index + size));
  }
  return chunks;
}

const INACTIVE_INVIMA_STATUSES = new Set<PharmacyInvimaStatus>([
  'vencido',
  'cancelado',
  'suspendido',
]);

/**
 * Products whose imported INVIMA registration is expired, cancelled or suspended.
 * Matches by CUM first; without a CUM, every catalog row of the registration must be inactive.
 */
export function findInactiveInvimaRegistrationProductIds(
  db: DatabaseInstance,
  tenantId: string,
  profiles: ReadonlyArray<{
    productId: string;
    cumCode: string | null;
    sanitaryRegistration: string | null;
  }>
): Set<string> {
  const keyed = profiles.map(profile => ({
    productId: profile.productId,
    cum: profile.cumCode ? normalizeCumCode(profile.cumCode) : null,
    registration: profile.sanitaryRegistration?.trim()
      ? normalizeSanitaryRegistration(profile.sanitaryRegistration)
      : null,
  }));
  const cums = [...new Set(keyed.flatMap(row => (row.cum ? [row.cum] : [])))];
  const registrations = [
    ...new Set(keyed.flatMap(row => (!row.cum && row.registration ? [row.registration] : []))),
  ];
  if (cums.length === 0 && registrations.length === 0) return new Set();

  const statusByCum = new Map<string, PharmacyInvimaStatus>();
  const statusesByRegistration = new Map<string, PharmacyInvimaStatus[]>();
  const seenRowKeys = new Set<string>();
  const recordCatalogRow = (row: {
    cumNormalized: string;
    sanitaryRegistrationNormalized: string;
    registrationStatus: PharmacyInvimaStatus;
  }) => {
    const key = `${row.cumNormalized}\0${row.sanitaryRegistrationNormalized}`;
    if (seenRowKeys.has(key)) return;
    seenRowKeys.add(key);
    statusByCum.set(row.cumNormalized, row.registrationStatus);
    const statuses = statusesByRegistration.get(row.sanitaryRegistrationNormalized) ?? [];
    statuses.push(row.registrationStatus);
    statusesByRegistration.set(row.sanitaryRegistrationNormalized, statuses);
  };

  for (const chunk of chunkArray(cums, SQLITE_IN_ARRAY_CHUNK_SIZE)) {
    const rows = db
      .select({
        cumNormalized: pharmacyInvimaCatalog.cumNormalized,
        sanitaryRegistrationNormalized: pharmacyInvimaCatalog.sanitaryRegistrationNormalized,
        registrationStatus: pharmacyInvimaCatalog.registrationStatus,
      })
      .from(pharmacyInvimaCatalog)
      .where(
        and(
          eq(pharmacyInvimaCatalog.tenantId, tenantId),
          inArray(pharmacyInvimaCatalog.cumNormalized, chunk)
        )
      )
      .all();
    for (const row of rows) recordCatalogRow(row);
  }

  for (const chunk of chunkArray(registrations, SQLITE_IN_ARRAY_CHUNK_SIZE)) {
    const rows = db
      .select({
        cumNormalized: pharmacyInvimaCatalog.cumNormalized,
        sanitaryRegistrationNormalized: pharmacyInvimaCatalog.sanitaryRegistrationNormalized,
        registrationStatus: pharmacyInvimaCatalog.registrationStatus,
      })
      .from(pharmacyInvimaCatalog)
      .where(
        and(
          eq(pharmacyInvimaCatalog.tenantId, tenantId),
          inArray(pharmacyInvimaCatalog.sanitaryRegistrationNormalized, chunk)
        )
      )
      .all();
    for (const row of rows) recordCatalogRow(row);
  }

  const inactive = new Set<string>();
  for (const row of keyed) {
    if (row.cum) {
      const status = statusByCum.get(row.cum);
      if (status && INACTIVE_INVIMA_STATUSES.has(status)) inactive.add(row.productId);
    } else if (row.registration) {
      const statuses = statusesByRegistration.get(row.registration) ?? [];
      if (statuses.length > 0 && statuses.every(status => INACTIVE_INVIMA_STATUSES.has(status))) {
        inactive.add(row.productId);
      }
    }
  }
  return inactive;
}

export function searchPharmacyInvimaCatalog(
  db: DatabaseInstance,
  tenantId: string,
  input: SearchPharmacyInvimaCatalogInput
) {
  const q = input.search?.trim();
  const escaped = q ? q.toLowerCase().replace(/[\\%_]/g, '\\$&') : null;
  const pattern = escaped ? `%${escaped}%` : null;

  const where = and(
    eq(pharmacyInvimaCatalog.tenantId, tenantId),
    input.status ? eq(pharmacyInvimaCatalog.registrationStatus, input.status) : undefined,
    pattern
      ? or(
          sql`lower(${pharmacyInvimaCatalog.cumCode}) like ${pattern} escape '\\'`,
          sql`lower(${pharmacyInvimaCatalog.sanitaryRegistration}) like ${pattern} escape '\\'`,
          sql`lower(${pharmacyInvimaCatalog.productName}) like ${pattern} escape '\\'`,
          sql`lower(${pharmacyInvimaCatalog.activeIngredient}) like ${pattern} escape '\\'`,
          sql`lower(coalesce(${pharmacyInvimaCatalog.authorizationHolder}, '')) like ${pattern} escape '\\'`
        )
      : undefined
  );

  const totalRow = db
    .select({ count: sql<number>`count(*)` })
    .from(pharmacyInvimaCatalog)
    .where(where)
    .get();
  const total = Number(totalRow?.count ?? 0);
  const perPage = input.perPage;
  const page = clampPharmacyPage(total, perPage, input.page);
  const offset = (page - 1) * perPage;

  const items = db
    .select()
    .from(pharmacyInvimaCatalog)
    .where(where)
    .orderBy(asc(pharmacyInvimaCatalog.productName), asc(pharmacyInvimaCatalog.cumCode))
    .limit(perPage)
    .offset(offset)
    .all();

  return { items, total, page, perPage };
}
