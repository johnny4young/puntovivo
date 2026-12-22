/**
 * immutable manager sign-off for the comprehensive day close.
 *
 * One row is allowed per tenant business date. The service freezes the exact
 * report presented to the manager, hashes its canonical JSON representation,
 * and writes the sign-off plus its audit row in one immediate SQLite
 * transaction. Reads verify both the schema and hash before returning legal
 * evidence to the UI.
 */
import { createHash } from 'node:crypto';
import { and, eq, isNotNull } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  DAY_CLOSE_PDF_MIME_TYPE,
  DAY_CLOSE_PDF_RENDERER_VERSION,
  DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
  cashSessions,
  dayCloseArtifacts,
  dayCloseSignoffs,
  tenants,
  users,
  type DayCloseSignatureMethod,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { verifyOwnStaffPin } from '../../security/staffPinCheck.js';
import { writeAuditLog } from '../audit-logs.js';
import { hashCanonicalInput } from '../idempotency/keyHasher.js';
import {
  comprehensiveDayCloseReportOutput,
  dayClosePdfArtifactOutput,
  dayCloseSignoffMetadataOutput,
  type DayClosePdfArtifactOutput,
  type DayCloseSignoffMetadataOutput,
  type DayCloseSignoffOutput,
} from '../../trpc/schemas/reports.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import { computeComprehensiveDayCloseReport } from './comprehensive-day-close.js';
import { closedInWindowConditions } from './day-close-checklist.js';
import { buildDayClosePdfFilename, renderDayClosePdf } from './day-close-pdf.js';

export type DayCloseSignatureInput =
  { method: 'pin'; pin: string } | { method: 'drawn'; path: string };

interface SignDayCloseInput {
  tenantId: string;
  actorId: string;
  date: string;
  operationId: string;
  signature?: DayCloseSignatureInput | undefined;
  now?: Date;
}

const signoffSelection = {
  id: dayCloseSignoffs.id,
  businessDate: dayCloseSignoffs.businessDate,
  schemaVersion: dayCloseSignoffs.schemaVersion,
  timeZone: dayCloseSignoffs.timeZone,
  currencyCode: dayCloseSignoffs.currencyCode,
  reportSnapshot: dayCloseSignoffs.reportSnapshot,
  reportHash: dayCloseSignoffs.reportHash,
  signedByUserId: dayCloseSignoffs.signedByUserId,
  signedByName: dayCloseSignoffs.signedByName,
  signedAt: dayCloseSignoffs.signedAt,
  signatureMethod: dayCloseSignoffs.signatureMethod,
  signaturePath: dayCloseSignoffs.signaturePath,
  artifactId: dayCloseArtifacts.id,
  artifactRendererVersion: dayCloseArtifacts.rendererVersion,
  artifactLocale: dayCloseArtifacts.locale,
  artifactFilename: dayCloseArtifacts.filename,
  artifactMimeType: dayCloseArtifacts.mimeType,
  artifactByteSize: dayCloseArtifacts.byteSize,
  artifactPayloadHash: dayCloseArtifacts.payloadHash,
  artifactReportHash: dayCloseArtifacts.reportHash,
  artifactPayload: dayCloseArtifacts.payload,
  artifactCreatedAt: dayCloseArtifacts.createdAt,
} as const;

type SignoffRow = {
  id: string;
  businessDate: string;
  schemaVersion: number;
  timeZone: string;
  currencyCode: string;
  reportSnapshot: Record<string, unknown>;
  reportHash: string;
  signedByUserId: string;
  signedByName: string;
  signedAt: string;
  signatureMethod: DayCloseSignatureMethod;
  signaturePath: string | null;
  artifactId: string | null;
  artifactRendererVersion: number | null;
  artifactLocale: string | null;
  artifactFilename: string | null;
  artifactMimeType: string | null;
  artifactByteSize: number | null;
  artifactPayloadHash: string | null;
  artifactReportHash: string | null;
  artifactPayload: Buffer | null;
  artifactCreatedAt: string | null;
};

export interface DayClosePdfDownload {
  metadata: DayClosePdfArtifactOutput;
  payload: Buffer;
}

function throwAlreadySigned(date: string, signoffId?: string): never {
  return throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'DAY_CLOSE_ALREADY_SIGNED',
    message: 'The business day already has an immutable manager sign-off',
    details: { date, ...(signoffId ? { signoffId } : {}) },
  });
}

function throwIntegrityFailed(row: Pick<SignoffRow, 'id' | 'businessDate'>): never {
  return throwServerError({
    trpcCode: 'INTERNAL_SERVER_ERROR',
    errorCode: 'DAY_CLOSE_SIGNOFF_INTEGRITY_FAILED',
    message: 'The signed day-close snapshot failed schema or hash verification',
    details: { signoffId: row.id, date: row.businessDate },
  });
}

function sha256(payload: Uint8Array): string {
  return createHash('sha256').update(payload).digest('hex');
}

function cashierNotesFingerprint(
  notes: ReadonlyArray<{ sessionId: string; recordedAt: string }> | undefined
): string {
  if (!notes || notes.length === 0) return '';
  return [...notes]
    .map(item => `${item.sessionId}:${item.recordedAt}`)
    .sort()
    .join('|');
}

function artifactMetadataFromRow(row: SignoffRow): DayClosePdfArtifactOutput | null {
  const artifactValues = [
    row.artifactId,
    row.artifactRendererVersion,
    row.artifactLocale,
    row.artifactFilename,
    row.artifactMimeType,
    row.artifactByteSize,
    row.artifactPayloadHash,
    row.artifactReportHash,
    row.artifactPayload,
    row.artifactCreatedAt,
  ];
  if (artifactValues.every(value => value === null)) return null;
  if (
    row.artifactId === null ||
    row.artifactRendererVersion !== DAY_CLOSE_PDF_RENDERER_VERSION ||
    row.artifactLocale === null ||
    row.artifactFilename === null ||
    row.artifactMimeType !== DAY_CLOSE_PDF_MIME_TYPE ||
    row.artifactByteSize === null ||
    row.artifactPayloadHash === null ||
    row.artifactReportHash !== row.reportHash ||
    row.artifactPayload === null ||
    row.artifactCreatedAt === null ||
    row.artifactPayload.byteLength !== row.artifactByteSize ||
    sha256(row.artifactPayload) !== row.artifactPayloadHash
  ) {
    throwIntegrityFailed(row);
  }
  const metadata = dayClosePdfArtifactOutput.safeParse({
    id: row.artifactId,
    rendererVersion: DAY_CLOSE_PDF_RENDERER_VERSION,
    locale: row.artifactLocale,
    filename: row.artifactFilename,
    mimeType: DAY_CLOSE_PDF_MIME_TYPE,
    byteSize: row.artifactByteSize,
    payloadHash: row.artifactPayloadHash,
    createdAt: row.artifactCreatedAt,
  });
  if (!metadata.success) throwIntegrityFailed(row);
  return metadata.data;
}

function metadataFromRow(row: SignoffRow): DayCloseSignoffMetadataOutput {
  if (row.schemaVersion !== DAY_CLOSE_SIGNOFF_SCHEMA_VERSION) {
    throwIntegrityFailed(row);
  }
  return {
    id: row.id,
    date: row.businessDate,
    schemaVersion: DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
    timeZone: row.timeZone,
    currencyCode: row.currencyCode,
    reportHash: row.reportHash,
    signedAt: row.signedAt,
    signedBy: { id: row.signedByUserId, name: row.signedByName },
    pdf: artifactMetadataFromRow(row),
    signatureMethod: row.signatureMethod,
  };
}

function presentVerifiedSignoff(row: SignoffRow): DayCloseSignoffOutput {
  if (hashCanonicalInput(row.reportSnapshot) !== row.reportHash) {
    throwIntegrityFailed(row);
  }
  const parsedReport = comprehensiveDayCloseReportOutput.safeParse(row.reportSnapshot);
  if (!parsedReport.success) {
    throwIntegrityFailed(row);
  }
  const metadata = metadataFromRow(row);
  if (
    parsedReport.data.date !== metadata.date ||
    parsedReport.data.timeZone !== metadata.timeZone ||
    parsedReport.data.currencyCode !== metadata.currencyCode
  ) {
    throwIntegrityFailed(row);
  }
  return { ...metadata, report: parsedReport.data, signaturePath: row.signaturePath };
}

function findSignoffRow(
  db: DatabaseInstance,
  tenantId: string,
  date: string
): SignoffRow | undefined {
  return db
    .select(signoffSelection)
    .from(dayCloseSignoffs)
    .leftJoin(
      dayCloseArtifacts,
      and(
        eq(dayCloseArtifacts.tenantId, dayCloseSignoffs.tenantId),
        eq(dayCloseArtifacts.signoffId, dayCloseSignoffs.id)
      )
    )
    .where(and(eq(dayCloseSignoffs.tenantId, tenantId), eq(dayCloseSignoffs.businessDate, date)))
    .get();
}

function findSignoffRowByArtifact(
  db: DatabaseInstance,
  tenantId: string,
  artifactId: string
): SignoffRow | undefined {
  return db
    .select(signoffSelection)
    .from(dayCloseSignoffs)
    .innerJoin(
      dayCloseArtifacts,
      and(
        eq(dayCloseArtifacts.tenantId, dayCloseSignoffs.tenantId),
        eq(dayCloseArtifacts.signoffId, dayCloseSignoffs.id)
      )
    )
    .where(and(eq(dayCloseSignoffs.tenantId, tenantId), eq(dayCloseArtifacts.id, artifactId)))
    .get();
}

export function getDayCloseSignoff(
  db: DatabaseInstance,
  tenantId: string,
  date: string
): DayCloseSignoffOutput | null {
  const row = findSignoffRow(db, tenantId, date);
  return row ? presentVerifiedSignoff(row) : null;
}

/**
 * Metadata of the signed close WITHOUT the report snapshot.
 *
 * The read is deliberately as expensive as the full one: the snapshot is
 * still loaded and its hash still verified, because answering "signed"
 * from an unverified row would hand a phone false reassurance about
 * evidence that may have been tampered with. What this saves is the wire,
 * not the work - the companion needs signed-or-not, who and when, and has
 * no use for the payments, cash and fiscal blocks of the report.
 */
export function getDayCloseSignoffMetadata(
  db: DatabaseInstance,
  tenantId: string,
  date: string
): DayCloseSignoffMetadataOutput | null {
  const signoff = getDayCloseSignoff(db, tenantId, date);
  if (!signoff) return null;
  // The metadata schema itself decides what metadata is, so a field added
  // to it later travels without anyone remembering to copy it here.
  return dayCloseSignoffMetadataOutput.parse(signoff);
}

/** Tenant-scoped binary lookup used only by the authenticated Fastify route. */
export function getDayClosePdfArtifact(
  db: DatabaseInstance,
  tenantId: string,
  artifactId: string
): DayClosePdfDownload | null {
  const row = findSignoffRowByArtifact(db, tenantId, artifactId);
  if (!row) return null;
  const verified = presentVerifiedSignoff(row);
  if (!verified.pdf || !row.artifactPayload) throwIntegrityFailed(row);
  return { metadata: verified.pdf, payload: row.artifactPayload };
}

function isDayCloseUniqueConstraint(error: unknown): boolean {
  if (!error || typeof error !== 'object') return false;
  const candidate = error as { code?: unknown; message?: unknown };
  return (
    candidate.code === 'SQLITE_CONSTRAINT_UNIQUE' &&
    typeof candidate.message === 'string' &&
    candidate.message.includes('day_close_signoffs.tenant_id') &&
    candidate.message.includes('day_close_signoffs.business_date')
  );
}

export async function signDayClose(
  db: DatabaseInstance,
  input: SignDayCloseInput
): Promise<DayCloseSignoffMetadataOutput> {
  const existing = findSignoffRow(db, input.tenantId, input.date);
  if (existing) throwAlreadySigned(input.date, existing.id);

  const signer = db
    .select({
      id: users.id,
      name: users.name,
      tenantName: tenants.name,
      staffPinHash: users.staffPinHash,
    })
    .from(users)
    .innerJoin(tenants, eq(users.tenantId, tenants.id))
    .where(and(eq(users.id, input.actorId), eq(users.tenantId, input.tenantId)))
    .get();
  if (!signer) {
    throwServerError({
      trpcCode: 'UNAUTHORIZED',
      errorCode: 'AUTH_USER_NOT_FOUND',
      message: 'The authenticated signer no longer exists in this tenant',
    });
  }

  const signatureMethod: DayCloseSignatureMethod = input.signature?.method ?? 'session';
  if (
    input.signature?.method === 'pin' &&
    !(await verifyOwnStaffPin(
      db,
      { tenantId: input.tenantId, userId: signer.id, staffPinHash: signer.staffPinHash },
      input.signature.pin
    ))
  ) {
    throwServerError({
      // Not 401: the client refreshes and resends on 401, which would count one wrong PIN twice.
      trpcCode: 'FORBIDDEN',
      errorCode: 'DAY_CLOSE_PIN_INVALID',
      message: 'The staff PIN does not match',
    });
  }
  const signaturePath = input.signature?.method === 'drawn' ? input.signature.path : null;

  const report = await computeComprehensiveDayCloseReport(db, {
    tenantId: input.tenantId,
    date: input.date,
    ...(input.now ? { now: input.now } : {}),
  });
  if (!report.readiness.readyToSign) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'DAY_CLOSE_NOT_READY',
      message: 'The day-close report still has blocking reconciliation items',
      details: { date: input.date, blockers: report.readiness.blockers },
    });
  }

  const expectedNotesFingerprint = cashierNotesFingerprint(report.cash.cashierNotes);
  const signedAt = (input.now ?? new Date()).toISOString();
  const reportSnapshot = report as unknown as Record<string, unknown>;
  const reportHash = hashCanonicalInput(reportSnapshot);
  const locale = await resolveTenantLocale(db, input.tenantId);
  const artifactPayload = await renderDayClosePdf({
    tenantName: signer.tenantName,
    report,
    reportHash,
    signedByName: signer.name,
    signedAt,
    signatureMethod,
    locale,
  });
  const id = nanoid();
  const artifactId = nanoid();
  const artifactPayloadHash = sha256(artifactPayload);
  const artifactFilename = buildDayClosePdfFilename(input.date, reportHash);
  const row: SignoffRow = {
    id,
    businessDate: input.date,
    schemaVersion: DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
    timeZone: report.timeZone,
    currencyCode: report.currencyCode,
    reportSnapshot,
    reportHash,
    signedByUserId: signer.id,
    signedByName: signer.name,
    signedAt,
    signatureMethod,
    signaturePath,
    artifactId,
    artifactRendererVersion: DAY_CLOSE_PDF_RENDERER_VERSION,
    artifactLocale: locale.locale,
    artifactFilename,
    artifactMimeType: DAY_CLOSE_PDF_MIME_TYPE,
    artifactByteSize: artifactPayload.byteLength,
    artifactPayloadHash,
    artifactReportHash: reportHash,
    artifactPayload,
    artifactCreatedAt: signedAt,
  };

  try {
    db.transaction(
      tx => {
        const concurrent = findSignoffRow(tx, input.tenantId, input.date);
        if (concurrent) throwAlreadySigned(input.date, concurrent.id);

        // Re-verify cashier closing notes under the writer lock so a note saved
        // while rendering the PDF is never omitted from the frozen sign-off.
        const currentNotes = tx
          .select({
            sessionId: cashSessions.id,
            recordedAt: cashSessions.cashierClosingNoteAt,
          })
          .from(cashSessions)
          .where(
            and(
              closedInWindowConditions(
                input.tenantId,
                report.window.start,
                report.window.endExclusive
              ),
              isNotNull(cashSessions.cashierClosingNote),
              isNotNull(cashSessions.cashierClosingNoteAt)
            )
          )
          .all();
        const currentNotesFingerprint = cashierNotesFingerprint(
          currentNotes.filter(
            (item): item is { sessionId: string; recordedAt: string } => item.recordedAt !== null
          )
        );
        if (currentNotesFingerprint !== expectedNotesFingerprint) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'DAY_CLOSE_EVIDENCE_CHANGED',
            message: 'Cashier closing notes changed while preparing the day-close sign-off',
            details: { date: input.date },
          });
        }

        tx.insert(dayCloseSignoffs)
          .values({
            id: row.id,
            tenantId: input.tenantId,
            businessDate: row.businessDate,
            schemaVersion: row.schemaVersion,
            timeZone: row.timeZone,
            currencyCode: row.currencyCode,
            reportSnapshot: row.reportSnapshot,
            reportHash: row.reportHash,
            signedByUserId: row.signedByUserId,
            signedByName: row.signedByName,
            signedAt: row.signedAt,
            signatureMethod,
            signaturePath,
          })
          .run();

        tx.insert(dayCloseArtifacts)
          .values({
            id: artifactId,
            tenantId: input.tenantId,
            signoffId: id,
            rendererVersion: DAY_CLOSE_PDF_RENDERER_VERSION,
            locale: locale.locale,
            filename: artifactFilename,
            mimeType: DAY_CLOSE_PDF_MIME_TYPE,
            byteSize: artifactPayload.byteLength,
            payloadHash: artifactPayloadHash,
            reportHash,
            payload: artifactPayload,
            createdAt: signedAt,
          })
          .run();

        writeAuditLog({
          tx,
          tenantId: input.tenantId,
          actorId: signer.id,
          action: 'day_close.sign_off',
          resourceType: 'day_close_signoff',
          resourceId: id,
          before: null,
          after: {
            businessDate: input.date,
            schemaVersion: DAY_CLOSE_SIGNOFF_SCHEMA_VERSION,
            timeZone: report.timeZone,
            currencyCode: report.currencyCode,
            reportHash,
            signedAt,
            pdfArtifactId: artifactId,
            pdfPayloadHash: artifactPayloadHash,
            pdfByteSize: artifactPayload.byteLength,
            pdfFilename: artifactFilename,
            signatureMethod,
          },
          metadata: { attestationAccepted: true },
          operationId: input.operationId,
        });
      },
      { behavior: 'immediate' }
    );
  } catch (error) {
    if (isDayCloseUniqueConstraint(error)) throwAlreadySigned(input.date);
    throw error;
  }

  return metadataFromRow(row);
}
