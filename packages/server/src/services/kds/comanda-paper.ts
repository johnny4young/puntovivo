/**
 * Whether a kitchen comanda may be on paper, remembered on its own print job.
 *
 * The job status, attempts and last error are overwritten by retries, so a
 * possible print is also kept in the payload, which no retry rewrites.
 *
 * @module services/kds/comanda-paper
 */
import { and, eq, sql, type SQL } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { hardwareOutbox } from '../../db/schema.js';
import type { NormalizedHardwareErrorKind } from '../peripherals/types.js';

/** Raised before the first byte leaves; anything else may have printed. */
const PRE_WRITE_ERRORS: ReadonlySet<unknown> = new Set<NormalizedHardwareErrorKind>([
  'DEVICE_OFFLINE',
  'DEVICE_TIMEOUT',
  'INVALID_CONFIG',
  'DRIVER_NOT_IMPLEMENTED',
]);

/** Whether an attempt that ended in this error may still have printed. */
export const leavesPaperInDoubt = (error: { errorCode?: unknown } | null): boolean =>
  error !== null && !PRE_WRITE_ERRORS.has(error.errorCode);

/** Payload with the mark set, for an update of `hardware_outbox`. */
export const markedPayload: SQL = sql`json_set(${hardwareOutbox.payload}, '$.mayHavePrinted', json('true'))`;

export function markComandaMayHavePrinted(
  tx: DatabaseInstance,
  job: { id: string; tenantId: string }
): undefined {
  tx.update(hardwareOutbox)
    .set({ payload: markedPayload })
    .where(and(eq(hardwareOutbox.id, job.id), eq(hardwareOutbox.tenantId, job.tenantId)))
    .run();
}

export function comandaMayHavePrinted(
  job: Pick<typeof hardwareOutbox.$inferSelect, 'status' | 'payload' | 'lastError'>
): boolean {
  return (
    job.status === 'submitting' ||
    job.status === 'printed' ||
    job.payload.mayHavePrinted === true ||
    // Jobs that failed before the mark existed only have their last error.
    leavesPaperInDoubt(job.lastError)
  );
}
