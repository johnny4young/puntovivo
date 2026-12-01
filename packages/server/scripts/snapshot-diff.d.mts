type SnapshotTables = Record<string, { columns: Record<string, unknown> }>;

export function renameAmbiguities(previous: SnapshotTables, current: SnapshotTables): string[];
export function touchedObjects(statements: readonly string[]): string[];
export function unexplainedObjects(statements: readonly string[], sql: string): string[];
