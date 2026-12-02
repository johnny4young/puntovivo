type SnapshotTables = Record<string, { columns: Record<string, unknown> }>;
type SnapshotViews = Record<string, unknown>;

export function renameAmbiguities(
  previous: SnapshotTables,
  current: SnapshotTables,
  previousViews?: SnapshotViews,
  currentViews?: SnapshotViews
): string[];
export function touchedObjects(statements: readonly string[]): string[];
export function unexplainedObjects(statements: readonly string[], sql: string): string[];
