/**
 * Snapshot diff helpers shared by db:generate and the schema drift test.
 *
 * @module scripts/snapshot-diff
 */

/**
 * A drop plus an add in the same scope makes drizzle-kit ask whether it is a
 * rename on stdin, so callers must stop before diffing.
 */
export function renameAmbiguities(previous, current) {
  const ambiguous = (before, after) =>
    before.some(name => !after.includes(name)) && after.some(name => !before.includes(name));
  const problems = [];
  if (ambiguous(Object.keys(previous), Object.keys(current))) {
    problems.push('tables were both dropped and created');
  }
  for (const [name, table] of Object.entries(current)) {
    const before = previous[name];
    if (before && ambiguous(Object.keys(before.columns), Object.keys(table.columns))) {
      problems.push(`${name} has columns both dropped and created`);
    }
  }
  return problems;
}

const OBJECT_NAME =
  /\b(?:TABLE|INDEX|ON|INTO|ADD|COLUMN|TO)\s+(?:IF (?:NOT )?EXISTS\s+)?`([^`]+)`/g;

/** Tables, indexes and columns the statements act on; rebuild temp tables map to their target. */
export function touchedObjects(statements) {
  const names = new Set();
  for (const statement of statements) {
    for (const [, name] of statement.matchAll(OBJECT_NAME)) {
      names.add(name.replace(/^__new_/, ''));
    }
  }
  return [...names];
}

/** Objects the statements act on that the migration SQL never names, itself or as its rebuild table. */
export function unexplainedObjects(statements, sql) {
  return touchedObjects(statements).filter(name => {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return !new RegExp(`(?<!\\w)(?:__new_)?${escaped}(?!\\w)`).test(sql);
  });
}
