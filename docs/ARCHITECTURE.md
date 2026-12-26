# Puntovivo Architecture

**Language:** English · [Español](es/ARCHITECTURE.md)

Puntovivo is a local-first modular monolith. The browser and Electron renderer
share one React application; Fastify and tRPC own business APIs; SQLite is the
operational authority. In Electron, the Fastify server runs in a
`worker_threads` worker inside the main process, not as a child process
([ADR 0032](architecture/0032-embedded-server-worker-thread.md)).

![Puntovivo architecture](./architecture.svg)

Source diagram: [architecture.mmd](./architecture.mmd).

## Repository map

| Path              | Responsibility                                                                                                              |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `apps/web`        | React application, routes, role/module gates, user workflows, i18n, and browser tests.                                      |
| `apps/desktop`    | Electron lifecycle, sandboxed window, preload bridge, updater, local peripherals, encrypted storage, and backup operations. |
| `packages/server` | Fastify host, tRPC routers, application services, persistence, workers, fiscal, sync, payments, and tests.                  |
| `packages/shared` | Cross-workspace contracts such as roles, money, and approval types.                                                         |
| `e2e`             | Browser and Electron end-to-end journeys.                                                                                   |
| `scripts`         | CI, release, performance, setup, migration, and runtime guards.                                                             |

## Runtime shape

```text
React renderer
  -> tRPC client
    -> Fastify /api/trpc
      -> authenticated tenant/site context
        -> role and site guards
          -> application services
            -> Drizzle + SQLite transaction
              -> audit, journal, and outbox evidence
```

The browser target connects to a standalone Fastify process. The Electron
target runs `@puntovivo/server` in a worker thread of the main process and
serves the same tRPC surface to its renderer over loopback HTTP. Main reaches
the server only through the message contract in
`apps/desktop/src/main/server-host/`, and imports only the light
`@puntovivo/server/desktop-main` entry itself.

## API and application boundaries

- `/api/trpc` is the canonical application API.
- `/api/health` remains a compatibility and operational health endpoint.
- `/api/realtime/*` carries server-sent events over the canonical Bearer
  access session. Browser and local-authority renderers use streaming `fetch`;
  Store Hub clients use a fixed-endpoint main-process relay. The server
  revalidates `sessionVersion` before each heartbeat so logout, device
  revocation, and disabled users or tenants close existing streams.
- Routers validate input, authorize the actor, enforce tenant/site scope, and
  delegate non-trivial rules to application or service modules.
- Server tests call `appRouter.createCaller(...)` against in-memory SQLite;
  they do not allocate HTTP ports.
- Every operation accepting a site identifier validates that the site belongs
  to the active tenant.
- The cashier voice screen reads only `ai.settings.voiceAvailability`, a
  tenant-scoped, `semantic-search`-gated enabled flag. The full
  `ai.settings.get` projection (provider, budget, spend, and quotas) remains
  manager/admin-only; a UI capability check must not widen that contract.

### Companion boundary

`/c` is an installable owner surface, not a smaller copy of the manager
application. Admin, manager, and viewer call one module-gated
`companion.snapshot` procedure. Its tenant-timezone read model contains only
bounded totals, twelve recent anonymous sale references, aggregate attention,
and integrity-verified day-close signer metadata. Cashier is excluded.

Admin and manager additionally read `operations.today` there and act on it:
they decide pending approvals with their staff PIN, and the receivables card
names up to five overdue debtors with phone, overdue amount and days overdue
so they can record an abono or open an operator-edited WhatsApp reminder.
Receivables are tenant-wide because the customer ledger carries no site.
Anonymized customers stay in the totals but never in that list. Viewer never
receives debtor names, phones or balances.

Unauthenticated entry through `/c` returns directly to that surface after
login, without first mounting the dashboard. The return destination accepts
only the exact Companion path and its allowed roles, not arbitrary redirect
URLs. Ordinary logins retain their role/readiness default.

The `companion` SSE collection carries only an invalidation scope and timestamp;
it never carries customer, line, site, or sale totals. The older detailed
`sales` collection remains manager/admin-only for compatibility. A generated
service worker is registered only by the production HTTP(S) Companion route
and precaches an exact content-versioned shell allowlist. `/api/*` is always
network-only. Going offline resets the authenticated snapshot cache, so
reconnect must complete a new read before operational cards reappear.

### Customer Display boundary

`/customer-display` boots as an authority-free local projection; it does not
mount `AuthProvider`, tenant queries or a tRPC provider, is not a second
transaction authority, and does not consume a raw cart or general sales event
feed. Its bootstrap does not install the Web Vitals reporter, so even
best-effort RUM cannot create an application-API request from the public
renderer. The checkout renderer publishes a versioned envelope through
`BroadcastChannel`, with scoped `localStorage` as reload and browser-window
fallback. A random UUID capability pairs active checkout publishers for one
tenant/site; only that opaque pairing value enters the display URL. Logout
deletes both the capability and every projection. The display sanitizes the
envelope again and fails closed on a pairing/scope mismatch, malformed input,
clock skew, staleness, or offline state.

The customer-visible sale content is an allowlist: product display name, unit
label, quantity, unit price, discount, line total, and sale totals, plus the
store's transfer destination label, account and QR payload with the amount
while the cashier charges by transfer. That block is the store's receiving
account, never customer payment data, and it leaves the envelope when the
transfer state closes. Its scope envelope necessarily carries opaque tenant,
site, and cash-session identifiers,
but product, unit, customer, employee, payment, prescription, note, stock,
serial, SKU, tax, and other business identifiers are not part of the displayed
sale contract. Register discovery reads only fresh locally published envelopes
with the exact pairing capability; there is no Customer Display server
procedure, access token, employee identity, cash balance, denomination, shift,
or template configuration in the auxiliary renderer.

In Electron, main owns one reusable Customer Display `BrowserWindow`; repeated
open requests focus that window rather than creating another renderer, while
concurrent requests for the same pairing share one in-flight load and a
different concurrent pairing fails explicitly. The opening IPC first derives
the tenant from the verified main-process session; an absent or stale session
cannot reach pairing validation or window creation and crosses preload through
the bounded `SESSION_NOT_REGISTERED` envelope. Opening does not report success
until `loadURL` succeeds; a failed load rejects every waiter, destroys the
partial window, and returns a bounded UI error. The window uses the normal
sandbox and context isolation plus a dedicated zero-capability preload: it
exposes no Electron, session, runtime, Hub, backup, filesystem, updater,
printing, database, synchronization, or device bridge. Browser launch creates
an empty named context, severs `opener` before application code loads, then
navigates it; a retained handle provides real reuse without Chromium's
`noopener` false-null/duplicate-window behavior. Closing the display affects
only that auxiliary window; when the owning POS window actually closes, main
also destroys the display so an ownerless projection cannot keep the process
alive. Close-to-tray only hides the POS and therefore preserves the active
display.

## Persistence invariants

- Drizzle migrations are the only schema-change path. They are generated only
  with `db:generate`, and `meta/` keeps one canonical `latest_snapshot.json`
  ([ADR-0041](./architecture/0041-single-canonical-drizzle-snapshot.md)).
- Every business query is tenant scoped. Site-owned workflows add site scope.
- Money is stored and validated under the shared rounding contract.
- Sale completion requires an active cash session for tenant, site, and
  cashier.
- A mid-day register handoff closes and opens drawers only through the cash
  session use-cases, in their transactions; see
  [ADR-0036](architecture/0036-mid-day-register-handoff.md).
- Versioned mutable resources use compare-and-swap updates and report conflicts
  rather than silently overwriting concurrent edits.
- AI payment tie-breaks create durable, tenant-scoped review proposals, never
  settlements. An admin decision revalidates the selected provider statement
  and outbox row before an atomic status change and audit; see
  [ADR-0031](architecture/0031-human-review-of-ai-payment-proposals.md).
- Payment, hardware, and sync effects use dedicated durable outboxes. A
  fiscal-enabled completed sale first records a frozen emission intent in the
  sale transaction; the fiscal worker materializes that intent into the fiscal
  document and provider outbox atomically before delivery.
- A transfer charged through a live, configured wallet rail is a
  `payment_outbox` charge row in `submitting`. The register polls the adapter's
  status (a local till has no public webhook URL) and the sale links the
  approved row to the transfer tender that carries its provider reference.
- Generic outbox acknowledgment requires tenant, row, processing status and the
  current claim token. Final fiscal/delivery evidence and acknowledgment share
  one synchronous immediate transaction; superseded responses report lost
  ownership without modifying the winner. Remote effects remain at-least-once.
  Optional fiscal accepted-event and health metadata use best-effort savepoints.
  A waiting queue row dated by a local clock that later moved back waits its own
  delay again, counted from the corrected time. A Colombian document dated ahead
  of the local clock takes a new date only if it was never submitted and a DIAN
  measurement from the last minute confirms the clock; otherwise it keeps its
  date and waits. That wait ends at that date at the latest, unless a stored
  measurement blocks the clock: then it lasts until the block clears, which
  after an excessive skew takes a new measurement. A document whose numbering
  range starts after the corrected date waits for that start instead.
- Purchase and inventory-order stock mutations finish their tenant/site-scoped
  business rows, audit evidence, sync outbox rows, canonical replay result, and
  idempotency success in one `BEGIN IMMEDIATE` transaction. A crash or replay
  cannot commit stock without its authoritative synchronization evidence.
- Sale creation, draft completion, and normalized returns finish their domain
  rows, audit evidence, sync outbox rows, canonical replay reference, and
  idempotency success in the same `BEGIN IMMEDIATE` transaction. Fiscal-enabled
  completed sales also freeze their buyer, line, tax, locale, configuration,
  and numbering-resolution inputs into `fiscal_emission_intents` in that same
  transaction. Post-commit worker wake-up, provider delivery, realtime
  broadcast, and journal summaries remain explicit best-effort effects rather
  than part of the money and stock commit; an interrupted wake-up cannot erase
  the durable fiscal obligation.
- Inventory movements carry an explicit nullable site foreign key. Current
  writers always provide the authoritative site; migration backfills only
  provable sale, purchase, return, and initial-inventory relationships, leaving
  genuinely ambiguous historical adjustments or transfers unattributed.
- A blind physical count is a site-owned session with immutable exact signed
  book-balance, balance-revision, base-unit, and cost snapshots. Counting reads
  redact those fields until submission. Every live balance writer advances a
  business revision independently from sync transport metadata. Approval runs
  under a reserved SQLite writer, rejects quantity, revision, base-unit, or
  tracking-policy drift instead of rebasing, and commits physical-count
  evidence, discrepancy movements, balance changes, audit, sync intent, and the
  command result atomically. Aggregate counts cannot mutate lot or serial
  identity. Identity-aware lines freeze a tracking mode and normalized
  tenant/site/product-owned identity snapshots. Lot/serial custody revisions
  are trigger-owned and independent of sync acknowledgements; full-set comparison
  rejects substitutions and ABA before any writes. Missing serials preserve their
  former in-stock/returned state; rediscovered zero-stock lots require quarantine,
  while recall/expiry/quarantine survive all adjustments. Counts never manufacture
  receiving provenance. Serial observations are blind: unscanned expected codes
  are absent from the response. The entire count is bounded to 10,000 identities;
  excess fails closed rather than truncating. Session, line and identity sync
  records remain local-only, including adopted historical pending records, until
  an aggregate-aware transport exists.
- Replenishment is a read projection, not an automatic stock writer. It compares
  minimum stock with available site stock plus still-unreceived quantities from
  draft, submitted, or partially received orders. An accepted suggestion creates
  only a purchase-order draft; explicit submission precedes the existing receipt
  transaction, and abandoning the draft has no stock or supplier-account effect.
- Lot-tracked purchase and order receipts require concrete batch rows whose base
  quantities reconcile exactly to the received line. Supplier returns and
  purchase voids debit only that frozen provenance and reject a current lot
  whose number, expiry, or unit cost no longer matches the receipt snapshot.
  Purchase detail distinguishes the unreturned receipt entitlement from what
  is physically returnable now: site balance for ordinary stock, exact sourced
  identities for serials, and still-present frozen batches whose current site,
  product, number, expiry, and cost still match the receipt. The UI offers only
  that projection, while the write transaction independently revalidates it
  under concurrency.
  Transfers freeze the exact source batch, status, expiry, cost, destination
  layer, and discrepancy so a move or reversal cannot substitute a different
  lot or reactivate non-vendable stock.
- Inventory transformation recipes describe global or site-owned expected
  inputs and weighted outputs. An execution freezes actual quantities, exact
  input-lot number/expiry/status, output identities, waste, cost allocation,
  both product cost bases before/after posting, actor, movements, audit, sync,
  and replay evidence in one write transaction. Non-lot inputs use the same
  `initialCost` basis consumed by inventory valuation; outputs update that
  basis and the distinct catalog `cost` atomically. Waste is evidence about
  already-consumed input, not another debit. Void succeeds only while every
  frozen input identity, output balance revision, both product costs plus their
  sync revision, and output lot remain untouched.
- The operation journal and audit log preserve who changed sensitive state and
  which effects committed.
- Signed day-close evidence and fiscal snapshots are immutable.
- Completed sales freeze customer, site, cashier, product-name, product-SKU,
  company identity/contact, customer tax-ID, ordinary receipt template layout,
  logo source, and receipt locale. Separate version markers distinguish
  deliberately empty sale-time identity or presentation fields from
  pre-migration rows, which retain current-row compatibility fallback. A sale
  completed without an active template remains on the legacy renderer even if
  a template is configured later.

## Reporting calendar boundary

Dashboard today, its thirty-calendar-day revenue series, and its seven-day top
products use the timezone resolved by `services/tenant-locale.ts`: explicit
tenant override, country default, then the existing unconfigured fallback.
`services/reports/day-window.ts` converts each calendar date into a half-open
UTC interval, including DST days and skipped local midnights. Reporting never
adds a fixed 24 hours to advance a local day or rewrites stored timestamps.

Completed sales are attributed by `checkoutCompletedAt`, with `createdAt` only
for historical rows without completion telemetry. Returns subtract immutable
amounts on their own booking day, not the original sale day. Today's money and
order count are the same aggregate as the final chart bucket. Fully returned
orders remain excluded from throughput while both dated money events remain
visible. Top products retain their positive-net-quantity policy and exclude
both sale and return events outside the same bounded local reporting window.

Calendar labels remain date-only values in the UI. A successful locale-setting
change invalidates the dashboard aggregate as well as locale formatting; a
cached old timezone must not survive a settings round trip. Locale writes reject
unsupported named time zones and fixed numeric offsets. A legacy invalid override
fails the dashboard closed with `TENANT_TIMEZONE_INVALID` and localized repair
instructions; it never silently substitutes another calendar. Administrators can
correct the override or clear it to restore country-default inheritance.

## Local storage and recovery

Packaged Electron databases use SQLCipher. The database key is obtained through
Electron secure storage and never crosses into the renderer. Node and Electron
share the target platform's bundled better-sqlite3 v13 Node-API binary. Runtime
preflights execute a SQLCipher probe under Node or Electron, and desktop
packaging prunes every non-target native binary before signing. Forge and
electron-builder do not recompile these portable addons; the runtime probe, not
an ABI-specific rebuild, qualifies them. Production main/preload builds execute
the public Forge Vite plugin hooks from the same configuration as development,
without invoking Forge packaging or publication.

Backups are encrypted bundles with integrity inspection. Creation checkpoints
the WAL first, derives passphrase keys asynchronously through a bounded scrypt
queue, and streams the database into a same-directory atomic ZIP. Restore
validates the bounded central directory and local records before extracting
known regular-file entries into private temporary files; duplicate, unknown,
traversal, symlink, overlapping, truncated, oversized, or integrity-mismatched
content fails closed before publication. The v2 bundle names, key derivation,
hashes, MAC, and legacy deflate readability remain stable. Scheduled snapshots,
restore drills, backup-protection status, and S3-compatible cloud-vault upload
all remain main-process capabilities.

## Vertical profiles, quantity, and GS1 boundary

Hardware and butchery are operating profiles over the shared retail kernel,
not separate product/catalog databases. Applying either profile records the
tenant business type and changes only its server-owned surface-module patch.
It never creates or rewrites products, categories, units, stock, lots, serials,
AI settings, or integrations.

Create-product templates are explicit unsaved form operations available only
for the selected profile. They resolve an active existing unit with the required
physical dimension; a weighted template also requires its positive canonical
mass factor. They configure length/serial/lot or weighted/packaged-cut fields,
preserve the current price grid with safe Tier 2/Tier 3 fallback, and leave the
form untouched if the unit is absent or incompatible. A cut template does not
itself consume stock or create transformation evidence. Managers configure and
execute those inputs, outputs, yield, waste, remnants, and distributed costs in
the separate Inventory transformation surface defined by
[ADR-0018](./architecture/0018-lot-procurement-and-transformations.md).

The shared `0.001` constant is the smallest increment exposed by current
product, alternate-unit, sale-cart, purchase, and order controls. It is not a
server-wide lower bound: existing valid positive fraction policies remain
readable and enforceable. Quantity normalization stays independent from the
two-decimal monetary rounding contract.

For a 13-digit 2x barcode, product lookup reads the active keyboard-wedge
scanner under the authenticated tenant and active site. Its optional 20–29
prefix map determines weight, price, or ordinary-EAN behavior. The client sends
only the raw barcode, so it cannot override site semantics. Missing maps retain
the historical even-weight/odd-price layout; malformed active maps fail closed
to ordinary EAN lookup, while absence of an active site disables embedded
interpretation entirely. A weight payload requires an explicit mass base unit
and is converted from kilograms through that unit's gram reference factor before
the product fraction policy runs; unclassified, non-mass, or packaging-only
matches fail closed. Consecutive weight packages add their measured quantities.
A price payload is one whole-package unit price interpreted through the tenant's
normal tax/pricing mode: equal prices may share a line, different prices keep
independent identities through suspend/resume, and neither customer-tier
repricing nor the exact `sale_price_override` approval is bypassed. A cashier
must consume a manager grant bound to the complete financial snapshot;
manager/admin roles and manager-authored accepted quotations retain their
existing authority. Before the drawer exposes that action, the authenticated
checkout preflight rereads the tenant-owned unit catalog or the draft's frozen
price snapshots. This read-side hint closes stale renderer metadata but never
replaces the independent completion check. Non-2x lookups avoid the peripheral
read. Country scheme names currently share the generic five-digit SKU/five-digit
payload layout and do not certify any physical scale or national label
convention.

[ADR-0017](./architecture/0017-vertical-profiles-site-gs1.md) owns these
profile, template, precision, and scanner-authority decisions.

## Restaurant service boundary

A restaurant check is a sale draft with a normalized operational graph, not a
second order or pricing authority. One physical table owns at most one open
service; that visit may expose multiple independent checks plus service-scoped
diners and check-scoped courses, submitted rounds, lines, and frozen structured
modifiers. `sales` and `sale_items` continue to own money, tax, stock, payment,
cash-session, receipt, return, and fiscal behavior.

`restaurantServices.openCheck` writes the sale and complete restaurant graph in
the same `BEGIN IMMEDIATE` transaction as stock, audit, sync intent, canonical
replay state, and idempotency completion. Capacity is a ceiling, the first
check establishes guest count, and later checks must match it. Completion or
discard closes the associated check; the service closes only after its final
open check. Table movement and check split preserve sale/check coherence and
serialize their authorization reads with their writes. A whole, unshared
service can move to an empty active table while retaining its diners. A
normalized split stays at its current table; the system rejects implicit party
splitting or merging rather than copying a service-level guest count onto two
visits. The split transaction also repartitions header discount, tip and
service charge, rebuilds provisional tenders, and rejects indivisible loyalty
or store-credit state. A normalized check cannot detach into a free-text label.
Settlement verifies that every frozen sale item has exactly one operational
check line before the financial transition can commit.

The table-state read batches each graph layer under tenant/site scope and
returns every open check. Voice Ordering and the traditional POS require that
authoritative state before opening another check and fail closed while it is
unavailable. Table-catalog search is a literal server-side filter applied
before stable pagination; the administrative floor map reads the separate,
bounded floor summary (state, seated time, amount, party, checks, unsent round,
bill request and today's next reservation) for the complete active catalog. Creation or reactivation beyond 500 active
tables per site is rejected rather than truncating an operational view. Legacy
create-then-suspend clients and migration `0058` normalize
only facts that can be proven from table-backed rows still in draft state,
including a draft currently resumed by an operator; they do not invent diners,
courses, rounds, or completed history. Migration `0059` allows an
honest cash-session-less historical draft to be cancelled without weakening
the session requirement for completed or voided sales. The suspended-sales
panel pages through the complete recoverable result set and scopes it by both
cash-session and physical-table site. An explicit site lets a cashier take over
an open normalized check there; generic retail drafts remain owner-only. Draft
transitions derive inventory provenance only from durable session, table, and
service anchors, and a stock-managed draft with no verifiable site fails closed
instead of crediting the operator's currently selected site.

Fresh retail drafts and resumed restaurant checks record the authenticated
actor and registered terminal in nullable `sales.resumed_by` and
`sales.resumed_device_id`. Suspend, complete, and discard enforce the actor
claim unless a manager or administrator uses the audited override. A graceful
logout invalidates all actor sessions and parks every actor claim; a staff
switch affects only the current terminal and parks only that device's claims.
Draft update, audit, sync intent, and authentication mutation share one
`BEGIN IMMEDIATE` transaction. Each device also records its active user and a
monotonic identity generation. Critical sale transactions revalidate that
generation and the JWT session version as their final in-transaction write, so
a concurrent switch or logout either parks a command that committed first or
forces a stale command to roll back. No client-supplied draft-id list crosses
the renderer or Store Hub boundary. Ordinary renderer restarts retain the
owner-keyed workspace. If local storage disappears or authentication expires,
the actor's active server claim remains visible as an explicit recovery item
and can be rebound to the registered terminal. Failed remote logout preserves
that local workspace and the Store Hub sealed credential. Recovery is never a
global process-start sweep that could interrupt another terminal.

Recovering a server draft always fetches its current snapshot, even when this
terminal already owns the claim. The server makes an unchanged claim a semantic
no-op for audit and sync effects. The renderer preserves the workspace ID but
replaces its frozen lines, customer and price tier, clearing stale selection
and undo history. Ownership alone never proves freshness after another
terminal splits or reassigns a restaurant check.

Ordinary device registration is idempotent only while the registered terminal
still belongs to the same active actor. A stale but otherwise valid token
cannot reclaim a terminal after a staff switch. Deliberate identity handoff
uses the switch transaction, which parks the prior device claims before it
advances the device generation. Logout and password rotation clear every
active device binding for the revoked actor and advance each generation; the
next login must explicitly register the terminal again.

Module deactivation and preset application refuse to hide any open restaurant
service or table-linked draft while holding the same immediate writer used for
the settings update. Legacy sales routes also reject every new physical-table
assignment inside their sale transaction while `dine-in` is disabled. Mobile
Waiter requires both its surface module and
`dine-in`; Voice Ordering similarly requires POS Touch plus `dine-in`. After a
resume commit, the renderer compensates failed local hydration by restoring the
original suspension; if restoration also fails, it explicitly warns against
recreating the sale.

KDS submission now joins the sale writer: frozen preparation, dispatch decisions,
ordered events and the durable invalidation outbox commit together. Configurable
site stations and product/category routing apply only to future submissions.
Splits, moves and voids update operational state without rewriting or duplicating
food already sent. Observed-version CAS protects kitchen transitions; recall and
resend retain ticket identity. [ADR-0021](./architecture/0021-durable-kitchen-preparation.md)
defines the bounded read, legacy adoption and at-least-once notification contracts.
Managers configure a versioned, site-local modifier catalog in the UI. Cashier
surcharges require an exact active catalog reference validated inside the sale
transaction; free-form zero-price instructions remain available, while custom
charges and restricted add-ons require a manager or administrator. Catalog edits
and archival never rewrite accepted orders. Options are grouped per dish
(preparation, without, extras). Maximums are enforced inside the same
transaction; minimums bind once an order sends the groups it showed (ADR-0020).

## Reservation and external fulfillment boundary

Reservations and delivery logistics are operational aggregates, not alternate
sale systems. Arrival holds a table without creating a sale; seating binds an
explicit reservation version inside the first real check transaction. Delivery
uses a strict versioned lifecycle and never silently charges or refunds a sale.
[ADR-0022](./architecture/0022-reservation-fulfillment-boundary.md) defines these boundaries.

The signed external inbox authenticates source intent and durably deduplicates
events/nonces. An explicit local-price review then accepts the request through
the original parked-sale kernel. Source cancellation requests block checkout and
fulfillment but require an operator's ordinary discard/return path to reverse
commercial effects. Credential management and inbox projections are tenant/site-
scoped; the graphs remain local-only. [ADR-0023](./architecture/0023-signed-external-order-inbox.md)
defines the signature, sealed-key, replay and commercial authority contracts.

## Product search boundary

Interactive literal search resolves indexed exact SKU/barcode lanes first,
then a tenant-scoped FTS5/BM25 shortlist, and uses a bounded `LIKE` scan only
as a compatibility fallback for text that the tokenizer cannot represent.

FTS ranking uses a materialized, indexed tenant-scope probe of at most 65
rowids in the same SQL snapshot as the candidate query. Up to 64 matches,
the complete scoped set is ranked with text-only BM25; this avoids computing
statistics for the zero-weight tenant phrase. Broader sets retain the full
scoped MATCH and are never truncated before ranking or business filters.
Both paths check authoritative product ownership, pharmacy membership when
requested, and stored index identity. A corrupt shortlisted identity triggers
the full guarded query, rather than dropping a row and losing recall. The
strategy never branches on global tenant cardinality or caches a result verdict.
The bounded shortlist projection reuses at most 32 prepared Drizzle filter
shapes per database, rebinding tenant, ids and filters on every read. It does
not cache product data and revalidates current ownership and eligibility.

Semantic search is a hybrid reranker rather than a second catalog scan. It
unions exact matches with a high-recall OR-token FTS shortlist, falls back to
substring candidates only when FTS returns none, and enforces a hard ceiling
of 200 candidate ids. Only those tenant-owned rows whose stored vector uses
the active embedding model are decoded and cosine-scored in JavaScript. Thus
request memory and CPU are bounded independently of catalog size. Invoice and
voice matching retain an explicit all-tenant embedding loader because they are
separate batch workflows; interactive routes must never call that loader.

New vectors use the portable, versioned `PVEC` float32 BLOB; legacy JSON rows
remain readable until explicit catalog regeneration replaces them. This avoids
another native extension while reducing the retained 200-vector pool's storage
and decode cost. The current Ollama default is the corpus-selected 768-dimension
`embeddinggemma`; OpenAI retains `text-embedding-3-small`. Equal dimensions do
not imply compatible embedding spaces, so model changes require regeneration.
[ADR-0011](./architecture/0011-product-search-vectors.md) owns the codec,
benchmark, market comparison, and extension-adoption trigger.

## AI analytics privacy boundary

The co-pilot loads a tenant-scoped, time-bounded sales snapshot before its first
model request. Its provider-only in-memory database replaces customer names,
cashier names and cashier IDs with request-local opaque labels **before** SQL
can compute aliases, substrings, encodings or aggregates. All tool steps use the
same snapshot; it closes on success and failure. Joins additionally constrain
the ownership of customers, users, sites, cash sessions and products.

The analytics body site, when present, defines the filtered snapshot and the
site charged by the Co-pilot quota; the selected UI site is only a prompt focus.
An omitted or null body site retains tenant-wide analytics. Those requests
check the quota of every tenant site the snapshot can read and record one
site-less audit row, so their cost is not duplicated across sites. A tenant-wide
successful row stores its call-time site list and counts once in each listed
site's monthly Co-pilot usage projection, without retroactively charging sites
created later in the month. Successful site-less rows written before that list
existed have unknown scope and conservatively count against every site.
The web conversation explicitly selects all sites or the current site,
clears earlier evidence when that selection changes, and discards responses
that finish after the user or site context has changed.

The same dictionary protects matching whole values in every user and assistant
message and in the snapshot's operational labels. This is not a general PII
detector or anonymization. The dictionary covers only identities present in the
selected analytics window/site; arbitrary text, partial names, embedded values,
audio and documents are not universally redacted. Other AI workflows have their
own egress paths. The legacy `privacy.piiRedaction` capability is therefore
reported as `false`, including when reading a stored historical `true` value.

Pseudonyms preserve exact name-value grouping (including homonyms), cashier-ID
grouping, anonymous customer NULLs and monetary values. They do not preserve
alphabetical ordering, partial-name searches or case-normalized name grouping.
Their namespace changes for each invocation: an old label must never silently
identify another person. The prompt asks for a restated name or aggregate
criteria when a conversation refers to old labels; this instruction is not a
deterministic semantic guarantee. Authorized local read-only SQL retains its
identity-bearing contract and is not used as the model tool.

The system prompt remains static for provider caching. Snapshot contents and
identity maps are not persisted to the AI audit log. Provider-boundary tests use
the real AI SDK with an in-process fake model and inspect every serialized model
call, including the calls following tool results and tool errors. These tests
are not a live-provider certification.

AI provider, SDK, and analytics SQLite exceptions are untrusted diagnostics:
client-facing tRPC errors expose a fixed fallback and stable error code, never
the raw exception message or a `cause` detail. Invoice OCR and voice
transcription parse failures keep their distinct code from transport failures.
The tenant audit records the code and call metadata, not exception text; only
locally constructed domain errors may cross the Co-pilot boundary unchanged.
Server logs carry only `summarizeProviderError` output (error class name,
HTTP status, transport code; the AI SDK retry wrapper is unwrapped to its last
provider answer) plus tenant, feature, provider, model and error code, never
the raw error object. This contract limits secondary leakage through the
browser response, centralized error tracing and server logs.

Every Co-pilot response requires at least one successful read-only SQL query
against a provider-safe snapshot table. The model-facing tool rejects
constant-only and CTE queries; authorized local SQL retains its separate WITH
contract. Up to five model SQL attempts are allowed, and every successful
result is returned in order rather than hiding earlier queries. Neither mode
displays model-authored prose. Guided mode adds only localized, deterministic
review guidance; verified-results mode shows queries and rows without that
guide. The provider's actual token usage is audited even when a response fails
the SQL requirement. These checks establish a minimum source boundary, **not**
semantic correctness: a SELECT can still produce a constant despite reading a
table, choose the wrong metric, or omit relevant records. Operators must
inspect SQL scope and columns before acting on any figure.

Generic AI completions, Co-pilot chat, voice transcription, legacy vision
invoice extraction, and Textract-backed invoice extraction admit one in-flight
provider attempt per tenant through a shared, durable, local-calendar-month
SQLite reservation acquired under `BEGIN IMMEDIATE`. Co-pilot checks every
authorized snapshot site's remaining monthly quota inside that same write
transaction, immediately before provider dispatch. Textract extraction also
rechecks the active site's invoice quota and tenant ownership under the writer
lock; earlier router checks provide only fast rejection. Upload, extraction,
and confirmation require the same active site. A second request while a call
is in flight receives `AI_BUDGET_BUSY` (retry shortly) before any quota is evaluated, because the
in-flight call may still consume the last slot; `AI_BUDGET_EXCEEDED` means the
limit was reached or an unknown-cost liability is held. Successful estimated
cost and reservation release commit with one audit row. A failure records one audit row
classified by what it proves:

- a definitive provider rejection (HTTP 400/401/403/404/422/429) or a
  connection that was never established (refused, DNS failure, connect
  timeout, TLS handshake rejection) is `not_incurred` and releases the hold;
- an Ollama model refused as cloud, or not verified as local before dispatch, sends nothing: it is
  `not_incurred` and holds no budget;
- any other Ollama model-call failure is `local_zero` and releases the hold;
- every other remote failure (5xx, a reset after the request was sent, our
  60 s deadline, an unpriceable or malformed result) is `unknown` and retains
  a month-scoped liability hold.

Client cancellation only cancels work that has not been dispatched. The
Co-pilot chat, connection-test, voice-transcription, legacy vision-invoice,
and Textract invoice procedures pass tRPC's request signal (aborted when the
HTTP response closes before the procedure answers; direct callers may omit it)
to the service as an admission check; it stops the request before
admission, without an audit row or hold, but never reaches a dispatched
provider call, which runs to its bounded deadline and settles its known cost
rather than turning into an unknown liability. The SDK's implicit
retries are disabled on these paths. Voice transcription prices the returned
audio duration; a missing duration or pricing row is not treated as a free
transcript. Audio sent without a transcript coming back
(`NoTranscriptGeneratedError`, e.g. silence) was still processed and billed
per audio minute: it settles `estimated` at the audio duration the provider
reported before the SDK rejected the empty text, never as an unknown
liability; when no duration was reported it is held as unknown. Co-pilot also records priced provider
usage when it rejects an answer without validated SQL, preserves the
call-time analytics site scope in its audit, and treats a definitive provider
rejection as not incurred only when no earlier tool-loop step had returned. This is a conservative **local
admission control**, not an exact USD invoice cap: a single call can exceed
the remaining budget, and other AI entry points adopt the reservation path
separately. Unknown liabilities are never automatically declared free: an
administrator books the provider-billed amount with
`ai.reconcileBudgetHold({ costUsd, note })` (AI settings card), which marks
the month's unknown rows `estimated`, releases the hold and writes an
`ai.budget_hold.reconciled` row to the tenant audit chain. A live in-flight
admission is never released. A `pending` admission older than 10 minutes
(every dispatch is bounded at 60 s) was orphaned by a crash or restart; the
next admission or reconciliation converts it into a visible `unknown`
liability with a `budgetHoldRecovery` audit row instead of leaving it
"in progress" forever. Preparation-hook failures occur before dispatch and
are sanitized without creating a call or liability. Malformed remote token
counters are not usable pricing evidence: valid counters remain auditable,
invalid counters store zero only alongside an unknown cost and retained hold.
A reservation remains in its original month across restart and rollover;
admitting a later month is not a reconciliation or proof that the earlier
provider call was free. Legacy vision invoice extraction settles token-priced usage like the
completion pipeline, and a local Ollama vision call settles `local_zero` and
releases its hold. Textract prices returned `DocumentMetadata.Pages` against an
operator-configured USD-per-page estimate for the exact AWS region; missing
price configuration blocks dispatch, and the estimate is not an AWS billing
statement or a guaranteed cap across pricing tiers. AWS answers that prove
no page was processed (throttling, access denied, unsupported document,
invalid parameter and other 4xx client faults, or credentials that fail
before any request is sent) release the hold; missing page
metadata after dispatch keeps an unknown liability. The Textract client
makes a single attempt. Month boundaries use the server's local calendar,
like the quota and spend reports; per-tenant time zones are a follow-up.

The synchronous Textract path preserves one-page PDF support, but parses PDF
bytes locally before regional-price lookup, budget reservation, and provider
dispatch. A ten-second preflight must find exactly one retrievable page;
malformed, unreadable, or multi-page PDFs fail without a cost reservation or
unknown-liability audit. This guard is not a promise that Textract accepts
every syntactically valid PDF or that a provider-side failure is free after
dispatch. JPEG and PNG do not load the PDF parser.

The Electron main bundle must ship PDF.js's matching `pdf.worker.mjs` next to
its generated PDF chunk; `build:main` parses a one-page fixture from the
generated bundle so a missing worker fails CI and packaging before release.

Invoice OCR confirmation accepts only a successful extraction audit linked to
the same tenant, active site, upload and upload payload hash. One
`BEGIN IMMEDIATE` transaction allocates the purchase number, creates the draft
and items, enqueues its sync intent, and appends the confirmation audit. A
tenant-scoped unique extraction claim and reviewed-input hash make an identical
retry return the original draft without new side effects; a changed review
conflicts. A committed retry remains available after extraction-audit metadata
retention or feature disablement, while an uncommitted confirmation fails closed
if its provenance is missing. The persisted draft uses net line costs, and
confirmation rejects a mismatch between those costs, reviewed subtotal, tax,
and invoice total. Every line must carry the operator's explicit acknowledgment
that its editable unit cost is net of tax. The UI mirrors the writer's rounded
net-line subtotal and subtotal-plus-IVA checks, allows OCR totals to be
corrected, and blocks confirmation until every line has been reviewed. The
confirmation audit records that net costs were checked; it does not claim OCR
can determine the tax basis. Textract does not indicate whether a line's unit
price includes tax; a tax-inclusive OCR proposal remains blocked until the
operator corrects its net unit cost and reconciles the invoice totals. Do not
weaken reconciliation to make that invoice pass implicitly.

## Price-tier boundary

Products expose a three-price grid for their base unit. Each alternate unit
assignment carries its own `price`, `price2`, and `price3`; an unset alternate
tier is stored as zero and resolves to that assignment's Tier 1 price rather
than to the product's base-unit price. The shared price-tier contract is used
by browser and server code so fallback behavior cannot diverge by surface.

Customer selection and price application are deliberately separate actions.
Selecting a customer validates identity and availability but never rewrites an
open cart or quotation. The operator must explicitly apply Tier 1, 2, or 3 in
Sales, POS Touch, or the quotation editor. Sale completion resolves the final
customer once under tenant scope, then reuses that canonical result for credit,
loyalty, persistence, and audit behavior. Modern sales clients also send the
ticket's explicit tier; the server freezes it on the sale header and uses that
snapshot as the price-override reference. Legacy clients that omit the field
retain their prior behavior by inheriting the resolved customer's default.
The global sales omnibox applies the active workspace tier through the same cart
pipeline even when the Sales page is not mounted. A GS1 package price is marked
as an explicit frozen override, so a coincidental match with a catalog tier
cannot silently reprice it.

Every completed sale item freezes the three catalog prices that were available
for its selected unit. Drafts also freeze the selected header tier; suspend and
resume preserve it, and completion rejects a stale client tier rather than
silently reclassifying prices. Override evaluation uses that frozen tier and
grid, so changing a draft's customer cannot erase a real override or manufacture
one from later catalog edits. Migration `0049` backfills open legacy drafts from
their tenant-owned attached customer while leaving settled history at the
conservative retail default. Quotations store the explicitly selected tier as
document metadata alongside their frozen line prices.

## Promotions and customer-value tenders

Promotions are server-owned pricing rules, not renderer calculations. A modern
checkout requests an authoritative quote and sends its fingerprint and total
back with the sale command. Completion re-resolves the same tenant, site,
customer, catalog, quantity, time-window, and lot facts inside the write
boundary; any drift rejects the checkout instead of silently changing its
price. Legacy clients that never request a quote keep their previous
unpromoted total, and accepted quotations preserve their already frozen terms.

Manual discounts remain the loss-prevention input. Active promotions apply to
the remaining line value in deterministic priority/specificity order, and each
applied rule is frozen separately from the effective compatibility discount.
Expiry suggestions have no pricing effect until a manager explicitly converts
one; the resulting rule applies only when FEFO can satisfy the whole line from
its still-sellable source lot. Pharmacy profiles reject that conversion.

Loyalty and store credit are first-class internal payment methods. The server
prices whole loyalty points from enabled tenant settings, reads balances under
tenant scope, and writes the sale payment, source-linked ledger movement,
materialized balance, sync intent, and command completion in one immediate
transaction. Returns restore the exact consumed source and remove earned points
proportionally; voids do the same exactly once. A legitimate return may expose
already-spent loyalty debt, but a later redemption or negative adjustment
cannot deepen it. Accounting exports and day close classify both tenders as
customer liabilities rather than external cash.

A resolved transfer difference never rewrites the sale in the accounting
export: an accepted shortfall or a kept surplus is a separate voucher dated by
its resolution, so resolving it later never changes a filed period. A later void
reverses the shortfall on the void date, and the invoice file always keeps the
invoice value. When audit retention has erased a resolution, its amount is gone:
the export names the affected sales instead of omitting the difference silently.

Partial refunds apportion each new amount against the remaining capacity of
the original tenders, using exact integer-cent cumulative boundaries. They
never recompute or decrease a previously persisted refund allocation. Each
step conserves its refund amount, respects the remaining source balance and
eventually restores the entire original tender mix, including legacy cent
remainders. Replaying a return command cannot restore money or stock twice.

Draft checkout resolves product names and SKUs once for both the completed
sale-item snapshot and its fiscal intent. Catalog edits after completion do
not change either snapshot or the identity used by subsequent returns.
This does not fill unknown descriptions on historical completed sales.
[ADR-0016](./architecture/0016-server-authoritative-promotions-and-customer-value.md)
owns the complete boundary.

## Quotation conversion and supplier-payable boundary

An accepted quotation becomes a sale only through `sales.create`. The renderer
may hydrate a dedicated POS workspace, but it cannot alter the quoted customer,
site, price tier, quantities, unit snapshots, prices, discounts, currency, or
tax components. Required serial identities remain a fulfillment input. The
server re-reads and verifies every frozen term inside the same
`BEGIN IMMEDIATE` transaction that completes the sale, then advances the quote
to `converted` and inserts the unique immutable `quotation_sale_links` row.
Manual conversion without a sale is not a supported transition. Historical
lines whose base unit could not be proven during migration remain readable but
fail closed at conversion.

The renderer mirrors that boundary in the cart store rather than relying only
on disabled controls: generic updates, undo, repricing, scanners, quick-create,
and the global sales omnibox cannot mutate resumed or quotation-backed
workspaces. Accepted quotations expose one narrow mutation for physical serial
selection. A quick-created customer attachment is scoped to the exact editable
workspace that requested it, so switching tickets cannot attach it to another
sale.

Purchasing inventory and supplier debt are separate facts. A completed
purchase may be linked to one explicit supplier invoice, but no migration or
read path infers payable debt from purchase history. Charges live in
`provider_payable_invoices`; historical amounts use the explicit
`opening_balance` kind. Payments and credits are immutable sources that must be
allocated in full to open invoices in their creation transaction. The account
equation is therefore charges minus allocated payments and credits, with aging
derived from each frozen due date rather than mutable supplier terms.

Completed purchases are selected through a bounded, tenant/provider-scoped
search with deterministic pagination and a separate total. The legacy account
overview remains a capped preview, not the source of selectable history.
Selection survives page/search changes; invoice creation revalidates the
purchase atomically if another operator linked it in the meantime.

Every payable write uses the command envelope and commits its row, allocations,
audit event, sync outbox effects, and canonical replay result atomically.
Managers and administrators may operate this ledger; supplier create, edit,
delete, and category management remain administrator capabilities on a separate
route. [ADR-0013](./architecture/0013-quotation-conversion-and-supplier-payables.md)
owns the durable rationale and migration boundary.

## Normalized return and exchange boundary

A completed sale is immutable. Each partial or full return is a new aggregate
whose header, selected lines, tax components, original-tender allocations,
lot provenance, and serialized identities freeze the evidence used for that
operation. The planner subtracts all earlier normalized returns before offering
remaining quantities, then derives proportional money only from the original
sale snapshots through `roundMoney`. It never re-reads current catalog prices
or tax configuration to rewrite history. Legacy full-ticket return rows remain
readable, but no detailed child evidence is invented for them.

The aggregate must reconcile exactly to its frozen payment destinations. Cash
changes the currently open drawer only at the original sale site; a credit-sale
portion reduces the same customer balance; external tenders require an operator
reference. Store-credit issuance requires the original sale customer and posts
one immutable movement to the tenant/customer/currency account with a
compare-and-swap balance update. Store credit is also a checkout tender under
the shared customer-value payment contract.

Stock restoration is equally evidence driven. A return restores only the exact
lot quantities and serial identities frozen on the selected sale lines. A
catalog tracking-mode change fails closed. Returning quantity never makes an
expired, quarantined, or otherwise non-vendable lot sellable; only a
still-valid depleted lot may become active again.

An exchange is a unique audited link from one normalized return to an
independently completed replacement sale. The replacement uses the normal sale
rules and, when the original sale has a customer, must retain that customer.
Return domain rows, inventory/customer effects, audit, the version-2 sync
aggregate, independent mutable-resource outboxes, and command completion commit
atomically. Fiscal-enabled returns also record a durable credit-note intent in
that transaction; a restartable worker materializes it and its provider outbox
after commit. Realtime notification and journal presentation remain best-effort
effects rather than guaranteed self-healing delivery. The sync payload is
durable local intent, not evidence of complete causal convergence between devices.

[ADR-0014](./architecture/0014-normalized-sale-returns-and-store-credit.md)
owns this boundary and its compatibility rules.

## Normalized line-tax boundary

Products, sale items, quotation items, and fiscal-document items may carry one
to four ordered, unique tax components. Catalog definitions store kind
(`iva` or `inc`), rate, and stable key; sale, quotation, and fiscal child rows
add the frozen taxable and rounded tax amounts. Every row is tenant owned.
Product selection resolves only active rates owned by the current tenant. Sale
and quotation writes use the stored product component definitions and require
any optional client component ids to match their canonical order. A legacy
numeric override remains valid only when it is unchanged or matches an active
tenant-owned rate of the same single tax kind; it cannot replace a
multi-component definition. Legacy clients that omit the component array
receive one component built from the existing summary columns.

The old `taxRate`, `taxKind`, `vatRateId`, and `taxAmount` columns remain a
read-compatible summary while clients migrate: the primary component supplies
the kind and rate id, and the rate/amount columns hold the combined totals.
Migration `0047` deterministically backfills one component for every historical
product, sale line, quotation line, and fiscal line. Component allocation uses
the shared inclusive/exclusive tax split and `roundMoney`; any rounding residue
is assigned deterministically so component amounts equal the frozen line and
header totals exactly.

Fiscal creation recomputes the rounded IVA and INC line totals and requires
their sum to equal the frozen sale header inside the same write transaction
that creates the document, enqueues its outbox item, and advances numbering.
Receipt renderers expand the legacy `taxTotal` layout token into distinct IVA
and INC rows from the immutable components. Fiscal creation copies the sale
components into its own snapshot in the document transaction, so credits,
reprints, exports, and provider adapters do not depend on mutable catalog data.
For completed sales, that document transaction is driven by a durable
`fiscal_emission_intents` row created with the sale. The worker claims intents
with compare-and-swap, recovers stale claims after a process exit, and creates
the document, component snapshots, consecutive advance, and provider outbox in
one transaction. Product labels prefer the immutable sale-item name and SKU
snapshots; live catalog labels are consulted only for historical rows that lack
them. Migration `0063` is additive and intentionally does not invent intents
for historical completed sales.

Voids and normalized partial returns also insert credit-note intents in their
business transaction. Materialization references the original immutable fiscal
buyer, currency and provider contract, not a live customer or a country inferred
from presentation locale. Certified/unknown providers require accepted original
evidence; registered mock/draft providers may reference their already-generated
local draft without claiming authority acceptance. Waiting for that original
evidence is a bounded polling dependency, not an exhausted transient retry.
Operations exposes paginated metadata-only inspection and audited admin recheck;
recheck preserves the frozen payload and never adopts replacement configuration.

The Colombia mock adapter may serialize the frozen `unitMeasureCode` as the
UBL 2.1 quantity `unitCode`. Its output is deliberately labelled a local,
unsigned, untransmitted and non-certified draft. It is not a provider,
authority response, certification artifact, or production transmission path.
Colombia can preserve IVA and INC on the same line in that local draft. Mexico
and Chile currently reject combinations their draft serializers cannot
represent instead of silently dropping a component.

## Audit-chain freshness boundary

In packaged Electron, each tenant audit chain has two authorities that must
agree: the SQLite `audit_chain_heads` row and a versioned envelope outside the
database. Audited writes read and write that envelope inside synchronous SQLite
transactions, which the asynchronous `safeStorage` API cannot serve, so it is
sealed in-process with AES-256-GCM under a key derived from the
`safeStorage`-sealed anchor secret. A state file sealed directly by
`safeStorage` in an earlier release is converted once at startup; releases
before that conversion cannot read the new format. The external envelope stores a confirmed
counter/head plus an ordered set of pending reservations. Audited writes reserve
every candidate that can exist before the next transaction-boundary settlement;
the observed committed database head selects the valid prefix and discards any
rolled-back suffix. A write reserves the next counter before advancing its
transactional database head, includes that counter in the
head HMAC, advances the database head through a versioned compare-and-swap, and
confirms the external state only after commit. Startup recovery accepts only
the confirmed point or an exact pending candidate created around that boundary;
rewind, disappearance, or any other divergence after adoption fails closed.

Verification starts from the persisted head and follows the chain-hash index
backwards in bounded pages, selecting only canonical hash fields. Large walks
hash in a short-lived worker and yield between pages. One in-flight verifier is
shared per tenant/database and administrator starts are rate limited, but no
integrity verdict is cached across calls: the head, counter, version, adoption
date, and row count are reread before success. Privacy redaction rewrites the
chain inside the caller's all-or-nothing write transaction with temporary
tables rather than materializing all history in JavaScript.

Rows created after a tenant's adoption date must be chained. Remote sync apply
of `audit_logs` is explicitly rejected because one database-wide chain cannot
honestly merge device histories without a device-aware model. ADR-0012 owns
this trust boundary and its crash-state reasoning. The server accepts an
optional `AuditAnchorStore`; a standalone deployment that supplies only the
HMAC key retains linkage checks but must not claim external rewind detection.

## Electron security boundary

The main and Customer Display windows use `contextIsolation: true`,
`nodeIntegration: false`, and `sandbox: true`. Renderer code cannot read files,
spawn processes, open native sockets, or import Node modules. Their preloads
are intentionally different: the public-facing display preload exposes no
bridge at all.

Every desktop capability follows:

```text
renderer -> contextBridge wrapper -> ipcRenderer.invoke
         -> handleTrusted (sender and origin check) -> main-process capability
```

Preload wrappers stay narrow and declarative. Business data flows over
tRPC; IPC is reserved for desktop-only lifecycle, storage, updater, backup,
printing, and local-device capabilities.

For authenticated Electron renderer sessions, the main process also retains
the currently verified access token in memory only. A renderer reload can
request that token through the narrow `session.resume` channel; main re-verifies it
against the active authority before returning it and clears the singleton when
it is expired, stale, or no longer belongs to the registered identity. The
token is never written to disk and remains absent from session diagnostics.

The renderer has no raw database bridge: neither `window.db` nor
`window.api.db` is exposed, and no `db:*` handlers are registered in main.
Generic table CRUD and raw outbox enqueue/diagnostics cannot bypass tRPC use
cases, role checks, audit, cash-session or fiscal invariants. Sync summary,
trigger and configuration IPC methods remain in an Electron-free handler
core that resolves the tenant from that verified main-process session before
validation or persistence can run; renderer tenant hints are compatibility
inputs only and never control scope. Workstation-settings writes and the
server-issued device-id setter use the same authorization primitive. The
pre-login locale update remains structurally separate because it must translate
the login window, tray, and updater before authentication. The read-only device
id is needed to complete login; read-only workstation presentation preferences
contain no tenant or business data. Node tests enumerate every authenticated
sync channel and pin those bounded pre-login exceptions. Expected stale-session
failures cross the main/preload wire as a closed error envelope instead of a
rejected `ipcMain.handle` call; preload recreates the renderer rejection without
Electron's internal invoke wrapper or a main-process stack diagnostic.

## Desktop update boundary

Downloaded update history and install authorization are separate states. The
schema-v2 history may show a completed version and SHA-512 identity after an
app restart, but the install action remains disabled until electron-updater
reconfirms that same artifact in the current process. The highest installed
version is independently sealed through `safeStorage` and advances
monotonically; the client rejects every feed candidate below that floor even
when the mutable remote policy calls it a rollback.

The appcast is therefore allowed to request staged promotion, never emergency
downgrade. Recovery to an older binary is a separately delivered manual
installer operation with explicit operator approval and database protection.
This local policy does not prove platform signing, a production updater round
trip, or representative-machine downgrade refusal; those remain Gate 5
evidence.

## Sync and Authority Node

The local database remains authoritative. `sync_outbox` records eventual
replication work and conflict policy without making network availability a
precondition for a local sale. Runtime modes are:

- `device_local` — one installation owns its local authority;
- `site_hub` — a LAN-accessible authority for a store;
- `hub_client` — a terminal that submits commands to the store hub and may use
  a local hardware bridge.

In Electron `hub_client` mode, authentication renewal is a main-process
capability rather than a renderer cookie flow. Main performs login, refresh,
staff switching, and logout against the configured hub; proxies renderer
`/api/*` traffic only to that fixed destination with an explicit request-header
allowlist; seals the rotating refresh and CSRF values with `safeStorage`; and persists the envelope with
owner-only file permissions (`0600` where supported and the per-user OS ACL on
Windows). The renderer receives only the short-lived access token and
response-shaped API results; it never receives the renewable cookies or a
general-purpose network primitive. Desktop IPC
registration accepts that token only when it exactly matches the grant
currently held by the main-process hub session, so it never attempts to
validate a remote-hub signature with the embedded local server secret. Packaged
clients require an HTTPS hub URL; development permits HTTP only on a loopback
address.

The sync kernel is implemented, but it is not a promise of hosted, offline
multi-master cloud replication. Public readiness and known operational gaps are
listed in [PROJECT-STATUS.md](./PROJECT-STATUS.md).

The current sync push path acknowledges local queue work, not remote delivery.
For each selected outbox ID, `sync.push` takes an IMMEDIATE SQLite writer
transaction and rereads the tenant-owned row. Only a current `queued` or
`retrying` row is processed; a deleted or completed row is skipped without
claiming it as processed. Entity metadata, a conflict or failure record, outbox
state, and the successful last-sync marker commit or roll back together for
that row. Helpers use synchronous statements on the same connection; the
transaction must not contain asynchronous work. The last-sync marker does not
move backward if the clock does. This is per-row atomicity, not an all-or-nothing
batch or an acknowledgement from a remote server, and does not rearm durable
`submitting` claims.

`sync.push` and the desktop trigger share `processSyncOutbox` and one entity
registry. A push processes one batch; the desktop drains the queue in batches,
returns to the event loop every 25 rows so other requests are served, and ends a
pass after 30 seconds; the main process starts another pass while healthy rows
remain, even if a conflict is pending. It checks the session's tenant and role
before each pass, and stops if they changed or the server restarted. Rows held by
a pending conflict sort last: a push reports the ones it reaches, and the desktop
drain leaves them until the conflict is resolved. A row that a concurrent run just
failed is not attempted again. A row whose type is `local_only`, or whose product
has a pharmacy profile, settles as `local_only`; a type with no registered table settles as
`dead_letter`. Neither is selected again: `sync.pull` and `sync.listQueue` list
dead letters, and `sync.retry` re-arms them. `synced` and `local_only` rows are
history until retention removes them: they do not affect conflict resolution, and
the diagnostic export lists them last and without payload.

The v4 contract separately exposes operator recovery restrictions: inventory
aggregates cannot be replaced or discarded through arbitrary JSON, and product
recovery accepts only allowlisted metadata for an existing tenant product.
Conflict capabilities are computed server-side and rechecked with the original
queued evidence inside the same immediate transaction as resolution and
replacement enqueue. Blocked incidents remain pending; original domain intent
can still be retried. See [ADR-0005](./architecture/0005-sync-payload-contract.md).

## Module and UI architecture

Routes are lazy loaded and protected by authentication, role, site, and module
state. Server and web share the role contract. TanStack Query owns server
state; Zustand or component state owns client-only interaction state. Visible
copy lives in bilingual locale namespaces and Spanish uses neutral Latin
American `tú` forms.

Global keyboard navigation and application actions come from one canonical
shortcut registry containing keys, scope, roles, and optional route. The
listener, role-shaped shortcut sheet, command-palette hints, navigation links,
and `aria-keyshortcuts` consume that registry. A visible control advertises a
shortcut only when that exact action is currently addressable; page-scoped and
editable-field collision rules remain enforced by the listener.

Vertical modules may exist without being part of the retail production wedge.
Inactive modules must not add navigation, permissions, or operational noise.
Hardware and butchery profiles reuse those module gates, while their catalog
templates remain explicit and form-only; profile selection itself is never a
catalog migration.

`setupReadiness.vertical` is a bounded, tenant-scoped read model over the
selected operating profile. It reports factual configuration and catalog
counts and links to existing self-service screens. It is advisory: it neither
blocks checkout nor converts software evidence into legal, hardware, fiscal,
or production certification.
For a configured operating profile, when a persisted tenant timezone is
unsupported, the projection returns only an actionable business-calendar
attention item leading to Locale settings.
It does not substitute another calendar day or report date-dependent pharmacy
policy and authorization counts as ready until the timezone is repaired. Newly
submitted timezone overrides reject unsupported named zones and bare numeric
offset strings before persistence; clearing an invalid legacy override remains permitted.

## Durable decisions

Architecture Decision Records in [architecture/](./architecture/README.md)
own decisions that future changes must preserve:

- local-store authority;
- command envelope;
- outbox taxonomy;
- conflict policy;
- sync payload contract;
- local data security;
- module activation;
- Authority Node runtime modes;
- money storage and validation;
- labor overtime evidence;
- [effective-dated employment terms](./architecture/0024-effective-employment-terms.md)
  with private compensation history;
- [operational employee absences](./architecture/0025-operational-employee-absences.md)
  and [date-effective availability](./architecture/0026-recurring-employee-availability.md);
- [recurring schedule drafts and explicit publication](./architecture/0027-recurring-schedule-publication.md);
- [consent-bound employee shift exchanges](./architecture/0028-employee-shift-exchanges.md);
- [explicit plan-to-attendance reconciliation and regular operational cost](./architecture/0029-attendance-reconciliation-and-operational-cost.md);
- [Colombia pre-payroll evidence and approval](./architecture/0030-colombia-pre-payroll-evidence.md),
  with transaction-bound calculation authority and an explicit non-certification boundary;
- product search vector storage and model selection;
- audit-chain external freshness;
- quotation conversion and supplier payables;
- vertical profiles, operational quantity precision, and site-authoritative
  GS1 decoding;
- exact lot procurement and inventory transformations;
- pharmacy policy, sealed evidence, professional authorization, recall, and
  regulated lot custody;
- normalized restaurant services, checks, diners, rounds, modifiers, and their
  sale-backed lifecycle.

## Related references

- [TRPC_ARCHITECTURE.md](./TRPC_ARCHITECTURE.md)
- [TRPC_TESTING_GUIDE.md](./TRPC_TESTING_GUIDE.md)
- [DESKTOP_RUNTIME_GUIDE.md](./DESKTOP_RUNTIME_GUIDE.md)
- [SECURITY.md](./SECURITY.md)
- [FISCAL-INTEGRATION.md](./FISCAL-INTEGRATION.md)
- [HARDWARE-POS.md](./HARDWARE-POS.md)
- [TESTING.md](./TESTING.md)

## Installation ownership boundary

`installation_setup` is an installation-local singleton, not a tenant or sync
entity. Its completion marker is adopted for historical business databases and
never reconstructed at runtime when missing. New interactive runtimes disable
demo seeding. `auth.setupStatus` exposes only a pending flag and global country
catalog choices; it never returns business identifiers or a setup capability.

The first-owner command validates an ephemeral process-owned capability before
password hashing, limits expensive work, and uses an immediate transaction to
recheck emptiness and create tenant, owner, company, site, locale, structural
unit, completion marker and audit row together. A rollback preserves the
capability for a bounded retry. Successful completion or process disposal clears
it. Concurrent database connections cannot both claim ownership.

Standalone claims require the actual loopback socket, a local Origin and an
explicit CSRF double-submit pair even without an existing refresh cookie.
Electron accepts only the trusted main window's main frame and dispatches the
fixed tRPC command through Fastify in-process transport, keeping capability and
CSRF material in main. This is not a generic HTTP proxy. Safe IPC results never
forward transport, SQLite or native invoke exception messages.

## Session-bound CSRF companion

Authenticated cookie requests use an opaque HMAC companion bound to the verified
refresh family, tenant, user and session version. Cookie/header equality alone
never authorizes a live session. Safe reads repair the companion deterministically;
refresh rotation keeps it stable, while login and staff handoff replace it.
Revocation clears it alongside the refresh cookie. The HTTP hook deliberately
leaves stale-JTI classification to the existing refresh replay detector.

A verified pre-family refresh JWT can bootstrap a separate, purpose-bound HMAC
proof on a safe read. Only the standalone refresh endpoint accepts that proof
and exchanges it for a new family; mixed batches and business mutations reject
it. Invalid or partially family-tagged credentials cannot use this upgrade.
Unverifiable sessions must sign in again; there is no equality-only authenticated
compatibility mode. Pre-auth installation ownership retains its separate contract.

The Web auth bootstrap performs its safe read before refresh. Store Hub keeps
refresh/CSRF custody in Electron main. After an explicit pre-handler CSRF rejection,
main may repair the companion through one safe same-Hub read and retry refresh
once, fenced against identity changes. It never retries replay rejection or an
ambiguous network/server failure. Hub HTTPS requirements remain unchanged.
