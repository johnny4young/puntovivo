# Pattern: Outbox Kernel

**Language:** English · [Español](../../es/architecture/patterns/outbox-kernel.md)

> Status: Active
> Companion ADRs: [ADR-0003](../0003-outbox-taxonomy.md)
> Code: `packages/server/src/lib/outbox/`

The **outbox kernel** factors the mechanical lifecycle of an
asynchronous fan-out queue (claim → process → complete | retry |
dead-letter) into a reusable factory. Concrete fiscal, hardware, webhook and operational-alert outboxes compose the
kernel with their own table, status enum, and retry policy; kitchen invalidation
uses its separate synchronous fenced path. ADR-0003 also describes sync and
payment outboxes, whose current workers do not compose this kernel.

## What

A factory and worker function that abstract:

- **Atomic claim** via the `status` + `claim_token` predicate —
  two workers can poll the same outbox concurrently and only one
  wins per row. Acknowledgments require the same tenant, row, processing status
  and claim token; an old worker cannot finish a replacement worker's attempt.
- **Explicit processing state** — `claimNext()` moves rows from
  `queued` / due `retrying` into the concrete outbox's processing
  status (`submitting`, `processing`, etc.) while also setting the
  worker lock.
- **Retry budget** with a per-outbox `OutboxRetryPolicy` —
  bounded exponential backoff by default for fiscal and hardware,
  and a separate webhook schedule.
- **Lifecycle terminals** — once a row is in a terminal state
  (`succeeded`, `dead_letter`, etc.), the kernel refuses further
  transitions.
- **Recoverable vs permanent** failure handling — non-recoverable
  errors dead-letter immediately regardless of remaining budget.
- **Worker function** — `tickOutbox()` runs one claim → process →
  complete | fail cycle and exposes the outcome to the caller, including
  `lost_claim` when a response has been superseded.

The kernel does NOT own:

- The concrete outbox table — each outbox declares its own with
  the SHARED columns (id, tenantId, status, payload, attempts,
  nextRetryAt, lastError, claimToken, lockedAt, etc.) plus
  per-outbox extras (`fiscal_document_id`, `peripheral_id`, etc.).
- The status enum — concrete outboxes ship their own (fiscal has
  `contingency`, payment has `settled`, hardware has `failed`).
- The wall-clock loop — workers can run on `setInterval`, after
  each enqueue, or on a Bull-style scheduler. The kernel just
  exposes `tickOutbox()` as the unit of work.

## Why

Concrete outboxes share lifecycle mechanics: claim, retry,
backoff, dead-letter and last-error normalization. ADR-0003 explicitly
rejected "one outbox per procedure" and "one monolithic outbox
table" — the kernel is the third path. Each outbox keeps its own
table (so the schema is honest about each lifecycle's quirks) but
inherits the shared mechanics while retaining domain-specific provider handling.

Without the kernel, each adopting worker would reimplement attempts++,
nextRetryAt math, claim_token guards and dead-letter transitions, creating
copies that drift over time. With the kernel, the mechanics live once and concrete outboxes
focus on their domain logic (the actual fiscal emit, hardware delivery or
webhook POST).

## Lifecycle (illustrative fiscal shape from ADR-0003)

```
       enqueue
           │
           ▼
        ┌──────────┐
        │  queued  │◄──────────────── claimNext (ready row)
        └────┬─────┘
             │ claimNext()
             ▼
        ┌──────────────┐
        │  submitting  │
        └──────┬───────┘
               │
       ┌───────┴─────────┐
       ▼                 ▼
    process()         process()
    returns ok        returns fail
       │                 │
       │      ┌───── recoverable ─────┐
       ▼      ▼                       ▼
 ┌───────────┐  ┌────────────┐   ┌─────────────┐
 │ succeeded │  │  retrying  │   │ dead_letter │
 └───────────┘  └────┬───────┘   └─────────────┘
   (terminal)        │ nextRetryAt arrives
                     │
                     └─► claimNext picks it up again
```

The diagram uses generic success terminology; the fiscal kernel maps success
to accepted. Terminal states are configured per outbox (no further transitions
allowed), for example:

- `succeeded`
- `dead_letter`
- `failed` (only some outboxes; e.g. hardware)

## When to use it

Build a concrete outbox **only when** the side effect:

1. Cannot block the primary transaction (fiscal emit, payment
   charge, webhook delivery — all may take seconds/minutes/hours
   to confirm).
2. Has retry semantics distinct from the next sale (a 5xx from
   DIAN should not pause the next click; the kernel reschedules
   without blocking).
3. Carries enough state that an in-memory queue would lose
   correctness on restart (Electron crash mid-charge,
   OS reboot, dev server kill).

Do NOT build an outbox for:

- Synchronous side effects that MUST happen inside the primary
  transaction (e.g. inventory movements that fail the sale if
  stock is insufficient — those belong inside `db.transaction`).
- Read-only queries.
- Single-shot computations with no retry semantics (use a regular
  service function).
- Cases that fit into existing infrastructure better (e.g. an
  audit log — that's already covered by `audit_logs`).

## Defining a concrete outbox (example)

A concrete outbox composes the following shape:

```ts
// packages/server/src/db/schema.ts
export const fiscalOutbox = sqliteTable(
  'fiscal_outbox',
  {
    id: text('id').primaryKey(),
    tenantId: text('tenant_id')
      .notNull()
      .references(() => tenants.id),
    status: text('status', { enum: fiscalOutboxStatusEnum }).notNull().default('queued'),
    payload: text('payload', { mode: 'json' }),
    payloadVersion: integer('payload_version').notNull().default(1),
    attempts: integer('attempts').notNull().default(0),
    nextRetryAt: text('next_retry_at'),
    lastError: text('last_error', { mode: 'json' }),
    priority: real('priority').notNull().default(0),
    claimToken: text('claim_token'),
    lockedAt: text('locked_at'),
    createdAt: text('created_at').notNull(),
    updatedAt: text('updated_at').notNull(),
    // Per-outbox extras live alongside the shared shape:
    fiscalDocumentId: text('fiscal_document_id').notNull(),
    providerId: text('provider_id').notNull(),
  },
  table => [/* indices */]
);

// packages/server/src/services/fiscal/fiscal-worker.ts
import {
  BOUNDED_EXPONENTIAL_BACKOFF,
  createOutboxKernel,
  tickOutbox,
} from '../../lib/outbox/index.js';

export const fiscalOutboxKernel = createOutboxKernel<FiscalOutboxStatus, FiscalPayload>({
  table: fiscalOutbox,
  kind: 'fiscal',
  initialStatus: 'queued',
  processingStatus: 'submitting',
  succeededStatus: 'accepted',
  retryingStatus: 'retrying',
  deadLetterStatus: 'dead_letter',
  terminalStatuses: ['accepted', 'dead_letter', 'rejected'],
  retryPolicy: BOUNDED_EXPONENTIAL_BACKOFF,
});

// Worker daemon (runs every 30 seconds inside the embedded server):
export async function fiscalWorkerTick(db, tenantId) {
  return tickOutbox(db, tenantId, {
    kernel: fiscalOutboxKernel,
    workerId: `fiscal-worker-${process.pid}`,
    loggerLabel: 'fiscal-outbox',
    process: async ({ row }) => {
      try {
        const result = await emitToProvider(row.payload);
        return {
          ok: true,
          persist: tx => {
            persistProviderResult(tx, row, result);
          },
        };
      } catch (err) {
        return {
          ok: false,
          error: normalizeProviderError(err),
        };
      }
    },
  });
}
```

The kernel handles claim/retry/dead-letter; the concrete worker supplies network
processing, synchronous persistence, and scheduling. Provider-error normalization
must not wrap the later persistence transaction.

## Retry policies

The kernel ships `BOUNDED_EXPONENTIAL_BACKOFF` as the canonical default, with
stages `1m → 5m → 15m → 1h → 6h → 24h` and a six-attempt cap. The kernel
increments attempts before checking that cap: the sixth failed attempt moves
to dead-letter, so the default cap prevents scheduling the final 24-hour stage:

```ts
import { BOUNDED_EXPONENTIAL_BACKOFF } from '../../lib/outbox/index.js';
// maxAttempts: 6, exponential, sized for human-scale provider outages.
```

Each concrete outbox can ship its own:

- **Hardware**: defaults to the same bounded exponential policy, with an
  injectable policy for the concrete worker; exhausted failures dead-letter.
- **Webhook**: uses 30s → 2m → 10m → 1h → 6h, with a six-attempt cap.
- **Payment**: the current worker performs housekeeping and injected statement
  imports, not charge dispatch through this kernel. A live charge retry policy
  is not an implemented capability.

## Multi-tenant invariant

Every kernel method takes `tenantId` explicitly. Concurrency tests
verify that two parallel `claimNext` calls scoped to different
tenants never grab the same row, even if both rows happen to share
priority + createdAt. The `peek` helper is also tenant-scoped — no
cross-tenant inspection at the kernel layer.

## Concurrency: status + claim_token contract

Two workers polling the same outbox simultaneously is the expected
case (a foreground worker driven by the renderer + a background
worker driven by setInterval). The kernel's atomic claim works as
follows:

1. SELECT the next eligible row (by priority + createdAt + retry
   schedule) whose `claim_token` is null and whose status is
   `initialStatus` or due `retryingStatus`.
2. UPDATE that row to `processingStatus` while setting
   `claim_token` and `locked_at`, guarded by
   `id = ? AND tenant_id = ? AND status = <candidate status> AND claim_token IS NULL`.
   If the UPDATE returns `changes = 0`, another worker beat us to
   it or the row completed before our claim — the worker returns
   `null` and tries again on the next tick.

`claim_token` is the technical lock. `status` is the operator-facing
lifecycle that fiscal/payment/hardware screens and Operations Center
can explain to support.

### Fenced settlement and intermediate progress

`complete`, `fail`, and `deadLetter` require `{ id, tenantId, claimToken }` and
only mutate the matching processing row. Completion and dead-letter return a
boolean; failure returns an `applied` discriminant. A false result is lost
ownership, not a provider failure, and does not consume a retry or revive a
terminal row. These acknowledgment methods are synchronous.

`defer` releases an owned row into a waiting state with its next check time and
without consuming a retry. `claimRow` claims one known row, for a worker that
orders its waiting rows by something other than priority and age.

`tickOutbox` performs the acknowledgment, the processor's optional `persist(tx)`
callback, and optional `onSettled(tx, outcome)` inside one `BEGIN IMMEDIATE`
transaction. If persistence throws, all three roll back; the exception stays a
local persistence failure rather than becoming a fiscal provider rejection.
Callbacks return `undefined`, not a Promise, and must use the received `tx`.
Network work is outside the writer transaction.

For effects needed before final settlement, `mutateIfOwned(tx => ...)` checks
ownership and runs the synchronous mutation under the same immediate writer.
Webhooks retain per-destination success before sending to the next subscriber;
retries do not resend already-delivered destinations. Webhook and operational
alert workers recheck ownership after DNS and before transport. Operational
alert attempt creation and final evidence are fenced, so a late response cannot
overwrite an attempt already marked interrupted by recovery.

Fiscal document status and CUFE commit with the owning acknowledgment. The
optional accepted webhook event and health metadata retain their existing
best-effort behavior through synchronous nested savepoints: their failure must
not undo fiscal acceptance or cause a second provider submission. Optional event
delivery is not a substitute for the durable fiscal obligation.

This protects local persisted results, not exactly-once external delivery. A
crash after a remote effect but before the local commit can still cause another
attempt. Keep stable idempotency keys, frozen fiscal inputs and numbering.
Kitchen invalidation retains its separate synchronous fenced delivery path.

## Outbox metadata table

`outbox_metadata` is the cross-outbox health surface. Each
concrete outbox refreshes its row periodically with
`pendingCount`, `oldestPendingAt`, `lastSuccessAt`, and
`lastFailureAt`. This is a shared health snapshot, not an exclusive read
contract for the Operations Center. Operations also reads concrete domain
tables for attention counts and payment health.

The kernel exposes `recordSuccess`, `recordFailure`, and
`refreshPendingCount` helpers. Success/failure writes are synchronous and belong
in the owning `onSettled` transaction; periodic pending-count refresh is separate.
These are NOT called automatically — concrete outboxes opt in.
That keeps the kernel decoupled from the metadata table; each concrete worker
owns its integration.

## Relation to other patterns

- **[Operation Journal](./operation-journal.md)** — outbox rows
  carry `operationId` in their payload; workers writing
  `operation_effects` (success) or `operation_errors` (failure)
  against the originating event close the trail end-to-end.
- **Command Envelope (ADR-0002)** — critical mutations enqueue
  durable domain outbox rows INSIDE the primary transaction through services.
  Provider delivery and worker wake-up happen after commit.
- **Local Store Authority (ADR-0001)** — outbox rows live in the
  local SQLite. Workers process them locally. Any upstream synchronization
  follows the separate sync admission contract; the kernel itself never
  reaches over the network.
