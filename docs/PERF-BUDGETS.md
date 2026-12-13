# Performance Budgets

**Language:** English · [Español](es/PERF-BUDGETS.md)

Puntovivo runs on legacy Celeron / 4 GB all-in-one tills. A 50 KB bundle bloat
or a 60 ms regression on a hot read is invisible on a fast workstation and a
visibly slow checkout on the cashier's box. CI budgets catch the regression in
the change that causes it, and every budget increase is a deliberate choice
made in that same change.

The source of truth is `perf-budget.json` at the repo root. These gates run on
fast hosts; [`TARGET-HARDWARE.md`](./TARGET-HARDWARE.md) measures a packaged
build on the J1900 till itself.

## What is enforced today

| Metric                                                                                            | Where                                 | Gate runner                                                                     |
| ------------------------------------------------------------------------------------------------- | ------------------------------------- | ------------------------------------------------------------------------------- |
| Per-chunk JavaScript gzipped bundle size                                                          | `ci:web`                              | `scripts/check-bundle-size.mjs` after `vite build`                              |
| tRPC procedure p95 latency for a curated set of read routes                                       | `ci:server`                           | `__tests__/perf-trpc-latency.test.ts` via vitest                                |
| Store-sized SQLite seed volume, hot-read p95, and critical query plans                            | `ci:server`                           | `packages/server/scripts/run-store-profile-gate.mjs` → isolated vitest          |
| Product/pharmacy profile build time, literal-search relevance, and p95 at 1k, 10k, and 50k rows   | `ci:server`                           | `packages/server/scripts/run-product-search-profile-gate.mjs` → isolated vitest |
| Audit-chain indexed verification, transactional redaction, and RSS at 100k rows                   | `ci:server`                           | `packages/server/scripts/run-audit-chain-profile-gate.mjs` → isolated vitest    |
| Maximum-size launch-product preview and commit elapsed time                                       | `ci:server`                           | `packages/server/scripts/run-store-profile-gate.mjs` → isolated vitest          |
| Virtualised data-table DOM window against a 1,000-row live specimen                               | local web E2E                         | `e2e/web/design-system-scale.spec.ts`                                           |
| Same-renderer retained heap, documents, DOM nodes, and event listeners after long-shift cycles    | opt-in local web E2E                  | `e2e/web/long-shift-soak.spec.ts`                                               |
| 256 MiB encrypted backup streaming + RSS, store create/extract, and bounded lifecycle queue       | `ci:desktop`                          | `scripts/profile-backup-streaming.mjs` + desktop Node tests                     |
| Electron per-process and total memory and built-runtime launch (strict in CI; warn-first locally) | `ci:desktop`                          | `scripts/run-electron-memory-gate.mjs` → `scripts/check-electron-memory.mjs`    |
| Lighthouse web vitals (LCP / TTI / CLS / score) for top routes (strict in CI; warn-first locally) | `ci:web` + `pnpm run perf:lighthouse` | `scripts/run-lighthouse-gate.mjs` → `scripts/check-lighthouse.mjs`              |

The locally enforceable baseline covers bundle size, fixture and store-sized
tRPC p95 latency, literal search at three catalog tiers, bounded data-table
rendering, launch import, encrypted recovery work, Electron memory/launch, and
Lighthouse web vitals. Each enforced budget fails its owning gate when it
regresses.

## How to update a baseline

Two flavors:

### 1. The regression is intentional (new feature legitimately costs the bytes / ms)

In the same PR that introduces the regression:

1. Edit `perf-budget.json` and bump the offending entry to the new
   measured value (round up to the nearest integer for bundle sizes,
   round up to the nearest 5 ms for latency).
2. Mention the metric + the delta in the commit body, e.g.
   `colateral: bump SalesPage bundle budget from 33 to 38 kB gz to
absorb the new keyboard-shortcuts hook`.
3. The reviewer signs off — the budget bump is part of the diff
   under review, not a sneaky escape valve.

### 2. The regression is accidental (no scope change should have moved the metric)

Stop the PR and find the actual cause. The threshold absorbed the
noise; if the gate is firing despite the threshold, something real
changed.

## How to add a new procedure to the latency gate

1. Open `perf-budget.json`, add an entry under `trpcLatencyMs.p95`
   with the desired p95 ceiling (start from a measured run, round
   to the nearest 5 ms).
2. Open `packages/server/src/__tests__/perf-trpc-latency.test.ts`,
   add a branch in `invokeProcedureForLatency()` that calls the
   procedure with minimal inputs (default pagination, identity
   defaults).
3. Run `pnpm run ci:server` to confirm the new gate passes.

## How to add a new chunk to the bundle-size budget

1. Open `perf-budget.json`, add an entry under
   `bundleSize.perChunkGzKb` with the measured gzipped size in KB
   (round up to the nearest integer).
2. The strip-hash logic in `scripts/check-bundle-size.mjs` is
   regex-based — your chunk's name (without the `-<hash>.js`
   suffix) must match the budget key verbatim.

Conditional chunks follow the same fail-closed contract. A chunk that exists only
in some builds cannot keep an unconditional budget entry if other supported
builds omit it: a missing budgeted chunk fails. Conversely, any emitted chunk
at or above 5 kB gzip needs a deliberate matching baseline, including optional
integrations. Do not treat an unbudgeted conditional chunk as a warning-only
exception.

## Capturing baselines from scratch

```
pnpm --filter @puntovivo/web run build
node scripts/check-bundle-size.mjs
```

The PASS report at the end of the script lists each tracked chunk
with budget vs actual. Copy the actual values into
`perf-budget.json`.

For latency, run the dedicated profile with no other performance gate active:

```
pnpm --filter @puntovivo/server run test:perf:trpc
```

When the test fails it prints the measured p95 in the error
message. Use that number as the new baseline.

For Electron memory:

```
pnpm --filter @puntovivo/server run build
pnpm --filter @puntovivo/web run build
pnpm --filter @puntovivo/desktop run build:main
pnpm run perf:electron-memory:gate --strict --require-measurement
```

The PASS table prints the measured main / renderer working-set MB.
Use those values only after a stable run on the same target class.

For Lighthouse web vitals:

```
pnpm run seed:dev                      # demo-co tenant in local.db
pnpm run dev:server                    # 8090 (background)
pnpm run dev:web                       # 3000 (background)
pnpm run perf:lighthouse
```

The script prints `check-lighthouse: host = {...}` followed by
`check-lighthouse: measured = {"schemaVersion":2,"routes":{...}}` with median
LCP / TTI / CLS / score plus
sample count and score-distribution evidence per route; copy the median metrics into
`perf-budget.json::lighthouse.perRoute` (round timings up a little to absorb
run-to-run variance). Retain the host and per-sample diagnostics when changing a
baseline. The isolated runner measures a production preview; the older manual
dev-server instructions are useful for diagnosis but must not recalibrate CI.

To reproduce the push-CI path locally:

```
node scripts/run-lighthouse-gate.mjs --strict --require-measurement
```

The runner owns a temporary database and web build by default, so the CI proof
does not depend on the operator's local `packages/server/data/local.db`, open
browser tabs, or ports 3000/8090.

## How the gates run

### Bundle size

`pnpm run ci:web` chains:

1. Shared checks and the owned dependency-audit runner (`pnpm run ci:audit`),
   then typecheck, lint, unit tests with coverage, and build.
2. `node --test scripts/check-bundle-size.test.mjs` — pins the
   strip-hash regex + compare logic.
3. `node scripts/check-bundle-size.mjs` — reads
   `apps/web/dist/assets/*.js`, computes the gzipped size of each
   chunk, strips the Rolldown content hash (e.g.
   `SalesPage-Br3xY9Q_.js` → `SalesPage`), compares against
   `perf-budget.json::bundleSize.perChunkGzKb`. A chunk that exceeds
   `budget * (1 + thresholdPercent/100)` fails the build with a
   markdown table pointing at the offending chunk and the delta.

Baseline integrity is part of the gate:

- A chunk in the build that is at least `5 kB` gzipped and is not in the
  budget fails the build. The same change must add its deliberate baseline.
  Smaller route splits and micro-icon chunks remain intentionally untracked
  until they grow large enough to deserve an explicit ceiling.
- A chunk in the budget that is no longer in the build fails the build. The
  same change must remove or replace the stale key so the baseline never
  presents dead coverage.

### tRPC p95 latency

`pnpm run ci:server` runs the functional coverage suite first, then
`packages/server/scripts/run-trpc-latency-gate.mjs` starts
`__tests__/perf-trpc-latency.test.ts` in a dedicated one-worker Vitest
process. The profile file is skipped unless that runner sets its explicit
opt-in flag. The test:

1. Boots `createServer({ dbPath: ':memory:' })`.
2. Seeds 30 products + 20 customers so the curated procedures
   exercise non-empty result paths.
3. For every key in `perf-budget.json::trpcLatencyMs.p95`:
   - Runs `warmupIterations` invocations (discarded — JIT settling).
   - Runs `samplesPerProcedure` measured invocations with
     `performance.now()` deltas.
   - Computes p95 with `computePercentile` (linear interpolation).
   - Asserts the p95 fits inside
     `budget * (1 + thresholdPercent/100)`.

Mitigations against runner jitter:

- The profile never shares a worker pool with coverage or the store profile.
- Default `warmupIterations` is 10.
- Default `samplesPerProcedure` is 50.
- p95 (not p99) — less tail noise.
- 20% threshold on top of the budget.

## Startup chunk reachability

The query/TRPC runtime and the interaction-only TanStack Table registry have
separate chunks. Their ceilings are 36 kB and 18 kB gzip, with the shared 5%
bundle tolerance.
The production-manifest regression walks static imports from the shell and POS,
rejects missing graph nodes, and proves Table remains reachable from sales history
without joining the initial route dependency closure.

The shared Vite preload helper has a small, high-priority runtime group. Without
that ownership, recursive vendor grouping can place the helper inside the PDF
chunk and make every dynamic importer eagerly load PDF despite source-level
`import()`. The regression also excludes PDF from the shell/POS static closure;
actual history and export interactions must still work. Native Rolldown
`codeSplitting.groups` retains recursive dependency defaults and React deduplication.
Chunk names alone are not proof of lazy loading.

Startup modules that the entry shares with lazy routes (icons, `Button`, `Modal`,
money helpers, the tRPC client, auth) collect into one `app-shell` chunk
(`$initial` tag, `minShareCount: 2`). Otherwise Rolldown ships them as dozens of
sub-3 kB chunks. Lighthouse simulates each request at 150 ms RTT over six
HTTP/1.1 connections, so request count, not bytes, drives FCP and LCP. Keep the
group at default priority after the vendor group: a negative priority outranks
every group and absorbs the vendor and error-copy splits. The artifact
regression bounds the startup closure and rejects an `app-shell` → entry import
cycle.

Icons live in their own `icons` chunk. Without it, every route pulled each
`lucide-react` icon as a separate request, 12 of them before the sales route's
LCP. The chunk adds about 12 KB gzip to the first load of each route in exchange
for those round trips.

Employment forms and private history load only when opening the employment
workspace, not at application boot.

### Date formatting on repeated POS renders

Tenant-scoped date formatting reuses at most 64 `Intl.DateTimeFormat` objects,
keyed by locale and the complete, canonicalized option set (including timezone).
Dates and formatted results are never retained. Calls without an explicit zone
bypass reuse so an OS timezone change is not hidden. The test oracle covers DST,
locale, calendar, numbering and hour-cycle variants. This removes repeated ICU
formatter construction without hiding checkout controls or changing any existing
Lighthouse score, latency, transfer, or memory budget. It is not, by itself,
evidence that a particular hosted performance failure has been resolved.

Fiscal Operations copy follows its already-lazy panel through the separate
`fiscalOperations` namespace, rather than increasing every Operations landing
visit. The fiscal recovery browser journey exercises its on-demand EN/ES
rendering.

### Initial route and shell translation ownership

Always-mounted chrome must resolve its copy from bootstrap namespaces, even
when its final output is null for a role or runtime. The fiscal contingency
badge and desktop update notice use the small `common` entries; they must not
suspend the entire shell to fetch the fiscal or company-settings dictionaries.
The isolated-i18n shell regression deliberately omits those feature resources
and exercises EN/ES warnings, verification, restart, and recoverable errors.

The sales route starts its initial namespaces alongside its lazy module, not
from an effect after a suspended render. Quick access keeps its own lazy boundary
so its catalog observers do not join the cart's initial commit. History, dialogs,
Table, and PDF also remain lazy. The ten small POS support dictionaries share a
chunk per language; the larger sales dictionary stays independently bounded.
This reduces tiny-module requests. The support chunks have their own ceilings in
`perf-budget.json`. Other routes using customers, promotions, or restaurants
also load that language's support chunk, so the gates measure every route.
Artifact regressions enforce that neither support chunk reaches the static shell
or initial POS graph, and that EN/ES remain separate.
Namespace preloading never starts business queries or bypasses site/role guards.
`useTranslation` retains authority over language changes and loading failures.
Cart summaries are memoized by immutable items and pricing mode so unrelated
query updates do not serialize the same Customer Display projection again.
Heartbeat and reconnect publication are unchanged. Lighthouse also logs bounded
renderer CPU events, with process-local opaque script IDs and no raw trace
arguments or headers. Only canonical same-origin URLs verified against regular
top-level `assets/*.js` files in the current build receive an ID; missing builds, queries, fragments,
external origins, and symlink assets remain unattributed. Bootup and CPU share
the same resolver so IDs correlate within a run. The reverse mapping stays
private, and IDs are not stable across processes. The isolated gate supplies
its own preview build directory to the resolver rather than inspecting an
older checkout dist; external-preview diagnostics can specify
`PUNTOVIVO_LIGHTHOUSE_BUILD_DIRECTORY`. No script names or paths
appear in either diagnostic channel.
Each sample also records its score, LCP, TTI, and CLS before aggregation. CPU
attribution uses the pinned Lighthouse trace processor to select the audited
main frame's renderer threads, including process swaps; tasks starting before
the measured navigation are excluded. The eight longest supported complete
CPU events are diagnostic examples, not an additive CPU total. Output includes
`cpuAttribution: main-frame`, or `unavailable` with an empty list if trace
identity/parsing is unavailable. No raw trace or parser errors are logged.
This internal Lighthouse API is isolated to diagnostics and covered by synthetic
multi-renderer trace tests; revalidate it when upgrading Lighthouse. Its failure
never changes metrics, sampling, score floors, or the strict acceptance policy.

LCP diagnostics expose only an allowlisted element tag and the four observed
trace subparts from the pinned Lighthouse breakdown insight. Missing or invalid
subparts remain null; Lighthouse omits both resource subparts when the LCP
element loads no resource, such as text. A test builds the details with the
pinned Lighthouse producers, so revalidate it when upgrading Lighthouse. Node
text, selectors, labels, attributes, and resource URLs are never included.
These observed timings are not additive to the simulation-adjusted LCP audit
used by the score and budget gates; they do not change measurements,
thresholds, or acceptance.

## Gate contracts

### Data-scale UI contract

`/design-system` Base 08 renders the production `DataTable` with the
deterministic row count declared in
`perf-budget.json::dataScale.designSystemRows` (currently 1,000). This is not a
painted mock: the specimen uses the same sorting, filtering, dense table,
roving keyboard focus, and `@tanstack/react-virtual` window as catalog and
inventory screens.

`e2e/web/design-system-scale.spec.ts` reads the same JSON contract and proves
four operator-visible invariants:

1. The table automatically enters virtualised mode.
2. Real mounted data rows remain at or below
   `dataScale.maxMountedRows` while all 1,000 rows remain addressable.
3. Filtering can locate the final portion of the dataset without changing
   screens or losing the total-row contract.
4. `End` moves keyboard focus across the virtual window to the final row while
   the mounted-row bound remains intact.

The test also applies the standard client-issue tracker, so console errors,
page errors, failed requests, and unexpected HTTP responses fail the proof.
This is a local E2E gate by repository policy; `ci:web` still covers the
component, type, build, bundle, contrast, adaptive, and Lighthouse contracts.

### Same-renderer long-shift contract

`pnpm run test:e2e:web:soak` drives a single authenticated Chromium renderer
through the repeated mount/unmount and query lifecycles declared in
`e2e/web/long-shift-soak.spec.ts`. Five warmup cycles populate finite route and
TanStack Query caches before the baseline. Thirty measured cycles then open and
close product creation, product details, and sales-history surfaces without a
document reload.

At baseline and every tenth cycle, the runner requests GC twice around a short
settle window, reads `Runtime.getHeapUsage`, and reads
`Memory.getDOMCounters`. `perf-budget.json::longShiftSoak.maxGrowth` applies to
the final sample minus the baseline: 4 MB used heap, one document, 100 nodes,
and eight listeners. Intermediate checkpoints stay in the JSON evidence but do
not fail the gate; temporary allocations that disappear by the final forced GC
are not retained leaks.

The same journey validates one concrete risk-heavy lifecycle: it instruments
the browser's Blob URL API, opens purchase OCR, holds the real upload request in
flight, closes the dialog, and requires the created preview URL to be revoked
before the successful response is released. This catches resource ownership
and stale-async regressions that a heap number alone cannot diagnose.

The live soak is opt-in and excluded from the ordinary functional suite and push
CI. `ci:web` does run `long-shift-memory.test.mts` and
`long-shift-soak-contract.test.mjs`, pinning comparison math, metric coverage,
budget shape, tags, serial execution, and that the soak cannot silently enter
the normal suite. Electron main/renderer RSS and launch remain owned by the
separate built-runtime gate below.

### Store-sized SQLite contract

`__tests__/perf-store-profile.test.ts` turns the deterministic `mega` seed into
a server-CI contract rather than a visual demo. The test refuses to benchmark
until one tenant contains at least 500 products, 80 customers, 800 sales, 2,500
inventory movements, 12 orders, 900 audit events, and 150 customer-ledger entries. The
seed also proves that every credit sale has an append-only receivable entry and
that refunded or voided credit sales net to zero through reversal rows.

The ordinary coverage suite intentionally sees this file as skipped. Wall-clock
p95 recorded while hundreds of test files contend across workers measures the
test scheduler, not the SQLite read path. After coverage completes,
`packages/server/scripts/run-store-profile-gate.mjs` starts a portable, single-worker Vitest
process with the explicit opt-in flag. `ci:server` fails if either coverage or
this isolated profile fails.

After five warmups, the suite measures 20 real tRPC caller invocations for each
hot read and computes p95. The checked-in baselines are 10 ms for sales and
inventory movements; 15 ms for stock and audit; 20 ms for replenishment
suggestions; 8 ms for ledger list/balance;
and 60 ms for day-close preview. The complete seed has a 4,000 ms elapsed-time
baseline. Every value receives the store profile's 30% runner-jitter allowance.

The same test runs `EXPLAIN QUERY PLAN` and requires the tenant/date indexes for
sales, inventory movements, customer ledger, and audit logs. This catches a
planner regression even when a fast development machine still hides it.
Parallel coverage inflates individual p95 values by more than an order of
magnitude. The enforced profile therefore runs after server coverage in its own
process, and top-level `ci:web`/`ci:server`/`ci:desktop` commands must run
sequentially on one host instead of weakening the budgets to absorb unrelated
scheduler contention.

This contract closes the server read-side of the store-volume profile. The
write/recovery and built-desktop measurements below are separate operational
profiles; do not infer signed-package or physical-device timings from the
in-memory SQLite gate.

### Product-search scale contract

`__tests__/perf-product-search-profile.test.ts` grows the same deterministic
tenant catalog through 1,000, 10,000, and 50,000 products twice, once per
tenant shape, each in its own in-memory SQLite database: a retail catalog with
no pharmacy profile, and a pharmacy catalog with a one-to-one profile on every
product. The profile runs after the ordinary coverage and store gates in its
own single-worker Vitest process. This keeps wall-clock samples free from the
parallel coverage pool and also exercises the same incremental FTS triggers
used by real product writes.

The shapes use separate databases so each budget is measured on the data it
protects. On hosted runners, profile content makes broad FTS and the hybrid
pool about 20% slower. The pharmacy shape also adds a regulated-metadata lane
that costs about 2.5 times the catalog substring. A single mixed fixture would
either bill retail stores for pharmacy data or let a pharmacy regression hide
under retail headroom. Within one hosted run, the generic substring lane costs
the same on both catalogs.

Each shape requires profile/FTS cardinality parity at every tier: no profile for
retail and one per product for pharmacy. Retail catalog construction and
pharmacy attachment have separate elapsed budgets for every tier, so a future
trigger or profile-write regression cannot hide inside the test timeout. The
gate then drives the production `products.search` tRPC procedure after three
discarded warmups. Both shapes measure:

1. exact SKU resolution through the tenant/code index;
2. selective multi-token prefix lookup through FTS5;
3. a broad two-token prefix that matches the whole generated catalog; and
4. an internal-token substring that deliberately reaches the compatibility
   `LIKE` fallback.

The pharmacy shape adds:

5. active-ingredient prefix lookup through the pharmacy FTS lane;
6. exact sanitary-registration lookup through its tenant-scoped index; and
7. a pharmacy-only internal-token fragment of the active ingredient, which
   reaches the joined regulated-metadata `LIKE` lane.

Exact, FTS, and hybrid-pool ceilings come from `p95` for both shapes. Only the
substring lanes are budgeted per shape: the retail catalog answers to
`p95.substringFallback`, while the pharmacy catalog's generic and metadata
substrings answer to `pharmacyP95`. Kitchen-routing lookups run on the retail
catalog. The catalog and literal search procedures evaluate regulated metadata
only for a tenant that owns a pharmacy profile, so a retail tenant never pays
that join probe.

The same process also calls the production hybrid candidate service directly
with a broad query. It requires exactly 200 tenant-safe FTS candidates and
measures that pool independently without calling an embedding provider. This
pins the request-memory boundary while keeping the timing deterministic and
free from provider latency.

Each query receives 30 recorded samples and a p95 ceiling from
`perf-budget.json::productSearchProfile`. The gate also requires exact result
identity for the selective paths, the configured result bound for broad
search, rejection of an identical cross-tenant SKU/name collision, one FTS row
per sellable tenant product, a successful FTS integrity check, and a virtual
table plus product-primary-key query plan. It therefore fails on relevance or
isolation drift even when a fast machine hides the timing regression.
Thirty samples make the interpolated p95 independent of a single maximum
pause; repeated slow samples still fail the budget, while one scheduler or GC
outlier cannot masquerade as a sustained search regression.

Checked-in baselines retain runner headroom, then apply the shared 35%
tolerance. They are regression budgets rather than user-facing latency SLAs.

- Catalog construction and pharmacy-profile attachment share the 200/800/4,000 ms
  build baselines.
- Broad FTS baselines are 5.5 ms, 24 ms, and 110 ms; the hybrid candidate pool
  uses 5 ms, 20 ms, and 100 ms.
- The 50k substring baseline is 23 ms for both catalog shapes and for kitchen
  routing, which reuses it.
- The pharmacy metadata lane uses 4 ms, 9.5 ms, and 41 ms and never sits below
  the retail substring budget of the same tier.

Recalibrate from a serial profile on the target CI host and keep the
measurements with the change. Do not increase the shared tolerance to hide one
query shape, and do not calibrate only against a faster developer machine.

### Sale catalog-scale contract

`__tests__/perf-sale-catalog-profile.test.ts` sells a three-line cart through
the real `sales.create` tRPC path on a site whose 50,000 active stock-tracked
products already have balance rows, in an isolated single-worker process. A
sale may issue at most one `inventory_balances` insert per cart line. That
count does not depend on host speed, so work that grows with the catalog fails
even on a fast runner. `perf-budget.json::saleCatalogProfile.p95Ms` (50 ms
before the 35% tolerance) bounds the checkout on top of the count.

### Audit-chain scale contract

`__tests__/perf-audit-chain-profile.test.ts` builds a file-backed chain of
100,000 tenant rows and drives the production verifier and privacy-redaction
rewrite in an isolated single-worker process. Verification walks backwards
from the persisted head in 512-row pages forced through
`idx_audit_logs_chain_hash`, hashes large chains in one short-lived worker, and
yields between pages. The test requires a timer to run during the walk, so a
future synchronous full-history loop cannot pass on elapsed time alone.

The redaction path deliberately stays in the caller's BetterSQLite3 write
transaction: the PII disposition, complete chain rewrite, anchor reservation,
and head CAS still commit or roll back together. A connection-local temporary
walk table and a bounded depth cursor keep memory bounded instead of loading
every row into JavaScript. Its depth is the sole temporary key: the source
audit id is already globally unique and the verified link/count walk rejects
cycles, so a second in-memory UNIQUE index on ids would add no integrity
evidence. The gate also proves temporary tables are removed on both success and
fail-closed corruption paths.

`perf-budget.json::auditChainProfile` sets 1,200 ms for verification, 3,500 ms
for redaction, and 160 MiB of maxRSS growth. The elapsed baselines receive the
35% tolerance; the RSS ceiling is absolute. Adjust a baseline only from repeated
serial evidence on the hosted runner class, never by increasing the shared
tolerance or by running this profile beside another performance gate.

`packages/server/scripts/run-audit-chain-profile-gate.mjs`, not the test, judges
all three budgets. When the first sample is over any of them, the runner takes
up to three samples in total and the median of each metric decides, so slow
verification or redaction fails as surely as RSS growth. A failing test is a
correctness failure and is never re-sampled.

The test runs a full GC right before taking the RSS baseline. Without it,
whether a major GC lands inside the measured window depends on the host, and
garbage left over from the seed would count as growth. The runner passes
`--expose-gc` for that, and the test refuses to run without it. Memory the code
retains still counts, because a GC frees only garbage.

The runner prints the host before sampling: Node and V8, CPU model, cores, total
and cgroup memory, THP mode, glibc, runner image, and memory-related environment
variables. The measured line carries RSS, anonymous, file-backed and huge-page
memory and the V8 heap at the baseline, after verification and after redaction.
A failure names the host and how much each component grew.

### Product-vector storage and model evidence

Two operator-invoked benchmarks make vector/model changes reviewable without
adding provider or host noise to ordinary CI:

- `pnpm --filter @puntovivo/server run benchmark:vector-storage` compares
  deterministic decimal JSON and portable `PVEC` float32 decoding plus cosine
  ranking over the production 200-candidate ceiling. It covers 384–4,096
  dimensions, 30 samples, storage bytes, p95, recall@10, and maximum similarity
  error.
- `pnpm --filter @puntovivo/server run benchmark:product-embeddings -- --models=<comma-separated-models>` embeds the versioned 36-product,
  24-query corpus with local Ollama. It records nDCG@10, recall@3, MRR, top-1,
  full top-ten evidence, dimensions, observed batch/warmup latency, installed
  model digest, and JSON/PVEC storage.

Use `--output=<path>` to retain a report. The checked-in evidence is under
`docs/assets/benchmarks/`; a server test binds it to the corpus SHA, the
selected Ollama default, the codec version, and the 200-candidate production
limit. The runners record no hostname. Ollama warmup is cache-, order-, and
host-sensitive and is diagnostic evidence, not a strict latency floor.

The retained evidence selected `PVEC` storage and `embeddinggemma` as the
Ollama default. These are architecture-selection observations, not universal
model rankings or user-facing service-level promises. The numbers are in
[ADR-0011](./architecture/0011-product-search-vectors.md).

### Operational continuity contract

`perf-budget.json::operationalProfile` extends the store profile beyond hot
reads:

- The isolated server runner previews and commits the transport maximum of 500
  launch-product rows through the real tRPC caller. The checked-in baselines
  are 750 ms for preview and 2,500 ms for commit.
- Desktop Node tests create an encrypted 5,000-row SQLCipher database, build a
  production backup ZIP, extract it, run integrity validation with the same
  key, and verify the full row count. Creation and extraction each have a
  2,500 ms baseline.
- `ci:desktop` also runs the production streaming path in an isolated worker
  against an encrypted 256 MiB database. Its OS-recorded high-water RSS must
  stay at or below 256 MiB and grow by no more than 96 MiB from the post-load
  baseline. A 1 MiB end-to-end warmup happens before that growth baseline so
  fixed SQLCipher/ZIP/JIT arenas remain covered by the absolute ceiling while
  growth measures payload scaling. This catches synchronous SQLite native
  peaks that an event-loop timer cannot observe. `pnpm run perf:backup:release` runs the same strict
  round trip locally with a 1 GiB database; it is intentionally too expensive
  for every push runner.
- The database-lifecycle FIFO accepts at most 16 outstanding backup/restore
  operations. A seventeenth request rejects explicitly instead of retaining
  unbounded closures while the embedded server is stopped.
- The Electron memory gate also times the built-runtime launch, from process
  creation to the end of the first window's load event, against a 20,000 ms
  baseline.

Elapsed-time baselines share a 35% runner-jitter allowance; the streaming RSS
ceilings and queue bound are exact. These are regression budgets,
not service promises. Signed installer startup and production-volume recovery
on Linux, macOS, and Windows remain release-candidate evidence because CI's
built runtime is not a packaged or signed artifact.

### Electron memory and built-runtime launch (strict in CI, warn-first locally)

`scripts/check-electron-memory.mjs` hands the measurement to
`@electron-stagewright/plugin-budget`. `scripts/lib/electron-budget.mjs`
writes the kit's budget file from `perf-budget.json::electronMemoryMb` and
`operationalProfile.desktopLaunchElapsedMs`, so `perf-budget.json` stays the
only place to change a limit. The kit's `electron-stagewright-budget measure`
launches the built app three times in one run, each on an empty profile
(`cold`), and skips a launch that fails (`--skip-failed-rounds`). The
workload in `scripts/electron-budget-mounted-workload.mjs` fails a launch
whose React root never mounted, so a Chromium error page cannot pass, then
idles for 2 s.

Memory stays in the metric the ceilings were captured in: the `workingSet` of
`app.getAppMetrics()`, summed per process type (`main`, `renderer`, `gpu`,
`utility`) and in total, with the shared `thresholdPercent`. Every report
table names the metric next to the value. Compositing and network memory live
outside main and renderer, so GPU and the total that includes it stay gated.
The working set does not see everything: on macOS the GPU process reports
about 100 MB while `footprint` shows most graphics memory outside it, and the
Linux CI runner starts a GPU process only on some launches. Each ceiling is
the largest of the macOS and hosted Linux measurements. The Linux leg runs on
a pinned `ubuntu-26.04` image, because a runner image change alone moved the
utility working set from about 95 to 120 MB. Recapture on the new image when
you move the pin. The gate compares the
median of the three launches. Startup is process creation to the end of the
first window's load event, against
`operationalProfile.desktopLaunchElapsedMs`.

`ci:desktop` builds the web bundle plus the Electron main and preload bundle,
starts a local Vite preview via `scripts/run-electron-memory-gate.mjs`, points
`WEB_DEV_SERVER_URL` at it, and runs the gate with `--strict` and
`--require-measurement`. On Windows, launch the runner through
`pnpm run perf:electron-memory:gate`. On ubuntu the gate runs the kit under
`xvfb-run -a` with `--no-sandbox`.

- **Strict.** Puntovivo's `--strict` fails the build on an over-budget value.
  It is never forwarded to the kit, whose `--strict` would drop the threshold.
- **Missing proof.** A metric needs two of three launches before its median
  counts (the kit's `minSamples`); with fewer it is unmeasured. Under
  `--require-measurement` an unmeasured metric fails. A missing main bundle or
  native runtime always fails.
- **Local runs.** Without `--strict` an over-budget result prints a `WARN`
  and exits 0, and so does an unmeasured one without `--require-measurement`.
  `PUNTOVIVO_BUDGET_ROUNDS` changes the number of launches.

`scripts/check-electron-memory.test.mjs` pins the budget translation, the
invocation and the exit codes, and `scripts/run-electron-memory-gate.test.mjs`
pins the preview runner.

### Electron main-thread responsiveness (strict in CI, warn-first locally)

`scripts/check-electron-main-thread.mjs` measures how much server work stalls
the Electron main thread, which owns windows, menus and every renderer IPC
call. It seeds a disposable demo database with the compiled `seed-dev`
script, raises its stock so no window can run out, and runs the kit with the
workload in `scripts/electron-budget-sales-workload.mjs` through
`run-electron-memory-gate.mjs --check=main-thread`. In each of three `cold`
launches the workload waits for the embedded server, signs in as the fixture
cashier, registers a device and sells one-item tickets back to back for
`perf-budget.json::electronMainThread.windowMs`: a product search,
`sales.create` with a command envelope and the active-session refetch. Fewer
than `minSales` sales fails that launch, since the server was not under load;
one skipped launch warns while a majority of launches still pass, and two or
more skipped launches fail the gate strictly. The kit's `--before-round` module,
`scripts/electron-budget-fixture-round.mjs`, hands each launch its own copy
of the fixture: launches that shared one file slowed down launch after launch
on the Windows runner. On Windows CI runners, `TEMP` and `TMP` are routed to
`RUNNER_TEMP` alongside canonical Windows Defender exclusions so SQLCipher WAL
writes and throwaway Electron profiles stay off the throttled `C:` OS disk.

Meanwhile the kit counts every tick of a 10 ms timer in main that fires 10 ms
or more late as blocked time, and times the `get-app-version` IPC every 25 ms.
The limits are absolute, without a percentage threshold, because the metric is
a latency tail.

**Worst stall across launches.** The gate compares the median of the three
launches, not one window. A host stall in one window of three does not fail
the gate; a stall the code causes repeats in every launch and does. When
`mainThread.maxStallMs` is the sole failing metric and the measured launches
straddle the 100 ms ceiling (with `blockedPercent` and `ipc.p99Ms` passing and
a majority of launches under full load), the gate runs one adaptive extension
batch (+1 launch when an even count such as 2 of 3 survived a skipped
workload, restoring an odd 3-sample median; +2 launches on a straddling
3-launch run to decide on a 5-sample median) and logs the per-round breakdown
before cleaning up its temp directory. Unambiguous regressions (every launch
stalling, or `blockedPercent`/`ipc.p99Ms` failing) never extend. Running the
server back on the main thread blocks far above every limit in every launch,
which is the regression this gate exists for.

`scripts/check-electron-main-thread.test.mjs` pins the workload's request
sequence, and `apps/desktop/src/main/__tests__/main-thread-probe.test.ts` pins
the sampler the soak still uses.

### Lighthouse web vitals (strict in CI, warn-first locally)

`scripts/run-lighthouse-gate.mjs` is the CI runner. The runner ensures
Playwright Chromium is present, seeds an isolated demo SQLite database, builds
a private web bundle pointed at a dedicated API port, starts the standalone API
server plus Vite preview on ports separate from the normal dev stack, and
invokes `scripts/check-lighthouse.mjs --strict --require-measurement`. The check measures the front-end load experience —
LCP, TTI, CLS, and the Lighthouse performance score — for the top
user-facing routes (`authenticatedBoot`, `/dashboard`, `/sales`, `/products`).
`authenticatedBoot` navigates an already authenticated browser to `/login` and
measures the resulting application bootstrap after the canonical redirect; it
does **not** claim to measure credential entry or the anonymous login screen.
Historical schema-v1 evidence named this route `login`; schema v2 normalises
that old key on read, while current evidence must use `authenticatedBoot`.
The measurements are
compared against `perf-budget.json::lighthouse.perRoute` with the section
`thresholdPercent`. `lower-is-better` metrics (timings, layout shift)
regress past `budget * (1 + t/100)`. Performance `score` is already a
normalised 0-100 quality floor. It keeps that declared floor visible and uses
only the absolute `scoreTolerancePoints` band; applying the duration percentage
to it would make the floor much weaker than it appears. The gate also rejects a
score distribution whose interquartile range exceeds `maxScoreIqrPoints` **and**
whose observed range crosses the enforced floor, so a contended host cannot
turn inconclusive evidence into either a pass or a product regression. A noisy
distribution whose samples all remain on the same side is conclusive; the
report keeps it visible without failing the gate.

How a run works:

1. Check the API, preview, and CDP ports before preparation, then revalidate
   each port immediately before its owning process is spawned. The isolated
   build receives a cryptographically random ownership nonce in a dedicated
   static asset; preview readiness requires that exact nonce, not merely a
   successful HTTP response. A stale or foreign listener therefore cannot be
   accepted as the candidate under test.
2. Launch a real Chromium via Playwright with a CDP port. The runner monitors
   the API and preview for the full Lighthouse child lifetime and terminates the
   audit immediately if either owned service exits.
3. Log in ONCE (the demo-seed admin from `docs/DEV-SEED.md`). The refresh token
   lands in an httpOnly cookie; the in-memory access token is re-minted via
   `auth.refresh` on each navigation, so authenticated routes measure correctly
   with `disableStorageReset:true`.
4. Warm up each route before the measured audits. The isolated runner serves a
   production preview; the direct diagnostic command can also target a dev
   server. Keep those host and build contexts distinct when comparing results.
5. Run Lighthouse `samplesPerRoute` times per route. The policy requires an odd
   sample count from 5 through 9; the checked configuration uses five complete
   audits per route.
6. Reduce each metric to its median and retain the score minimum, maximum, and
   Tukey interquartile range. Requiring every sample keeps missing audits from
   being hidden while the median removes one-off CPU scheduler spikes.
7. **Adaptive extension.** When the five-sample score IQR exceeds
   `maxScoreIqrPoints` **and** the observed range straddles the enforced floor
   — the same condition that would reject the run as unstable — the route is
   extended to `maxSamplesPerRoute` complete audits (odd, currently seven) and
   re-aggregated before judging. Extension is evidence-gathering, not
   tolerance: the floors, the IQR cap, and the straddle rule below are
   unchanged, and a distribution that stays wide across the boundary after
   seven samples is still rejected. It deliberately does **not** extend a
   wide-but-conclusive (volatile) distribution: that run already passes, so
   extra samples could only drag its minimum under the floor and turn a pass
   into a rejection. The extension never weakens the evidence it started
   from — if an extra audit fails, or if it returns a partial result that
   would null a metric for the whole route, the original five-sample
   distribution is judged instead, so a partial count never passes as
   complete evidence.
8. Compare timings and CLS with their percentage variance and score with its
   current five-point absolute band. Fail missing evidence or a high-IQR score range that
   crosses the enforced floor; report high-IQR same-side ranges as conclusive
   volatility.

Every run prints a non-identifying host profile beside the distribution: runner
class, OS release, architecture, Node version, logical CPU count, CPU model, and
memory size. It deliberately omits the hostname. Keep that line when comparing
local and shared-runner calibration; a score without its host class is not
portable evidence.

The score uses a five-point absolute band. The declared sales floor is 69, so a
sales median below 64 fails. A slower or busier runner moves the whole
distribution between runs, which the within-run IQR rule cannot see, so the
score catches only large regressions; bundle and timing budgets keep their
independent coverage. The checker records Lighthouse CPU benchmark indices per
sample to support same-host comparisons, and the report prints both the
declared and enforced limits. An IQR above four points rejects the run only
when samples straddle the enforced floor; this targets decision uncertainty
rather than punishing harmless variance far away from the boundary.

#### Reading a red sales score

A red sales score on a slow runner needs two costs at once, so check both before
calling it runner noise:

- **Blocking time follows the CPU.** Lantern multiplies observed main-thread work
  by four, so tasks cross the 50 ms long-task line on `benchmarkIndex` near 2500
  and not near 4000. Sales TBT is about 350 ms on the slow class and 100 ms on the
  fast one.
- **Late LCP follows the content, not the CPU.** Sales LCP is either about 757 ms
  or about 2900 ms. The low value means no later text outgrew the workspace loading
  heading, so it measures a placeholder, not the register. A register text block
  larger than that heading moves LCP to the late value and costs about 16 points
  on every runner.

Print the LCP element from the audit before acting. Do not shrink text to bring
the placeholder back: the page is no faster, and the next larger text undoes it.

Normalizing or pinning does not solve this. `ubuntu-latest` mixes at least seven
CPU models and cannot pin a class without paid larger runners. Scaling
`cpuSlowdownMultiplier` by `benchmarkIndex` either leaves the slow class where it
is or relaxes the gate on it. Spawning full Chromium instead of the headless shell
also changes the score by itself: a paired run scored 12 points higher with worse
TBT, because LCP read 756 ms with no LCP element. Treat a browser binary change as
a measurement change.

The CI path hard-fails on two classes:

- **Regression.** An over-budget metric exits 1 under `--strict`.
- **Missing or inconclusive proof.** A missing browser, dead server / preview,
  failed login that prevents authenticated route coverage, missing route,
  missing metric, wrong sample count, malformed distribution, or high-IQR score
  range that crosses its enforced floor exits 1 under
  `--require-measurement`.

The local direct script remains tolerant for operator diagnostics:

- **Warn-first.** An over-budget metric prints a `WARN` and still exits 0. Pass
  `--strict` (or `PUNTOVIVO_LIGHTHOUSE_STRICT=1`) to make a regression exit 1.
- **Self-skip.** If Playwright/Lighthouse is unavailable, the dev:web/dev:server
  stack is not up, or the browser fails to launch, the gate prints a
  `WARN: skipped` and exits 0 unless `--require-measurement` (or
  `PUNTOVIVO_LIGHTHOUSE_REQUIRE_MEASUREMENT=1`) is present.

The pure helpers ride `ci:web` via `scripts/check-lighthouse.test.mjs` and
`scripts/run-lighthouse-gate.test.mjs` before the live launch. The measured
evidence uses a versioned `{ schemaVersion, routes }` envelope. The numbers are
preview-build figures under Lighthouse's simulated throttle, not
production telemetry — the gate detects regressions from the checked-in
baseline.

## Web Vitals real-user monitoring (RUM)

The bundle-size and tRPC-latency gates above are synthetic — they measure the
build and the server in isolation. They cannot see what the cashier's actual
browser experiences on the actual hardware. RUM closes that gap with
field measurement.

`apps/web/src/lib/observability.ts::installWebVitalsReporter()` hooks the
`web-vitals` library (LCP, CLS, INP, TTFB, FCP) at bootstrap and forwards each
finalised metric to the public `observability.reportWebVital` tRPC mutation,
which stores one row per metric in `web_vital_samples`
(`tenant_id`, `tenant_plan`, `route`, `metric`, `value`, `rating`,
`device_class`, `created_at`). Properties of the pipe:

- **Sampling** — decided once per page load (all five metrics report, or none),
  default 10% in production and 100% in dev, overridable via
  `VITE_WEB_VITALS_SAMPLE_RATE`.
- **Privacy** — the mutation derives `tenant_id` server-side from the session
  (anonymous login-page loads store `NULL`) and drops the sample when the
  tenant has not opted into telemetry (`tenants.settings.telemetryOptIn`).
- **Logging** — every accepted sample emits a structured pino line under
  `module: web-vitals`.

### Task usability measurements

The Web Vitals pipe answers whether a route rendered quickly; it cannot answer
whether an operator understood what to do next. The companion
`observability.reportTaskMeasurement` mutation records a sampled, aggregate
attempt for sale completion, product creation, stock receipt, day close, and
actionable declined-payment recovery.
It measures first usable control, first progress and interactions to reach it,
total interactions, backtracking, validation errors, recovery attempts/outcome,
task outcome, and total duration.

The task and route are fixed allowlists, all values are bounded integers, and
the server derives the tenant from the authenticated session. There is no
generic metadata field and no product, customer, payment, sale, site, query,
error, or notes content. Opted-out tenants are dropped before insertion. The
default sampling rate is 10% in production and 100% in development, overridable
with `VITE_TASK_MEASUREMENT_SAMPLE_RATE`. The app stores these samples locally
and does not forward them to the centralized telemetry sink.
Operations begins recovery measurement only after the tenant-scoped attention
query exposes a real retryable payment incident; support navigation alone is
not a recovery result.

### Per-route targets

These targets are advisory: no CI gate reads the RUM data. Values follow the
Google Web Vitals "good" thresholds, tightened for the routes a cashier hits
hundreds of times a day.

| Route                                  | LCP (good) | INP (good) | Notes                                                |
| -------------------------------------- | ---------: | ---------: | ---------------------------------------------------- |
| `/login`                               |   <= 2.0 s |  <= 200 ms | First impression; no auth round-trip yet.            |
| `/sales`                               |   <= 2.5 s |  <= 200 ms | The hot path — checkout responsiveness matters most. |
| `/dashboard`                           |   <= 2.5 s |  <= 200 ms | First screen after sign-in.                          |
| `/products`, `/inventory`, list routes |   <= 2.5 s |  <= 200 ms | Large DataTables with virtualised rows.              |
| CLS (all routes)                       |     <= 0.1 |          — | Explicit image dimensions reduce layout shifts.      |

## Runtime memory and search invariants

### SQLite read-mapping envelope

File-backed application connections use a 32 MiB mmap ceiling alongside the
existing approximately 64 MiB SQLite page cache. Mapped read pages can coexist
with dirty write-cache pages, in-memory temporary tables and the audit hashing
worker during a large privacy rewrite; allowing a 256 MiB mapping inflated that
combined working set. This is a uniform runtime policy, not a profile-only
setting or an increase to any RSS budget. An mmap ceiling is not a total-process
memory cap. File-backed latency profiles, encrypted recovery and native runtime
verification remain necessary when adjusting it.

The audit pager reuses one weakly connection-owned prepared statement, rebinding
tenant, cursor and page size for every read. It does not retain business rows or
cache an integrity verdict, and redaction stays in the authorizing transaction.

### Bounded FTS content reads

Broad product searches rank against the complete matching index with authoritative
product tenant and business filters applied before the final limit. A materialized
shortlist then validates FTS textual identity and tenant ownership in the same SQL
snapshot. This avoids reading full FTS content for every broad match. Ranking,
weights and case-insensitive name/id tie-breaks are unchanged.

If any shortlisted identity is invalid or missing, the search reruns the complete
original guarded query. It never merely drops a corrupt shortlisted row or hides
valid matches after the cutoff. Only a fully validated shortlist can use the fast
path; no business results or integrity verdicts are cached. The fallback is a
correctness boundary, not permission to ignore or repair index corruption silently.

### Prepared product-search statements

FTS shortlist and corruption-fallback SQL are reused per native SQLite connection
with a weakly owned, bounded cache (32 filter shapes, at most 64 statements).
All tenant, query, filter and limit values are rebound on every call. Results,
pharmacy membership and integrity verdicts are never cached; authoritative
filters remain before the cutoff and identity validation stays in the same SQL
snapshot. Independent-connection, live-mutation and full-query oracle tests pin
those guarantees. This optimization does not change a search performance budget.

### Authentication and account maintenance startup

The recovery screen and its EN/ES copy remain in the static application closure,
so a failed route download cannot remove the retry/sign-in controls. Account
password maintenance loads only on explicit action, with a dismissible localized
loading dialog. The configured-Hub HTTP adapter loads only on a Hub request;
credential custody and generation fences remain in Electron main. Detailed setup
readiness copy is separate from the always-available onboarding banner/checklist.
The production-manifest regression verifies both absence from startup and actual
dynamic reachability. Existing chunk budgets and tolerances are unchanged.
