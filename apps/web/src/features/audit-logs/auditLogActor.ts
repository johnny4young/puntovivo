import type { TFunction } from 'i18next';
import type { AuditLogEntry } from '@/types';

/** The barcode a system update removed, or null when a person made the change. */
export function getMigrationClearedBarcode(entry: AuditLogEntry): string | null {
  if (entry.action !== 'product.update' || entry.metadata?.source !== 'migration') return null;
  return typeof entry.before?.barcode === 'string' ? entry.before.barcode : null;
}

/** Migration rows store a tenant admin only because the column requires a user. */
export function resolveAuditActorLabel(entry: AuditLogEntry, t: TFunction): string {
  if (getMigrationClearedBarcode(entry) !== null) return t('auditLogs:history.systemActor');
  return entry.actorName ?? entry.actorEmail ?? entry.actorId;
}
