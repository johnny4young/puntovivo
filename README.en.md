<div align="center">

<img src="./docs/assets/logo.svg" alt="Puntovivo" width="88" height="88" />

# Puntovivo

**Language:** [Español](./README.md) · English

### Local-first, fiscal-native POS for Latin American retail

Fast checkout, cash accountability, site-owned stock, and fiscal readiness —
running on local SQLite authority with offline operation, before any cloud
dependency.

[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-16a34a.svg)](./LICENSE)
[![CI](https://github.com/johnny4young/puntovivo/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnny4young/puntovivo/actions/workflows/ci.yml)
[![Node](https://img.shields.io/badge/node-%3E%3D26.15.1-339933.svg?logo=node.js&logoColor=white)](./package.json)
[![Electron](https://img.shields.io/badge/Electron-45-47848F.svg?logo=electron&logoColor=white)](./apps/desktop)
[![React](https://img.shields.io/badge/React-19-61DAFB.svg?logo=react&logoColor=black)](./apps/web)
[![tRPC](https://img.shields.io/badge/tRPC-11-2596BE.svg?logo=trpc&logoColor=white)](./packages/server)

<br />

<img src="./docs/assets/demo-pos.gif" alt="Live Puntovivo walkthrough: scanning items, cash checkout with suggested change, receipt and WhatsApp handoff options, and today's sales summary" width="880" />

<br />

**[7-day store pilot](./docs/PILOT-7-DAYS.md)** · **[Community POS hardware](./docs/HARDWARE-POS.md#community-hardware-matrix)** · **[Manual & screenshots](https://johnny4young.github.io/puntovivo/#capturas)** · **[Discussions (Q&A)](https://github.com/johnny4young/puntovivo/discussions)**

</div>

---

## What is Puntovivo

Puntovivo is a point-of-sale system for Latin American retail operators. The
first sellable wedge is **Colombia retail for 1–10 site stores**: fast
checkout, cash accountability, site-owned stock, auditability, and fiscal
readiness — with the local database as the source of truth so the store keeps
selling even when the network does not.

It runs the same React app in two targets — an **Electron desktop** app and a
**browser** app — over an embedded **Fastify + tRPC** API. On desktop the
server runs on a dedicated `worker_threads` worker inside Electron (off the main
window/IPC thread), and all data lives in an encrypted local **SQLite**
(SQLCipher) database.

It is deliberately **not** a generic ERP, not a cloud-only suite, and not
trying to ship every vertical at once. Restaurant, KDS, AI, delivery, public
API, and hosted SaaS exist as modules or roadmap lanes — the production gate is
retail POS sellability.

## Highlights

- 🧾 **Fiscal-native from the ground up** — tenant fiscal profiles, DIAN
  identification catalogs, NIT verification-digit validation, receipt
  templates, and a durable fiscal outbox. The document, its numbering
  advance, and the outbox enqueue commit in a single write transaction.
  Includes a draft Colombia direct DIAN engine (UBL 2.1, `XAdES-EPES`, SOAP 1.2
  and Contingencia tipo 08), not yet certified for production.
- 📲 **Receipts that leave through a human-controlled handoff** — completed
  sales can render a customer-facing text receipt, prepare a PNG locally, and
  open WhatsApp for the operator to review, attach, and send. Puntovivo does not
  upload or send the receipt in the background.
- 🛒 **Fast checkout, promotions, and phone selling** — scan or type SKU,
  keyboard-driven cart (`Alt+P` search, `Alt+C` quantity, `Alt+D` discount),
  command bar, command palette (`Ctrl/⌘+K`), suspended sales, incident sheet
  (`F9`), and in-register receipt returns. Includes per-site QR transfers,
  in-register credit and payments, promotions (`NxM`, fixed amount, and
  percentage), multi-SKU combo/kit bundles, PDF/ZPL/TSPL shelf labels, touch
  POS (`/touch`), and mobile selling with camera barcode scanning.
- 💵 **Cash accountability, shift handoffs, and day close** — one open cash
  session per register, mid-day shift handoff with blind denomination counts,
  movement ledger with an expected-balance invariant, configurable COP cash
  rounding (`$ 50`), and guided day close from `Hoy` with screen or PIN sign-off
  and a WhatsApp totals summary.
- 📦 **Site-owned inventory and purchasing** — per-site stock authority, a
  materialized stock rollup maintained by SQLite triggers, FEFO lot tracking,
  and an expiry radar. Variant matrices, serialized logistics, exact inter-site
  transfers, printable purchase orders, receiving-document image capture, and
  consolidated supplier payables are part of the same model.
- 🏪 **Vertical profiles and owner companion** — operating profiles over the
  retail core for restaurants (rounds, station thermal comandas, prechecks, and
  check splits), pharmacies (lot fractionation, per-dose generic comparison,
  Resolution 1403 logbook, INVIMA/CUM import, and FNE ledger), and hardware
  stores (alternate units/cuts and job-site deliveries), plus the mobile owner
  Companion view with morning recap and push alerts.
- 👥 **Workforce and loss prevention** — shared-terminal staff switching,
  schedules, attendance evidence, corrections, overtime classification,
  manager approval grants with margin context, and auditable site-level alerts.
- 💾 **Operational recovery** — encrypted storage, encrypted backup bundles,
  scheduled snapshots, restore drills, S3-compatible cloud-vault upload,
  privacy disposition, retention controls, and guided launch imports.
- 📥 **Source-aware imports without blind guesses** — up to 2,000 products per
  file with three price levels and Windows-encoded CSVs, with versioned
  profiles covering tested export layouts for Loyverse, Alegra, Siigo, World
  Office, and Mónica. Changed or unknown layouts fall back to generic mapping,
  and every import still requires preview and confirmation. Acceptance by real
  third-party accounts remains an external validation gate.
- 🔒 **Multi-tenant by construction** — every query is tenant-scoped, role
  guards and site-scope guards are shared primitives, and cross-tenant
  isolation is pinned by tests.
- 🔑 **Password recovery without email** — a forgotten password is recovered
  from the sign-in screen through another administrator, one of five one-use
  recovery codes, or, on desktop, from the computer that holds the data:
  directly for the only owner, or after the operating-system sign-in prompt
  where the business enabled it. An operator can also issue a 15-minute
  emergency code from the local command line.
- 🌎 **Bilingual, offline-first** — neutral Latin American Spanish and English
  UI, local SQLite authority, and a durable outbox/sync kernel for eventual
  cloud replication.

## Screenshots

<div align="center">

|                                                                     Point of sale                                                                      |                                                                          Inventory                                                                           |
| :----------------------------------------------------------------------------------------------------------------------------------------------------: | :----------------------------------------------------------------------------------------------------------------------------------------------------------: |
|      <img src="./docs/assets/screenshots/02-pos.png" alt="Barcode-first POS with an active cart and IVA-inclusive payment summary" width="420" />      | <img src="./docs/assets/screenshots/03-inventory.png" alt="Inventory with total units, inventory value, movement ledger, and FEFO expiry tab" width="420" /> |
|                                                           **Guided setup & fiscal profile**                                                            |                                                                        **Guided day close**                                                                        |
| <img src="./docs/assets/screenshots/04-company.png" alt="Company configuration with a ready-to-open readiness score and fiscal profile" width="420" /> | <img src="./website/public/capturas/cierre-dia.webp" alt="Guided day close with cash count, expected balance, and WhatsApp summary" width="420" /> |

</div>

> The interface is shown in Spanish — Puntovivo ships neutral Latin American
> Spanish and English, switchable per user.

## Current Status

Puntovivo is under active development. Honest gates:

| Stage                    | Verdict                   | Why                                                                                                                                                        |
| ------------------------ | ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Development demo         | Ready                     | The retail core, workforce, serialized inventory, launch import, privacy, backup, and operations surfaces are demonstrable and covered by automated tests. |
| Controlled internal beta | Ready with release checks | Published desktop releases still require representative-host clean install, production-updater upgrade, and downgrade-refusal checks.                      |
| Private retail pilot     | Not yet                   | Fiscal contingency, certified provider transmission, final fiscal receipt proof, and physical POS hardware still need to close.                            |
| Production sale          | No                        | Requires fiscal certification, legal retention evidence, hardware validation, externally delivered alerts, payment-terminal policy, and an observed pilot. |

The canonical capability inventory, the remaining external gates (fiscal
provider certification, physical hardware validation, representative-host
release checks, and an observed pilot), and the release policy live in
[docs/PROJECT-STATUS.md](./docs/PROJECT-STATUS.md).

## Tech stack

| Layer    | Choice                                                 | Notes                                                         |
| -------- | ------------------------------------------------------ | ------------------------------------------------------------- |
| Desktop  | Electron 45.8.2 + electron-builder packaging           | SQLite uses one bundled Node-API binary per target platform.  |
| Web      | React 19 + Vite 8 + TypeScript 7 (TS 6 API for ESLint) | Browser target and Electron renderer share the app code.      |
| API      | Fastify + tRPC 11                                      | `/api/trpc` is the canonical application API.                 |
| Database | SQLite via better-sqlite3-multiple-ciphers             | SQLCipher path is wired; dev modes can share an encrypted DB. |
| ORM      | Drizzle                                                | Migrations are the single schema path.                        |
| State    | TanStack Query + Zustand                               | Server state and local UI state are separated.                |
| Styling  | Tailwind CSS v4 + CVA                                  | See [docs/STYLING.md](./docs/STYLING.md).                     |
| Realtime | SSE                                                    | `/api/realtime/*` remains for live updates.                   |

<div align="center">

<img src="./docs/architecture.svg" alt="Puntovivo architecture" width="820" />

</div>

The desktop app runs `@puntovivo/server` on a `worker_threads` worker inside
Electron — it is not a spawned child server process.

## Quick start

### Prerequisites

- Node.js `>=26.15.1`
- pnpm `11.29.1` through Corepack (Node 25+ no longer bundles it: `npm install --global corepack`) or a matching local install

```bash
git clone https://github.com/johnny4young/puntovivo.git
cd puntovivo
corepack enable
pnpm install --frozen-lockfile
./scripts/check-setup.sh
```

pnpm 11 blocks dependency build scripts unless they are allowlisted. The repo
allowlist lives in [pnpm-workspace.yaml](./pnpm-workspace.yaml) and covers the
runtime pieces that still expose lifecycle hooks: argon2 and esbuild.
better-sqlite3-multiple-ciphers v13 ships integrity-checked Node-API binaries
and its implicit pnpm build is explicitly denied. Electron 45.8.2, like every line
since 42, has no install hook; Puntovivo installs its development runtime
lazily during the desktop preflight. If install prints
`ERR_PNPM_IGNORED_BUILDS`, review the package and record an explicit true/false
policy before installing again.

### Run it

```bash
pnpm run dev:desktop   # web dev server + Electron desktop
# or
pnpm run dev:web-stack # web app + standalone backend, in the browser
```

On a fresh interactive installation, create the business and its first owner
from the login screen. Standalone web ownership can only be claimed from the
same computer with the private installation code shown by the server. If the
database is already owned, use its real account. See the
[login guide](./docs/LOGIN_GUIDE.md).

Development fixture accounts are opt-in and are not a recovery path for an
actual installation; see
[DEV-SEED.md](./docs/DEV-SEED.md#fixture-accounts-and-tenant-isolation).

## Development commands

Run workspace commands from the repo root.

| Task                        | Command                      |
| --------------------------- | ---------------------------- |
| Desktop stack               | `pnpm run dev:desktop`       |
| Electron shell only         | `pnpm run dev:desktop-shell` |
| Web app only                | `pnpm run dev:web`           |
| Web + standalone backend    | `pnpm run dev:web-stack`     |
| Backend only                | `pnpm run dev:server`        |
| Stop dev-launcher processes | `pnpm run dev:stop`          |
| Documentation languages     | `pnpm run ci:docs`           |
| Web CI gate                 | `pnpm run ci:web`            |
| Server CI gate              | `pnpm run ci:server`         |
| Desktop CI gate             | `pnpm run ci:desktop`        |
| Web E2E                     | `pnpm run test:e2e:web`      |
| Electron E2E                | `pnpm run test:e2e:electron` |
| Desktop package build       | `pnpm run build:desktop`     |

After install, verify the native SQLite binding with
`pnpm --filter @puntovivo/server run native:ensure:node` and
`pnpm --filter @puntovivo/desktop run native:ensure:electron`. If either fails,
see [Troubleshooting](./docs/TROUBLESHOOTING.md#1-native-module-fails-to-load).

## Documentation

Start at [docs/README.md](./docs/README.md). The short version:

- [docs/PROJECT-STATUS.md](./docs/PROJECT-STATUS.md) — shipped scope, remaining gaps, and release readiness.
- [docs/PILOT-7-DAYS.md](./docs/PILOT-7-DAYS.md) — one-page guide to evaluate Puntovivo over 7 days in parallel.
- [docs/HARDWARE-POS.md](./docs/HARDWARE-POS.md) — peripheral support boundary and community-tested hardware matrix.
- [docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md) — current system shape.
- [docs/TESTING.md](./docs/TESTING.md) — validation contract and release-candidate checks.
- [docs/ENVIRONMENT_CONFIGURATION.md](./docs/ENVIRONMENT_CONFIGURATION.md) — env var reference.
- [docs/DESKTOP_RUNTIME_GUIDE.md](./docs/DESKTOP_RUNTIME_GUIDE.md) — Electron runtime details.
- [docs/SECURITY.md](./docs/SECURITY.md) — auth, hardening, and audit policy.

## Contributing

Contributions are welcome. Please read
[CONTRIBUTING.md](./CONTRIBUTING.en.md) and the
[Code of Conduct](./CODE_OF_CONDUCT.en.md) first, and run the CI gate that matches
the area you touched; the gates are listed under
[Checks before opening a PR](./CONTRIBUTING.en.md#checks-before-opening-a-pr).

Any user-facing UI change also needs a live web or Electron smoke in addition
to tests. For usage questions, store pilots, or compatible hardware reports, use
[GitHub Discussions](https://github.com/johnny4young/puntovivo/discussions).
Security issues: see [docs/SECURITY.md](./docs/SECURITY.md) — please
do not open a public issue for a vulnerability.

## Support

If Puntovivo is useful to your store or team, you can support ongoing maintenance via [GitHub Sponsors](https://github.com/sponsors/johnny4young).

## License

[GNU AGPLv3](./LICENSE) © Johnny IV Young Ospino. Also available under a [commercial license](./COMMERCIAL-LICENSE.md) for proprietary or SaaS deployments.
