# Architecture Decision Records

**Language:** English · [Español](../es/architecture/README.md)

This directory contains durable decisions that constrain the implementation.
Use [`../ARCHITECTURE.md`](../ARCHITECTURE.md) for the current system overview
and these records for the reasoning behind boundaries that remain active.

## Lifecycle

- **Proposed**: open for review; not yet binding.
- **Accepted**: binding for new and changed code.
- **Superseded**: retained only for historical reasoning and linked to its replacement.
- **Rejected**: retained only when the rejected alternative is likely to recur.

New records use the next four-digit sequence and contain context, decision,
consequences, alternatives, and verification evidence. Implementation schedules,
estimates, and private work queues do not belong in ADRs.

## Decision index

| Record                                                                   | Decision                                   | Status   |
| ------------------------------------------------------------------------ | ------------------------------------------ | -------- |
| [ADR-0001](./0001-local-store-authority.md)                              | Local Store Authority                      | Accepted |
| [ADR-0002](./0002-command-envelope.md)                                   | Command envelope                           | Accepted |
| [ADR-0003](./0003-outbox-taxonomy.md)                                    | Outbox taxonomy                            | Accepted |
| [ADR-0004](./0004-conflict-policy.md)                                    | Conflict policy                            | Accepted |
| [ADR-0005](./0005-sync-payload-contract.md)                              | Sync payload contract                      | Accepted |
| [ADR-0006](./0006-local-data-security.md)                                | Local data security                        | Accepted |
| [ADR-0007](./0007-module-activation.md)                                  | Module activation                          | Accepted |
| [ADR-0008](./0008-authority-node-runtime-modes.md)                       | Authority Node runtime modes               | Accepted |
| [ADR-0009](./0009-money-storage-and-validation.md)                       | Money storage and validation               | Accepted |
| [ADR-0010](./0010-labor-overtime-policy.md)                              | Labor overtime policy                      | Accepted |
| [ADR-0011](./0011-product-search-vectors.md)                             | Product search vectors                     | Accepted |
| [ADR-0012](./0012-audit-chain-external-freshness.md)                     | Audit chain external freshness             | Accepted |
| [ADR-0013](./0013-quotation-conversion-and-supplier-payables.md)         | Quotation conversion and supplier payables | Accepted |
| [ADR-0014](./0014-normalized-sale-returns-and-store-credit.md)           | Normalized returns and store credit        | Accepted |
| [ADR-0015](./0015-retail-counts-and-replenishment.md)                    | Retail counts and replenishment            | Accepted |
| [ADR-0016](./0016-server-authoritative-promotions-and-customer-value.md) | Promotions and customer-value tenders      | Accepted |
| [ADR-0017](./0017-vertical-profiles-site-gs1.md)                         | Vertical profiles and site GS1 authority   | Accepted |
| [ADR-0018](./0018-lot-procurement-and-transformations.md)                | Lot procurement and transformations        | Accepted |
| [ADR-0019](./0019-pharmacy-policy-evidence-and-lot-custody.md)           | Pharmacy policy and regulated lot custody  | Accepted |
| [ADR-0020](./0020-restaurant-service-check-model.md)                     | Restaurant service and check model         | Accepted |
| [ADR-0021](./0021-durable-kitchen-preparation.md)                        | Durable kitchen preparation                | Accepted |
| [ADR-0022](./0022-reservation-fulfillment-boundary.md)                   | Reservation and fulfillment boundaries     | Accepted |
| [ADR-0023](./0023-signed-external-order-inbox.md)                        | Signed external order inbox                | Accepted |
| [ADR-0024](./0024-effective-employment-terms.md)                         | Effective employment terms                 | Accepted |
| [ADR-0025](./0025-operational-employee-absences.md)                      | Operational employee absences              | Accepted |
| [ADR-0026](./0026-recurring-employee-availability.md)                    | Effective recurring availability           | Accepted |
| [ADR-0027](./0027-recurring-schedule-publication.md)                     | Recurring schedule publication             | Accepted |
| [ADR-0028](./0028-employee-shift-exchanges.md)                           | Consent-bound shift exchanges              | Accepted |
| [ADR-0029](./0029-attendance-reconciliation-and-operational-cost.md)     | Attendance reconciliation and labor cost   | Accepted |
| [ADR-0030](./0030-colombia-pre-payroll-evidence.md)                      | Colombia pre-payroll evidence              | Accepted |
| [ADR-0031](./0031-human-review-of-ai-payment-proposals.md)               | Human review of AI payment proposals       | Accepted |
| [ADR-0032](./0032-embedded-server-worker-thread.md)                      | Embedded server in a worker thread         | Accepted |
| [ADR-0033](./0033-desktop-stack-stays-on-electron.md)                    | Desktop stack stays on Electron            | Superseded |
| [ADR-0034](./0034-server-worker-restart.md)                              | Restart the server worker after a crash    | Proposed |
| [ADR-0035](./0035-backups-off-the-main-thread.md)                        | Build backup bundles off the main thread   | Proposed |
| [ADR-0036](./0036-mid-day-register-handoff.md)                           | Mid-day register handoff                   | Accepted |
| [ADR-0037](./0037-guided-day-close.md)                                   | Guided day close                           | Accepted |
| [ADR-0038](./0038-register-zones-by-profile.md)                          | Register zones by business profile         | Accepted |
| [ADR-0039](./0039-serial-scale-reader.md)                                | Serial scale reader in the main process    | Accepted |
| [ADR-0040](./0040-owner-web-push.md)                                     | Owner web push from the local server       | Accepted |
| [ADR-0041](./0041-single-canonical-drizzle-snapshot.md)                  | Single canonical Drizzle snapshot          | Accepted |
| [ADR-0042](./0042-rust-backend-strangler-and-webview-path.md)            | Rust backend strangler and WebView path    | Accepted |

## Reusable implementation patterns

Patterns document proven implementation shapes that support more than one
architecture decision. They are not chronological and do not contain planning
ownership metadata.

| Pattern                                              | Companion decisions          | Code                                              |
| ---------------------------------------------------- | ---------------------------- | ------------------------------------------------- |
| [Operation Journal](./patterns/operation-journal.md) | ADR-0001, ADR-0002, ADR-0003 | `packages/server/src/services/operation-journal/` |
| [Outbox Kernel](./patterns/outbox-kernel.md)         | ADR-0003                     | `packages/server/src/lib/outbox/`                 |

## Documentation boundary

Public architecture documents describe current constraints and stable reasoning.
Private planning, handoffs, prioritization, and estimates belong in an ignored
private planning artifact. Feature guides must link to code, tests, or an
ADR—not to internal ticket identifiers.
