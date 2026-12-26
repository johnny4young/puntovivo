# 0002 — Command Envelope

**Language:** English · [Español](../es/architecture/0002-command-envelope.md)

> Status: Accepted
> Date: 2026-05-02
> Updated: 2026-10-15 (documented command inventory verified against the current client contract)

## Decision

**Critical mutations require a Command Envelope header with `operationId`,
`idempotencyKey`, and `clientCreatedAt`, plus a separate registered
`x-device-id` header. Non-critical CRUD does not. The list of critical
mutations is closed and lives at the bottom of this ADR.**

Each envelope field has a single purpose:

- `operationId` — UUID v4 minted by the cashier device per click /
  user intent. Used to correlate UI events, tRPC calls, DB
  transactions, and outbox effects in the operation journal. It is not the
  same as a sale id; one operation may produce
  multiple downstream effects.
- `deviceId` — string FK to the `devices` table. It identifies which terminal
  fired the operation and is validated independently from the envelope so a
  renderer cannot claim an unregistered or cross-tenant device. The device also
  carries an active-user binding plus a monotonic identity generation. Staff
  handoff advances that generation atomically with parking the previous
  operator's active drafts. Ordinary authenticated registration is idempotent
  only for the same active actor; a stale session cannot rebind a terminal that
  now belongs to another operator.
- `idempotencyKey` — string supplied by the client (or derived from
  the operation id when the client cannot supply one). Server-side
  storage in an `idempotency_keys` table makes retries safe: the
  first caller reserves the key before the command runs, duplicate
  requests return the cached resource after success, concurrent
  retries get a structured in-progress error, and a conflicting
  payload under the same key is rejected with a structured conflict. A
  successful result remains cached for 24 hours. A processing reservation has
  a separate 60-second crash-recovery lease; only a new reservation owner can
  complete the row after that lease.
- The versioned canonical request hash binds the input to user id, role, JWT
  session generation and device identity generation. The unique key remains
  device-scoped: a different actor cannot turn a replay into a second command.
  Old unbound cache entries fail closed. A password change or staff handoff
  invalidates the old identity's envelope, including its cached response.
  Role guards precede cache lookup, and current identity is checked again after
  cache hydration. Processing-lease recovery requires the same bound hash.
- `clientCreatedAt` — ISO 8601 UTC timestamp captured on the cashier
  device. Used for sync ordering metadata and debugging clock-skew issues.
  The server clock is still authoritative for `created_at` columns
  on the row itself; `clientCreatedAt` is metadata for sync /
  diagnostics, not a substitute.

The envelope is mandatory only on operations that mutate money,
fiscal, cash, stock, or durable fulfillment state. Read queries, preference toggles, and
catalog management (products, customers, providers, units, vat
rates, receipt templates, locale settings) do not require it because
their row-level constraints are separate from the critical-command contract.
Catalog writes may still emit tenant-scoped synchronization intent.

## Alternatives Rejected

- **Server-derived idempotency only** — breaks retry from a cashier
  device that lost connectivity mid-charge. The client cannot replay
  the same logical operation without a key it owns.
- **Trace id only (no idempotency key)** — sufficient for logs but
  insufficient for the duplicate-prevention contract. A trace id
  changes on every retry; an idempotency key intentionally does
  not.
- **No envelope at all** — leaves race
  conditions on double-click charge, suspend, or void, and makes
  cross-system debugging painful (a click cannot be traced from UI
  through tRPC to the DB transaction without grepping timestamps).
- **Carry envelope on every procedure (including read queries and
  catalog CRUD)** — needless ceremony. Catalog rows are protected by
  per-row uniqueness constraints; they do not need an idempotency
  table to be safe.

## Implementation Impact

- **Persistence**: `idempotency_keys` stores
  columns `tenant_id`, `device_id`, `idempotency_key`,
  `operation_kind`, `request_hash`, `status`, `result_ref`,
  `locked_at`, `completed_at`, `created_at`, `expires_at`.
  Composite unique index on `(tenant_id, device_id,
idempotency_key, operation_kind)`. Replaying a key with a
  matching `request_hash` returns `COMMAND_IN_PROGRESS` while
  `status='processing'` or `result_ref` after `status='succeeded'`;
  a mismatched hash returns a typed conflict error.
- **tRPC middleware**: `commandEnvelope`
  wraps procedures listed in the closed list below. It validates
  the envelope shape via Zod, atomically reserves `idempotency_keys`,
  and short-circuits with the cached `result_ref` on a completed hit. Critical
  migrated application services call `completeInTransaction` as their final
  write
  so business rows, audit evidence, authoritative sync outbox, canonical
  response, and idempotency success commit or roll back together. The operation
  journal remains best-effort observability outside that primary transaction.
  For operation kinds in the explicit transactional-completion set, returning
  from a real authenticated command without that call fails the reservation.
  Legacy kinds remain on compatibility completion until their entire domain
  write set is moved; applying the guard before that move would report failure
  after business state had already committed.
  For real JWT requests, that final write also revalidates both the user's
  `sessionVersion`, current role and the captured device identity generation under the domain
  writer lock. A logout or staff switch that wins the race therefore rolls the
  stale command back; if the command wins, the later identity transaction parks
  its newly created or recovered claim.
- **Renderer**: `useCriticalMutation` mints one envelope per logical user
  intent. Concurrent equivalent clicks share one in-flight Promise and React
  Query retries reuse that envelope. Success or an explicit terminal server
  rejection closes the identity; transport-uncertain, safe temporary-availability,
  busy, and in-progress
  outcomes retain it for the next user retry so a lost response cannot create
  a second money/stock command. Retained failed intents expire with the
  server's 24-hour replay window and are released when the owning view unmounts.
  The registered device id is read from the renderer's bounded device store and
  sent as its own header. If `sales.resume` commits but local workspace
  hydration fails, the renderer removes any partial workspace and compensates
  with `sales.suspend` using the original label and table. A second failure is
  reported as an uncertain committed state and explicitly blocks recreation.
- **Existing primitives reused**: `desktopSession.requireTenantId()` gives the
  tenant scope; the envelope adds the device and
  operation dimensions on top. Audit logs gain an `operation_id`
  column that joins back to the journal.

### Closed list of critical commands

The Command Envelope applies to exactly these procedures as verified on 2026-10-15.
Adding to this list requires a superseding ADR or a documented amendment here.

**Sales lifecycle**

- `sales.create`
- `sales.completeDraft`
- `sales.suspend`
- `sales.resume`
- `sales.discardDraft`
- `sales.returnSale`
- `sales.void`
- `sales.getForReprint` (writes counter / audit row)
- `sales.changeTable` (manager/admin restaurant transfer)
- `sales.splitDraft` (manager/admin restaurant split-bill)
- `sales.carryOver` (manager/admin leaves a parked draft for the next day)
- `restaurantServices.openCheck` (atomic table service and sale draft)
- `restaurantServices.addRound` (append sequential round onto an existing open check)
- `restaurantServices.printPrecheck` (non-fiscal precheck print job, bill-requested mark and audit; a retry replays instead of printing twice)
- `restaurantServices.regroupChecks` (manager/admin moves lines between a table's open checks)
- `restaurantServices.splitEqual` (waiter/cashier equal split `Total / N` across payable checks)
- `restaurantServices.splitSharedLine` (waiter/cashier fractional split of a shared dish across checks)
- `restaurantModifiers.save` (site catalog CAS with its ingredient recipe, audit and replay snapshot)
- `restaurantModifiers.saveGroup` (site modifier group CAS with its options and dishes, audit and replay snapshot)

**Cash sessions**

- `cashSessions.open`
- `cashSessions.close`
- `cashSessions.recordMovement` (for `paid_in`, `paid_out`, `skim`,
  and `replenishment`)
- `cashSessions.startHandoff` and `cashSessions.receiveHandoff` (mid-day
  register handoff, ADR-0036)
- `cashSessions.explainDifference` (manager/admin reason for a closed
  over/short)
- `cashSessions.submitCashierClosingNote` (one-time note from the owning
  cashier on a closed over/short)

**Reports / attestations**

- `reports.dayClose.signOff` (one irreversible manager/admin
  attestation of the frozen comprehensive business-day report)

**Inventory**

- `inventory.adjustStock`
- `inventory.createMovement` (compatibility-only positive manual adjustment;
  domain sale/purchase/transfer/return types are rejected)
- `inventoryLots.receive`
- `inventory.createCountSession`
- `inventory.saveCountSession`
- `inventory.submitCountSession`
- `inventory.approveCountSession`
- `inventory.rejectCountSession`
- `transfers.create`
- `transfers.receive`
- `transfers.void`
- `inventoryTransformations.createRecipe`
- `inventoryTransformations.updateRecipe`
- `inventoryTransformations.execute`
- `inventoryTransformations.void`

**Reservations and external orders**

- `reservations.create`
- `reservations.update`
- `reservations.advance`
- `externalOrders.createConnector`
- `externalOrders.updateConnector`
- `externalOrders.accept`
- `externalOrders.reject`
- `externalOrders.resolveCancellation`

Reservation seating participates in the original restaurant sale fence. External
acceptance likewise uses the original fresh-sale fence, binding one suspended
draft to one reviewed intent in the same writer. Credential replay results expose
metadata only. Signed `externalOrders.receive` is not a human Command Envelope:
its nonce, source event ID and immutable receipt provide a separate durable inbox
transaction, without authorizing any local payment or sale.

**Delivery fulfillment**

- `deliveryOrders.create` (manual logistics quote, not a sale)
- `deliveryOrders.createFromSale` (owned completed-sale snapshot; cashiers
  only for sales of their open register session, without choosing the courier)
- `deliveryOrders.advance` (observed-version transition; delivered and cancelled are terminal)

These commands finish their idempotency result inside the same immediate transaction as the
projection, immutable event, audit record and local-only outbox. Only the delivery id, status
and version are cached, not recipient PII. Role and module guards run before cached replay.
Sale-backed commands resolve the site through the sale's cash session and reject any refund
header or return ledger. Cancelling a delivery never cancels/refunds the financial sale.

**Procurement**

- `purchases.create`
- `purchases.createFromOrder`
- `purchases.returnPurchase`
- `purchases.void`
- `orders.create`
- `orders.submitDraft`
- `orders.void`
- `providerPayables.createInvoice`
- `providerPayables.createOpeningBalance`
- `providerPayables.recordPayment`
- `providerPayables.recordCredit`

**Customer ledger**

- `customerLedger.addPayment`
- `customerLedger.addTillPayment` (cash taken at the register; also moves the open drawer)
- `customerLedger.addAdjustment`

All three change the customer balance and require one retained logical intent so a
repeated confirmation cannot debit the debt twice.

**Peripherals**

- `peripherals.kickCashDrawer` (audited physical dispatch)
- `peripherals.buildDrawerKickBytes` (audited hub-client dispatch)

**Users / security**

- `users.create`
- `users.update` (administrative identity changes, including `role` or `isActive`)
- `users.setStaffPin` (staff credential rotation or removal)
- `auth.changePassword`

**Private employment terms**

- `workforce.contracts.create` (explicit administrator-authored terms)
- `workforce.contracts.end` (reasoned exclusive end date)
- `workforce.contracts.replace` (atomic effective salary/site replacement)
- `workforce.contracts.void` (retain corrected evidence instead of deleting it)

These administrator-only commands complete their idempotency reference inside
the contract/event/audit transaction. General audit, command results and the
local-only outbox carry identifiers and versions, never compensation or reasons.
Private history remains in the tenant-scoped employment event ledger.
The administrator guard precedes replay. Safe error mapping surrounds the command
envelope to cover reservation/recovery failures and also wraps the resolver so
private storage details do not enter the operation journal.

**Private payroll evidence**

- `workforce.payroll.profiles.create`
- `workforce.payroll.profiles.end`
- `workforce.payroll.profiles.replace`
- `workforce.payroll.profiles.void`
- `workforce.payroll.periods.create`
- `workforce.payroll.periods.close`
- `workforce.payroll.runs.create`
- `workforce.payroll.runs.recalculate`
- `workforce.payroll.runs.review`
- `workforce.payroll.runs.approve`
- `workforce.payroll.policy.setAnnualOverride`

These administrator-only commands retain private payroll evidence in its own
ledger and use minimal generic audit/outbox/result projections. Calculation,
review and approval are separate explicit steps; they do not transmit payroll
or authorize a payment provider.

**Employee absences**

- `workforce.timeOff.create` (explicit pending request, never automatic approval)
- `workforce.timeOff.advance` (versioned approval, rejection or cancellation)

Manager/admin authorization precedes replay. An immediate writer revalidates
identity, site, employee and clock before committing the request, private event,
minimal audit/local-only outbox and completion together. Reasons and absence
dates do not enter generic transports. Approval and scheduling share reciprocal
in-transaction exclusions across sites; neither silently edits the other.
See [operational employee absences](./0025-operational-employee-absences.md).

**Recurring employee availability**

- `workforce.availability.create` (explicit employee-global weekly policy)
- `workforce.availability.replace` (atomic effective split with a linked successor)
- `workforce.availability.void` (audited removal without editing scheduled work)

Manager/admin authorization precedes replay. Asynchronous bounded preflight
checks existing schedules; the immediate writer fences its fingerprint and current
authority before persisting both sides of replacement, private evidence, minimal
local-only transports and command completion. Weekly slots and private reasons
never enter generic audit/outbox payloads. See
[effective recurring availability](./0026-recurring-employee-availability.md).

**Employee shift exchanges**

- `workforce.shiftSwaps.create` (employee-owned request with frozen terms and exclusive shift claims)
- `workforce.shiftSwaps.respond` (counterpart consent or participant cancellation)
- `workforce.shiftSwaps.decide` (independent manager approval with atomic replacement lineage, or rejection)

A request freezes the two original shift intents and versions. The counterpart
must consent before an independent manager or administrator can approve. Approval
revalidates current authority and scheduling policy, cancels both originals and
creates their exact replacements under one immediate writer. Original shifts,
published-plan occurrence links and exchange events remain immutable evidence.
Generic audit, outbox and command-result payloads contain only the exchange id,
version and status; private notes and intent fingerprints never enter them.

**Recurring schedule plans**

- `workforce.schedulePlans.create` (persist non-operative intent and frozen occurrences)
- `workforce.schedulePlans.regenerate` (explicit versioned replacement of a draft)
- `workforce.schedulePlans.discard` (retain an unused draft and its decision evidence)
- `workforce.schedulePlans.publish` (activate every frozen occurrence atomically)

A draft never reserves employee time. Publication revalidates frozen intent,
current authority and scheduling policy under one immediate writer before
inserting operational shifts, links, private evidence, minimal local-only
outbox/audit and one command completion. Prior snapshots remain immutable.
Current display names are a separate tenant-scoped read projection, not part of
historical intent. Generic transports never contain names, rule bodies or notes.

**Employee attendance**

- `employeeShifts.clockIn` (start the authenticated employee's shift)
- `employeeShifts.clockOut` (close the authenticated employee's open shift)
- `employeeShifts.closeForEmployee` (administratively close another employee's open shift and active break)
- `employeeShifts.breaks.start` (start an explicit rest interval)
- `employeeShifts.breaks.end` (close the authenticated employee's active rest interval)
- `employeeShifts.schedule.create` (create an immediately effective durable shift)
- `employeeShifts.schedule.update` (revise a versioned scheduled shift)
- `employeeShifts.schedule.cancel` (cancel without deleting labor evidence)
- `employeeShifts.attendance.corrections.create` (append an effective attendance snapshot without rewriting raw evidence)
- `employeeShifts.attendance.planActual.record` (record or revise one explicit plan-to-attendance or no-show decision)

Schedule create, update and cancel complete the command inside an immediate
SQLite writer transaction with the shift, audit and minimal local-only outbox.
Actor, tenant, target employee, site and tenant business clock are revalidated
under that writer before mutation; no asynchronous work occurs while it is held.
Cancellation checks the supplied version even if the shift is already cancelled.
That no-op completes the new command without duplicating business effects.
Archived employees or sites do not prevent cancelling historical evidence.
Viewer employees are valid scheduling targets, not administrators; managers still
cannot schedule an administrator. Remote schedule application remains blocked.
Schedule creation is not a separate draft/publication approval workflow.

Attendance reconciliation freezes the exact planned shift on its first decision.
The command either links one eligible same-employee attendance record or records
an explicit no-show after the plan ends. Projection, private reasoned event,
minimal audit, local-only outbox and command completion share one immediate
transaction. Generic transports omit reasons, clock details and compensation.
See
[explicit attendance reconciliation and operational cost](./0029-attendance-reconciliation-and-operational-cost.md).

**Manager approvals**

- `managerApprovals.request` (create one bounded sensitive-action request)
- `managerApprovals.decideWithPin` (approve/reject with a fresh manager PIN)
- `managerApprovals.cancel` (requester withdraws a still-pending request)

**Module activation**

- `modules.setActive` (admin toggle of a tenant module)
- `modules.applyPreset` (admin application of one explicit vertical preset)

**Pharmacy custody**

- `pharmacy.createAuthorization`
- `pharmacy.revokeAuthorization`
- `pharmacy.recordEvidence`
- `pharmacy.approveEvidence`
- `pharmacy.revokeEvidence`
- `pharmacy.createRecall`
- `pharmacy.closeRecall`
- `pharmacy.transitionLot`
- `pharmacy.destroyLot`
- `pharmacy.fractionateLot`
- `pharmacy.recordEnvironmentalLog`
- `pharmacy.createFneAuthorization`
- `pharmacy.revokeFneAuthorization`

**Loss prevention**

- `lossPrevention.updateSettings` (audited per-role checkout
  authority and blocked-hours policy)
- `lossPrevention.acknowledgeAlert` (shared manager review of a
  deterministic loss-prevention alert)

Procedures **not** in the envelope: every read query
(`*.list`, `*.get`, `*.search`, `*.export`), every catalog mutation
(`products.*`, `customers.*`, `providers.*`, `units.*`, `vatRates.*`,
`categories.*`, `locations.*`, `receiptTemplates.*`, `tenantLocale.*`),
preference toggles (`ai.settings.update`, `fiscalSettings.*`),
notification reads, dashboard reads, and the audit log query API.

## Implementation map

- `packages/server/src/trpc/middleware/commandEnvelope.ts` validates devices and
  envelopes, reserves/replays keys, provides transactional completion, maps
  lock contention safely, and writes best-effort operation-journal evidence.
- `packages/server/src/services/idempotency/idempotencyService.ts` owns the
  reservation state machine, cache TTL, crash-recovery lease, versioned
  completion, and cleanup.
- `apps/web/src/lib/useCriticalMutation.ts` owns the typed closed list, logical
  intent lifetime, duplicate-click coalescing, and retry reuse.
- Sales, cash, inventory, transfers, procurement, workforce, approvals,
  security, modules, peripherals, and loss-prevention routers opt in only via a
  `criticalCommand*Procedure` decorator.
- The operation journal correlates attempts and errors but does not replace the
  domain transaction or authoritative audit/outbox rows.
- Fiscal-enabled sale completion stores a frozen `fiscal_emission_intents` row
  before `completeInTransaction`. A separate worker transaction materializes
  the document, fiscal line snapshots, consecutive advance, and provider outbox
  atomically. Command replay remains read-only and never recreates side effects.

## Amendment history

- 2026-05-02: accepted foundation with device registry, idempotency table,
  middleware, renderer envelope plumbing, and password-change proof command.
- 2026-05-03: expanded to sales, cash, inventory, transfers, and users; added
  typed renderer dispatch, Electron device persistence, request correlation,
  and operation-journal integration.
- 2026-07-14 to 2026-07-16: added staff PIN, attendance, breaks, schedules,
  manager approvals, day-close sign-off, modules, and loss prevention.
- 2026-08-30: added procurement commands and transactional idempotency
  finalization; duplicate clicks, automatic retries, and user retries after an
  uncertain outcome now retain one envelope, the processing lease is separate
  from the successful cache TTL, and SQLite writer contention returns a safe
  retry code.
- 2026-09-02: added `restaurantServices.openCheck`; sale, stock, normalized
  service/check metadata, audit, sync intent, canonical result, and idempotency
  success now share one immediate transaction.
- 2026-09-03: moved draft suspend, resume, discard, table transfer, bill split,
  and module toggle/preset result completion into their domain transactions.
  The renderer now treats post-commit cache or hydration failures as recovery
  states instead of retryable command failures.
- 2026-09-03: made transactional completion mandatory for the explicitly
  migrated real-JWT commands, closed stale-session device re-registration, and added the
  sale-bound fiscal intent so a process exit before the post-commit wake-up
  cannot lose the fiscal obligation.
- 2026-09-04: added explicit attendance reconciliation; frozen plan evidence,
  private events, exclusive attendance claims, minimal local-only effects and
  command completion now share one immediate transaction.
