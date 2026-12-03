# Puntovivo Project Status

**Language:** English · [Español](es/PROJECT-STATUS.md)

> Updated: 2026-12-03. This is the public source of truth for shipped
> capabilities and release readiness. Internal prioritization, estimates, and
> execution notes stay in an ignored private planning artifact.

## Product position

Puntovivo is a local-first POS for Latin American retail. Its first production
wedge remains Colombian stores with one to ten sites. Restaurant, ferretería,
carnicería, and pharmacy now have explicit operating-profile entry points over
that retail core, not separate claims of legal or vertical certification.
Production sale is still gated by fiscal certification and physical-hardware
validation.

## Shipped capability baseline

The current validated candidate includes:

- barcode-first sales, suspended carts, split tenders, normalized full or
  partial returns by line and quantity, linked replacement sales for exchanges,
  customer store-credit issuance and redemption, loyalty earning and
  redemption, voids, receipt reprints, credit sales, manager approval controls
  whose checkout requests show the approver the requester's discount limit, the
  sale's margin with and without the discount, and the customer's usual cadence
  and discount, server-authoritative promotions supporting percentage,
  fixed-amount, and buy-X-get-Y (`NxM`) rules with recurring day/hour schedules,
  explicit lifecycle, and frozen line evidence, multi-SKU combo/kit bundles with
  atomic component stock deduction and reversal, shelf/barcode label generation
  (A4/Letter PDF sheets and thermal ZPL/TSPL output), and a
  human-controlled WhatsApp receipt handoff that renders text plus an optional
  local PNG without background delivery;
- a cash charge that leads with the change: Exact and round-amount keys, an
  on-screen keypad for the amount received, and the change as the largest
  figure with one way to hand it over in the tenant currency's bills and coins.
  After the sale, a strip offers print, WhatsApp, the receipt or no receipt
  while the register is already back on the scanner. Till counts use the same
  bills and coins;
- one focused state per tender in the charge: a split lists each method with its
  reference and fills what is left or half and half; a credit sale shows the
  customer's debt against the cupo, takes part in cash now and names both
  amounts on Confirm. On the register itself the customer's debt and cupo sit
  under the ticket with Abonar, which takes the payment into the open drawer
  as cash, and Fiar (A crédito for hardware) beside Cobrar says what the
  account would come to; the electronic invoice keeps the NIT and its
  verification digit apart, fills a saved buyer from the typed number and says
  the invoice queues when offline;
- hardware selling on the register: product search names the site with the
  most stock after this one and lists the other units with their price, each
  one a tap from being picked; a ticket line switches unit in place, marks
  products cut to measure and service lines, and strikes the list price beside
  a cheaper tier price. A ticket from a quotation says prices and terms are
  locked and how many days the quotation still holds, and Entregar en obra
  sends the charged sale out as a delivery with the customer's address filled
  in. Measured lines count as one article;
- selling from a phone: a search field with a camera scan button that reads
  retail barcodes on the device in any secure phone browser, with a torch where
  the camera has one, the site's quick keys as chips, one
  line per item that opens its keys on a tap, and the total with Cobrar,
  Suspender, Fiar and the suspended sales pinned to the bottom edge. Status
  banners give way to a register pill; only a blocker stays above the sale. The
  WhatsApp receipt card previews the exact message and keeps the image a
  separate choice, handed to the share sheet on touch devices;
- operator-first task navigation, command search, guided business setup, and
  plain-language readiness and recovery surfaces for non-technical staff. The
  vertical readiness card derives bounded, tenant-scoped facts for the selected
  operating profile and deep-links missing setup; it is advisory and never
  claims legal, hardware, or production certification;
- an opt-in Customer Display for sales roles, enabled by an administrator and
  opened as a named browser window or one reusable sandboxed Electron window.
  Its versioned customer-visible sale content allowlists only display name,
  unit, quantity, prices, discount, line total, and sale totals. The opaque
  envelope is scoped to one tenant, site, and open cash session behind a random
  local pairing capability. The independently booted display mounts no auth,
  tenant or tRPC provider; register discovery consumes only paired local
  projections and excludes employee identity, cash balances, shifts,
  denominations, and template configuration. Stale, malformed, offline,
  switched-register, failed-window, and logout states hide prior data or fail
  with bounded copy. Its bootstrap also omits Web Vitals delivery, so the
  auxiliary renderer makes no application-API request. Opening the Electron
  surface additionally requires a currently registered main-process session;
  stale or pre-login renderers cannot create an auxiliary window. The Electron
  surface uses a dedicated zero-capability preload rather than the main POS
  bridge. This is a local second-screen workflow, not a physical-display driver
  or hardware certification claim;
- active declarative receipt templates shared by live preview, browser/Electron
  system printing, server and hub-client ESC/POS output, with native QR/Code
  128 symbols, immutable fiscal evidence, sale-time display, business identity,
  template-layout, logo-source, and locale snapshots for ordinary reprints,
  configured printer code pages, and a safe legacy fallback for sales completed
  without a configured template; authenticated desktop system-printer selection
  saved per business on each computer, explicit test tickets, and network-only
  ESC/POS setup guidance. Direct USB/serial ESC/POS and physical-printer
  certification remain unavailable;
- cash-session accountability, blind close, audited movements, day-close
  evidence, anomaly signals, and immutable manager sign-off;
- mid-day register handoff: from the register, Hand over shift counts the
  drawer blind by denomination, shows the shift's sales, the suspended sales
  that pass on, returns still waiting for approval, low change and a missing
  printer, takes a note for the next cashier and signs with the staff PIN when
  there is one. Receive keeps the counted drawer and recounts it against that
  count, showing whether it matches, or starts a new drawer with its own float;
  the next cashier reads the note, can resume a passed sale and record the
  change brought to the drawer, and signs to start selling. Hoy shows the
  handoff each register came from and the registers still waiting to be
  received;
- guided day close inside Hoy: Close the day walks the manager through count,
  compare and sign. It shows the cash to deposit, card and transfers, the cash
  difference and the day's sales over an hour-by-hour arc, then lists the
  registers still open, gives every register difference an inline reason
  (wrong change, unrecorded withdrawal or other with a note), lets each
  suspended sale be discarded or left for tomorrow, and shows DIAN documents in
  progress and high anomalies without blocking. A difference without a reason
  or an unresolved suspended sale now blocks signing on every surface. The
  manager signs with a finger on screen or with the staff PIN, the day shows a
  sealed stamp, the signature method is stored with the evidence and its PDF,
  and a totals-only summary opens in WhatsApp for the owner;
- site-owned inventory, units, lots, FEFO, expiry suggestions that remain
  informational until a manager converts them into an explicit lot-bound
  promotion, serialized products, warranty lookup, variant matrices, purchases,
  supplier returns, and exact inter-site transfers. Direct purchases and order
  receipts require complete concrete lot identity for lot-tracked lines;
  returns and voids debit only frozen receipt provenance, while transfers
  preserve batch, expiry, effective status, cost, destination layer, and
  explicit discrepancy. Stock, lot, and serial modes remain frozen while a
  deferred transfer holds physical custody in transit. A missing site balance
  means zero at that physical site; tenant-wide totals never seed another
  site's row. Normalized sale returns and full sale reversals restore the
  frozen lot cost into the current layer while preserving expiry or quarantine,
  including when a later receipt changed the batch's weighted cost. Purchase
  detail and its return composer distinguish the quantity not yet returned
  from the quantity physically available at the receiving site, including
  exact lot and serial provenance. Managers can run site-scoped blind physical
  counts for ordinary stock, exact lot quantities, and scanned serials. Approval
  requires an unchanged balance, identity snapshot, and applicable valuation
  basis. Exact integer-cent carrying values preserve residual value through
  fractional transformations, sale returns, supplier reversals, transfers, and
  counts; inventory cost and commercial cost of goods remain separate. A
  historic unknown value remains unknown until an explicit supported adoption,
  rather than being invented during migration. Stock and expiry summaries use
  the adopted values, including known zero, with a legacy fallback only when
  evidence is absent. Tracking changes require reconciled stock, reservations,
  and carrying value at every site. Unknown identities require
  receipt; counts preserve blocked lot states and quarantine rediscovered depleted
  lots. Missing serials retain their prior stock state, cost, and warranty for
  exact recovery. Expected serial identities stay hidden until submission. Minimum-stock shortages produce site-scoped
  replenishment suggestions; an operator chooses the supplier and creates a
  draft purchase order with no stock or payable effect, then submits it
  explicitly before receipt. Lot- and serial-tracked drafts are allowed because
  the receiving command captures and revalidates their physical identity; no
  order is placed automatically. Purchase, inventory-order, transfer, and
  transformation stock commands atomically bind their audit, sync outbox,
  canonical replay result, and idempotency completion; movement history
  defaults to the active site but can expose all sites plus honestly
  unattributed legacy rows. Service items round-trip through catalog imports
  and exports, remain sellable, and are excluded from inventory procurement at
  both search and server-write boundaries;
- selectable hardware and butchery profiles that only shape module surfaces
  and never rewrite a tenant catalog. Explicit create-product templates cover
  length, serialized or lot-managed hardware and weighted or packaged butcher
  cuts by resolving existing units. Product, alternate-unit, sale, purchase,
  and order controls retain quantities down to `0.001`. Active-site keyboard-
  wedge scanners can map in-store prefixes 20–29 to weight or price, and the
  server—not the renderer—owns that interpretation. Missing maps preserve the
  historical layout and corrupt active maps fail closed to ordinary EAN lookup.
  Weight labels require a classified mass base unit, convert from kilograms to
  that unit, cannot silently resolve a packaging barcode, and accumulate
  successive weighed packages. Whole-package price labels retain different
  encoded prices as distinct sale lines through suspend/resume and support a
  per-site configurable price divisor (whole-peso or cent scale labels). A cashier must
  consume a manager grant bound to the exact checkout before completing any
  off-catalog price; the checkout preflight rereads the current tenant catalog
  or frozen draft snapshots instead of trusting renderer metadata. Manager/admin
  roles retain direct authority. Embedded GS1 interpretation is disabled when
  no active site exists;
- quick keys for items without a barcode, shared by every register of a site
  and by the touch POS, where they open first. Managers and administrators
  choose up to eight from the register, and name, colour and order them;
  cashiers use them. An amount key asks for the value and sells the quantity it
  buys at the catalog price, so it never becomes an off-catalog price. A site
  without keys offers what it sold most, topped up from the catalog, and a
  browser's former local favourites seed it once;
- one incident sheet on F9 (or the Novedad key and `/` in the scan field) over
  the open ticket: return, void, price check, out of stock, product without
  barcode, shelf price mismatch, cash in or out, reprint and calling the
  manager, each on a fixed letter. Stockout, barcode, price and call reports
  land on the manager's Today pending queue until resolved, a stockout with the
  other site holding the most stock, and the sheet names today's last incident;
- a return sheet over the open ticket from the Devolución key, `/` or the
  incident sheet: the cashier scans or types the receipt, or picks one of
  today's sales at the site, ticks the lines and quantities that come back,
  picks a reason and sees the refund as it was paid. When the refund needs a
  manager (always for cashiers, or past a shift limit, which the sheet names)
  the cashier asks for approval and keeps selling, or a manager enters a PIN at
  the till; an exchange opens the linked replacement sale;
- by-weight products ask how much they weighed when tapped or picked on the
  register and the touch POS: quarter, half and one kilogram keys, a sale by
  value that buys the quantity to 0.001 at the line's price after tier,
  discount and tax, or a typed weight, with a live weight and amount readout. Picking another weight
  corrects the same line. The weight and value register zone turns it on;
- transfer destinations per site: Bre-B keys, Nequi and Daviplata numbers and
  bank accounts, up to six, each with a label the administrator chooses and
  edits under payment settings. Charging by transfer shows the site's QR for
  the whole total, mirrored on the customer display when it is on: the bank's
  own EMVCo QR read with the scanner is shown as stored, otherwise the QR spells
  out the destination and the amount. The cashier types the last digits or the
  voucher reference before confirming, and it is saved with the payment and
  printed on the receipt. Every QR shown is recorded with its site, amount and
  destination, and the completed sale links its transfer payment to it with
  that destination frozen; unused QRs expire after 24 hours. Each transfer
  payment carries a status, Operations records manual deposits and adds them up
  in exact cents (surplus and deposits against rejected or cancelled charges
  are kept as evidence, never applied), and the receipt and the day close show
  what is confirmed, pending and unapplied per destination. Transfers are still
  confirmed by hand: the drawer confirms by itself only when a wallet provider
  ships a live integration and has its credentials, and no provider does yet,
  and no bank feed brings deposits in. A site with a destination no longer
  reports that only cash is configured;
- profitability by payment method: revenue, cost of goods sold, gross profit,
  fees, net profit and margin per payment method and per transfer destination,
  with mixed payments split to the cent and returns subtracted on their own
  date, filtered by site, payment method and local date presets, and exported
  to CSV. Per-method fee rates are frozen on each payment at sale time. The day
  close shows the same split live, outside the signed evidence, to
  administrators by default and to managers only when the owner allows it;
- site-scoped reservations with capacity/overlap checks, explicit arrival and
  reservation-to-check seating without empty sales; versioned delivery creation,
  courier dispatch and cancellation from UI, with no implicit charge or refund;
  signed external-order intents with durable replay/cancellation evidence,
  administrator-managed sealed connectors, explicit local-price acceptance into
  suspended sales and operator-controlled reversal. These graphs remain local-only;
  the generic sender simulator does not establish real aggregator compatibility;
- restaurant table service backed by the ordinary sale kernel. Voice Ordering
  and the traditional POS can atomically open a table-linked draft together
  with one normalized service, independent check, bounded diners, course,
  submitted round, line assignment, and structured modifier snapshot. Mobile
  Waiter and Voice Ordering can edit up to twenty distinct modifiers per line,
  including quantities and per-unit surcharges, without merging customized plates. One
  table visit can expose every simultaneous check; the established guest count
  and table capacity are enforced server-side. Completion, discard, adding
  subsequent rounds directly onto an open check, a whole unshared-service table
  move, and same-table check splits (by item, equal parts, or shared dish,
  accessible to cashiers and waiters) keep sale and service state aligned under
  serialized writes; implicit party splitting or merging between tables fails
  closed. Operators can print a non-fiscal precheck with suggested voluntary tip
  and Ley 1935/2018 notice without advancing fiscal numbering, route station
  thermal comandas (kitchen/bar) through the hardware outbox on round
  submission, and deduct recipe and modifier bill-of-materials ingredients
  automatically on completion. Settlement requires exact coverage of every
  frozen sale line, and splitting reconciles header adjustments, totals, and
  provisional payment rows without dividing loyalty or store-credit evidence.
  Price tier, stock, taxes, receipts, returns, cash session, and audit continue
  through the shared retail rules. Legacy open drafts on active tables,
  including drafts resumed when an upgrade occurs, are adopted conservatively
  without inventing diners or kitchen history; drafts
  attached to archived tables remain available through legacy recovery rather
  than silently reactivating the table. Dine-in cannot be disabled while open
  table work exists, and resume compensates a local hydration failure by
  restoring the original suspension. Same-site cashiers can take over and
  settle a normalized check while generic retail drafts remain private; the
  receipt and audit retain distinct opener and settlement identities. Table
  catalogs search on the server before deterministic pagination, the floor map
  reads a bounded summary of every active table with its seated time, amount,
  party, checks, unsent round, staff-set bill request and next reservation, and suspended work pages through
  the complete recoverable result set instead of hiding excess rows. Fresh and
  resumed drafts record actor-and-device claims; every lifecycle mutation
  enforces the active actor, logout parks all actor claims, and staff switch
  parks only the current terminal before identity rotation. A monotonic
  per-device identity generation and the JWT session version are rechecked
  inside critical sale transactions, closing the in-flight switch/logout race.
  Ordinary registration cannot reclaim a terminal now bound to another active
  actor; logout and password rotation clear all bindings for the revoked actor
  and advance their generations.
  Legacy sales routes cannot assign, move, or split work onto tables while
  `dine-in` is disabled. Lost local state
  can recover the actor's durable claim, while a failed logout preserves its
  owner-keyed recovery copy. Mobile Waiter and
  Voice Ordering require their surface module plus `dine-in`;
- durable kitchen preparation with configurable site stations and product/category
  routing, immutable submitted lines, versioned preparation/recall, void events,
  current split/table destinations and same-ticket notification resend. The sale
  transaction persists preparation and its invalidation outbox together; worker
  restart retries notifications without creating another cooking ticket. The board
  identifies the site, refreshes peer configuration and disables stale/offline
  actions. This is local durable state, not guaranteed delivery to physical hardware;
- global or site-owned inventory recipes for assembly, disassembly, cutting,
  portions, and prepared products. Executions freeze exact actual inputs and
  lots, new output lots, primary/by-product/remnant roles, per-input and per-lot
  waste, deterministic cost distribution, both resulting product cost bases,
  actor, movements, audit, and replay evidence in one transaction. The same
  transformed cost basis feeds inventory list/count valuation after reload.
  Managers can inspect that snapshot and can void only while every output
  balance revision, both product costs plus their revision, and lot remain
  untouched;
- a selectable pharmacy profile with a tenant-scoped medicine extension,
  indexed commercial/generic/ingredient/manufacturer/registration search,
  server-effective country policy, professional authorizations, sealed minimal
  prescription evidence, deterministic quantity consumption, immutable
  dispensations, append-only lot-state events, quarantine, cold-chain incident,
  recall, release, destruction, supplier return, and affected-sale lookup.
  At the register, medicine search results and ticket lines show the FEFO lot,
  near-expiry lots to sell first, the sale class, per-dose generic equivalent
  savings, customer allergy and duplicate active-ingredient cart alerts, and
  each prescription or controlled line shows its approved evidence before Cobrar.
  Colombia v1 permits OTC and requires current customer, evidence, and an
  effective authorized employee for prescription products. Controlled medicines
  remain fail-closed by default until an administrator records an active FNE
  Resolution 1478/2006 authorization backed by a valid pharmacist; once enabled,
  receipts, dispensations, returns, voids, transfers, counts, and fractionations
  record immutable entries in a monthly printable FNE ledger. Pharmacies also
  have regulated lot fractionation (box to blister to tablet) preserving batch,
  expiry, sanitary registration, integer-cent valuation, and bidirectional recall
  propagation, a daily Resolution 1403/2007 environmental temperature and humidity
  logbook with printable inspection reports, an official INVIMA/CUM CSV catalog
  importer, and DSAR-covered patient allergy records. Prescription operation in
  countries without a reviewed adapter remains fail closed. A still-valid prescription whose frozen professional approval
  expires or is revoked stays blocked until an authorized employee explicitly
  re-approves the same sealed evidence. Purchases, transfers, returns, voids,
  and sale completion preserve non-sellable lot state and exact custody;
  ordinary transformations reject medicines rather than inventing a regulated
  preparation workflow;
- customers, suppliers, quotations, catalog administration, launch imports of up
  to 2,000 products per file (with three price levels and Windows-encoded CSV
  support) with versioned profiles for locally tested Loyverse, Alegra, Siigo,
  World Office, and Mónica export layouts plus fail-closed generic fallback,
  privacy export/anonymization, and data-retention controls. An accepted
  quotation can enter a term-locked POS workspace and convert exactly once
  through the normal sale transaction; the immutable quotation-to-sale link,
  inventory effects, status, and audit commit together. Purchase orders can be
  printed for the supplier preserving the ordered unit; purchases can record the
  receiving document and attach its image with in-app preview and audit logging.
  Supplier accounts expose explicit invoices, consolidation of multiple purchases
  into a single supplier invoice (netting returns before reconciling), opening
  balances, due-date aging, fully allocated payments and credits, and a running
  statement to managers and administrators without widening supplier-catalog
  administration. Historical purchases never become debt through an inferred
  backfill. Importer names identify mapping fixtures, not certified acceptance
  by an external importer;
- country-aware demo tax catalogs and one to four tenant-owned tax components
  frozen on product, sale, quotation, and fiscal-document lines. Legacy summary
  columns remain readable, while receipts and the unsigned local Colombia UBL
  draft preserve IVA and INC even when both apply to the same line. Mexico and
  Chile reject combinations their draft serializers cannot represent instead
  of discarding evidence. This local model is not fiscal certification.
  Fiscal-enabled completed sales record an immutable emission intent in the
  same transaction as stock, cash, audit, synchronization, and command result.
  A restartable worker materializes the document, frozen line labels and tax
  components, consecutive advance, and provider outbox atomically; a lost
  post-commit wake-up no longer loses the fiscal obligation. Historical sales
  are not assigned invented intents.
  Standardized product units and three-level pricing cover base and alternate
  units across sales, POS Touch, and quotations. Selecting
  a customer never changes an open ticket silently: the operator explicitly
  applies that customer's tier, and completed sales freeze the catalog grid
  used to judge later overrides. The tenant-scoped accountant bridge exports
  bounded, auditable period files;
- employee PIN switching plus effective-dated employment terms, site and
  position assignments, approved absences, recurring availability, recurring
  schedule drafts, explicit publication and consent-bound shift exchanges.
  Employment reasons and compensation remain administrator-only; managers see
  a bounded assignment projection without private history or pay. Planned work
  is reconciled explicitly to correction-aware clock evidence or a confirmed
  no-show, freezes the scheduled snapshot, records tardiness and breaks, and
  exposes report-window-clipped regular operational cost only to administrators.
  Attendance classifications and accounting evidence exports remain operational
  inputs. Administrators additionally have a Colombia-first pre-payroll workspace
  with private effective profiles, bounded periods, append-only regular and
  adjustment runs, immutable calculation revisions, exact source snapshots,
  explicit review/approval, stale-evidence rejection, and policy limitations
  frozen per revision. It is internal review evidence, not payroll-final money,
  PILA, DIAN electronic payroll, provider submission, or legal certification;
- encrypted desktop storage, fail-closed SQLCipher for production-like
  standalone deployments, encrypted backup bundles, scheduled snapshots,
  restore drills, a packaged-recovery rehearsal and evidence gate,
  S3-compatible cloud vault upload, and backup-protection attestation;
- tenant and site isolation, audit logs, role guards (including server-side
  catalog purchase-cost and margin redaction for non-privileged roles), device
  registration, local Authority Node modes, device-scoped renewable Store Hub
  client sessions with main-process credential custody (so revoking one terminal
  never drops unrelated staff sessions), fixed-destination API transport, and
  Authorization-authenticated realtime with replay, reconnect, and active
  revocation checks; a durable sync kernel and operational health surfaces;
- an installable, mobile-sized Companion for admin, manager, and viewer roles,
  backed by one module-gated tenant-safe read model and payload-free live
  invalidation. It exposes bounded sales/attention summaries and
  integrity-verified day-close signature metadata, caches only versioned app
  shell assets, and hides operational data offline instead of presenting a
  cached read as current. It is not an offline sales app. Viewers keep the
  read-only pulse; admins and managers get the owner's phone: today's sales
  against last week, the approval waiting on them with its decision context
  (approve, counter at the customer's usual discount, or reject with their
  PIN), the registers, and the sealed day with its figures and signature.
  Before the store opens, Hoy becomes a morning recap: yesterday's seal, what
  the DIAN accepted or rejected since it, whether the scheduled backup ran,
  the registers to open with their suggested float, sales carried over from
  yesterday, and today's expected curve from the same weekday last week.
  They can opt in per phone to encrypted web push when an approval waits, a
  register handoff is received or the day is sealed, and a notification opens
  the matching screen;
- optional tenant-scoped outbound webhooks for a small versioned business-event
  contract, with fixed HTTPS destinations, encrypted one-time signing secrets,
  HMAC signatures, stable idempotency keys, bounded retry and dead-letter
  recovery, per-destination evidence, audited controls, and contract-tested
  integration guidance; this is not a general public REST API or a certified
  third-party connector catalog;
- tenant-scoped operational alert lifecycle for sync, fiscal, device, and
  payment incidents, with manager/admin acknowledgement, an explicitly
  provisioned signed-HTTPS receiver, bounded retry and dead-letter recovery,
  immutable attempt evidence, and retention enforcement; failed or missing
  external delivery never hides the in-product incident, and this software
  path is not a staffed monitoring service;
- tenant-scoped Co-pilot analytics over a bounded read-only snapshot, with an
  administrator-controlled choice between guided explanations and
  verified-results-only responses; both expose SQL, row counts, tables, and
  available deterministic charts, while results-only suppresses generated narrative and
  explicitly does not claim that valid SQL guarantees a correct business
  conclusion;
- a provider-neutral recovery ownership board for sync, fiscal, receipt
  hardware, payments, encrypted backup, and desktop updates, with explicit
  thresholds, responsible roles, response targets, recovery runbooks, and
  executable drill evidence; tenant-scoped incident counts poll and invalidate
  after recovery, and web clearly distinguishes server actions from
  desktop-only controls; guided lost-device and damaged-storage procedures lead
  administrators to the real revoke and encrypted backup/restore surfaces;
- Colombia fiscal foundations plus draft Mexico and Chile document packs. The
  Colombia mock can retain an unsigned, untransmitted local UBL 2.1 draft with
  the frozen UN/ECE unit code; this is development evidence, not a signed
  provider document. The Colombia pack also includes DIAN UBL 2.1 structural
  grouping (`TaxSubtotal` by `01` IVA / `04` INC and `LegalMonetaryTotal`
  identity), an offline `XAdES-EPES` signer, and a `WS-Security` SOAP 1.2
  transport with Contingencia tipo 08 (`ColombiaDianAdapter`, `draft` maturity
  pending live `vpfe-hab` certification). No pack is certified for production
  transmission yet;
- Electron 45 (running the embedded Fastify + tRPC + SQLCipher server on a
  dedicated `worker_threads` worker, with a fail-closed update install policy;
  the detached `Ed25519` Linux verifier exists but is not wired into the updater
  yet) and browser targets sharing the same React, Fastify, tRPC, and SQLite
  application core;
- configurable COP cash rounding (`$ 50`) with balanced rounding-adjustment
  accounting export, simplified `/sales` dock with header shift menu, complete
  `/touch` checkout, dark-mode WCAG AA contrast parity, cross-site sequential
  prefix uniqueness, and an automated full-day accounting reconciliation suite
  backed by an SQLite invariant auditor.

## Readiness verdict

| Stage                          | Verdict                       | Evidence and remaining gate                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------ | ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Development demo               | **Ready**                     | Eleven shift-defining browser journeys have an executable EN/ES and adaptive evidence index; ten are also target-agnostic Electron journeys. Store-scale read, import, encrypted-backup, queue, built-runtime launch, and opt-in long-shift renderer-memory budgets are automated.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Controlled internal beta       | **Ready with release checks** | [v1.14.4](https://github.com/johnny4young/puntovivo/releases/tag/v1.14.4) is published; as checked on 2026-09-22, the [live update policy](https://johnny4young.github.io/puntovivo/update-policy.json) and platform feeds offer it at 10 percent. Its [release workflow](https://github.com/johnny4young/puntovivo/actions/runs/35138577582) passed, but hosted packaging is not representative-host installation or updater proof. The documented v1.10.1 [packaged/recovery matrix](https://github.com/johnny4young/puntovivo/actions/runs/31264233582) is historical regression evidence, not evidence for the v1.14.4 binary. A fail-closed, hash-bound Gate 5 contract and standalone Electron runner exist; no approved v1.14.4 clean-install, production-updater upgrade, and real downgrade-refusal manifest is linked here. Complete Gate 5 on representative machines before promoting the rollout beyond 10 percent. |
| Private Colombian retail pilot | **Not ready**                 | Requires a real fiscal provider path, contingency operation, signed fiscal receipt proof, and validation against the selected printer, drawer, scanner, and payment terminal.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Production sale                | **Not ready**                 | Requires fiscal certification, legal retention evidence, hardware support policy, a provisioned and observed external alert receiver, payment-terminal policy, and an observed pilot.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

## Remaining product gaps

### Release and operations

- Keep cross-platform packaging, runtime-smoke, signing, notarization, and
  staged-update evidence reproducible for every candidate. Two distinct checks
  sit behind that sentence and should not be conflated: the release pipeline
  owns signing and notarization, and the manual cross-OS workflow reproduces
  packaging, smoke and encrypted recovery on unsigned artifacts. The documented
  v1.10.1 recovery matrix predates the current v1.14.4 binary. A later
  [four-target manual build run](https://github.com/johnny4young/puntovivo/actions/runs/34649168839)
  also passed packaged recovery in September, but on a branch commit rather
  than the published v1.14.4 candidate. Neither run retains downloadable
  artifacts. Clean installation of v1.14.4, upgrade through the production
  updater from a previous supported signed release, and downgrade refusal on
  representative machines remain operator-run gates. The Gate 5 collector
  hashes the signed installers, captures, canary exports, unchanged database
  pair, and standalone Electron report; its validator fails closed on
  candidate/host drift or a missing independent review.
- Keep the cross-platform packaged encrypted-recovery rehearsal reproducible
  for every candidate. Use the documented 262,865-row v1.10.1 results as a
  baseline, then set operational recovery-time and recovery-point expectations from a
  representative pilot rather than treating one CI runner measurement as a
  universal service target.
- Validate the shipped fiscal, update, cloud-vault, lost-device, and
  damaged-storage runbooks against packaged release artifacts.
- Provision the shipped signed-HTTPS operational alert channel against the
  selected production receiver, verify receiver-side signature validation and
  alert ownership, and observe it during a pilot. The software delivery path is
  not a staffed monitoring service or response-time guarantee.

### Fiscal and payments

- Integrate and certify a Colombian technology provider using sandbox and
  production credentials.
- Complete contingency issuance, retry/dead-letter handling, signed XML
  retention, QR/identifier proof, and operator-visible recovery.
- Validate the payment-terminal adapter and offline-risk policy with a chosen
  provider and physical terminal.
- Treat Mexico and Chile packs as draft-only until signing, transmission,
  cancellation, certification, and authority-specific conformance pass.

### Hardware and store topology

- Certify representative ESC/POS printers, RJ11 drawers, USB HID scanners, and
  the supported network printing path in a physical lab.
- Validate Customer Display placement, scaling, hot-plug/reconnect behavior,
  kiosk operation, and privacy on representative physical second monitors.
  Browser and Electron window-level automation does not certify that hardware.
- Implement or explicitly exclude direct USB and serial ESC/POS transports;
  today the safe production path is system or TCP printing.
- Observe multi-register Authority Node operation in a real store before
  promising satellite offline writes or remote multi-node replication.

### AI and integrations

- Reconcile the local monthly AI estimate with provider invoices and quotas in
  a real pilot. The guard now covers language, OCR, voice, semantic catalog,
  invoice-match, and per-query embedding calls; each embedding attempt records
  its tenant context and reports estimated, local-zero, unknown, or
  not-incurred cost explicitly. Provider-side limits remain the authoritative
  cap because Puntovivo cannot reserve or certify a third-party bill in advance.
- Validate generated accounting and launch-import files by uploading them to
  real Siigo, Alegra, and World Office accounts before advertising connector
  compatibility. Current fixtures prove local parsing, mapping, splitting,
  ZIP assembly, and round trips only; they do not prove that an external
  importer accepts the files.

### Business completeness

- Store-credit issuance, customer-value tenders, promotion snapshots, return
  restoration, and exchange linkage are shipped. Refund destinations for
  external/card payments still require operator evidence; Puntovivo records
  that evidence but does not claim that an external payment provider moved the
  funds. Expiry-based promotion conversion remains disabled for pharmacy
  operation; no medicine discount is inferred from a nearing expiry.
- Operations Center lists unresolved pre-document fiscal intents with paginated
  access and safe reasons. Managers can inspect them; administrators can recheck
  the frozen contract with an audited action. Rechecking never substitutes a
  changed provider or numbering configuration. Invalid sale-time configuration
  still requires an explicit replacement/adoption workflow, which is not yet
  supported. This is not a claim of unattended fiscal recovery or certification.
- The pharmacy profile proves local software controls, not pharmaceutical
  compliance. Country legal review, live INVIMA or equivalent registry API
  integration (beyond local CSV import), legal FNE audit sign-off, electronic
  prescriptions, cold-chain hardware sensors, physical pharmacy hardware, and a
  supervised real-store pilot remain external gates. Regulated aggregates remain
  local-only until sync can apply product identity, policy, evidence, recall,
  and lot custody atomically.
- Durable kitchen notification is at least once and requires polling/reconnect;
  a local broadcast acknowledgement or queued station print command is not proof
  of physical screen or printer delivery. Managers configure versioned,
  site-local add-ons and modifier ingredient recipes from the UI and group them
  per dish (preparation, without, extras) with required and maximum choices that
  orders must meet. The ordering screen opens one sheet per plate with the diner,
  those groups, the course and a kitchen note, lists the table's sent rounds
  above the round being built, and can append additional rounds to an existing
  open check or print a non-fiscal precheck. Cashier surcharges require an exact active catalog reference
  checked inside the sale transaction. Free-form instructions go in the plate's kitchen note, while custom
  charges and restricted add-ons require a manager/admin. Catalog edits and
  archival do not alter accepted orders. Reservation scheduling
  cannot guarantee that a prior table service finishes on time. The signed external
  order adapter is generic sandbox-only, not certified provider compatibility;
  real aggregator mapping and reconciliation remain external requirements. A destructive client-storage loss after a
  resume commit is recoverable explicitly through the actor's durable claim;
  fully automatic background reclamation would still need a bounded device
  lease/heartbeat. Global server-startup parking remains intentionally unsafe
  when another terminal may be active.
- Model commissions and aggregate day-close waste when a pilot requires them;
  transformation-specific waste is frozen per execution, but day-close still
  reports general commissions and waste as unavailable instead of inventing
  zero values.
- Hardware and butchery profiles remain catalog/checkout entry points: applying
  one never creates a recipe or rewrites stock. The shared transformation
  engine now supports exact input-lot consumption, remnants, recipes, yield,
  waste, distributed cost, output-lot traceability, and guarded reversal, but
  it is not manufacturing planning, serial transformation, legal production
  certification. Physical counts use their own exact-identity workflow. Exact
  integer-cent carrying values preserve fractional allocation residuals through
  supported stock mutations; a lot's displayed unit cost remains a two-decimal
  value and must not be used to reconstruct that authoritative carrying value.
  The desktop app reads a serial scale into the weight panel (continuous,
  Toledo 8217 and ENQ protocols); no scale model is qualified yet.
  Physical scales, scanners, variable-measure label layouts, and legal metrology still require
  representative-device validation; country labels in configuration currently
  share the generic parser and do not certify a national convention. A scale's
  price payload must also be calibrated against the tenant's
  inclusive/exclusive pricing mode; software fixtures do not prove that a
  physical label's printed total has the same tax semantics.
- Supplier accounts are a local operational ledger. Bank/payment-rail
  initiation, statement ingestion, three-way matching, and posting into a full
  general ledger remain outside the current boundary and must not be inferred
  from a locally recorded payment.
- Supplier invoices, payments, and credits are append-only, but the current UI
  does not yet provide a dedicated void/reversal workflow or manual remittance
  allocation. It applies payments oldest-first; an incorrectly recorded source
  still requires controlled operator remediation rather than an invented
  compensating document.
- Complete effective country holiday, collective-agreement, withholding,
  benefit, statutory deduction, and contribution policy review; validate a real
  payroll-provider adapter, PILA/electronic-payroll submission, accounting
  reconciliation, and a supervised payroll pilot before treating internal
  pre-payroll revisions or operational labor cost as payroll-final money.
- Complete a Windows NVDA accessibility sweep and keep real-device cashier
  ergonomics in the release checklist.
- Connect the shipped alert delivery evidence to the selected production
  receiver and ownership rotation; tenant error-rate and crash-free-session
  dashboards remain separate observability gaps.

## Release policy

A release may package functionality that is complete and truthfully labelled
without implying that the product is production-certified. A release does not
change the pilot or production verdict above unless every corresponding gate
has fresh evidence.

Any public release is appropriate only after its release candidate passes:

1. web, server, and desktop CI gates;
2. browser and Electron end-to-end suites;
3. database upgrade plus downgrade-refusal validation;
4. automated encrypted backup and isolated cross-key restore evidence, plus a
   packaged platform recovery check;
5. manual Linux, macOS, and Windows package validation;
6. a curated, human-first `docs/releases/vX.Y.Z.md` note that explains operator
   impact and preserves the fiscal, hardware, recovery, and support limitations
   above; `CHANGELOG.md` remains the technical commit history.

## Documentation ownership

- This file owns product status, shipped scope, and externally meaningful
  gaps.
- `ARCHITECTURE.md` and the ADRs own system invariants and design decisions.
- `TESTING.md` owns validation commands and coverage boundaries.
- Feature guides describe current behavior only; they must not contain planning
  state, ticket identifiers, or future-work queues.
- Detailed strategy and execution planning belongs in an ignored private
  planning artifact.

### First-use ownership

New interactive desktop and standalone installations can create their first
business, location and administrator from the login UI. Historical installations
keep their existing ownership. The one-time claim does not establish fiscal
readiness, balances, stock or regulated-product authorization; those remain
explicit manager setup and external validation concerns. The standalone claim
is local-only and requires a private startup code; Electron retains the proof
in its trusted main process. See [Login and Access Guide](./LOGIN_GUIDE.md).

### Forgotten passwords

The sign-in screen offers recovery without email. Another administrator can
reset a password from Users; each administrator can keep a one-use recovery
code generated after confirming the current password; and on desktop, the only
active administrator of an installation without a recovery code can set a new
password from the computer that holds the data. Every reset ends existing
sessions and is audited. See
[Forgotten Passwords](./LOGIN_GUIDE.md#forgotten-passwords).
