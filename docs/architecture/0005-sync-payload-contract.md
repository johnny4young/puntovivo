# 0005 — Sync payload contract

**Language:** English · [Español](../es/architecture/0005-sync-payload-contract.md)

> Status: **Accepted** — v1 2026-05-05; v3 transport-policy extension 2026-09-02; v4 operator recovery boundary 2026-09-06
> Affects: every router that emits an entity change for replication; (Operations Center) read surfaces; (chaos suite) acceptance assertions; + multi-store sync negotiation.
> Predecessor ADRs: 0002 (command envelope), 0003 (outbox taxonomy), 0004 (conflict policy).

## Decision

The sync outbox carries a per-row contract that is exhaustively keyed against an entity-type manifest. Every row in `sync_outbox` carries:

- `payload_version` (integer, default 1) — schema-drift guard.
- `idempotency_key` (nullable text) — links the row to its emitting envelope (ADR-0002). Network retries with the same envelope collapse via the partial unique index `(tenant_id, entity_type, entity_id, operation, idempotency_key) WHERE idempotency_key IS NOT NULL`.
- `device_id` (nullable FK to `devices.id`) — provenance for cross-device debugging.
- `depends_on_operation_id` (nullable text, soft FK to `operation_events.operation_id`) — topological ordering hint so consumers apply parents before children.
- `operation_event_id` (nullable FK to `operation_events.id`) — journal trail correlation.
- `priority` (real, default 0) — drains by `(priority DESC, created_at ASC)`.
- `conflict_policy` (`manual | auto_lww`) — per ADR-0004 routing. `manual` for sales/cash/fiscal/inventory/audit; `auto_lww` for catalog/preferences. v1 surfaces the marker; the actual auto-resolution branch is parked for a follow-up.
- `status = local_only` — a terminal support trace for entities that cannot be
  transported safely. It is excluded from pending queues and readiness, and is
  removed only by the tenant retention policy after its cutoff.

The manifest at `packages/server/src/services/sync/contract.ts` is the single source of truth. New entity types added to a writer MUST land an entry in `SYNC_ENTITY_TYPES` + `SYNC_CONFLICT_POLICY` — TypeScript exhaustiveness on `Record<SyncEntityType, ...>` plus a vitest test that scans every router file for `entityType: '...'` literals catch drift at build time.

Consumers negotiate the contract via `sync.getContract()` (manager-or-admin),
which returns
`{ payloadVersion, entities: Array<{ entityType, conflictPolicy, transportPolicy, defaultPriority, operatorPayloadPolicy }> }`.
`transportPolicy` is `outbound | local_only`; consumers must never turn a
`local_only` entry into remote work. This is source-side policy, not an
implemented remote handshake or inbound codec. Queue readers preserve each
historical row's version without reconstructing absent financial snapshots.
Version 3 added the explicit transport policy for the
regulated pharmacy aggregate while keeping its rows terminal on the source
device.

Version 4 advertises exact inventory-value snapshots and the independent
`operatorPayloadPolicy`: `blocked`, `product_metadata_only`, or `existing`.
`existing` means the pre-existing recovery guards still apply, not unrestricted
remote apply. Inventory-owning entities cannot be reconstructed or discarded
through operator-authored queue/conflict JSON. Product recovery permits only
an existing tenant product's allowlisted metadata update; quantity, cost,
valuation cursors, tracking modes and unknown fields are rejected. Domain
transactions still write their complete original outbox intent and its retry
path remains available.

Conflict reads expose `resolutionAvailability` for each choice. Mutations
revalidate tenant/entity bindings and all original queued payloads under an
immediate writer transaction before replacing anything. The pending decision,
queue deletion and replacement enqueue commit together or all roll back.
Deleting a protected queue row separately is also rejected. An unavailable
choice preserves the incident for domain-aware recovery; it is not a UI-only
restriction. The current `sync.push` path acknowledges local intent, not
delivery or atomic application to another database.

## Alternatives Rejected

- **Free-form payload column with policy inferred at consumer side.** Pushes the routing decision out of the source-of-truth tenant, opening a window where two consumers disagree on whether a `customers` row is `manual` or `auto_lww`. The manifest closes that window: the policy is decided at emit time and travels with the row.
- **Separate `sync_outbox_manual` + `sync_outbox_auto_lww` tables.** Doubles the kernel plumbing without buying anything — the same kernel + the same retry policy + the same metadata table apply to both. A single column with an enum is sufficient.
- **Combining the initial contract and every legacy writer cutover.** The original v1 isolated the contract foundation from the `sync_queue` to `sync_outbox` migration. That cutover subsequently shipped through `0017_drop_sync_queue.sql`; it is not pending work.

## Implementation Impact

- **Migration `0016_sync_contract_v1.sql`** creates `sync_outbox` mirroring the `fiscal_outbox` / `hardware_outbox` shape (kernel projection + 6 contract columns + 4 indexes including the partial unique on idempotency_key). A one-shot `INSERT OR IGNORE` copies pending `sync_queue` rows over with sensible defaults so consumer state survives the upgrade. **Migration `0017_drop_sync_queue.sql` (2026-05-05)** drops the legacy table once every writer routes through `enqueueSync` and the eight `sync.*` procedures cut over to `sync_outbox`.
- **`services/sync/contract.ts`** holds the manifest plus
  `resolveConflictPolicy(entityType)`, `resolveSyncTransportPolicy(entityType)`,
  `resolveDefaultPriority(entityType)`, and `buildSyncContractManifest()`.
- **`services/sync/entities.ts`** maps every outbound type to its local table. It is exhaustive, so a new type does not compile without an entry; `null` marks a type that has no table.
- **`services/sync/process-outbox.ts`** is the only consumer of pending rows, for both `sync.push` and the desktop. Unsupported types become `dead_letter` after one attempt and are not selected again until `sync.retry` re-arms them.
- **`services/sync/enqueue.ts`** ships `enqueueSync(ctx, args)` — the helper every writer should call instead of inlining `db.insert(syncQueue)`. Reads the envelope context (`ctx.envelope?.{operationId, idempotencyKey}` + `ctx.deviceId`) when present, looks up `operation_event_id` via the operation_events index, populates the contract, writes one row + one `operation_effects` trail.
- **tRPC procedures** (`sync.getContract` / `sync.peekOutbox` / `sync.retry`) operate on `sync_outbox`. `sync.retry` re-arms only `retrying` / `dead_letter` rows; `queued` / `submitting` / `synced` / `conflict` are no-ops so a drained row is not replayed accidentally. The reset compare-and-swaps on the observed `status` / `attempts` / `updatedAt`; a push that settles, fails or deletes the row between the read and the write turns the call into `CONFLICT` / `STALE_VERSION` instead of overwriting the newer attempt, while a row already requeued by a concurrent retry stays a no-op success. The existing procedures (`status / listQueue / addToQueue / removeFromQueue / listConflicts / push / pull / resolve`) also use `sync_outbox`. Operator writes validate the recovery policy before calling the enqueue helper; trusted domain writers do not pass through this manual recovery surface. `sync.listQueue` + `sync.pull` retain the `payload→data` and `payloadVersion→localVersion` projection for compatibility.
- **Acceptance tests** at `packages/server/src/__tests__/sync-contract-v1.test.ts` cover ordering, retry, duplicate suppression, and manual-conflict-on-high-risk; manifest exhaustiveness tests at `sync-contract-manifest.test.ts` lock the entity → policy mapping against the writer file scan.

## Implementation map

- (this ADR) — Sync contract v1: contract foundation + 3 new procedures + acceptance tests. Shipped 2026-05-05.
- (Shipped 2026-05-05) — Migrated the 19 router inline writers from `db.insert(syncQueue)` to `enqueueSync` (plus 4 application services + 1 dev seed), cut the existing 8 `sync.*` procedures over from `sync_queue` to `sync_outbox`, dropped the legacy table via migration `0017_drop_sync_queue.sql`, and renamed the web client `services/storage/syncQueue.ts` → `offlineQueue.ts` to clear the file-name collision (the IndexedDB ObjectStore name stays `SYNC_QUEUE` to avoid a client-side DB version bump).
- Operations Center. Reads the manifest via `sync.getContract` + the per-row policy via `sync.peekOutbox` to render manual conflicts distinctly.
- Chaos suite. Asserts ordering / retry / dedup invariants under simulated network failures. The contract gives the suite something concrete to assert against.
- Multi-store replication still requires an implemented, validated inbound aggregate codec and transport. The manifest alone does not establish either capability.
