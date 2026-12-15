import type { TFunction } from 'i18next';
import type { AuditLogEntry } from '@/types';

/** The id survives the retention sweep, which empties before, after and metadata. */
export function isBarcodeMigrationEntry(entry: AuditLogEntry): boolean {
  return entry.id.startsWith('0125_unique_product_barcodes:');
}

/** Migration rows store a tenant admin only because the column requires a user. */
export function resolveAuditActorLabel(entry: AuditLogEntry, t: TFunction): string {
  if (isBarcodeMigrationEntry(entry)) return t('auditLogs:history.systemActor');
  return entry.actorName ?? entry.actorEmail ?? entry.actorId;
}
