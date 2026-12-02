# Testing and Release Validation

**Language:** English · [Español](es/TESTING.md)

This document describes the current validation contract. It is an operational
reference, not a future-work tracker. Qualification counts and measurements below
are historical evidence for the candidate described, not fresh validation of the
current checkout.

## Server fixture concurrency

The server Vitest runner uses at most four workers, and never more than Vitest's
own default of one fewer than the available CPU parallelism. Each worker repeatedly migrates SQLite fixtures and performs
native password hashing; letting host core count multiply that work can exhaust
memory or time out otherwise bounded lifecycle checks. This controls fixture
concurrency only: no suite, assertion, coverage floor or timeout is relaxed.
Strict performance profiles still run independently, without overlapping other
workspace gates. Keyring lifecycle checks separate restart, replacement and each
invalid-input contract rather than placing five server boots in one test budget.

## Required workspace gates

Run commands from the repository root.

| Changed area                                        | Required command                                |
| --------------------------------------------------- | ----------------------------------------------- |
| Shared contracts                                    | `pnpm run ci:shared`                            |
| React or browser application                        | `pnpm run ci:web`                               |
| Fastify, tRPC, database, or server services         | `pnpm run ci:server`                            |
| Electron main process or preload bridge             | `pnpm run ci:desktop`                           |
| Bounded critical browser contract                   | `pnpm run test:e2e:web:critical`                |
| Login, sales, inventory, import, or browser E2E     | `pnpm run test:e2e:web`                         |
| Long-shift renderer lifecycle or leak-sensitive UI  | `pnpm run test:e2e:web:soak`                    |
| Electron bootstrap, IPC, backup, or updater E2E     | `pnpm run test:e2e:electron`                    |
| Release automation                                  | `pnpm run ci:release`                           |
| Encrypted upgrade, downgrade, and restore rehearsal | `pnpm run rehearse:upgrade-recovery`            |
| One packaged desktop recovery rehearsal             | `pnpm run rehearse:packaged-recovery -- <args>` |

The workspace CI commands include type checking, linting, tests, dependency
audit, and the build or runtime measurements appropriate to that workspace.

`ci:release` includes the distribution-trust verdict and packaged-binary resolver
contracts through `test:release-script`. Pull-request release automation runs
when either test or its implementation changes, via the existing `scripts/**`
path filter. Both contracts use injected trust tool results and temporary
executable-layout fixtures; they do not sign, notarize, launch or certify a real
distributable. Actual OS trust and packaged execution still require the
release-candidate checks below.

A registration test in `scripts/ci-path-filters.test.mjs` fails when any
`scripts/*.test.mjs` or `scripts/*.test.mts` file is not run by a gate that some
CI job reaches, so a new script test cannot silently skip CI.

### Web browser-suite isolation

The Web Playwright commands build the server before global setup. Global setup
initializes the suite-owned, unencrypted `packages/server/data/local.db` through
the server's migrations and default seed, then prepares E2E identities. This
works on a fresh checkout without depending on server-start timing or a
developer's shared database. Playwright starts its own loopback `device_local`
standalone server on 8090 and Vite renderer on `http://localhost:5173` by default;
inherited Hub mode or LAN bind settings cannot change that server. Both owned
children explicitly use development mode for this plaintext test fixture,
even if the operator shell marks production; production standalone startup
still requires SQLCipher. Playwright neither reuses an existing listener nor
runs the dev launcher, which could stop
another worktree's app on port 3000. A port collision fails the run instead
of borrowing another process. Keep the configured four-worker/zero-retry
full-suite contract;
the bounded critical subset remains serial in CI.
The suite also fails before browser boot if the server-selected local `.env`
defines `PUNTOVIVO_DB_KEY`: the plaintext fixture must not silently borrow an
operator's SQLCipher setting. Run that validation in a clean worktree instead
of weakening standalone encryption policy.
`PUNTOVIVO_E2E_API_ORIGIN` can select another owned backend port. It must be an
HTTP origin on `localhost` or `127.0.0.1`, with an explicit non-default port
other than the dedicated Web port 5173, and no credentials, path, query or
fragment. The renderer, health probe, backend
bind and direct HTTP/CLI probes use that same port. The owned Web origin uses
the API hostname on port 5173 so strict refresh cookies survive full navigation;
production cookie policy is not relaxed. Invalid overrides fail
before any test service starts.

### Server test type ratchet

`ci:server` runs the production server typecheck and then a separate test
typecheck through `packages/server/tsconfig.tests.json`. The test configuration
keeps all production strictness, expands `rootDir` only far enough to include
the server's imported fixtures, and exposes the ES2024 library implemented by
the required Node 26 runtime. It does not widen the production build config.

The current test suite has a checked-in baseline of 227 diagnostics across 111
files. `test-typecheck-baseline.json` records counts by file and diagnostic code,
not line number. Invalid metadata, non-integer counters and inconsistent totals
are rejected before comparison, as are unlocated or `tsconfig` diagnostics and
unrecognized compiler output, because those can stop or hide the whole check. A new file/code pair or a higher count fails, while a resolved
diagnostic also fails until the baseline is deliberately reduced. This prevents
new debt and ensures improvements cannot leave a stale allowance behind. After
reviewing the raw compiler output, maintainers can regenerate the smaller
snapshot with `pnpm --filter @puntovivo/server run typecheck:tests:update`; CI
never updates it automatically. Passing this ratchet means no type debt was
added relative to the snapshot, not that every server test is type-clean yet.

### Server coverage floors

`pnpm --filter @puntovivo/server run test:coverage`, which `ci:server` runs,
enforces the V8 floors declared in `packages/server/vitest.config.ts`: minimum
statements, branches, functions and lines of **85%, 76%, 82% and 87%**,
respectively. The floors retain roughly 1.6–2.4 percentage points of headroom
below repeated backend measurements on the same scope (about 87%, 78.4%, 84%
and 88.6%), enough to absorb run-to-run noise while failing a real regression.
Raise them when the measured baseline climbs; do not lower them without a
documented rationale.

The measured scope is every server source file the suite loads, minus test
files, generated migrations, `src/standalone.ts`, the package-level `scripts/`
directory and config files. The config sets no `coverage.include`, so a module
that no test imports is absent from the denominator rather than counted as
uncovered: the floors catch regressions in exercised code, not an untested new
file. Tested development CLIs under `src/scripts/` are part of the aggregate. A
green aggregate does not prove every tenant, fiscal or rollback path is
covered; focused invariant tests remain mandatory for those changes.

### Migration snapshot guards

`meta/` holds only `_journal.json` and the canonical `latest_snapshot.json`
([ADR-0041](./architecture/0041-single-canonical-drizzle-snapshot.md)). Four
checks keep it consistent with the schema and the SQL:

- `scripts/check-migration-chain.mjs` and its tests (`ci:shared`): journal and
  SQL files match one to one, and `meta/` contains nothing else.
- `schema-snapshot-drift.test.ts` (`ci:server`): `schema.ts` diffed against
  `latest_snapshot.json` with `drizzle-kit/api` yields zero statements.
- `schema-vs-effective-db.test.ts` (`ci:server`): the SQL replayed into an
  empty database matches the snapshot.
- `packages/server/scripts/generate-migration.test.mjs` (`ci:server` and
  `ci:desktop`, so it also runs on Windows): adoption, promotion, refusals that
  leave `meta/` untouched (including a snapshot whose content changes objects
  its SQL never names), and a real `drizzle-kit` run whose `--custom`
  snapshot diff is two lines.

## Responsive operator shell

`e2e/web/header-responsive.spec.ts` exercises real, isolated tenants with long
business, site and employee names in English and Spanish. It checks header
controls at 320, 390, 640, 768, 1024, 1280, 1440, 1536 and 1920 CSS pixels,
including account-menu dismissal with Escape and focus restoration, selecting a
site and preserving it across reload, horizontal overflow and axe accessibility.
Locale and site selection remain available on narrow screens; compact search
retains its accessible name and keyboard shortcut. Component regressions also
cover outside-pointer dismissal without stealing focus from the chosen control.

## Local responsive-shell and delivery qualification

On 2026-09-05 the isolated local candidate passed 3,935 server tests,
3,394 web tests, 342 desktop runtime tests, 41 shared tests, 62 desktop-policy
tests and 112 release-contract tests. The final backend and renderer combination
passed all 155 web and 25 Electron journeys without retries. The 30-cycle
renderer soak grew by 1.04 MiB with no document, node or listener growth.

Strict sequential measurements passed unchanged limits: 50,000-product retail
and pharmacy search, 100,000-row audit verification/redaction, Lighthouse,
Electron launch/memory, and both 256 MiB and 1 GiB backup round trips. The 1 GiB
sample peaked at 142.17 MiB RSS with 34.33 MiB growth. The encrypted historical
recovery rehearsal upgraded 11 to 79 migrations, rejected downgrade and restored
the backup under a different key. The dependency audit reported no known
vulnerabilities and validated the installed production reachability graph.

The first server run failed two local-listen fixtures with sandbox `EPERM`;
the unrestricted rerun passed every test. The first responsive UI run exposed
real checkout-viewport and cashier-identity regressions, which were corrected
without changing their assertions. These remain local source/build measurements,
not hosted CI on a final Git SHA, signed-install evidence, or physical multi-OS
qualification. Disposable-workspace launchers invoked the same underlying tools
without pnpm's dependency-reinstallation preflight; root CI wrappers were not
claimed as executed verbatim in that workspace.

## Outbox lease and persistence regressions

The kernel and worker tests reject wrong tenants/tokens, late success/failure,
and terminal resurrection. Concrete operational-alert tests recover a stale
lease while HTTP is in flight and retain the winner plus interrupted-attempt
history. A trigger-induced metadata failure proves that final attempt evidence
and acknowledgment roll back together.

`fiscal-worker-lease.test.ts` uses the real worker and SQLite to prove that late
accepted/recoverable/permanent results cannot change document, CUFE, accepted
event or metadata; a local SQL failure cannot become a fiscal rejection; and
optional event/metadata errors do not cause a second provider submission.
Webhook tests cover lease loss during DNS, late HTTP responses and preservation
of per-subscriber success across retries. External provider and printer effects
remain at-least-once, not certified exactly-once delivery.

## Integrated local qualification — 2026-09-03

The restaurant-service candidate, including the identity, fiscal-recovery,
resumed-cart, Companion-entry, and real Electron logout corrections, passed the
mandatory local qualification matrix on macOS arm64 with Node 24.19.0,
pnpm 11.7.0, Electron 43.4.1, and the shared
`better-sqlite3-multiple-ciphers` 13.0.3 Node-API prebuild. Workspace and
performance gates ran sequentially. The optional 1 GiB backup-profile exception
is recorded separately below:

- `ci:server`: 3,256 tests plus the 50,000-product search profile and bounded
  100,000-row audit verification/redaction profile;
- `ci:web`: 2,971 tests, production build, memory/bundle contracts, and
  nonce-owned Lighthouse runs for authenticated boot, dashboard, sales, and
  products;
- `ci:desktop`: 308 tests plus 62 policy/runtime tests, the 256 MiB
  streaming-backup profile, packaging and memory policies, and a real Electron
  launch/memory measurement;
- `test:e2e:web`: 124 browser journeys under four workers without retries,
  including the full retail-day, exact-lot transformation, and bilingual
  in-transit inventory-identity rejection round trips, plus the restaurant
  module gate, 101-table search, structured service lifecycle, bilingual fiscal
  incident recovery, and Companion login without broad dashboard reads;
  `test:e2e:electron`: 14 real Electron journeys without retries, including the
  restaurant lifecycle against the embedded Fastify server and isolated
  SQLCipher database. Cashier handoffs invoke the visible logout action and
  require a successful server logout rather than clearing local credentials;
- `ci:release`: 112 release-contract tests;
- `rehearse:upgrade-recovery`: encrypted historical upgrade from 11 to 64
  migrations, idempotent second boot, downgrade refusal without database
  mutation, and isolated cross-key backup restore preserving 24 fingerprints;
  and
- the repository audit, raw `pnpm audit --audit-level low` over the installed
  dependency graph, setup check, and explicit Node/Electron native-runtime
  verifiers passed with no known package vulnerabilities. Setup artifacts were
  verified; its dev-server probes correctly reported stopped listeners after
  test teardown, not an active development stack.

The opt-in `perf:backup:release` profile measured on 2026-09-01 did **not**
reproduce its earlier 1 GiB RSS-growth result. Three candidate samples
grew by 106.84–112.44 MiB against the exact 96 MiB ceiling, although their
215–220.14 MiB absolute peaks remained below the independent 256 MiB ceiling.
The exact parent `dafb93c5` failed equivalently at +110.77 MiB/217.66 MiB on
the same host and dependency graph. The latest mandatory 256 MiB CI profile
passed at +26.33 MiB/134.73 MiB. This is therefore not evidence of a
PR8 backup regression; at that checkpoint it remained allocator/runtime
calibration or memory debt. The budget was not raised and those historical
samples remain failed evidence.

On 2026-09-04, the local backup candidate addressed payload allocation churn:
creation reads bounded 16 KiB chunks, while stored-entry extraction reuses one
256 KiB buffer and awaits every complete partial write before reusing bytes.
Three predeclared, sequential strict 1 GiB samples then passed with
32.88–33.55 MiB RSS growth and 140.72–142.88 MiB absolute peaks, below the
unchanged 96 MiB / 256 MiB ceilings. The command was
`pnpm --filter @puntovivo/desktop run profile:backup:release`. This is current
local evidence for that implementation, not a retroactive pass for older runs.

The same candidate passed 80 focused backup tests, the complete desktop gate
(334 runtime tests plus 62 policy tests, including the 256 MiB profile), and a
real Electron backup/restore smoke. Range-copy tests cover one-buffer ownership,
short reads/writes, EOF, invalid/no-progress I/O, and verifier failure. Archive
lifecycle tests cancel after real file data, require both descriptors to close,
and preserve the trusted destination after asynchronous and synchronous errors.
CRC, hash/MAC, size limits, atomic publication and legacy DEFLATE compatibility
remain enforced.

This is local candidate evidence, not representative-machine Gate 5 evidence.
It does not prove signed clean installation, production-updater upgrade from
the previous signed release, or downgrade refusal on Sequoia, Tahoe, Windows,
and Linux, and it does not authorize promoting the current staged rollout. Exact timings are
host-sensitive and remain in the command logs or ignored `.artifacts/` reports;
the committed performance budgets, rather than this machine's measurements,
remain the normative thresholds.

## Vertical profile and variable-measure contracts

Hardware and butchery reuse the retail transaction kernel but add explicit,
bounded configuration evidence:

- shared tests pin the six profile IDs, the five form-only product templates,
  unit-resolution failure without catalog mutation, the historical GS1 mapping,
  configurable/ignored prefixes, and the `0.001` operational UI floor;
- module-preset router tests apply hardware and then butchery with fresh command
  envelopes and compare every tenant category, product, and unit before and
  after, while preserving AI and integration settings outside the patch;
- scanner/parser/router tests cover default rows, typed prefix maps,
  overlapping/empty/out-of-range rejection, `gs1Scheme: none`, corrupt legacy
  rows, checksum policy, and different meanings for the same code at two sites
  without tenant leakage; scale kilograms require an explicit mass base unit,
  convert through its gram reference factor, and are rechecked against the
  product's whole/fraction/minimum/step policy before cart entry. Variable-
  measure codes cannot resolve a packaging barcode, and price-only labels fail
  closed for fractional products that require a weight payload. Missing active
  site disables embedded decoding rather than applying a tenant-global guess;
- sale, purchase, order, fraction-policy, alternate-unit, and cart regressions
  retain an exact thousandth rather than rounding it to a centesimal quantity;
  multiple weight labels accumulate, differently priced whole packages keep
  exact independent cart keys, and duplicate product/unit lines survive a real
  create→suspend→resume server round-trip. Money still rounds through the
  separate two-decimal contract;
- product-modal and peripheral-form tests require an explicit template click,
  active physical-unit resolution, positive mass conversion, Tier 2/Tier 3
  fallback, immediate confirmed-profile coherence, typed 20–29 role controls,
  and prevention of an empty prefix map. Omnibox regressions also prove that an
  existing customer tier is applied when Sales is not mounted while GS1 price
  overrides remain frozen. Checkout integration rejects an off-catalog price
  from a cashier without `sale_price_override`, rejects a grant after the exact
  price changes, consumes it once, emits the immutable override audit and
  repeats the same boundary for a frozen draft surfaced after resume. The
  server-owned preflight covers exact catalog prices, remote catalog drift,
  frozen drafts, and a foreign-tenant product probe; a component regression
  proves that its action remains visible even when local catalog metadata says
  the line is unchanged. A live isolated-browser smoke adds the line first,
  changes the persisted catalog afterward, and observes the server-required
  override action in the open cashier drawer with no client errors;

The isolated running-target qualification on 2026-09-01 applied both profiles
through the authenticated UI, confirmed profile-specific templates, created and
reloaded MT and KG products at `0.001`, persisted the active-site scanner map,
and sent a real keyboard-wedge burst whose server lookup added `0.199 kg` to the
cart. The long administrative sequence reached the development rate limit
before its final lookup, so the final scan was repeated after cooldown as a
bounded continuation with zero browser client errors. Screenshots were retained
with the local task evidence. Physical scanner/scale certification, country-
specific label conformance, legal metrology, and production-line certification
remain outside that profile smoke. The profile smoke predates the separate
transactional transformation engine; its focused software evidence is described
below and does not turn a catalog template into an execution.

## Restaurant service contracts

Restaurant qualification treats the table workflow as a sale-backed state
machine rather than a screen-only feature:

- server integration tests open checks through real tRPC callers and Command
  Envelopes, then inspect the persisted sale, stock, audit, service, check,
  diner, course, round, line, modifier, and compatibility KDS rows. Fixed
  envelope replay must return the same sale and create each graph node once;
- capacity, established guest count, active diner count, table site, module
  state, the 100-check/200-line/20-modifier request bounds, and the 1,000-line/
  4,000-modifier service projection bounds fail before a partial graph can
  commit. A rejected open proves sale, sequential, and stock rollback. Table
  catalog tests exercise stable pagination and atomically reject an active
  table beyond the per-site bound, including archived-row reactivation;
- multiple checks remain visible on one table. Completion and discard close
  only their check, and the service closes after the last open check.
  Same-table split tests preserve price tier, course, round, modifiers,
  compatible diner identity, stock, and tenant/site scope; they proportionally
  reconcile header discounts, tips, service charges, totals, and provisional
  payment rows, and reject indivisible loyalty/store-credit drafts. Table-move tests
  preserve the service and its diners for a sole account and reject source
  services with shared checks, occupied destinations, and implicit cross-table
  party allocation;
- a competing-resume regression drives two distinct command intents against
  one suspended sale and permits exactly one transition and one audit row.
  A separate two-cashier journey lists, resumes, re-parks and settles one
  normalized check at the same site while keeping unrelated retail drafts
  private; receipt and audit assertions distinguish the opener from the
  settlement cashier.
  Table archive/update regressions run their open-service guards under the same
  immediate writer lock. Module toggle and preset tests prove `dine-in` cannot
  be disabled while normalized or legacy table work remains;
- migration tests upgrade from the prior journal entry, adopt active-table
  drafts including rows that were already resumed, leave archived-table drafts
  and completed history untouched, default the compatibility modifier delta
  safely, verify foreign keys, preserve cancellation of cash-session-less
  historical drafts, and prove restart idempotency;
- Voice Ordering component tests exercise manual and voice entry, structured
  modifiers, notes, diner/course selection, duplicate-click suppression,
  command failure recovery, every open check, guest-count locking, full editor
  locking while the atomic open command is pending, capacity,
  module/session gates, loading/error/empty fail-closed states, EN/ES
  accessibility metadata, touch/mobile parity, and every inventory, product,
  movement and serial projection invalidated after a committed reservation.
  Traditional POS tests cover generic parking plus explicit table selection
  without silently using table capacity as party size. POS Touch tests freeze
  the selected price tier, lock the entire ticket during settlement, and prove
  late product hydration cannot enter the settled or following ticket.
  Draft-panel tests pin active-site filtering, complete server pagination,
  page reset/clamping across site and result-count changes, explicit recovery
  of an actor's active claim, and ownership-aligned discard controls.
  Table-page tests prove literal server-side search, a complete bounded
  floor-map query, and recovery after archiving the only row on a final page.
  Route coverage proves Mobile Waiter
  cannot mount without both its surface module and `dine-in`. Resume tests
  cover local hydration failure, compensating re-suspension, actor-lock
  enforcement against the stale creator, fresh retail claim recovery, atomic
  actor-global parking before logout, device-local parking before staff switch,
  device-generation fencing of the prior cashier, in-transaction session
  invalidation rollback, disabled-module rejection across legacy table routes,
  stale-session registration takeover rejection, global device-binding cleanup
  after logout/password rotation, preservation after failed logout/auth expiry,
  actor isolation, transaction rollback, and an honest warning when
  compensation also fails. Migration
  coverage proves legacy active drafts are parked without fabricating an owner;
- the local Playwright browser journey creates a physical table through the
  administrative UI, opens a two-diner check from Mobile Waiter with a seat,
  course, kitchen note and priced modifier, verifies the frozen SQLite graph,
  reloads it, resumes the draft in the standard till, settles it, and confirms
  that the final check and service close. The corresponding Electron journey
  repeats that lifecycle against the sandboxed renderer, in-process Fastify
  server and an isolated encrypted database. Both assert a clean client error
  channel and retain open/settled screenshots. These journeys prove the
  implemented English UI path; EN/ES copy parity remains covered by component
  and locale-contract tests rather than being misrepresented as a bilingual
  live-operator trial. Unit and in-memory integration tests do not substitute
  for these running-target gates.

The durable kitchen contracts are owned by `kds.test.ts`,
`kds-configuration.test.ts`, `kds-worker.test.ts`, `kds-upgrade.test.ts` and
`kds-migration-adoption.test.ts`. They exercise sale/kitchen atomicity, observed
versions, tenant/site scope, legacy evidence and crash recovery without turning
an at-least-once invalidation into another preparation ticket.
`e2e/web/kds-durable.spec.ts` drives configuration and structured ordering through
UI, reconciles persisted snapshots/events, covers EN/ES reload and proves that a
second already-open kitchen receives configuration without reloading. The same
journey performs an axe AA scan, disconnects real browser networking, requires
preparation controls to be disabled with no queued writes, and resumes from
persisted state after reconnect. The Electron restaurant journey also configures
routing, prepares/recalls/resends a ticket, reloads and settles without another
cooking ticket. These are software contracts; physical screen/printer delivery
and human kitchen trials remain external evidence.

Fiscal integration coverage proves that fresh and resumed completed sales
insert one frozen emission intent before the Command Envelope result commits.
A restart test stops before the post-commit hook, mutates buyer and catalog
labels, then verifies that worker recovery materializes and accepts exactly one
document using the sale-time snapshots and advances numbering once. A separate
crash test reclaims a stale `materializing` claim. Migration coverage proves
`0063` adds an empty intent table without fabricating obligations for historical
sales. Additional regressions use the real Colombian mock to recover void and
partial-return credit notes after a failed post-commit claim, preserve the
original buyer/currency/locale, and keep normalized return obligations visible
at cash close. Dependency waiting does not exhaust transient retries. Fractional
fresh/draft discounts use exactly the transactional gross-first rounding.
Operations tests cover tenant-scoped intent listing, audited admin-only recheck,
safe reasons, and access beyond the first twenty rows. A bilingual real-browser
incident journey rechecks a blocked obligation, verifies its unchanged payload
and single audit entry in SQLite, and reloads the visible blocked state without
inventing a fiscal document. Its fixture models an already-committed sale bound
to a cash session and movement; it is not evidence of provider acceptance.

Companion's real-browser journey starts at its protected entry, checks that
login and relogin never request broad dashboard/operations/day-close queries,
and proves offline clearing plus SSE refresh after the manager signs a close.
Cart regressions additionally require authoritative refresh for existing
same-device and remote-device claims without duplicating the workspace.

## Procurement command and movement-site contracts

The procurement boundary has focused regressions beyond ordinary router CRUD:

- fixed-envelope replays of purchase and order creation return the persisted
  canonical result and create exactly one aggregate/audit/header outbox effect;
  order-line outbox effects are present once per persisted line rather than
  duplicated by replay;
- a forced failure on the idempotency-success write rolls back purchasing,
  numbering, stock, movement, audit, and outbox rows together;
- a second SQLite connection holds `BEGIN IMMEDIATE` to prove
  `COMMAND_DATABASE_BUSY` is safe to present, leaves no partial reservation or
  domain write, and allows the exact same envelope to succeed once after the
  lock is released;
- an abandoned processing row stays owned before the 60-second lease boundary,
  can be reclaimed at the boundary, rejects completion by its stale owner, and
  cannot erase an owner that committed after the takeover reader's snapshot;
- renderer regressions prove concurrent clicks, automatic retries, and later
  user retries after transport-uncertain/busy outcomes reuse one envelope,
  while an explicit terminal server rejection closes that identity;
- migration `0050` upgrades a `0049` database, backfills only movements whose
  sale/cash-session, purchase, purchase-return, or initial-inventory site is
  authoritative, keeps ambiguous history nullable, and passes foreign-key and
  index checks; and
- inventory queries prove tenant-safe site filtering and the web regression
  proves operators can switch from the active-site view to all sites plus
  unattributed historical evidence.

## Exact physical count contracts

Identity-count integration regressions cover blind serial redaction, exact lot
allocation, opposite variances with zero net quantity, unknown/foreign identity
rejection, stock-reserved serial exclusion, custody ABA versus real sync ACK,
missing/rediscovered serial provenance, blocked-lot preservation, and rollback
when the transactional outbox fails. An active lot counted to zero becomes
depleted; rediscovery requires quarantine rather than silently returning to sale.
The upgrade fixture applies the preceding migration journal to both encrypted
and cleartext files, then verifies additive adoption, historical pending-outbox
reclassification, independent custody revisions and persistence after reopen.

`e2e/shared/inventory-identity-count-journey.ts` drives the real UI in web and
Electron: receive and quarantine pharmacy lots, save exact counts across reload,
review and approve opposite lot differences, receive serialized stock, record a
missing unit, rediscover it, and reload the EN/ES read-side. Actual count responses
must not contain unscanned serial codes. The web wrapper additionally reads SQLite
to reconcile final lot custody, serial state and original warranty. Initial login
identities are fixture-provisioned; this is not first-use onboarding, signed
installation, physical scanner or regulatory certification evidence.

## Exact lot procurement and transformation contracts

The lot-procurement matrix exercises direct purchase, order receipt, supplier
return, purchase void, immediate transfer, deferred transfer, discrepant
receipt, and transfer void using concrete batches rather than aggregate balance
shortcuts. It proves full-allocation requirements, purchase-provenance caps,
tenant/site isolation, expiry and quarantine preservation, frozen weighted
cost, supplier-return and purchase-void cost-drift rollback, exact
destination-layer reversal, replay, rollback, and movement/audit/sync
consistency. Replenishment tests also prove a lot-tracked shortage may create a
quantity-only draft while its later receipt still fails closed without physical
identity. Scalar observations remain rejected for identity-tracked count lines.
Deferred-custody regressions dispatch the entire ordinary balance, then prove
stock, lot, and serial tracking cannot change merely because both sites now
read zero. Directly corrupted service metadata fails closed on transfer create,
receipt, and void without changing balances or lifecycle state; restoring the
ordinary inventory mode permits the same operation to complete exactly once.
Purchase-read regressions additionally drain ordinary stock, move a purchased
lot away, change one sourced serial to a foreign product, and return another
serial to prove `remainingQuantity` can remain positive while
`returnableQuantity` follows current physical evidence. Exact-lot
options are separately pinned to zero after tracking drift, transfer, void,
identity change, or blended-cost receipt, so a child allocation control cannot
contradict either its frozen provenance or fail-closed line budget.

The transformation matrix covers global and site-owned recipe lifecycle,
optimistic conflicts, stock-only product eligibility, exact recipe-line
matching, ordinary and multi-lot inputs, new output lots, primary/by-product/
remnant roles, multi-lot waste, last-cent cost allocation, fractional quantity,
insufficient and non-vendable stock, tenant isolation, concurrent replay,
transaction rollback, and guarded void before and after output consumption or
cost drift. A divergent-cost regression proves ordinary inputs are valued from
`initialCost`, each output updates `cost` and `initialCost` independently, the
inventory KPI/list uses the resulting basis, and an untouched void restores
both exactly. The web regressions create and edit recipes beyond the first
catalog page, preserve global scope, execute exact lots, display frozen detail,
surface read errors without contradictory empty states, hide internal
purchase-detail transport diagnostics, and build lot-aware purchase/transfer
payloads. Purchase detail and return-modal regressions label the physical
quantity explicitly and disable an exhausted lot instead of offering the
unreturned receipt quantity as stock. The detail-modal regression also pins a
zero freshness window so a close, inventory mutation, and reopen cannot reuse a
five-minute-old returnability snapshot; cached debit controls stay fail-closed
during the refresh.

The live browser journey creates two lot-tracked products, receives a concrete
supplier lot, and first opens the purchase while all four units are returnable.
It then keeps that query cached in the same SPA, executes a 4-to-3 recipe, checks
the frozen rows and balances directly in SQLite, asserts the output's persisted
dual cost and COP 10,000 valuation contribution, and reconciles the visible
tenant-wide KPI with the database. Before the five-minute global cache window
can expire, the journey switches through the live language control to Spanish
and reopens the same purchase by number. It requires a fresh read showing zero
returnable units, the preserved received quantity and expiry, the current lot
status, and no supplier-return action. It then reloads the UI and reopens the
transformation evidence. The Electron journey repeats the operator path through the
embedded server, signs out and back in, and proves both the lot/cost snapshot
and visible valuation remain available from the encrypted desktop database.
Both journeys fail on browser console, page, transport, or Electron process
errors.

Canonical focused evidence is
`packages/server/src/__tests__/lot-procurement-transfers.test.ts`,
`packages/server/src/__tests__/inventory-transformations.test.ts`, the existing
purchase/order/count suites, and the corresponding purchase, order, transfer,
lot-editor, and transformation component tests, plus
`e2e/web/inventory-transformations.spec.ts` and
`e2e/electron/inventory-transformation.spec.ts`. Migration `0056` is covered
by new-database, historical-upgrade, foreign-key, index, journal-parity, and
legacy-adoption gates. The deliberately narrow purchase-only adoption shape
pins `0056` only when every lot, return, transfer, and transformation target is
absent; a mixed or partially materialized database keeps the migration pending
and fails closed rather than claiming an incomplete schema.
[ADR-0018](./architecture/0018-lot-procurement-and-transformations.md) owns the
durable boundary and its honest external limitations.

## Quotation conversion and supplier-payable contracts

Quotation conversion tests exercise the real sale transaction rather than a
status-only shortcut. Server regressions pin accepted and unexpired state, ISO
instant comparison, tenant/site/customer/tier/currency and exact-line parity,
unit-snapshot migration, rollback on drift, and one winner under concurrent
conversion. The browser journey accepts a quote, opens its term-locked POS,
charges it once, proves inventory was debited once, reloads, and reads the
authoritative linked sale.

Supplier-payable tests pin explicit opening balances, completed-purchase links,
two-decimal money, tenant-calendar dates and ordering, full allocations, the equation
`invoices - payments - credits = outstanding`, aging, statement ordering,
cash-payment drawer reconciliation, supported sync draining, Command Envelope
replay and rollback, role guards, and tenant isolation. The
live manager journey registers an invoice and opening amount, allocates a credit
and payment oldest-first, reaches zero, reloads the account, and reconciles the
SQLite totals. It never receives supplier CRUD controls.
The bilingual purchase-picker journey independently seeds 101 uninvoiced
purchases, locates the oldest via pagination and literal search, preserves the
selection and amount, registers its invoice, reloads, and reconciles its exact
purchase/site link in SQLite. The 25-row response remains bounded.

The maintained money regressions include three successive one-cent returns
against three split tenders (including replay), randomized integer-cent
allocation partitions, and dated margin assertions after real checkout/return
commands. Bilingual customer-ledger browser cases reject rounded-zero
adjustments without persisting a row, show translated errors, recover with a
valid amount, and reload the accepted ledger entry. Expected validation
responses are asserted specifically; unhandled rejections are failures.

`scripts/e2e-baseline-cleanup.test.mjs` protects repeatability of those journeys:
restrictive AP and quotation-sale children plus their AP sync rows are removed
before disposable E2E parents, while template users, operator data, and other
tenants remain intact. Each isolated E2E tenant also starts without queued sync
work or unresolved conflicts: otherwise an old outbox row whose disposable
entity was deleted would be auto-pushed into a false conflict during the next
journey. Promotion rules, restrictive sale-line snapshots, audit rows, and
logical expiry-suggestion links are pruned before their disposable product,
customer, or actor. The reset is tenant-scoped, idempotent, and covered against
cross-tenant deletion. This fixture cleanup is not a production deletion path.

## Live UI requirement

Every user-facing change also requires a running-target smoke. The smoke must:

1. navigate to the affected surface;
2. assert the user-visible result or persisted round trip;
3. check browser console and uncaught page errors;
4. capture a screenshot when visual behavior changed;
5. exercise Electron as well when the change crosses the preload or main
   process boundary.

Component tests alone do not prove route mounting, bundled localization,
client-cache invalidation, or backend round trips.

## Current end-to-end boundaries

The browser suite covers the critical retail money path and administrative
journeys, including authentication, role gating, sales, normalized returns,
voids,
purchases, inventory transfers, cash sessions, imports, approvals, loss
prevention, staff attendance, variants, serials, and day-close sign-off.

The normalized-return server matrix separately proves successive partial
quantities, last-cent tax and tender reconciliation, exact lot/serial recovery,
credit-balance reduction, store-credit issuance, exchange linkage, concurrent
last-unit protection, idempotent replay, tenant/site isolation, and migration
compatibility. The browser and Electron refund journeys select the remaining
lines through the real return composer and then verify restored stock and
immutable actor/reason audit evidence after re-authentication. A separate live
browser regression creates a card sale, converts its payment rows into the
supported legacy shape, records the required provider reference through the
composer, verifies the normalized external allocation in SQLite, and reloads
the refunded ticket. Provider-side card refund execution is not implied by
those tests.

The promotions and customer-value matrix exercises versioned draft, active,
paused, and archived rules; tenant/role isolation; product, category, site,
customer, quantity, and UTC-window targeting; exclusive and combinable
precedence; manual-first pricing; stale fingerprints; legacy clients;
manager-approved FEFO expiry conversion; and pharmacy fail-closed behavior.
Separate server journeys pin whole-point pricing, insufficient and concurrent
last-balance rejection, mixed loyalty/store-credit tenders, draft completion,
successive returns, void-once restoration, and ledger/materialized-balance
parity. The live browser journey configures the feature, activates a targeted
promotion, charges points + store credit + card, checks frozen SQLite evidence,
reloads EN/ES history, returns the ticket with external provider evidence, and
reconciles both customer-value ledgers back to their opening balances.

The pharmacy integration matrix exercises Colombia and unsupported-country
policy, OTC/prescription/controlled classification, effective employee
authorization, encrypted-evidence authentication, duplicate and expired
references, deterministic partial consumption, bounded fragmented-evidence
selection aligned with the 200-id sale contract, concurrent reuse rejection,
tenant/site isolation, lot FEFO, expiry, quarantine, cold-chain incidents,
recalls across purchase and transfer provenance, exact returns, destruction,
supplier return, business-date changes, migration adoption, and 50,000-product
search. Component coverage pins profile lock reasons, checkout subject changes,
external evidence approval refresh, and manager/admin PII boundaries.

The shared pharmacy-day journey in `e2e/shared/pharmacy-*-journey.ts`, driven by
`e2e/web/pharmacy-operations.spec.ts` and its Electron counterpart, creates the
operational data through UI: explicit Colombia country selection and reload,
pharmacy profile, unit, supplier, medicines, exact-lot purchases, cash opening,
professional authorization, customer, prescription record and approval. It
checks ingredient search, OTC FEFO, cold-chain quarantine, blocked checkout
without identity/evidence, invalid prescription date order, once-only approved
dispensing after reload, and controlled medicines remaining disabled despite
stock and professional credentials. The operator then starts a product recall,
reads its affected receipt from the recall table and refunds the exact sold unit.
The recalled lot gains that unit without becoming sellable, including after a
Spanish-language reload. The web oracle reconciles tenant/site SQLite balances,
dispensation allocation, consumed evidence and sealed credential storage; the
same UI steps run against Electron's embedded server and encrypted database.
The day also receives a genuinely expired batch and requires a typed rejection
from the real sale command, records an expired prescription and rejects its
approval, then switches to an unsupported country through company settings.
OTC dispensing consumes a separately received valid batch; prescription and
controlled medicines stay blocked. Failed commands do not change cash, lot
quantities, or consumed evidence. Intentional negative HTTP responses are accepted
only after verifying the exact procedure, status and business error; a separate
diagnostic contract rejects unrelated or duplicate errors.

The companion `pharmacy-transfers.spec.ts` journey creates a destination site,
ships exact active and quarantined quantities, receives them after a site switch
and verifies their status after reload. It locates the original receipt through
its supplier, returns an exact quarantined source unit, and reconciles both
sites, frozen transfer allocations, supplier-return quantity and cost in SQLite.
The separate `pharmacy-roles.spec.ts` journey creates manager and cashier accounts
through UI and changes actors through authoritative logout. It checks the actual
manager response for redacted customer identity, read-only professional controls,
EN/ES privacy copy, and a cashier route redirect without private pharmacy reads.
Both web and Electron wrappers retain screenshots and reject unexpected client
diagnostics; the desktop target uses the embedded server and encrypted database.

Initial identity/company/site provisioning remains a test prerequisite, not
proof of first-run tenant creation from UI. Concurrent dispensing and recall
races have integration coverage, not a multi-terminal live pharmacy simulation.
Neither these journeys nor unit tests replace legal review, physical hardware,
registry providers, or a production pharmacy pilot.

`operator-journeys.json` is the executable index for eleven shift-defining
journeys: first sale, suspended cart, split tender, manager approval, refund,
blind cash close, signed day close, purchase receiving, inter-site transfer,
secure operator switching, and one full retail day. Each entry owns an exact Playwright file/title
and declares its role, language, viewport, interaction, and continuity
coverage. `scripts/check-operator-journeys.mjs`, invoked by `ci:web`, fails when
an indexed test disappears, its title drifts without updating the contract, a
required journey is removed, or the matrix loses a required operating variant.
The contract indexes real flows; it does not replace their browser execution.

The retail-day journey is the cross-module reconciliation proof. Through the
live browser it performs a blind count and approval, creates/submits/receives a
replenishment draft, opens attendance and cash, suspends a two-unit cart across
reload, charges it, returns one unit after a manager handoff, records and settles
the supplier invoice, transfers one unit to another site, closes the cashier and
day, reloads again, and verifies the final per-site and aggregate SQLite-backed
stock. Separate live packs keep the same retail core qualified for food-style lot
tracking, serialized purchase/sale/return/transfer provenance, and Size x Color
variant-child sales. Those packs do not claim automatic ordering or external
supplier reconciliation. The separate shared identity-count journey exercises
lot quantities and serial scans in both web and Electron.

Schema v3 also selects live aggregate UX evidence for product creation, first
sale, signed close, stock receiving, and operational recovery. The referenced
Playwright journeys must assert the current route, a concrete first usable
control, and the browser-emitted `observability.reportTaskMeasurement` payload,
including expected backtracks and validation/recovery errors. The E2E helper
observes the real tRPC request rather than relying on the persistence query, so
the proof still runs when a tenant has opted out of storing aggregate metrics.
These deterministic signals catch broken route mounting, inaccessible first
actions, lost validation feedback and recovery loops; they do not claim a
moderated usability study or real Windows NVDA coverage.

The same contract selects one executable journey for each shift-critical area
under `criticalE2E`: first sale for selling, exact manager approval for control,
immutable signed day close for closing, and discrepant inter-site transfer for
stock. Those four tests carry the `@critical` Playwright tag and run serially
through `pnpm run test:e2e:web:critical`. The contract checker keeps the subset
at four or fewer, rejects missing area coverage or tag drift, and prevents a
fifth tagged journey from silently expanding the CI budget. Push and pull-
request web CI runs this bounded subset after `ci:web`; the complete browser
suite remains the local requirement for any affected login, sales, inventory,
import, or browser flow.

The opt-in `test:e2e:web:soak` contract keeps one authenticated renderer alive
instead of reloading between journeys. After five warmup cycles it exercises
product creation/details, sales history, route transitions, and their query
lifecycles for 30 measured cycles. Each checkpoint forces Chromium GC and
records used JS heap plus live document, DOM-node, and event-listener counts;
only final-minus-baseline retained growth is gated, because a transient peak is
not a leak. The same running-target proof closes the purchase OCR dialog while
upload persistence is deliberately held in flight and asserts that its exact
Blob preview URL is revoked before the late response completes. The normal
browser suite excludes `@long-shift-soak`; `ci:web` still runs the pure
growth comparator and the command/budget contract.

The operational recovery contract is defined in
`packages/shared/src/operational-readiness.ts`. It covers synchronization,
fiscal delivery, receipt hardware, electronic payments, encrypted backup, and
desktop updates. `scripts/check-operational-readiness.mjs`, invoked by the web
CI gate, fails when any service loses its explicit owner, response target,
threshold, runbook anchor, recovery route, or exact executable drill title.
The Operations browser smoke verifies that the same contract is visible in
English and Spanish and that recovery actions reach the owning surface. It
also inserts a real declined payment outbox incident, retries it as an
administrator, verifies the audit event and non-failure status, and confirms
that the invalidated attention count falls in the browser. The same drill proves
that aggregate task measurement records one `recover_operation` success with a
succeeded recovery outcome. This pins the signal → action → mutation → measured
outcome → refreshed queue loop rather than navigation alone.

### Vertical readiness and Customer Display evidence

`setupReadiness.vertical` has a dedicated 14-test server suite that exercises
the unset-profile state, tenant isolation, pharmacy lot/registration/policy and
same-country active-user authorization requirements, expired sanitary
registrations, corrupt or unavailable-key professional credentials,
unsupported-policy fail-closed behavior, inactive sales units, tenant-local business dates,
hardware/butchery recipe separation, optional restaurant and Customer Display
modules, role rejection, and a profile change that leaves the catalog
untouched. Recipe evidence is aggregated in tenant-scoped SQL rather than
materialized in JavaScript. The UI card suite covers loading/error states,
factual counts, optional versus attention status, immediate refresh after
profile/module/country mutations, safe deep links, neutral LATAM Spanish, and
axe. A real pharmacy-profile browser journey reads persisted tenant evidence,
renders the advisory disclaimer, and follows its recovery link without turning
readiness into a checkout block or certification claim.

Customer Display unit and component suites pin the allowlisted v1 projection,
economic and size bounds, safe-integer revisions and ISO currency shape,
failure-safe channel/storage fallback, pairing and scoped lifecycle, scope and
clock checks, offline/stale fail-closed behavior, explicit reconnection,
register switching, EN/ES rendering, logout cleanup, and serious-WCAG floor.
Register discovery reads only local envelopes matching an unguessable UUID
pairing; the display mounts no authentication, tenant or tRPC provider and no
server endpoint exists for it. The Web journey enables the module through the
authenticated UI, opens and reuses the actual named window without a false
error toast, mirrors a real cart only to the paired register, proves that PII
and internal product/unit identifiers are absent from content and URL, makes no
API request, hides all prior values offline, and clears the public projection
on logout.

The Electron journey repeats module activation, product creation, cash-session
opening, cart publication, and live display through the real preload and
in-process Fastify server. It verifies that repeated activation focuses and
reuses one Customer Display `BrowserWindow`, while unit contracts prove that
concurrent opens share one in-flight operation and one load failure rejects
every waiter, destroys the partial window, and prevents false IPC success. The
journey proves the auxiliary renderer has no `window.electron`, `window.session`,
`window.api`, database, synchronization, backup, filesystem, updater, printing,
runtime-destination, Hub, or device capability and makes no API request. Its
close action closes only that window while the main POS session remains usable.
The same live journey reopens the display, closes the owning POS window, and
proves that the auxiliary renderer closes instead of retaining stale data or
keeping Electron alive.
An Electron-free handler regression also proves that a missing or stale desktop
session fails before pairing validation and before any `BrowserWindow` creation;
the main/preload wire returns and unwraps only the bounded session envelope.
These are browser/window software contracts; physical second-monitor layout,
hot-plug, kiosk, scaling, and privacy remain operator-run evidence.

The final qualification of this surface ran sequentially on the same local
candidate: server 326 files / 3916 tests; Web 387 files / 3392 tests; desktop 71
suites / 342 tests plus 62 runtime-policy tests; standard Web E2E 153/153;
Electron E2E 25/25; and the long-shift renderer soak 1/1. Coverage remained
86.58/77.36/83.35/88.25 percent on the server and
82.17/75.16/75.13/84.05 percent on Web (statements/branches/functions/lines).
The soak retained 1.69 MiB heap growth with zero document, DOM-node, or listener
growth. Strict Lighthouse medians were 2303 ms for authenticated boot, 2270 ms
for dashboard, 3636 ms for sales, and 2269 ms for products; all existing
budgets passed without adjustment. The 256 MiB backup profile peaked at
118.64 MiB RSS with 10.78 MiB growth, while Electron measured 307.6 MB main,
138.1 MB renderer, and a 2957 ms built-runtime launch. This is local software
evidence, not signed package, physical display, or Sequoia/Tahoe hardware
certification.

`apiBootstrap.test.ts` and the Web Vitals reporter tests verify single-flight
safe HTTP initialization, failed-connection retry ownership, and preservation
of first-paint values and route while initialization is pending.
`e2e/web/telemetry-bootstrap.spec.ts` holds the initial health response and proves
that no POST precedes it with anonymous, stale, valid, or malformed-CSRF cookies.
It then verifies real session restoration or stale-cookie cleanup and successful
individual telemetry results. An initial HTTP 207 batch can legitimately contain
successful telemetry and an anonymous refresh 401; assertions inspect each
operation rather than exempting the entire response from validation.
`observability-csrf.test.ts` separately pins HTTP rejection of missing/mismatched
CSRF for cookie-backed telemetry. No telemetry exemption or blanket 403 retry is
introduced, and the Customer Display no-API contract remains required.

The Electron suite launches the real desktop runtime and validates the
renderer sandbox, embedded server, authenticated application boot, encrypted
backup creation, cloud-vault write, scheduling, and restore readiness. Ten
target-agnostic operator journeys run against either the development bundle or
a packaged desktop application: first sale, suspended cart, split tender,
manager approval, blind cash close, signed day close, refund, and purchase
receiving, inter-site inventory transfer, and secure staff handoff. The manager
approval journey keeps the exact cashier checkout mounted while a different
eligible manager presents a fresh PIN, then proves one-use grant consumption
and correlated immutable request, approval, and consumption audit evidence. The
signed-close journey verifies the stored PDF response and proves that the
signer and evidence hash remain immutable after a renderer reload and fresh
authentication. The refund journey proves the normalized return composer,
direct manager authority, visible inventory restoration, and immutable
actor-and-reason audit evidence after re-authentication. The
purchase-receiving journey proves the completed receipt
details, exact aggregate and site stock effects, and immutable actor-attributed
receipt evidence after a fresh authentication. The transfer journey proves an
exact source debit, in-transit custody, a discrepant destination receipt, the
resulting aggregate and per-site stock, and immutable actor-attributed
create/receive evidence after a fresh authentication. The staff-handoff journey
proves that an administrator can enroll a cashier PIN and yield the same
terminal without leaking privileged route access, while the selected cashier
survives renderer reload and the actor/target audit row remains available after
fresh authentication.
Node-side Electron tests additionally pin Store Hub URL policy, OS-keychain
sealing, owner-only credential-envelope permissions, refresh rotation after an
app restart, rejected-session cleanup, exact-token IPC registration, and the
fixed-destination API proxy's header/path restrictions. They also enumerate all
13 db/sync channels behind an Electron-free session-first core, prove the
device-id setter cannot persist before login, and pin the locale/device-read
pre-login exceptions. The live Electron smoke clears main-process session state
under an authenticated renderer, then requires localized re-entry UI with no
raw invoke error or expected-error main-process diagnostic before returning to
login. Shared, web, server,
and Electron tests also pin incremental SSE framing, Authorization-bearing
fetch, Store Hub refresh-and-retry, bounded reconnect with `Last-Event-ID`,
stream cleanup, and `sessionVersion` revocation. The web E2E suite opens the
real KDS stream, verifies its Bearer header, revokes that session, and observes
the canonical login redirect after server revalidation. Its observer uses an
independent API cookie jar so the second principal cannot inherit the browser
operator's refresh cookie and accidentally cross the intended CSRF boundary.

The Companion journey uses an isolated module-enabled tenant and two
principals: a manager signs the current close while an already-connected viewer
receives a payload-free invalidation and reloads verified metadata. The same
journey pins mobile EN/ES chrome, explicit offline concealment, mandatory
network refresh on reconnect, logout cache clearing, and a mobile screenshot.
Build tests inspect the generated service worker and reject API caching or
missing shell assets.

The launch-import journey also pins service-item semantics end to end: the
preview exposes the stock-tracking column and rejects opening stock for a
service, the accepted row persists as a service, inventory and procurement
pickers omit it, and the normal sales search still offers it. Server tests pin
the matching write-side invariant by rejecting a service before either a
purchase or an inventory order header is created.

Price-tier regressions are split across the shared, server, and web suites.
Shared tests own base/alternate-unit fallback; server tests own tenant-safe
customer resolution, frozen three-price sale snapshots, draft completion,
quotation persistence, and legacy migration/backfill; web tests prove that
customer selection does not silently reprice and that an explicit action
updates Sales, POS Touch, and quotation drafts. Any change to these visible
flows still requires the running-target smoke described above, including a
persisted quotation or completed-sale readback.

Quotation checkout tests also attack renderer bypasses: direct Zustand writes,
quick-created products, barcode/global omnibox additions, undo and tier changes
cannot alter locked commercial terms. Serial selection remains the only narrow
quotation mutation, and a quick-created customer is attached only to the
editable workspace that requested it rather than whichever ticket opens the
payment drawer next.

Normalized line-tax regressions pin the one-to-four-component boundary. Server
tests cover tenant-owned active rates, uniqueness and the database position
ceiling, unrelated product updates, Colombia IVA + INC inclusive/exclusive
rounding, sale/quotation/fiscal snapshots, legacy migration backfill,
tenant-scoped privacy export, header parity, receipt expansion, and the honest
unsigned Colombia UBL draft. MX/CL tests require fail-closed rejection for a
combination their serializers cannot preserve. Web tests cover component form
state and IVA/INC browser-receipt output from one line. Visible product changes
still require a running-target smoke that saves and reloads both components,
completes the sale, and verifies separated receipt evidence. These tests do not
claim provider transmission, certification, or authority conformance.

The server and desktop CI gates also consume
`perf-budget.json::operationalProfile`: the server measures a maximum-size
launch-product preview/commit; desktop tests time an encrypted 5,000-row backup
round trip and enforce a bounded recovery queue; the Electron runtime gate
checks boot elapsed time together with main/renderer memory. See
`PERF-BUDGETS.md` for thresholds and the packaged-artifact boundary.

Server CI additionally runs the isolated product-search scale contract after
coverage and the store profile. It grows one tenant to 1,000, 10,000, and
50,000 products with a pharmacy profile on every row, then pins relevance,
tenant isolation, FTS/profile cardinality, indexed query plans, and p95 for
exact SKU and sanitary registration, selective and broad retail/pharmacy FTS,
and compatibility substring searches. It also profiles the bounded 200-id
hybrid semantic candidate pool without contacting an AI provider. On the same
catalog, the manager kitchen-routing
procedure covers literal SKU/name searches, first/deep keyset pages, and sparse
configured-only rules, asserting exact ids, cursors, and current rule projections.
Kitchen reads must satisfy the existing substring-search p95 ceilings; the
profile does not introduce a looser budget for the joined query. Pharmacy
profile-build time has its own 1,000/10,000/50,000-row elapsed budgets, reusing
the existing catalog-build ceilings and unchanged 35% host tolerance instead
of hiding the new write phase inside the absolute timeout. The profile is
intentionally separate from the parallel coverage pool; see `PERF-BUDGETS.md`
for its samples and baselines.

The exact-code lookup additionally has real-SQLite regressions for statement reuse
across tenants and filter values, false-versus-absent filters, four-lane priority
and deduplication before the final limit, pharmacy profile ownership, literal
input binding, live mutations/rollback, and independent or recreated connections.
Only prepared statements are reused, with at most 32 filter shapes per DB;
query results and tenant-bound values are never cached.

Product-vector selection also has retained, non-network CI evidence. Corpus and
evaluator tests pin 36 representative products, 24 graded neutral LATAM and
cross-language queries, fail-closed vector-map validation, and retrieval metric
math. Codec/storage tests pin the versioned little-endian `PVEC` envelope,
legacy JSON compatibility, corrupt-payload rejection, float32 recall/error, and
the production 200-candidate boundary. The evidence-binding test rejects drift
between the corpus SHA, selected Ollama default, retained reports, and codec
contract. Re-running providers remains an explicit operator benchmark because
CI must not need Ollama or cloud credentials. See `PERF-BUDGETS.md` and
[ADR-0011](./architecture/0011-product-search-vectors.md).

## Hardening evidence map

The current product hardening baseline is represented by durable, executable
contracts rather than by a standalone manual checklist:

| Quality boundary                          | Canonical evidence                                                                                                                                                                                                                                                                                              | Gate                                                                       |
| ----------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| Operator Deck adoption                    | `scripts/check-operator-deck-adoption.mjs` and its regression tests                                                                                                                                                                                                                                             | `ci:web`                                                                   |
| Shift-defining operator journeys          | `operator-journeys.json`, its four tagged critical flows, eleven indexed browser journeys, and the ten target-agnostic Electron ports                                                                                                                                                                           | `ci:web`, `test:e2e:web:critical`, `test:e2e:web`, and `test:e2e:electron` |
| Accessibility and adaptive layouts        | `e2e/web/a11y.spec.ts`, `assistive-technology.spec.ts`, `navigation-responsive.spec.ts`, and `payment-drawer-responsive.spec.ts`                                                                                                                                                                                | `test:e2e:web`                                                             |
| Light/dark theme token contrast           | `scripts/check-contrast.mjs` measures the cascaded light (`:root`) and dark (`:root` + `.dark`, source order) token maps after resolving `var()` aliases; tests reject missing scopes/pairs, unsupported or translucent colors, non-finite conversions, CSS clamp semantics and light- or dark-only regressions | `ci:web` static gate; not a substitute for rendered accessibility checks   |
| Dense data behavior                       | `e2e/web/design-system-scale.spec.ts`, including the 1,000-row bounded table contract                                                                                                                                                                                                                           | `test:e2e:web`                                                             |
| Same-renderer retained memory             | `e2e/web/long-shift-soak.spec.ts`, its pure growth comparator, and `perf-budget.json::longShiftSoak`                                                                                                                                                                                                            | `ci:web` contracts plus opt-in `test:e2e:web:soak`                         |
| Migration journal integrity               | `migrations-parity.test.ts`, `migration-tracking.test.ts`, `scripts/ensure-migrations-bundled.mjs`, and the migration snapshot guards                                                                                                                                                                           | `ci:server` plus `ci:desktop`                                              |
| Query plans and store/search/audit scale  | `perf-store-profile.test.ts`, `perf-product-search-profile.test.ts`, `perf-audit-chain-profile.test.ts`, `perf-trpc-latency.test.ts`, and `perf-budget.json`                                                                                                                                                    | `ci:server`                                                                |
| Promotions and customer-value liabilities | `promotions.test.ts`, `customer-value-tenders.test.ts`, and `e2e/web/retail-promotions-loyalty.spec.ts`                                                                                                                                                                                                         | `ci:server`, `ci:web`, and `test:e2e:web`                                  |
| Vertical profiles and site GS1 semantics  | shared profile/template/GS1 tests, module/catalog-safety tests, thousandth sale/procurement tests, barcode authority tests, and live UI evidence                                                                                                                                                                | `ci:shared`, `ci:server`, `ci:web`, and `test:e2e:web`                     |
| Exact lot procurement and transformations | exact lot purchase/return/transfer and transformation server suites, UI payload/detail regressions, migration `0056`, and ADR-0018                                                                                                                                                                              | `ci:server`, `ci:web`, `ci:desktop`, plus live web/Electron smoke          |
| Product vector/model selection            | `product-embedding-evidence.test.ts`, `vector-codec.test.ts`, retained corpus/reports, and ADR-0011                                                                                                                                                                                                             | `ci:server` plus operator benchmarks                                       |
| Desktop continuity and recovery           | `recovery-rehearsal.test.ts`, the encrypted recovery rehearsal, and the Electron runtime memory/launch gate                                                                                                                                                                                                     | `ci:desktop` plus `rehearse:upgrade-recovery`                              |
| Packaged encrypted recovery               | `packaged-recovery-rehearsal.test.ts`, `run-packaged-recovery-rehearsal.mjs`, and candidate evidence validation                                                                                                                                                                                                 | `ci:desktop`, `ci:release`, plus the full manual desktop matrix            |
| Recovery ownership and executable actions | `packages/shared/src/operational-readiness.ts`, `scripts/check-operational-readiness.mjs`, and `e2e/web/operational-readiness.spec.ts`                                                                                                                                                                          | `ci:web` plus `test:e2e:web`                                               |
| Authenticated realtime continuity         | shared SSE parser tests, server SSE tests, Electron Store Hub tests, and `e2e/web/realtime-auth.spec.ts`                                                                                                                                                                                                        | workspace CI plus `test:e2e:web`                                           |
| Companion least-privilege PWA             | `companion-snapshot.test.ts`, generated-worker contracts, and `e2e/web/companion.spec.ts`                                                                                                                                                                                                                       | `ci:server`, `ci:web`, and `test:e2e:web`                                  |
| Vertical self-service readiness           | `vertical-readiness.test.ts`, `VerticalReadinessCard.test.tsx`, and `e2e/web/vertical-readiness.spec.ts`                                                                                                                                                                                                        | `ci:server`, `ci:web`, and `test:e2e:web`                                  |
| Customer Display least privilege          | projection/feed/shell tests, preload/window contracts, `e2e/web/customer-display.spec.ts`, and `e2e/electron/customer-display.spec.ts`                                                                                                                                                                          | `ci:web`, `ci:desktop`, `test:e2e:web`, and `test:e2e:electron`            |
| Quote conversion and supplier accounts    | atomic router tests, `e2e/web/quotations.spec.ts`, `e2e/web/provider-payables.spec.ts`, and the child-first baseline cleanup contract                                                                                                                                                                           | `ci:server`, `ci:web`, `ci:shared`, and `test:e2e:web`                     |
| Exact shortcuts and live task regressions | canonical shortcut/role tests, schema-v3 task measurement contracts, and `e2e/web/shortcuts.spec.ts`                                                                                                                                                                                                            | `ci:web` and `test:e2e:web`                                                |
| Full dependency-graph advisories          | `scripts/run-dependency-audit.mjs` plus pnpm's low-severity registry audit                                                                                                                                                                                                                                      | each workspace CI gate; every advisory still fails closed                  |
| Exact dependency-override lifecycle       | `config/exact-overrides-policy.json` and `scripts/check-exact-override-policy.mjs`                                                                                                                                                                                                                              | `ci:shared` rejects missing, stale, duplicate, or expired review metadata  |
| Runtime dependency reachability           | production graphs rooted at web, server, and desktop plus `config/runtime-dependency-reachability.json`                                                                                                                                                                                                         | audit output classifies vulnerable installed versions by artifact path     |

This map proves that the local development and automated validation baseline
remains covered. It does not replace the multiplatform packaging, signing,
provider certification, physical-device, or controlled-pilot evidence required
for release readiness.

Exact registry overrides are reviewed as explicit, temporary exceptions rather
than permanent lockfile decoration. The policy binds both selector and target,
requires an owner, rationale, removal criteria, and category-specific deadline,
and fails closed after 14 days for regression ceilings, 30 days for security or
deprecation floors, and 90 days for compatibility pins. A review removes an
unneeded override or refreshes its evidence and deadline only after
`pnpm run ci:audit` plus the applicable runtime gate pass. Local `file:`
replacements are maintained workspace packages and are not version-pin debt.

Audit scope is derived from paths, never from a package name or its declared
development scope. The audit wrapper obtains pnpm's complete advisory report,
then builds production graphs from the web bundle, standalone server, and
packaged Electron roots. Findings are matched to the vulnerable installed
version before being labelled runtime-reachable, not-runtime-reachable, or
unknown. The Electron contract explicitly pins the shipped
`@puntovivo/desktop → electron-updater → js-yaml` path and rejects Electron
Forge in the desktop production graph. Every low-or-higher advisory fails CI,
including tooling-only findings, and registry, JSON, graph, or version
ambiguity fails closed.

A not-runtime-reachable label is still not permission to ignore an advisory on
its own: it is a conservative manifest-graph result. It is now the
precondition for the one legitimate exception, an expiring disposition
recorded in `config/audit-dispositions.json` and described in
[SECURITY.md](./SECURITY.md). The audit refuses a disposition whose advisory it
classifies as runtime-reachable or unknown, whose package does not match, or
whose review date has passed, and it fails when a disposition outlives the
advisory it covers. The bundle/import and packaged-artifact argument remains a
recorded human claim bounded by the review deadline rather than an automated
proof, because the audit runs before any build exists to inspect.

## Release-candidate additions

Automated gates are necessary but not sufficient for a desktop release. A
release candidate also needs:

- manual package validation on Linux, macOS, and Windows;
- signing and notarization verification where credentials are available;
- clean install and upgrade from the previous production version;
- database migration and downgrade-refusal checks;
- backup and restore rehearsal using production-equivalent data volume;
- printer, drawer, scanner, and terminal checks for every supported device;
- review of known limitations in `PROJECT-STATUS.md` and the release notes.

The manual **Build Desktop** workflow accepts only a complete 40-character
candidate commit SHA. Every selected platform checks out that exact commit. A
full build clears the package output, creates the platform installer, runs the
full packaged-runtime smoke (including native-module structure), runs a
packaged-renderer first-login journey, executes encrypted recovery inside the
packaged Electron binary, and uploads:

- the exact `Puntovivo-<version>-<os>-<arch>` installer;
- its blockmap when electron-builder emits one;
- the matching `latest*.yml` update feed;
- `packaged-recovery-<os>[-<mac-generation>]-<short-sha>.json`;
- `candidate-evidence-<os>[-<mac-generation>]-<short-sha>.json`.

The evidence manifest binds the candidate SHA to the exact package version,
platform, architecture, actual host OS version, stable support target, artifact
names, byte sizes, SHA-256 checksums, and matching update-feed reference. macOS
evidence uses distinct Sequoia and Tahoe filenames so a Tahoe result cannot be
reported as Sequoia compatibility. It also recomputes the installer SHA-512 and
size and requires them to match the values electron-updater will enforce.
Collection fails if the checkout differs from the requested SHA, the expected
installer/feed is missing, the feed points at another version, its integrity
metadata differs from the installer, or the packaged structure, runtime, or
renderer smoke did not pass. It also fails unless the packaged recovery report
belongs to the same SHA, version, platform, and architecture and passes every
recovery check described below. The renderer journey is required on Linux,
macOS, and Windows. It proves the secure custom renderer origin, preload
bridges, embedded API access, first-run authentication, and the data-backed
post-login landing. It uses a random per-run SQLCipher key plus a temporary
Chromium credential store so UI automation does not depend on runner keychain
prompts; the separate runtime smoke keeps exercising the normal OS-key-store
startup path. This exact-name contract prevents stale local output from being
reported as current evidence.

Distribution trust is now measured rather than declared. On macOS the collector
runs the host's own tooling against the packaged bundle — `codesign --verify --deep --strict`, `xcrun stapler validate` and `spctl --assess` — and records
one of four verdicts plus the per-check evidence:

- `trusted` — signed, notarized, and accepted by Gatekeeper.
- `signed-not-notarized` — a valid signature without a stapled ticket. This is
  what the manual workflow produces, because it ad-hoc signs so the runtime
  smoke can launch the app and never loads release signing credentials.
- `untrusted` — the signature did not verify, or the tooling could not answer.
  A tool that is absent is recorded as unknown and never counted as a pass.
- `unsupported-platform` — Linux and Windows, whose trust models this collector
  does not assess. It is reported as its own state so it cannot be mistaken for
  either a pass or a failure; verify those hosts separately with the Windows
  signature verifier before accepting a candidate.

The verdict is reported, not enforced: an untrusted manual build is the expected
outcome and must not fail evidence collection. Only `trusted` on every required
platform clears the release gate, and reaching it requires the release workflow
with real Developer ID material — ad-hoc signing remains validation-only.

Run `pnpm run rehearse:upgrade-recovery` for the database migration item. It
builds a verified v1.7.0 encrypted fixture with two tenant graphs, upgrades it
through the current migration journal, verifies a second idempotent boot, and
launches the historical build contract in an isolated process to prove that a
downgrade is refused without modifying the database. It then adds
current-schema attendance, approval, privacy, staff, and serialized-inventory
sentinels; creates a production-format encrypted ZIP; extracts it into a
separate installation directory; rekeys the staged database to a fresh
installation key; and boots the restored database through the real server.

The report proves historical and current-domain fingerprints, tenant
separation, device-identity preservation, key separation in both directions,
source-database immutability, bundle size/hash, snapshot time, and elapsed
backup/restore time. The command writes the sanitized report under the ignored
`.artifacts/recovery-rehearsal/` directory; retain it with release-candidate
evidence. The report must never contain either SQLCipher key, credentials,
device identifiers, absolute paths, or raw business rows.

### Packaged encrypted recovery evidence

The full manual **Build Desktop** workflow runs the recovery-only mode of the
actual packaged executable on every selected operating system. It does not run
the source-level Node rehearsal and does not open the operator's database. The
host wrapper creates isolated temporary storage, launches the package with an
explicit recovery authorization flag, validates the resulting report, copies
only that sanitized report into `out-builder`, and removes the temporary
installation.

The immutable `retail-annual-medium-v1` profile represents one active retail
location for a year: 2,500 products, 10,000 customers, 365 closed cash
sessions, 50,000 completed sales, 150,000 sale lines, and 50,000 payment rows.
The package must:

1. create the current schema from its bundled migrations and seed the full
   profile into a SQLCipher database;
2. create and integrity-check the production ZIP backup format;
3. reject an unrelated encryption key without changing the valid snapshot;
4. reject a ZIP whose encrypted database entry was truncated;
5. restore and rekey into a separate installation, then boot that copy through
   the packaged server graph;
6. fingerprint every representative business row before and after restore;
7. prove the original database byte hash is unchanged after the recovery;
8. record the app version, database schema version, platform, architecture,
   recovery time, and snapshot age without paths, keys, credentials, device
   identities, or business rows.

For a package already built on the current host, run:

```bash
pnpm run rehearse:packaged-recovery -- \
  --against-packaged apps/desktop/out-builder \
  --candidate-sha "$(git rev-parse HEAD)" \
  --output .artifacts/packaged-recovery/current-platform.json
```

A local pass proves only that package and host. Cross-platform readiness still
requires one fresh full workflow run for Linux, macOS, and Windows against the
same 40-character SHA. Do not copy a report between platforms or translate a
source-level rehearsal into packaged evidence.

The documented historical cross-platform encrypted-recovery baseline is manual workflow
[run 31264233582](https://github.com/johnny4young/puntovivo/actions/runs/31264233582)
from 2026-08-08 against the released candidate
`c6aebb8ee27e1f6f73e593cbd0a4ff117fd8a567` (app `1.10.1`, database schema
`35`). Linux x64, macOS arm64, and Windows x64 each passed package creation,
the native/runtime and first-login renderer smokes, and all nine encrypted
recovery checks over the 262,865-row profile. The downloaded manifests were
revalidated against their actual installer, update-feed, and recovery-report
hashes; each rejected a wrong key and corrupt bundle, preserved the source
database, and booted the restored copy. These are validation-only manual
candidate artifacts: they prove runtime and recovery behavior, not release
signing, notarization, certification, or a production recovery-time commitment.
The macOS job ran on Tahoe 26.5.2 arm64. It does not replace a separate
Sequoia run or the representative-machine clean-install, real-updater upgrade,
and downgrade-refusal checks required before rollout promotion.

A later [four-target manual build run](https://github.com/johnny4young/puntovivo/actions/runs/34649168839)
passed on 2026-09-11 for branch commit `ef85c941`, not a release candidate. It
packaged, smoke-tested and rehearsed encrypted recovery on Linux, Windows,
Sequoia and Tahoe. It predates published v1.14.4 and cannot be used as Gate 5
evidence for that release. Neither run retains downloadable artifacts, so both
are historical records rather than inspectable evidence. The
[v1.14.4 release workflow](https://github.com/johnny4young/puntovivo/actions/runs/35138577582)
passed on 2026-09-16 and published platform artifacts and an update feed; it
also does not establish representative-machine Gate 5.

## Representative-machine Gate 5

Gate 5 is deliberately outside GitHub-hosted CI. Each distributed platform and
support target needs its own manifest; a candidate passes that target only when
one representative machine retains hash-bound evidence for all of these
observations against the same session UUID, platform, architecture, observed OS
version, app version, and complete candidate SHA:

1. install the signed candidate into a fresh, isolated OS profile with no prior
   Puntovivo user data, launch it, and capture the observed version;
2. install the previous supported signed release in another isolated profile,
   create a deterministic canary, receive the candidate through the production
   `electron-updater` path, relaunch, observe the candidate version and update
   history, and export the same canary before and after;
3. attempt the previous supported signed installer and retain its visible
   refusal plus byte-identical closed/checkpointed encrypted database snapshots
   from before and after the attempt. Regressive normal/rollback appcast policy
   is covered by deterministic updater tests; manual emergency-install recovery
   remains a separate operator exercise;
4. run all Electron journeys from a standalone interactive terminal against a
   completely clean checkout of that exact candidate; and
5. have a release-operator role independently review distinct clean-install,
   upgrade, and downgrade captures.

Do not perform any of these steps against an operator's production profile.
Use a disposable OS account or disposable machine image and close Puntovivo
before copying the encrypted database. Retain the raw captures and databases
locally under the ignored `.artifacts/` tree; the sanitized manifest contains
only basenames, byte counts, hashes, bounded host labels, observations, and a
non-personal reviewer-role label.

The external Electron command refuses non-interactive shells and any CI,
Codex, XCTest, dynamic-library injection, or dirty-worktree signal. That is an
evidence boundary, not a workaround for failing tests:

Generate one fresh correlation id with `node -p "crypto.randomUUID()"` and use
that exact UUID in both the external command and the Gate 5 draft:

```bash
pnpm run test:e2e:electron:external -- \
  --candidate-root /absolute/path/to/clean-candidate-worktree \
  --packaged-app /absolute/path/to/the/installed/signed/Puntovivo.app \
  --session-id 018f6f8c-4e5b-7a21-8abc-1234567890ab \
  --output .artifacts/gate5/macos-sequoia/external-electron.json
```

`--candidate-root` lets the current tooling orchestrate a historical release
checkout without modifying it; `--packaged-app` makes Playwright drive the
installed signed candidate through the packaged CDP path rather than launching
the development Electron bundle. On the representative host, place both signed
installers, the three distinct captures, before/after canary exports,
before/after encrypted database snapshots, and `external-electron.json` in one
session directory. Create `draft.json` in that directory with the final report
fields plus an `artifactFiles` object whose ten values are basenames:

```json
{
  "schemaVersion": 1,
  "outcome": "passed",
  "sessionId": "018f6f8c-4e5b-7a21-8abc-1234567890ab",
  "candidateSha": "0123456789abcdef0123456789abcdef01234567",
  "candidateVersion": "1.11.0",
  "previousVersion": "1.10.0",
  "startedAt": "2026-08-28T09:00:00.000Z",
  "completedAt": "2026-08-28T11:00:00.000Z",
  "environment": {
    "platform": "darwin",
    "architecture": "arm64",
    "osVersion": "15.7.1",
    "supportTarget": "macos-15-sequoia-arm64",
    "machineProfile": "retail-register-apple-silicon"
  },
  "probes": {
    "cleanInstall": {
      "freshUserData": true,
      "installedVersion": "1.11.0",
      "firstLaunchSucceeded": true
    },
    "upgrade": {
      "fromVersion": "1.10.0",
      "offeredVersion": "1.11.0",
      "installedVersion": "1.11.0",
      "transport": "production-auto-updater",
      "updateHistoryRecorded": true
    },
    "downgrade": {
      "attemptedVersion": "1.10.0",
      "attemptMethod": "previous-signed-installer",
      "policyMode": "normal",
      "downgradeRefused": true,
      "refusalKind": "installer-refused"
    }
  },
  "artifactFiles": {
    "candidateInstaller": "Puntovivo-1.11.0-mac-arm64.zip",
    "previousInstaller": "Puntovivo-1.10.0-mac-arm64.zip",
    "cleanInstallCapture": "clean-install.png",
    "upgradeCapture": "upgrade.png",
    "upgradeCanaryBefore": "upgrade-canary-before.json",
    "upgradeCanaryAfter": "upgrade-canary-after.json",
    "downgradeCapture": "downgrade-refusal.txt",
    "downgradeDatabaseBefore": "downgrade-before.db",
    "downgradeDatabaseAfter": "downgrade-after.db",
    "externalElectronE2e": "external-electron.json"
  },
  "review": {
    "outcome": "approved",
    "reviewerRole": "release-operator",
    "reviewedAt": "2026-08-28T11:05:00.000Z",
    "notes": "Captures and immutable before/after pairs reviewed on the representative host."
  },
  "failureCode": null
}
```

Collect hashes from actual files, then independently re-read every file and
require a passing reviewed manifest. The validator also parses the external
Electron report and pins it to the same session UUID, SHA, version, exact OS,
platform, architecture, and Gate evidence window:

```bash
pnpm run collect:gate5-evidence -- \
  --input .artifacts/gate5/macos-sequoia/draft.json \
  --output .artifacts/gate5/macos-sequoia/gate5-manifest.json

pnpm run validate:gate5-evidence -- \
  --evidence .artifacts/gate5/macos-sequoia/gate5-manifest.json \
  --artifacts-dir .artifacts/gate5/macos-sequoia \
  --candidate-sha 0123456789abcdef0123456789abcdef01234567 \
  --candidate-version 1.11.0 \
  --previous-version 1.10.0 \
  --support-target macos-15-sequoia-arm64
```

The historical v1.11.0 example illustrates the continuing limitation:
source-level migration, sealed-floor unit tests,
and deterministic updater E2E do **not** prove that the signed v1.10.0 → v1.11.0
pair upgrades or that a representative machine refuses the previous signed
installer. Gate 5 needs that observed updater round trip and visible refusal
with unchanged database bytes. No approved Gate 5 manifest for v1.14.4, the
latest published release as of 2026-09-22, is linked here. Its
[live update policy](https://johnny4young.github.io/puntovivo/update-policy.json)
still specifies a 10 percent rollout as checked on 2026-09-22.

If any recovery check fails, the host wrapper copies the bounded failure report
before returning non-zero, and the artifact step still uploads it with the
workflow logs. Promotion remains blocked. The package never swaps the source
database, so the immediate rollback is to keep distributing the last trusted
release and preserve the original encrypted database plus its last known-good
backup. The operator should classify the stable `failureCode`, reproduce against an
isolated copy on the failing OS, and escalate database-integrity, wrong-key,
or source-mutation failures before another candidate is built. No failing
candidate may be promoted by rerunning only the successful platforms.

## Desktop soak

`scripts/desktop-soak.mjs` runs the built app against a disposable encrypted
copy of the demo fixture and keeps it busy: one-item cash sales over loopback
HTTP, server worker crashes injected through the soak control directory, and
scheduled backups through the worker. Every sale that loses its answer is
replayed with the same command envelope until the server answers. Main prints a
sample every 15 s with each process's working set, the worker's heap and RSS,
the worst main-thread stall and whether a backup was running.

| Parameter | Short (`--profile=short`)                | Long (`--profile=long`)                   |
| --------- | ---------------------------------------- | ----------------------------------------- |
| Duration  | 20 min                                   | 8 h                                       |
| Sales     | one every 5 s                            | one every 20 s, bursts of 10 every 30 min |
| Backups   | every 5 min                              | every 30 min                              |
| Crashes   | 2                                        | one per hour                              |
| Where     | `build-desktop.yml` with `soak`, Windows | the target register, by hand              |

The run passes only when:

- every sale the client saw confirmed is in the database exactly once, and no
  other sale appeared;
- sale numbers and fiscal consecutives never repeat, and every sale of a
  tenant with fiscal emission on has its intent or document;
- the audit chain verifies at the end;
- restarts in `worker-crashes.ndjson` equal the injected crashes and each
  recovery, measured to the first healthy answer, takes under 10 s;
- every backup succeeds and the worst main-thread stall while one runs stays
  within `perf-budget.json::electronMainThread.maxStallMs`;
- on runs of 2 h or more, the working-set slope of every process type over
  the last 6 h stays under 5 MB/h.

Fiscal emission runs with the mock adapter, which in a soak answers after
250 ms and fails one call in five with a recoverable provider error.

### Short run

```bash
pnpm --filter @puntovivo/server run build
pnpm --filter @puntovivo/web run build
pnpm --filter @puntovivo/desktop run build:main
pnpm --filter @puntovivo/desktop run electron:ensure:binary
pnpm run soak:desktop --profile=short --out=output/soak
```

In CI, dispatch `build-desktop.yml` with `soak` checked; it runs the short
profile on `windows-latest` and keeps `summary.json` and `samples.ndjson` as an
artifact.

### Long run on the target register

Run it on the Celeron J1900 with 4 GB before opening a store and before each
release. Use a disposable Windows account, never the store's profile.

1. Install Node from `.nvmrc` with fnm, clone the candidate commit and run
   `pnpm install --frozen-lockfile`.
2. Build as for the short run.
3. Close every other program, plug the machine in and disable sleep.
4. Run
   `pnpm run soak:desktop --profile=long --out=C:\pv-soak\<date>`.
5. Keep the output folder outside the repository. Record the verdict table,
   the sale p50/p95 and the slopes in the release notes for that candidate.

Use the measured worker heap peak to set the old-generation cap (at least
twice the peak) and the RSS alert, then record both in ADR 0034.

## Failure reporting

Record the exact command, runtime, operating system, failing test, and whether
the failure came from project code or the execution environment. Do not report
a gate as passing when it was skipped, interrupted, or replaced by a narrower
test.

## Reservation, delivery and signed inbox regression contracts

The fulfillment suites distinguish operational intent from financial authority:

- `reservations.test.ts` and the restaurant sale suites cover table capacity,
  overlap, explicit reservation version/party binding, legacy entry points and
  eligibility rechecks under the writer.
- `deliveryOrders.test.ts` covers strict transitions, courier/reason validation,
  sale ownership, refunded-sale rejection, replay and transactional rollback.
- `external-orders.test.ts` covers signed ingress, nonce/event identity, reordered
  cancellation, local catalog acceptance and explicit financial reversal.
- `external-order-upgrade.test.ts` migrates historical databases and reopens both
  plaintext and SQLCipher files while preserving sealed credentials and exact
  inbox/receipt/nonce/transition evidence. A second real SQLite connection holds
  the writer to exercise safe failure and exact retry after lock release.
  `delivery-upgrade.test.ts` preserves
  legacy delivery fields without invented provenance.
- `external-order-simulator-cli.test.ts` executes the actual CLI against a
  loopback endpoint. A successful HTTP status must include a valid receipt for
  the submitted event/order; arbitrary JSON and another order's receipt fail.
- Web `delivery.spec.ts`, `reservations.spec.ts` and `external-orders.spec.ts`
  drive real UI and API paths and reconcile their own isolated SQLite records.
  Connector credentials originate in the UI; the sandbox client sends exact signed
  events over HTTP. The fractional fixture declares both step and minimum. The
  mobile assertion checks visible layout bounds after resize, not only document
  overflow (clipped content can otherwise produce a false green). Reservation
  overlap is rejected through the real lazy-loaded error dictionary. Sale-detail
  navigation is one-shot and must not reopen the dialog after reloading.
  Saving a future reservation selects its local day and clears incompatible
  queue filters. The next-day journey verifies visibility, a real overlap
  rejection, and exactly one reservation with no sale created by booking.
- Electron `external-orders.spec.ts` and `reservations.spec.ts` exercise
  connector-to-checkout/delivery and reservation-to-table-service against the
  in-process backend, without direct writes to the encrypted runtime DB. The
  reservation journey navigates back within the SPA before reloading: a full
  navigation alone can hide a missing post-commit cache invalidation.
- Fulfillment failures use a route-loaded dictionary, not the synchronous
  bootstrap error packs. The delivery queue loads create/detail workflows only
  when requested; the account-menu approval workflow is also lazy. Bundle ceilings
  remain fixed, and the full manager-approval journey verifies its EN/ES actions.

Run these focused suites while developing, then all applicable workspace gates,
complete web/Electron suites and recovery qualification. Passing focused cases
alone is not a full candidate verdict or real-provider certification. The signing
simulator and its limits are documented in [External orders](./EXTERNAL-ORDERS.md).

## Effective employment terms and private evidence

Employment qualification separates administrator compensation from the minimal
assignment projection available to managers:

- `employment-contract.test.ts` and `employment-contract-storage.test.ts` cover
  explicit money, half-open effective periods, immutable compensation, overlap
  rejection across sites, archived-site corrections, active actor rechecks and
  atomic private events, safe audit, local-only outbox and completion fences.
- `employment-contract-upgrade.test.ts` upgrades both plaintext and encrypted
  historical databases without inventing salaries or modifying attendance. Real
  SQLite writer contention leaves no partial contract; two subsequent boots
  preserve records and pass foreign-key and integrity checks.
- `workforce.test.ts` covers tenant and role boundaries, bounded keyset reads,
  private history, safe manager projections, replay and reservation failures.
  A real idempotency-storage trigger exercises the error boundary outside the
  command decorator, not only resolver failures.
- `employee-schedule-commands.test.ts` exercises schedule create/update/cancel
  with real completion, audit and outbox storage faults, crash-after-commit replay,
  competing devices, SQLite writer contention and authority/clock changes before
  the writer. Cancellation preserves history and rejects stale no-op versions.
  Viewer workers remain unable to access manager scheduling APIs.
- Attendance visibility uses the same worker-targeting policy for list, filters,
  corrections and exports. `employee-attendance.test.ts` asserts that changing a
  worker to viewer does not hide historical hours from authorized administrators
  or managers; it still rejects viewer report access and manager targeting of
  administrators. The historical-role-change journey in
  `e2e/web/employee-shifts.spec.ts` changes the role through Users, verifies both
  authorized roles, downloads all historical CSV rows and reloads in Spanish
  without rewriting raw attendance. This does not grant viewer clock-in rights.
- `TimeClockControl.transport.test.tsx` mounts the real tRPC and QueryClient
  providers with pending shift/break reads, then proves their network signals
  abort when the operator menu unmounts. This prevents a pre-logout read from
  completing against an already-revoked session; clock mutations and the
  authoritative logout remain unchanged.
- `EmploymentPanel.test.tsx`, `employmentTypes.test.ts` and audit summary tests
  cover raw blank amounts, explicit zero, hidden monthly costing, stale versions,
  duplicate confirmation, exact cents, escaping, role handoff and dirty editor
  retention through failed context refreshes and changed tenant currency.
- The shared journey in `e2e/shared/employment-journey.ts` runs from both
  `e2e/web/employment.spec.ts` and `e2e/electron/employment.spec.ts`. It creates
  users and employment evidence through the UI, replaces and ends terms, inspects
  frozen history, voids a correction, reloads in Spanish and signs in as manager.
  The manager must never request private contracts or see compensation controls.
  The browser wrapper also reconciles the persisted contract versions and events.
  Consecutive user creation must start with blank identity and initial password.
  The manager creates, edits and cancels a viewer worker's shift, reloads the
  cancelled history in Spanish and verifies the active navigation state. Browser
  SQLite reconciliation asserts the final version and three minimal local-only
  outbox events without employee notes.
- `e2e/web/schedule-recovery.spec.ts` induces a tenant-scoped real SQLite failure
  in EN and ES, verifies safe copy and retained form values, then compares the
  exact command envelopes across retry. It reconciles one durable shift, audit
  and local-only outbox after reload. Its continuous issue tracker excludes only
  the single deliberately failed request; other failures still reject the test.

Electron's explicit single-frame axe transport uses the same WCAG tags and
severity as the browser helper. It refuses child frames before and after the
scan rather than silently excluding them; `accessibility-execution.spec.ts`
proves that serious violations still fail and embedded frames are rejected.
Normal browser audits retain their multi-frame execution path.

```sh
pnpm run test:e2e:web e2e/web/employment.spec.ts e2e/web/accessibility-execution.spec.ts --workers=1
pnpm run test:e2e:electron e2e/electron/employment.spec.ts
```

These are employment evidence and regular-time costing contracts, not legal
validation of a labor agreement, statutory payroll, or a substitute for the
complete release qualification matrix.

### Operational employee absences

The absence contracts use real router callers and isolated SQLite databases.
`employee-time-off.test.ts` covers bounded manager-safe employee options, tenant
and role isolation, explicit approval, no self-approval, frozen calendar intervals,
reciprocal cross-site scheduling exclusion, stale versions, fault rollback and
same-command replay. `employee-time-off-upgrade.test.ts` covers additive adoption
without inferred leave and preserves approval/cancellation through plaintext and
encrypted restarts. DST cases include Santiago's skipped midnight.

`e2e/web/time-off.spec.ts` and `e2e/electron/time-off.spec.ts` share the same real
manager request/approve/cancel journey, including private history, original
approval after cancellation, Spanish reload and accessibility assertions. The
manager phase asserts that no administrator-only employee-directory request is
sent. `e2e/web/time-off-recovery.spec.ts` injects an event-insert failure only for
its isolated test tenant, checks the exact safe EN/ES error, proves rollback,
then retries the same envelope and verifies one persisted result after reload.
Only the precisely correlated injected failure is allowed in client diagnostics.

These checks are not evidence of statutory leave entitlement, payroll compliance,
medical-record handling, human usability testing or physical macOS qualification.

### Effective recurring employee availability

- Pure availability tests cover real-minute admission, repeated/skipped DST time,
  midnight/week boundaries, adjacent slots and explicit unavailable periods.
- Router tests use real SQLite writers for tenant/role checks, reciprocal schedule
  admission, version conflicts, storage-fence rollback, replay, lost responses,
  competing commands and schedule changes during paged preflight. Upgrade tests
  cover plaintext and encrypted databases without inventing employee preferences.
- Web component tests exercise date-effective forms, empty-week acknowledgement,
  bounded manager employee selection, private history, staff handoff, EN/ES safe
  errors and command identity retained after outcome-uncertain failures.
- `e2e/shared/availability-journey.ts` drives the real web and Electron UI: a manager
  creates a Sunday overnight policy, rejects an out-of-policy shift, schedules an
  allowed shift, creates an effective successor, voids it explicitly and reads
  private history after Spanish reload. The web wrapper reconciles the two policy
  rows, four events, unchanged shift and privacy-minimal local-only outbox in SQLite.
- `e2e/web/availability-recovery.spec.ts` injects a tenant-scoped event-write fault,
  asserts rollback and safe EN/ES copy, then verifies the same command envelope
  produces exactly one decision after retry and reload. Expected HTTP errors are
  matched to the exact deliberately failed request; unrelated diagnostics fail.

These scenarios are local operational evidence, not automatic schedule publication,
statutory availability rules, leave entitlement, payroll approval or a human pilot.

### Recurring schedule drafts and explicit publication

- Generator tests cover bounded cadence, ISO Monday anchors, DST gaps/repeats,
  overnight real-hour limits, stable rule/date identity and overlap rejection.
- Router and migration tests cover atomic multi-shift publication, immutable
  snapshots, exact event actor attribution, shared-DB read coherence, stale
  versions, absence/availability changes during admission, writer contention,
  replay, rollback and encrypted/plaintext historical adoption without backfill.
- React tests cover draft editing, explicit acknowledgement, preservation of
  displayed versions after failures, pending-action locks, staff handoff,
  site-owned pagination, bounded preview and fail-closed private read errors.
- `e2e/shared/schedule-plans-journey.ts` drives the same manager lifecycle in web
  and Electron: create a two-shift draft, regenerate it, publish explicitly,
  reload the operational schedule, reject a conflicting publication, discard
  that draft and reload the frozen evidence in Spanish. It also switches back
  to an administrator to inspect the privacy-minimal audit summaries in EN/ES.
- The web wrapper reconciles plan versions, five immutable events, two exact
  occurrence/shift links, actual scheduled duration, minimal audit and local-only
  sync rows against SQLite. The intentionally rejected publication permits only
  its exact HTTP conflict and associated browser diagnostic; other errors fail.
- Both wrappers preserve screenshots, and axe checks the real draft and persisted
  preview. New tenants enter administrator setup at `/company`; successful plan
  decisions open a persisted preview that must be closed before tab navigation.
- Electron runs the manager lifecycle and administrator audit as separate
  actor-owned fixtures with the default 100-request HTTP cap still enabled.
  Concatenating every setup, role switch and reload rapidly can saturate that cap;
  the split is functional coverage, not an aggregate traffic-budget qualification.
- `global-rate-limit-transport.test.ts` preserves the default cap, IP isolation,
  mutation rejection and `Retry-After`, and checks a decodable tRPC error rather
  than Fastify's incompatible string-valued error. The client transport regression
  verifies a throttle neither retries the request nor expires an active token.
  This does not claim auth-bootstrap recovery during a saturated reload.

Recurring plans do not establish worked hours, payroll approval, legal compliance,
physical macOS compatibility or human usability qualification.

### Consent-bound employee shift exchanges

- `employee-shift-swaps.test.ts` covers exact published-shift versions, requester
  ownership, recipient consent, independent approval, active claims, conflicting
  final decisions, archived or revoked actors, absence and availability admission,
  atomic replacement lineage, replay, writer contention and private evidence.
- `employee-shift-swaps-upgrade.test.ts` and the shared workforce-adoption matrix
  cover fresh and historical plaintext and SQLCipher databases. Adoption creates
  no requests, claims or replacement shifts and remains stable across restarts.
- React tests keep the employee self-service route distinct from manager schedule
  authority, require explicit frozen-pair acknowledgement, reset private state on
  staff handoff and preserve safe EN/ES conflict messages.
- `e2e/shared/shift-swap-journey.ts` executes the same three-actor journey in web
  and Electron. A cashier requests an exact pair, the recipient accepts in Spanish,
  and an independent administrator approves before the requester reloads the final
  version. The web wrapper reconciles both cancelled originals, two replacements,
  actor-attributed immutable events, released claims and three local-only outbox
  rows directly in SQLite. Generic audit and sync evidence contains neither the
  private reason nor schedule notes or the frozen fingerprint.

An exchange is an operational scheduling decision, not proof of employee consent
under local labor law, collective-agreement compliance or payroll treatment.

### Explicit planned-versus-actual reconciliation

- `employee-attendance-reconciliation.test.ts` keeps an ended plan in
  `needs_review` until a manager records an explicit attended or no-show outcome.
  It covers correction-aware variance, exclusive attendance claims, immutable
  private events, frozen plan snapshots, stale versions, early no-show rejection,
  tenant/role boundaries, local-only sync and database integrity triggers.
- `employee-attendance-reconciliation-upgrade.test.ts` and
  `workforce-migration-adoption.test.ts` cover fresh and historical plaintext and
  SQLCipher databases, repeated restart, ciphertext verification and the rule that
  migration never invents a plan-to-clock relation.
- `labor-costing.test.ts` prices only the exact half-open report window, splits
  contract date boundaries in the frozen timezone, handles DST and crossing breaks,
  preserves contract gaps and mixed currencies, rejects overlapping terms, and
  converts unsafe row or aggregate money into explicit unavailable evidence. A
  property test proves adjacent windows partition the same attendance without
  double counting.
- `PlanActualPanel.test.tsx` covers explicit evidence/reason input, no-show without
  an attendance identity, administrator-only regular operational cost, safe-range
  overflow and invalidation of the weekly schedule after a plan becomes immutable.
  `TeamSchedulePage.test.tsx` verifies reconciled shifts expose historical evidence
  without edit or cancel actions.
- `e2e/shared/attendance-reconciliation-journey.ts` drives administrator-created
  employees, hourly terms and plans, employee clock-in/out, an attended decision,
  a previous-week no-show, frozen schedule controls, Spanish reload, generic audit
  privacy and a manager view without compensation. The browser wrapper verifies
  both reconciliations, the closed raw clock, private actor-attributed events,
  contract amount, minimal audit and local-only sync directly in SQLite. The same
  UI journey runs against Electron's sandboxed renderer, in-process Fastify server
  and encrypted database.

The cost projection is deliberately labelled regular operational evidence. It is
not statutory payroll: it does not calculate overtime or holiday premiums,
benefits, taxes, withholding, social-security contributions or legal approval.

### Colombia pre-payroll evidence

- `payroll-profiles.test.ts`, `payroll-periods.test.ts`, `payroll-runs.test.ts`,
  and `payroll-router.test.ts` cover administrator-only tenant/site authority,
  effective profile replacement, non-overlapping half-open periods, one regular
  run, idempotent replay, stale versions, transaction rollback, immutable
  review/approval, manual-only adjustments, and safe transport errors.
- `policy.test.ts` and `calculator.test.ts` freeze the effective 2026 Colombia
  source/rate profile, exercise its transition dates, money rounding,
  contribution brackets, ARL classes, integral salary, withholding, transport,
  explicit blockers, and overflow behavior. These tests validate implemented
  arithmetic; they are not a legal opinion.
- Authority regressions include employees whose profile/contract overlap only
  part of a period, inactive historical workers, exact preparation tokens,
  profile/contract changes between preparation and commit, overlapping
  attendance, two hourly workers loaded from one bounded snapshot, and
  adjustment calculation from the approved frozen contract rather than current
  mutable terms.
- `payroll-storage.test.ts`, migration tracking/parity tests, and the historical
  adoption matrix cover immutable SQLite triggers, foreign keys, fresh and
  partially adopted databases, repeated restarts, plaintext and SQLCipher, and
  the rule that migration never invents a profile, period, run, or result.
- `e2e/shared/payroll-journey.ts` configures Colombia, creates an employee,
  employment terms, payroll profile, period, regular run, and immutable revision
  entirely through the UI. Its Web wrapper verifies exact SQLite totals, generic
  audit privacy, absence from the synchronization outbox, reload, EN/ES, axe,
  screenshots, and clean client diagnostics. The Electron wrapper repeats the
  same journey through the sandboxed renderer and in-process Fastify server.
- `e2e/web/payroll-hourly.spec.ts` freezes a real one-second attendance interval,
  keeps the server-derived hours read-only in the UI, submits the authoritative
  integer second without a decimal-hours round trip, and verifies the frozen
  `ordinaryWorkedSeconds`, gross, and net amounts directly in SQLite.
- Final local qualification after the on-demand workforce splits passed all
  3,333 Web component tests, 151/151 Web E2E journeys, and 24/24 Electron E2E
  journeys. The unchanged bundle budget kept `TeamSchedulePage` at 5.99 KiB
  gzip; strict Lighthouse measured scores of 82 for authenticated boot, 81 for
  dashboard, 75 for sales, and 82 for products. Release-contract tests passed
  112/112, the encrypted upgrade/recovery rehearsal passed, and the production
  dependency graph reported no known vulnerabilities. These numbers are local
  evidence from the candidate host, not cross-platform or production certification.

This evidence qualifies the internal preparation workflow only. Legal review,
PILA, DIAN electronic payroll, a real provider adapter, bank/payment execution,
signed package installation, physical Sequoia/Tahoe coverage, and a supervised
payroll pilot remain external gates.

### Authentication recovery and late-response races

The focused auth suites exercise locked recovery after health, refresh, and
identity-check throttling, service outages, and network loss. Cooldowns require
an explicit retry, identity-owned UI remains absent, and carts retain their
original owner. Deferred-response tests cover renderer refresh, desktop token
verification, and Hub sealed-state writes against clear, replacement login,
and concurrent refresh. A late success or rejection must not install, return,
or remove another operator's authority.

The web and Electron recovery journeys deliberately inject one transport failure
before retrying against the real authority and reloading the restored cart. Web
covers EN/ES and verifies SQLite stock is unchanged; Electron uses the actual
main-process resume path and UI-created products. A separate browser journey
retains the old httpOnly cookie, removes its CSRF peer, chooses explicit re-entry,
and requires safe bootstrap before a fresh login. These injected failures are
not claims of a real rate-limit exhaustion journey: the server transport suite
separately pins the production 100-request default and origin/header policy.
No global console or response exception is added for these scenarios; only the
single injected boundary is accepted by its own journey.

Password-change journeys drive the deferred account dialog, sign in with the new
credential and reload. Electron additionally checks that the real resume bridge
returns no token between revocation and re-entry, and receives a verified token
again after fresh login. Provider tests cover rejected commands, late completion
after another login, sealed-credential cleanup, and storage failures. Real cart
store tests prove its in-memory reset precedes a failed persistence write. Task
measurement tests cover current-owner delivery and suppress anonymous,
replacement-identity and queued-batch samples after revocation. Ordinary logout
tests also hold its response pending and assert that task cleanup is fenced
before unmount, without clearing the bearer required to park server work. Late
refresh responses cannot reinstall credentials during that pending logout.
The HTTP/console
assertions remain strict.

### Empty-installation ownership contract

`installation-setup.test.ts` exercises real tRPC/SQLite validation, explicit
pre-login CSRF, loopback transport, capability rotation, rollback, historical
adoption and competing database connections. The Electron-free IPC suite checks
main-window/frame/origin identity and safe transport failures.

`e2e/web/installation-setup.spec.ts` creates independent empty databases through
a child-owned real Fastify server; browser API requests are forwarded without
fabricating responses. EN/ES journeys create the actual owner from UI, backtrack
between steps, log in, reload and reconcile SQLite. Ordinary web-suite demo
identities are now explicitly seeded by the test harness rather than interactive
runtime boot. The Electron first-use journey uses `emptyInstallation: true`,
not a copied seeded identity. These checks do not replace signed installation,
physical macOS version coverage or an operator acceptance pilot.

### First-owner retail reconciliation

The shared `e2e/shared/first-owner-retail-journey.ts` drives the same unseeded
operator path in web (EN/ES) and Electron: claim ownership, enter synthetic
business details, configure IVA and all four document sequences, import one
product with opening stock, open a drawer, complete a cash sale, reload its
persisted history, close by denomination and reload stock. Every business write
uses the UI and the real tRPC backend; no fixture inserts an owner or sale.

The independent read-only SQLite oracle checks the encrypted desktop database
as well as the isolated web database: COP 11,900 total, COP 1,900 frozen IVA,
COP 6,000 unit cost, four remaining units, one numbering advance and a closed
cash balance of COP 11,900 without a difference. It also checks the ownership
audit and foreign keys. Screenshots cover import, persisted sale and stock.

These are accelerated functional journeys, not default-rate load tests: the
isolated empty server uses the same test-only global HTTP allowance as the
existing web/Electron harnesses. Production throttles and their security tests
are unchanged. The global setup banner describes outstanding requirements;
each operation retains its own authoritative readiness checks.

### Exact inventory carrying values

The carrying-value suites execute real SQLite transactions for fractional
transformations, sale/draft/partial-return/void chains, supplier receipts and
reversals, in-transit repricing, identity substitutions, and count approval.
They distinguish invoice amounts from inventory and commercial cost, preserve
residual cents, and reject changed valuation bases without partial writes.
Storage and upgrade suites cover safe-integer bounds, nullable legacy evidence,
coherent quantity/value pairs, plaintext and encrypted historical databases,
foreign-key preservation, FTS row identifiers, and restored triggers.

`e2e/web/inventory-tracking-value.spec.ts` exercises the actual EN/ES product
editor and inventory read surfaces through UI, tRPC, SQLite and reload. It
proves that opposite per-site balances cannot hide behind a zero global total,
that the operator sees actionable translated conflict copy, and that adopted
lot cents and known zero are not reconstructed from rounded unit costs.
`e2e/web/sync-inventory-policy.spec.ts` verifies that blocked recovery incidents
preserve their evidence and expose only server-authorized actions.

These tests qualify the exercised local flows, not remote multi-master sync,
signed installation, hardware, or regulatory certification. Fresh runs must
identify their candidate; historical successful logs do not validate a later
reconstructed or edited checkout.
