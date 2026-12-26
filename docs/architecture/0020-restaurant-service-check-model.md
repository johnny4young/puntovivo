# 0020 — Restaurant service and check model

**Language:** English · [Español](../es/architecture/0020-restaurant-service-check-model.md)

> Status: Accepted
> Date: 2026-09-03

## Context

The original restaurant path reused a generic sale draft and then suspended it
in a second command. That left an interruption window between stock debit and
table visibility, represented only one convenient draft per table in some read
surfaces, and had no durable structure for a visit with multiple checks,
diners, preparation courses, submitted rounds, or priced modifiers.

A restaurant check still participates in the ordinary sale, inventory, tax,
payment, cash-session, receipt, return, and audit rules. Creating a parallel
order aggregate with independent prices or quantities would let the dining-room
view drift from the sale that is eventually paid.

## Decision

### Sale-backed operational graph

- `sales` and `sale_items` remain the financial and inventory authority. The
  restaurant tables add operational metadata; they do not duplicate totals,
  tax, stock, payment, or fiscal state.
- One physical table may own at most one open `restaurant_service`. A service
  represents one contiguous visit and may expose up to 100 simultaneous open
  `restaurant_checks`, each backed by exactly one sale draft.
- Diners belong to the service, while courses, rounds, and operational lines
  belong to a check. A check line references exactly one frozen sale item and
  may reference one diner, course, and submitted round.
- Up to 20 unique structured modifiers may be frozen per line. Their
  non-negative per-unit delta is included in `sale_items.unit_price`, while
  `restaurant_modifier_amount` preserves the aggregate delta so draft
  completion can distinguish a legitimate modifier from an unauthorized price
  override.
- The unpaginated table projection is bounded to 1,000 open lines and 4,000
  modifiers across the service. New checks fail closed at that ceiling instead
  of allowing an authenticated client to grow an unbounded response.

### Atomic opening and lifecycle

- `restaurantServices.openCheck` is the preferred opening command for Voice
  Ordering, Mobile Waiter, and table-linked traditional POS flows. It runs
  through the Command Envelope and one `BEGIN IMMEDIATE` sale transaction that
  writes the sale, stock, table service, check, diners, courses, round, line
  metadata, audit, sync intent, canonical replay reference, and idempotency
  completion together.
- Table identity, active site, dine-in module state, capacity, established
  guest count, active diner seats, check and projection bounds, and modifier
  shape are revalidated under the writer lock. Sale pricing is resolved and
  frozen by the shared sale kernel. A table capacity is a ceiling, not a
  default party size; every check joining an existing service must use its
  established guest count.
- Completing or discarding the sale settles or cancels its check in the same
  sale transaction. The service closes only after its last open check closes.
- Discarding a check is controlled once its food was prepared or its precheck
  was printed. Preparation is read from history, not only from the current line
  state: a recall, a split, a regroup or a comanda that may be on paper still
  counts. Only a print attempt that failed before writing, such as an offline or
  misconfigured printer, proves there is no paper; later retries never clear
  the doubt. Doubts that a release without this rule had already overwritten
  cannot be recovered. A controlled discard needs a reason, and a cashier also
  needs a `sale_discard` approval bound to that sale, its total and its reason.
  Managers need one only past the void limits of their shift or the
  dual-approval threshold. Prepared lines leave stock as waste; the rest
  returns to it.
- Moving a normalized check is allowed only when it is the sole account of its
  service and the target table has no draft or open service. The writer moves
  the service row itself together with the sale table, preserving diner
  identity instead of manufacturing a second visit. A normalized split stays
  at its current table because service-level diners cannot be divided or
  merged without an explicit party reassignment; it preserves price tier,
  course, round, modifier, and compatible diner identity. Legacy splits remain
  readable through the existing sale path.
- Suspend, resume, move, split, complete, and discard serialize their
  authorization reads with their writes so two devices cannot publish stale
  transition evidence or lose a sync-version advance.
- Every fresh retail draft and every resumed check records the authenticated
  actor plus registered terminal as the durable server-side claim. Suspend,
  complete, and discard enforce that actor claim unless a manager or
  administrator uses the existing audited override. Logout invalidates all of
  the actor's sessions and therefore parks every actor claim; staff switch
  rotates only the current terminal and parks only claims from that device.
  Both paths share the immediate identity transaction, and the client never
  transmits a private list of draft ids as cleanup metadata.
- A same-service split partitions the frozen header discount, tip, and service
  charge proportionally, recomputes both totals, and replaces provisional
  payment rows inside the same transaction. Drafts carrying loyalty or store
  credit fail closed because those customer-value ledger references cannot be
  divided without inventing evidence.
- `modules.setActive` and `modules.applyPreset` reject disabling `dine-in`
  while any open service or table-linked draft exists. The operational probe
  and settings update share the same immediate writer reservation.

### Compatibility and read boundary

- Existing create-then-suspend clients remain supported. When dine-in is
  active, suspending a table-linked legacy draft creates only the normalized
  structure that can be proven from the sale. Migration `0058` follows the
  same conservative rule: it adopts active-table rows still in draft state,
  including rows with a cleared suspension flag, without inventing diners,
  courses, rounds, or completed history. A historical draft
  attached to an archived table remains a legacy draft that an authorized
  operator can move or discard; the migration never silently reactivates its
  table or creates hidden service state.
- Migration `0059` permits a cash-session-less historical draft to become
  `cancelled`, while preserving the storage rule that completed and voided
  sales require a cash session. It never invents a register assignment.
- Migration `0060` introduces the nullable actor claim. Migration `0061`
  introduces its nullable device scope and conservatively parks every legacy
  active draft whose owner cannot be proven; it preserves creator history and
  never fabricates `suspendedBy`.
- `restaurantServices.getTableState` is tenant/site scoped and loads the graph
  with bounded batched queries rather than one query per check. Table catalogs
  expose every open check; table lists paginate deterministically within a
  maximum of 500 active rows per site instead of silently truncating them.
  Literal name search runs on the server before pagination, while the floor map
  uses a separate bounded query for the complete active catalog. The singular
  legacy draft field remains only as a compatibility projection.
- Cashier, manager, and administrator roles may read tables and open checks.
  Administrator authority owns table-catalog mutations; manager or
  administrator authority remains required for table transfer and check split.
- A cashier requesting one explicit tenant-owned site may list, resume, re-park
  and settle an open normalized check there even when another cashier opened
  it. Generic retail drafts remain owner-only. The normalized check preserves
  `openedBy`; the receipt and completion audit identify the settlement actor.
- The UI fails closed when the authoritative table catalog or service state is
  loading or unavailable. It never replaces an unknown table with free text.
  The suspended-sales panel is scoped to the active site using both cash-session
  and physical-table ownership, and pages through the server's full result set;
  a site-less legacy draft remains visible only as an explicit recovery case.
- Suspend, table move, completion, and discard cross-check site provenance from
  the draft's persisted cash session, physical table, and normalized service.
  A destination or current UI site never establishes origin; stock-managed
  drafts without consistent durable evidence fail closed.
- Once resume commits, local hydration is a separate failure boundary. The
  renderer removes partial local state and re-suspends the same sale with its
  original table/label. If that compensation fails, copy instructs the
  operator not to recreate the sale.
- A graceful identity change also closes that boundary through the durable
  claim. Ordinary restarts retain the owner-keyed local workspace. If local
  storage is missing or authentication expires, `sales.listDrafts` exposes the
  actor's still-active claim as an explicit recovery item and `sales.resume`
  rebinds it to the registered terminal. A failed remote logout keeps the local
  recovery workspace and Store Hub sealed credential instead of deleting the
  only path back to reserved stock. Recovery is operator-initiated; no global
  startup sweep interrupts another terminal.
- Mobile Waiter is usable only when both `mobile-waiter` and `dine-in` are
  active. Voice Ordering has the equivalent `pos-touch` plus `dine-in` gate.

### Floor summary and table markers

- `restaurantTables.listSummary` pages the active tables of one site with a
  state (`free`, `occupied`, `billRequested`, `reserved`), the visit start,
  party size, open checks and amount. Amount and checks come from the table's
  open sale drafts, so a legacy draft without a service still reads occupied.
  The response carries `generatedAt`; clients measure elapsed time against it
  instead of a moving clock. The next booked or arrived reservation counts
  only while it has not ended and starts before the tenant business day ends.
- "Asked for the bill" is a staff-set marker on the open service
  (`restaurantServices.setBillRequested`). It is idempotent, audited per
  change, advances the service version and ends with the visit.
- An ordering device reports its unsent plates with
  `restaurantServices.setPendingRound` and repeats the report every two
  minutes while any plate waits. The round exists only in that device's
  memory, so the marker is a hint: one JSON entry per waiter, never audited,
  never advancing the version. Sending a round clears only the sender's
  entry, one waiter's report never changes another's, and an entry without a
  report for five minutes is ignored and pruned, so a closed, crashed or moved
  screen cannot leave a round on the floor. The summary adds the live entries
  and ages them from the oldest. A table without an open service has nothing
  to mark.
- The summary also lists the site's takeaway orders: parked sale drafts with
  no table whose register belongs to the site, oldest opened first and aged
  from when they were opened, capped at 50 with
  the full count. They are the same tickets the kitchen labels takeaway. A
  cashier sees only the tickets they parked, as in `sales.listDrafts`. Open
  deliveries stay in `deliveryOrders`; the floor only links to that queue.
- Migration `0105` adds the marker columns with plain `ADD COLUMN` and no
  foreign keys, so `restaurant_services` is never rebuilt.

### KDS boundary

The original post-commit compatibility hook is superseded by
[ADR-0021](./0021-durable-kitchen-preparation.md). Kitchen submission, immutable
preparation, event history and invalidation outbox now join the sale writer.
This service/check decision still does not imply physical kitchen delivery or
hardware certification; the durable preparation contract is owned separately.

## Consequences

- A successful open-check response cannot leave stock debited without a
  discoverable check, and replay returns the original sale rather than opening
  another check.
- Multiple parties are not silently merged merely because they choose the same
  physical table. An operator must resolve a guest-count conflict explicitly.
- A table move never copies the full guest count onto two simultaneous
  services. Shared checks must first be settled or cancelled, and cross-table
  bill splits remain unavailable until the UI can capture an explicit diner
  reassignment.
- Restaurant totals, taxes, loyalty, receipts, returns, and cash reconciliation
  continue through the proven retail sale kernel.
- Settlement requires exact one-to-one coverage between frozen sale items and
  restaurant check lines; missing or repointed metadata blocks completion.
- Existing table drafts remain readable, but incomplete legacy history is
  represented as unknown rather than fabricated.
- Mobile Waiter and Voice Ordering expose up to twenty independently editable
  modifiers per line, with quantity and a non-negative per-unit price delta.
  Their preview and command use the same per-unit rounding and accumulation
  order; blank optional rows contribute nothing. Duplicate names block saving
  instead of silently merging rows. Keyboard focus follows addition/removal,
  and every modifier control is disabled while the command is pending.
- Managers/admins configure a site-local catalog at `/restaurants/modifiers`.
  Each active entry freezes a name, non-negative two-decimal unit delta, per-plate
  maximum quantity, optional manager-only restriction and optimistic version.
  There are at most 500 active entries per site; reads return bounded pages.
- Cashiers may add free-form zero-price instructions, but priced additions need
  an active same-tenant/site catalog identity and exact name, price and version.
  Manager-only entries require the actual current manager/admin actor. Manager
  ad-hoc prices remain supported. Authority is rechecked under the existing sale
  writer after table validation; a mismatch rolls back rather than repricing a
  line whose tax and stock were already computed.
- Configuration saves use the Command Envelope: CAS, audit and replay response
  commit together. Historical modifiers gain nullable provenance, not invented
  catalog authorization. Archive/edit never rewrites accepted snapshots; replay,
  split, settlement, KDS and receipts continue using those frozen values.
- The operator explicitly removes and reselects a stale choice to accept a new
  price. Neither a background refresh nor a site switch reprices a cart.
- Managers group catalog options per site: a group has a kind (preparation,
  without, extras), one or several selections, a minimum and a maximum, up to
  20 ordered options and the dishes that show it (at most 8 groups per dish,
  100 active per site, and a dish's minimums fit in one 20-modifier line;
  variant parents are refused because sales reference the variant). Dishes
  read their active groups in that kind order. A line option may name its
  group; one sent without it counts against the dish's only group that lists
  it. Preparations and removals are chosen once. Every order checks that the option belongs
  to an active group of that dish and that no group exceeds its maximum; a line
  that sends the groups it showed, with their versions, must also meet each
  minimum and fails as changed when a group moved on. Paths that never show
  groups keep ordering. The group kind is frozen on the line modifier, so a
  kitchen reads a removal as one even after the group changes.
- The plate sheet sends the groups it showed, so their minimums bind; voice
  lines skip the sheet and keep ordering. A round is sent with
  `restaurantServices.openCheck`, so each round opens its own check on the
  table's service, and the order rail numbers rounds across those checks by
  their send time. Appending a round to an open check needs a draft-append
  command in the sale pipeline and is not part of this model yet.
- `restaurantServices.regroupChecks` (manager or administrator) rearranges the
  lines of a table across its open checks in one immediate transaction: an
  explicit layout of accounts, or one account per diner by seat with shared
  plates last. Every arrow in the split screen is its own command, so the
  server always holds the layout the staff sees and a second device never
  works from an unsaved one. The command carries the version of every open
  check the screen read, and each check whose lines change moves to a new
  version (a bill split bumps its source too), so a layout built on an older
  table fails as stale and the screen reloads instead of undoing another
  device's move. Lines only move between checks with the same price tier and
  customer, because completion prices and credits by the draft's terms. Every check must be a suspended draft; one
  resumed on a register blocks the move. A new account opens a suspended draft
  with its own sale number, and a check left without lines is cancelled with
  its draft without touching stock, because the reservations travel with the
  lines. Each draft's discount, tip and service charge are split across its
  lines to the cent before anything moves, so the table owes the same amount
  afterwards. Rounds and courses belong to a check: a moved line reuses the
  receiving check's copy of the same submission or course, or gets a clone
  (keeping the round sequence when it is free). A round or course a surviving
  check no longer uses is removed, except a round a kitchen line still names.
  Kitchen lines follow their plates.

## Alternatives rejected

- **Keep create plus suspend as the primary flow:** a crash between commands
  can debit stock without making the order discoverable at its table.
- **Create a second restaurant price/order aggregate:** duplicates the sale
  authority and creates reconciliation drift at payment and return time.
- **Treat one table as one bill:** cannot represent independent checks or show
  every account already open for a party.
- **Infer diners and rounds during migration:** turns absent historical facts
  into false operational evidence.
- **Allow a normalized check to detach to free text:** leaves the service graph
  pointing at a physical table while the sale says otherwise.
- **Claim KDS durability from a post-commit hook:** hides the precise crash
  window that a durable ticket outbox must close.

## Verification evidence

- `packages/server/src/__tests__/restaurant-services.test.ts`
- `packages/server/src/__tests__/restaurant-regroup-checks.test.ts`
- `packages/server/src/__tests__/restaurant-tables-router.test.ts`
- `packages/server/src/__tests__/sales-park-and-reprint.test.ts`
- `packages/server/src/__tests__/kds.test.ts`
- `packages/server/src/__tests__/migrations.test.ts`
- `apps/web/src/features/restaurants/__tests__/VoiceOrderingScreen.test.tsx`
- `apps/web/src/features/restaurants/__tests__/RestaurantModifierEditor.test.tsx`
- `apps/web/src/features/sales/SalesModals.restaurant.test.tsx`
- `apps/web/src/features/sales/useSalesFlows.test.tsx`
- `e2e/web/restaurant-service.spec.ts`
- `e2e/electron/restaurant-service.spec.ts`
- `scripts/e2e-baseline-cleanup.test.mjs`
- migration `0058_demonic_solo.sql`
- migration `0059_slimy_silver_centurion.sql`
- migration `0060_bent_masque.sql`
- migration `0061_wakeful_jack_murdock.sql`

The live web and Electron smokes prove UI-to-tRPC-to-database round trips,
reload persistence, the selected table's open check, settlement, screenshots,
and a clean client error channel. Component and locale-contract tests cover
EN/ES copy plus keyboard/touch semantics; a bilingual human trial is not implied.
Kitchen routing/recovery evidence belongs to the separately durable KDS
boundary.
