# 0042 — Rust Backend Strangler and System WebView Desktop Path

**Language:** English · [Español](../es/architecture/0042-rust-backend-strangler-and-webview-path.md)

> Status: Accepted
> Date: 2026-12-27
> Supersedes: [ADR-0033](./0033-desktop-stack-stays-on-electron.md)

## Context

[ADR-0033](./0033-desktop-stack-stays-on-electron.md) kept Puntovivo on Electron
based on a small control app measured on Apple Silicon macOS. It noted that
nothing had been measured on Windows or in Puntovivo itself.

Most Puntovivo client tills run modest Windows hardware (4 GB RAM, Celeron-class
CPUs). Subsequent target-hardware measurements on Windows 11 (4 GB RAM, 4 vCPU)
showed that the packaged Electron application (`puntovivo.exe`) consumes
390.4 MB of private bytes and 601.6 MB of working set at idle, reducing system
available RAM by 451 MB (`1485 -> 1034 MB`) and reaching 735.2 MB working set
with heavy paging during checkout soak runs.

In contrast, an equivalent prototype serving the real compiled Puntovivo React
bundle (`apps/web/dist`) from a native Rust `axum` server inside Windows
WebView2 (`tao` + `wry`) measured 142.5 MB of private bytes (16.4 MB for the
Rust backend process) and 349.3 MB of working set, reducing system available RAM
by 144 MB (`1576 -> 1432 MB`): a 63.5% reduction in private bytes and a 68.1%
reduction in physical RAM impact, because Windows 11 shares WebView2 read-only
binaries across OS processes.

Static dependency analysis of `packages/server/src` also showed that application
use-cases, services, database helpers, and tRPC routers form a single large
import cycle, ruling out an in-process Node-API (`napi-rs`) module-by-module
replacement without untangling the entire graph first. Meanwhile, bidirectional
SQLCipher compatibility was verified between `better-sqlite3-multiple-ciphers`
(`cipher = 'sqlcipher'`, `legacy = 4`, raw 64-hex key) and Rust `rusqlite`
(`bundled-sqlcipher-vendored-openssl`), including concurrent WAL coexistence,
FTS5 `MATCH`, `BEGIN IMMEDIATE`, and wrong-key rejection.

## Decision

Puntovivo adopts a two-stage migration to a native Rust backend while preserving
the existing HTML/React web interface (`apps/web`) so desktop, local hub, and
future cloud deployments share one UI codebase:

1. **Stage 1 — Strangler Fig backend in Rust (`rust/`):** Introduce a Cargo
   workspace at `rust/` containing `pv-db` (SQLCipher-compatible SQLite layer
   preserving the existing migration chain and tenant/site invariants) and
   `pv-trpc` (an `axum` HTTP front-door implementing `/api/health`, tRPC v11
   plain-JSON single and batched requests including `allowMethodOverride`, and a
   transparent reverse proxy to the existing Fastify server for unported
   procedures). Procedures migrate domain by domain over the shared SQLCipher
   WAL database until Fastify has zero remaining routes.
2. **Stage 2 — Desktop shell transition after backend lift:** Electron remains
   the shipping desktop shell while backend domains migrate. Once `pv-trpc`
   covers the full HTTP/SSE surface, background workers, and the embedded host
   operations currently exposed by the server worker thread, the desktop shell
   transitions to Tauri v2 (system WebView2 on Windows, WKWebView on macOS,
   WebKitGTK on Linux). `pv-desktop` keeps its secrets in the native credential
   store (macOS Keychain, Windows Credential Manager, Linux Secret Service). On
   macOS and Windows it copies those that Electron sealed with `safeStorage` the
   first time it opens an existing installation, and leaves the originals in
   place. Linux still needs a bridge release that re-seals them; until then
   `pv-desktop` refuses to start there on an Electron installation. Going back to
   Electron works only while three things hold: Electron created the business,
   it was version 1.11 or later that left its audit secret in `.anchorkey.enc`,
   and the Electron version knows the migrations already applied. `pv-desktop`
   writes no `safeStorage` envelopes, so Electron reports a business created by
   `pv-desktop` as damaged and refuses the audit history of one that never had
   that file. The data stay intact and `pv-desktop` still opens them.

## Consequences

- **Contract stability:** `apps/web` continues calling `/api/trpc`,
  `/api/health`, `/api/realtime/*`, and binary artifact routes with zero API
  breakage. Mixed tRPC HTTP batches containing both Rust-owned and
  Fastify-owned procedures are split and reassembled transparently by `pv-trpc`.
- **Single source of truth for schema and invariants:** Drizzle migrations in
  `packages/server/src/db/migrations/` remain the canonical schema definition
  during coexistence. With no Fastify upstream, `pv-db` applies those same files
  to create or upgrade the database, with the file to itself, in one transaction
  and after a checked copy in `pre-migration/`. It refuses a database that a
  newer version migrated, and outside development one with no migration history,
  which only Fastify can adopt. Rust handlers enforce the same multi-tenant scoping
  (`tenant_id`), paired-device site confinement, Argon2id (64 MiB) password
  verification, refresh-token family rotation, and `BEGIN IMMEDIATE` write
  atomicity.
- **Exclusive worker ownership:** Each of the eight background workers runs in
  either Fastify or Rust at any point in time, never in both processes against
  the same database.
- **License boundary:** Every Rust crate added to `rust/` must be compatible
  with Puntovivo's `AGPL-3.0-only` license (preferring MIT and Apache-2.0
  dependencies), and no code is copied from external GPL/AGPL projects.
- **Storage backend openness:** `pv-db` isolates SQL queries behind domain
  repository modules so a future cloud deployment can choose either
  SQLite-per-tenant or PostgreSQL without rewriting HTTP or domain logic.

## Alternatives rejected

- **Stay permanently on Electron + Node.js:** Cannot meet the 4 GB RAM target on
  low-spec Windows tills without paging under sustained shifts.
- **Rewrite the UI in a native Rust toolkit (GPUI, Iced, Slint):** Discards
  `apps/web` and splits desktop from local companion, customer display, and
  future cloud web surfaces.
- **In-process `napi-rs` migration inside Fastify:** Blocked by the server
  import cycle, retains the Node.js and V8 memory floor until the final step,
  and adds Node-API packaging complexity across platforms.
- **Big-bang rewrite:** Freezes product delivery and risks fiscal, inventory,
  and cash-session regressions without incremental production verification.

## Verification

- **SQLCipher bidirectional interoperability:** Verified reading, writing,
  FTS5 `MATCH`, `BEGIN IMMEDIATE`, `PRAGMA integrity_check`, wrong-key
  rejection, and concurrent WAL access between `better-sqlite3-multiple-ciphers`
  and `rusqlite` (`bundled-sqlcipher-vendored-openssl`).
- **Windows 11 memory benchmark:** Measured on a 4 GB RAM / 4 vCPU Windows 11
  24H2 VM comparing packaged `puntovivo.exe` (390.4 MB private bytes, -451 MB
  available RAM) against the Rust `axum` + WebView2 prototype serving
  `apps/web/dist` (142.5 MB private bytes, -144 MB available RAM).
- **Incremental runtime verification:** Every ported wave must pass `cargo test`,
  `cargo clippy`, `cargo fmt --check`, and live HTTP integration verification
  proxying unported routes to Fastify against a shared SQLite database.
