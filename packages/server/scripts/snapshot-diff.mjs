/**
 * Snapshot diff helpers shared by db:generate and the schema drift test.
 *
 * @module scripts/snapshot-diff
 */

/**
 * A drop plus an add in the same scope makes drizzle-kit ask whether it is a
 * rename on stdin, so callers must stop before diffing.
 */
export function renameAmbiguities(previous, current, previousViews = {}, currentViews = {}) {
  const ambiguous = (before, after) =>
    before.some(name => !after.includes(name)) && after.some(name => !before.includes(name));
  const problems = [];
  if (ambiguous(Object.keys(previous), Object.keys(current))) {
    problems.push('tables were both dropped and created');
  }
  if (ambiguous(Object.keys(previousViews ?? {}), Object.keys(currentViews ?? {}))) {
    problems.push('views were both dropped and created');
  }
  for (const [name, table] of Object.entries(current)) {
    const before = previous[name];
    if (before && ambiguous(Object.keys(before.columns), Object.keys(table.columns))) {
      problems.push(`${name} has columns both dropped and created`);
    }
  }
  return problems;
}

const SQL_NOISE = /'(?:''|[^'])*'|--[^\r\n]*|\/\*[\s\S]*?\*\//g;
const OBJECT_NAME =
  /\b(?:TABLE|VIEW|INDEX|ON|INTO|ADD|COLUMN|TO)\s+(?:IF (?:NOT )?EXISTS\s+)?`([^`]+)`/gi;
const REBUILD_TABLE = /\bCREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?`(__new_([^`]+))`/gi;

/** Remove string literals and comments in one pass so their text never masquerades as DDL. */
function stripSqlNoise(sql) {
  return sql.replace(SQL_NOISE, ' ');
}

function sqlMentions(cleanedSql, pattern) {
  return new RegExp(`(?<![\\w$])${pattern}(?![\\w$])`).test(cleanedSql);
}

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** Tables, views, indexes and columns the statements act on; rebuild temp tables map to their target. */
export function touchedObjects(statements) {
  const names = new Set();
  for (const statement of statements) {
    for (const [, name] of stripSqlNoise(statement).matchAll(OBJECT_NAME)) {
      names.add(name.replace(/^__new_/, ''));
    }
  }
  return [...names];
}

/** Objects the statements act on that the migration SQL never names, itself or as its rebuild table. */
export function unexplainedObjects(statements, sql) {
  const cleanedSql = stripSqlNoise(sql);
  const rebuilt = new Map();
  for (const statement of statements) {
    for (const [, tempName, targetName] of stripSqlNoise(statement).matchAll(REBUILD_TABLE)) {
      rebuilt.set(targetName, tempName);
    }
  }
  return touchedObjects(statements).filter(name => {
    const rebuildTemp = rebuilt.get(name);
    if (rebuildTemp) {
      return !sqlMentions(cleanedSql, escapeRegExp(rebuildTemp));
    }
    return !sqlMentions(cleanedSql, `(?:__new_)?${escapeRegExp(name)}`);
  });
}
