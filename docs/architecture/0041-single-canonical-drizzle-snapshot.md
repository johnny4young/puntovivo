# 0041 — Single canonical Drizzle snapshot

**Language:** English · [Español](../es/architecture/0041-single-canonical-drizzle-snapshot.md)

> Status: Accepted
> Date: 2026-12-01

## Context

`drizzle-kit generate` (0.31) writes the whole schema to a new
`meta/NNNN_snapshot.json` for every migration: about 40,000 lines and 1.2 MB
for 220 tables. Git counts a new file whole, so a migration that adds one column
produced a pull request of more than 40,000 lines, and `meta/` had grown to
117 files and 81 MB. Every upgrade test that copies the migrations folder paid
for those 81 MB too.

Only the newest snapshot matters. To generate, drizzle-kit lists `meta/`
without the files that start with `_`, sorts them and diffs the schema against
the last one. The runtime migrator never reads snapshots: it reads
`meta/_journal.json` and the `.sql` files.

## Decision

- `packages/server/src/db/migrations/meta/` holds exactly `_journal.json` and
  `latest_snapshot.json`. The SQL files and the journal are unchanged, so
  installed databases are not affected.
- Migrations are generated only with
  `pnpm --filter @puntovivo/server run db:generate -- --name=<name>`
  (`packages/server/scripts/generate-migration.mjs`). The wrapper runs
  drizzle-kit in place with `drizzle.config.ts`. drizzle-kit reads
  `latest_snapshot.json` as the previous snapshot because it is the only file
  without a leading underscore. The wrapper then promotes the new numbered
  snapshot onto `latest_snapshot.json` and deletes it.
- The snapshot is written in canonical form: object keys sorted recursively,
  array order kept, two-space indentation and a final LF. drizzle-kit's own key
  order is not stable, so a `--custom` migration with no schema change used to
  rewrite 2,237 lines. In canonical form it changes 2 lines (`id` and
  `prevId`), and a one-column change is +9/-2.
- The wrapper fails closed. It rejects `--config`, `--out`, `--schema`,
  `--dialect`, `--prefix`, `--driver` and `--casing`. It refuses to run
  without `latest_snapshot.json`, because drizzle-kit would then diff against
  an empty schema and recreate every table. It writes through an
  underscore-prefixed temporary file and an atomic rename.
- `latest_snapshot.json` is marked `linguist-generated` and ignored by
  Prettier, because the wrapper is its only writer.

### Rejected alternatives

- **Staging in the system temp folder.** drizzle-kit 0.31 reads snapshots
  through `./${path}`, so an absolute `out` fails with `ENOENT`. On Windows the
  temp folder can be on another drive, and a temporary config outside the
  package is not loaded.
- **Drizzle 1.0.** The release candidate still writes a full `snapshot.json`
  per migration, so the diff problem stays.
- **No snapshot at all.** drizzle-kit would then generate every table from
  scratch.

## Guards

Without a `prevId` chain, three checks keep `schema.ts`, the snapshot and the
SQL in agreement:

- `scripts/check-migration-chain.mjs` (`ci:shared`) checks the journal against
  the SQL files and rejects any file in `meta/` other than the two above,
  including a numbered snapshot left by a direct `drizzle-kit generate`.
- `schema-snapshot-drift.test.ts` (`ci:server`) diffs `schema.ts` against
  `latest_snapshot.json` with `drizzle-kit/api` and requires zero statements.
- `schema-vs-effective-db.test.ts` (`ci:server`) replays the SQL into an empty
  database and compares it with the snapshot.

A snapshot merged by hand, or a schema change without a migration, fails one of
these checks.

## Branches with an old-format migration

A branch that already carries `NNNN_<tag>.sql` and `meta/NNNN_snapshot.json`
rebases onto `main` and runs `db:generate`:

```bash
git rebase origin/main
pnpm --filter @puntovivo/server run db:generate
```

The wrapper adopts the numbered snapshot when it belongs to the newest journal
entry, its SQL file exists, its `prevId` equals the `id` of
`latest_snapshot.json`, and every table, index and column its content changes
on top of `latest_snapshot.json` is named in that SQL. A matching `prevId` alone
does not prove a branch snapshot carries what `main` changed since. drizzle-kit
then reports no schema changes. The `.sql`
file is never regenerated, so hand-written data changes and the journal
`tag`/`when` are kept. Otherwise the wrapper stops without changing anything,
and the migration has to be generated again on top of `main`. A branch stacked
on an adopted one can bring the same snapshot back after its rebase; the
wrapper deletes it when it matches `latest_snapshot.json`.

Two branches that each add a migration still conflict, now on the `id`/`prevId`
lines of `latest_snapshot.json` and on `_journal.json`. The second branch
regenerates on top of `main`; it never resolves the snapshot by hand.

## Consequences

- A migration pull request shows the schema change, not 40,000 lines, and
  `meta/` stays about 1.2 MB instead of growing 1.2 MB per migration. Git
  history is not rewritten.
- `packages/server/dist/db/migrations/` and the Electron build copy only the
  SQL files and the journal.
- Moving to Drizzle 1.0 later needs every historical snapshot for
  `drizzle-kit up`. Snapshots `0000`–`0116` come from the commit before this
  change, and later ones from successive versions of `latest_snapshot.json` in
  git.
