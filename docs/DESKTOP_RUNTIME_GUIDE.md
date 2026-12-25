# Desktop Runtime Guide

**Language:** English · [Español](es/DESKTOP_RUNTIME_GUIDE.md)

> Updated: December 22, 2026
> Audience: developers who need to understand Electron runtime behavior in Puntovivo

## Supported macOS contract

The desktop release supports **Apple Silicon on macOS 15 Sequoia and macOS 26
Tahoe**. `LSMinimumSystemVersion` is pinned to `15.0`; Intel is not implied by
the OS version and has no release artifact today. The manual candidate workflow
runs package, renderer, and encrypted-recovery evidence on both pinned arm64
runner generations. The signed release artifact is built on the pinned Tahoe
runner instead of the moving `macos-latest` label.

Future macOS majors enter the support contract only after native-module,
packaged-runtime, renderer, recovery, and representative-machine checks pass.
Do not translate one Tahoe result into Sequoia or future-version evidence.

The current toolchain uses Node 26+, Electron 45.8.2, and
`better-sqlite3-multiple-ciphers` 13.0.3. SQLite uses portable Node-API
prebuilds shared by standalone Node and Electron. Verify the installed
binary with `pnpm --filter @puntovivo/server run native:ensure:node` and
`pnpm --filter @puntovivo/desktop run native:ensure:electron`; do not rebuild
it or swap binaries between runtimes. The desktop `rebuild` script is a
compatibility alias for verification. Packaging verifies the Electron runtime
and prunes prebuilds inside its staging directory, without replacing the
checkout binary. Electron embeds its own Node 24, so the packaged app runs on an
older Node line than the tooling.

The local server runs on Electron's Node, so `engines` and `.nvmrc` do not patch
it: only an Electron bump does. Dependabot skips `electron` because each bump
needs installer tests, so the daily `electron-freshness.yml` workflow opens or
updates one issue when the pinned line has had a newer version for more than 30
days, when its Node is older than the latest security release of that Node line,
or when support ends within 60 days. A run that reports `No comprobado` failed to
check; it is not an approval. To accept a finding for up to 30 days, add its id,
a reason and an expiry date to `config/electron-freshness-policy.json`; closing
the issue by hand does not silence it. The Node index does not flag every
security fix with `security`, and Electron can patch Chromium without changing
its Node, which is why the age limit also applies.

## Supported Windows contract

The desktop release is **x64 only and needs 64-bit Windows 10 or later**. Electron
stopped publishing 32-bit builds at line 44 and Puntovivo never shipped one, so a
machine running 32-bit Windows cannot run it, even on a 64-bit CPU, until 64-bit
Windows is installed.

## Why This Document Exists

The repo already had partial information spread across:

- `docs/ARCHITECTURE.md`
- `docs/DEBUGGING.md`
- `apps/desktop/src/main/index.ts`
- `apps/desktop/src/preload/index.ts`

What was missing was one document that explained, in one place:

1. the desktop application lifecycle
2. how IPC is structured and why it is exposed the way it is
3. what "watch-state" means in this repo and how it is actually used

This guide fills that gap.

## The Short Version

Puntovivo desktop is an Electron application with this shape:

- Electron main process is the host and orchestrator
- Fastify server runs in a worker thread of the Electron main process
- React runs in the renderer
- renderer never talks directly to Node or SQLite
- preload exposes a narrow IPC bridge to the renderer
- most application data still flows through HTTP/tRPC to the embedded server
- direct IPC is used mainly for desktop-only capabilities

That means the desktop runtime is not "frontend + separate local backend process".
It is "Electron main process hosting both the backend and the desktop OS integrations".

## High-Level Diagram

```mermaid
flowchart LR
    User[User]
    Renderer[Renderer\nReact + TanStack Query + tRPC client]
    Preload[Preload\nwindow.electron / window.sync]
    Main[Electron Main Process\nwindow lifecycle + IPC handlers]
    Server[Embedded Fastify Server\nworker thread of main]
    DB[(SQLite local.db)]
    OS[Desktop OS\ntray, dialogs, printing, updates]

    User --> Renderer
    Renderer -->|HTTP /api/trpc| Server
    Renderer -->|IPC invoke| Preload
    Preload -->|ipcRenderer.invoke| Main
    Main --> OS
    Main --> DB
    Server --> DB
```

## 1. Project Lifecycle

### What "lifecycle" means here

In this project, lifecycle refers to the runtime sequence of the Electron desktop app:

1. Electron starts
2. main process boots
3. main browser window is created hidden, and the renderer loads either Vite dev server or `puntovivo-app://app/index.html` from packaged assets
4. embedded Fastify server starts while the renderer shows a spinner
5. desktop preferences are loaded from SQLite
6. the window is shown and the renderer mounts the app
7. tray / theme / update / print / backup capabilities remain available through main
8. on quit, main tears down tray and shuts down the embedded server

### Actual boot flow in the project

The main entry is:
[index.ts](../apps/desktop/src/main/index.ts)

The key lifecycle path is:

1. `app.requestSingleInstanceLock()` keeps one copy per user profile. A second launch exits before Electron opens `Local State`.
2. `app.whenReady()` waits until Electron is ready.
3. `windowLifecycle.create({ deferReveal: true })` creates the main `BrowserWindow` hidden. The renderer loads and shows a spinner until main reports the server is up (`runtime:when-server-ready`).
4. `app.on('activate')` and `app.on('second-instance')` show and focus the main window, or recreate it.
5. `initAutoUpdater()` initializes desktop update state.
6. `serverLifecycle.start()` starts Fastify on the embedded loopback port (default 127.0.0.1:8090).
7. theme and tray settings are loaded from `app_settings`.
8. `markServerReady()` releases the renderer, `trayController.refresh()` creates or updates the tray if enabled, and `windowLifecycle.reveal()` shows the window.
9. `app.on('before-quit')` marks the app as intentionally quitting and cancels a first-launch key wait.
10. `app.on('will-quit')` destroys tray resources, stops the updater, and runs graceful shutdown: wait for an unfinished boot, stop the backup scheduler, drain queued backup operations, stop the embedded server, and clear pending restore staging.

On Windows, the `safeStorage` key lives in `Local State`, which Electron saves
about 10 seconds after startup. On a fresh profile, the update floor and the
SQLCipher and audit anchor key envelopes wait for that save before they are
sealed ([os-key-gate.ts](../apps/desktop/src/main/os-key-gate.ts)). A crash or
power loss in those seconds then leaves no envelope that the next launch cannot
open. The first launch takes those seconds longer; later launches do not wait.
The window shows its spinner as soon as that wait begins. Closing it during the
wait ends the launch with nothing sealed.

Relevant source:

- [index.ts](../apps/desktop/src/main/index.ts)

### Lifecycle sequence diagram

```mermaid
sequenceDiagram
    participant E as Electron App
    participant M as Main Process
    participant S as Embedded Server
    participant W as BrowserWindow
    participant R as Renderer

    E->>M: app.whenReady()
    M->>W: windowLifecycle.create({ deferReveal: true })
    W->>R: loadURL (Vite / secure packaged origin)
    R->>M: runtime:when-server-ready
    M->>M: initAutoUpdater()
    M->>S: serverLifecycle.start()
    S-->>M: server.listen() complete
    M->>M: load theme + tray settings
    M-->>R: server ready
    M->>W: windowLifecycle.reveal()
    R->>S: /api/trpc requests
    E->>M: before-quit
    M->>M: isQuitting = true
    E->>M: will-quit
    M->>M: trayController.destroy()
    M->>S: serverLifecycle.stop()
```

### Why the backend is embedded in main

This is one of the most important architecture choices in the repo.

The project explicitly does not spawn a separate server process in desktop mode.
Instead, Electron main starts `@puntovivo/server` in one `worker_threads` worker
([ADR 0032](architecture/0032-embedded-server-worker-thread.md)). Synchronous
SQLite and the server's JavaScript then run off the thread that owns windows and
IPC, while main keeps `safeStorage`, every sealed key and the updater. Main calls
the server only through `apps/desktop/src/main/server-host/contract.ts`; an
unexpected worker exit is fatal, as a crash of the server was before.

Why this is used:

- simpler packaging: one desktop runtime owns app window, local DB, and local HTTP server
- fewer deployment moving parts: no extra child-process supervision
- lower local orchestration complexity: backup/restore can stop and restart the embedded server directly
- easier access to shared local resources like `local.db`, tray settings, print settings, and sync metadata

Technical tradeoff:

- main process becomes operationally important because it owns window lifecycle and backend lifecycle
- if main crashes, or native code crashes inside the worker, both desktop shell and local server go down together
- desktop-only responsibilities must be kept disciplined so main does not become a giant uncontrolled service layer

### What is used in the lifecycle today

Used:

- `app.whenReady()`
- `app.on('activate')`
- `app.on('before-quit')`
- `app.on('window-all-closed')`
- `app.on('will-quit')`
- `BrowserWindow`
- `Tray`
- embedded Fastify start/stop/restart helpers

Not used as the primary model:

- spawned backend child process
- renderer-side direct Node access
- renderer-side direct SQLite access

### How close-to-tray changes lifecycle behavior

The window close flow is intentionally not always the same as app quit.

If tray is enabled and `closeToTray` is enabled:

- clicking the close button does not end the process
- `mainWindow.on('close')` prevents default
- the window is hidden instead
- tray keeps the app alive

If `closeToTray` is disabled:

- the window is allowed to close; `window-all-closed` quits on non-macOS platforms, while macOS keeps the app available for activation

Why this is used:

- POS-style desktop software often needs to stay available for quick reopen
- it avoids repeated cold-starts during workstation use

### Why backup/restore uses a server restart

Manual backup and destructive restore stop the embedded server around the file operation.
Scheduled snapshots use the shared snapshot helper and do not all require a server restart.

The project uses:

- `runWithServerRestart(...)` (injected as `serverLifecycle.restartAround`)
- `serverLifecycle.stop()`
- file operation
- `serverLifecycle.start()`
- optional renderer reload

Why this is used:

- SQLite file replacement is safer when the embedded server is not holding it open
- it avoids DB corruption risks and stale file handles
- it ensures the server reconnects to the restored file cleanly

This is a good example of why embedded lifecycle ownership in main is useful.

## 2. IPC

### What IPC means here

IPC in Electron is the communication channel between:

- renderer process
- preload bridge
- main process

In Puntovivo, IPC is used only for desktop-native or desktop-private capabilities.

The business API is still primarily tRPC over HTTP.

That distinction matters:

- business logic: usually `/api/trpc`
- desktop capabilities: usually `ipcRenderer.invoke(...)`

### The IPC layering in this repo

```text
Renderer code
  -> window.electron / window.sync
  -> preload bridge
  -> ipcRenderer.invoke(channel, payload)
  -> handleTrusted(channel, handler): main window, top frame and app origin only
  -> Electron main code
```

Relevant files:

- [index.ts](../apps/desktop/src/preload/index.ts)
- [index.d.ts](../apps/desktop/src/preload/index.d.ts)
- [index.ts](../apps/desktop/src/main/index.ts)

### Why preload exists

The renderer runs with:

- `sandbox: true`
- `contextIsolation: true`
- `nodeIntegration: false`

So the renderer cannot and should not call Node/Electron APIs directly.

Preload exists to expose a controlled surface into `window`.

This project exposes:

- `window.electron`
- `window.sync`
- `window.session`
- `window.api` as an aggregate compatibility surface

Why this is used:

- keeps Node/Electron power out of arbitrary renderer code
- makes the allowed desktop API explicit
- improves security compared with enabling Node integration in the renderer
- allows TypeScript typing of the desktop bridge

### IPC diagram

```mermaid
flowchart LR
    UI[React component]
    Bridge[window.electron / window.sync]
    Preload[contextBridge.exposeInMainWorld]
    Invoke[ipcRenderer.invoke]
    Handle[ipcMain.handle]
    Main[Main process handler]

    UI --> Bridge
    Bridge --> Preload
    Preload --> Invoke
    Invoke --> Handle
    Handle --> Main
```

### What IPC channels are used

The repo currently uses `ipcMain.handle(...)` / `ipcRenderer.invoke(...)` request-response channels.

Examples:

Desktop shell / workstation:

- `get-app-version`
- `get-server-url`
- `get-auto-update-status`
- `check-for-app-updates`
- `restart-to-apply-app-update`
- `get-tray-settings`
- `update-tray-settings`
- `get-theme-preference`
- `update-theme-preference`
- `get-receipt-print-settings`
- `update-receipt-print-settings`
- `create-database-backup`
- `restore-database-backup`
- `print-receipt`

Desktop sync bridge:

- `sync:getStatus`
- `sync:triggerSync`

### Why this project uses invoke/handle instead of event-style IPC

The repo mostly uses request-response IPC because it matches how the UI consumes desktop capabilities:

- ask for tray settings
- save theme preference
- create backup
- trigger sync
- print receipt

These are all command or query operations with a natural return value.

Why this is technically preferable here:

- easier to type
- easier to reason about than free-form event buses
- easier to test because each channel maps to one function
- simpler error propagation because the promise rejects or resolves

What is not used heavily:

- long-lived streaming IPC channels
- renderer-to-main event bus for business state synchronization
- general-purpose pub/sub desktop state store

### Why most business data does not go through IPC

The project intentionally keeps business CRUD on tRPC instead of moving everything to IPC.

Why:

- same application API can run in desktop, web dev, and standalone server modes
- business rules stay in `packages/server`
- avoids duplicating backend logic into Electron main handlers
- keeps renderer code consistent across browser and desktop runtimes

This is one of the cleanest architecture decisions in the repo.

### No raw database bridge

The renderer has no generic table or outbox access: neither `window.db` nor
`window.api.db` exists, and main registers no `db:*` handlers. Business reads
and writes go through tRPC so role checks, audit, cash-session and fiscal
invariants always apply.

### How to extend IPC safely

Preferred process:

1. decide whether the feature is truly desktop-only
2. if it is business logic, prefer adding it to tRPC instead
3. if it is OS/runtime integration, add a preload method and a matching main handler
4. validate inputs in main, not only in renderer
5. return structured results, not ad hoc string payloads
6. keep channel names narrow and purpose-specific

Recommended pattern:

1. add method to `ElectronAPI` or `SyncAPI` in [index.ts](../apps/desktop/src/preload/index.ts)
2. mirror the typing in [index.d.ts](../apps/desktop/src/preload/index.d.ts)
3. expose it with `ipcRenderer.invoke(...)` in preload
4. register it in main with `handleTrusted(...)` from [trusted-ipc.ts](../apps/desktop/src/main/ipc/trusted-ipc.ts); a test rejects direct `ipcMain.handle(...)` calls
5. keep the actual logic in a helper function instead of inlining large handlers

Good use cases for new IPC:

- workstation hardware integration
- OS-level dialogs
- printer or receipt-device management
- packaged-app update behavior
- desktop-only file system operations

Bad use cases for new IPC:

- normal CRUD that already belongs in the tRPC backend
- duplicating a router procedure inside Electron main
- bypassing auth/tenant rules just because desktop is local

## 3. Watch-State

### Important clarification

There is no single subsystem called "watch-state" in the repo.

In practice, this phrase maps to three different patterns:

1. React local state watched by the component render cycle
2. TanStack Query watching server state
3. `useWatch(...)` from React Hook Form watching form field changes

If you were looking specifically for a desktop runtime watcher, that is not a major architectural primitive in this project today.

### The main "watch-state" pattern actually used in the repo

The most explicit "watch" API in the codebase is React Hook Form's `useWatch(...)`.

Examples:

- [useProductForm.ts](../apps/web/src/features/products/useProductForm.ts)
- [InventoryEntryModal.tsx](../apps/web/src/features/inventory/InventoryEntryModal.tsx)
- [InventoryAdjustmentModal.tsx](../apps/web/src/features/inventory/InventoryAdjustmentModal.tsx)
- [SiteLocationAssignmentsModal.tsx](../apps/web/src/features/sites/SiteLocationAssignmentsModal.tsx)
- [ProviderCategoryAssignmentsModal.tsx](../apps/web/src/features/providers/ProviderCategoryAssignmentsModal.tsx)

### What `useWatch(...)` is doing

`useWatch(...)` is used when one field needs to react to another field's current value during render.

Typical examples:

- payment method changes how payment UI behaves
- quantity changes a calculated preview
- mode changes what inventory form fields are shown
- selected IDs change checkbox/list selection behavior

Why this is used:

- avoids copying form data into extra component state
- keeps the form as the source of truth
- makes conditional UI render directly from current form values

This is consistent with the repo's general style:

- avoid duplicated derived state
- avoid `useEffect` just to mirror form state
- compute derived UI from the current source of truth

### Watch-state diagram in the renderer

```mermaid
flowchart LR
    Input[Form Input]
    RHF[React Hook Form state]
    Watch[useWatch(...)]
    UI[Conditional UI / derived preview]

    Input --> RHF
    RHF --> Watch
    Watch --> UI
```

### How watch-state relates to TanStack Query

For server data, the repo does not usually "watch" data manually.
It relies on TanStack Query subscriptions through hooks like:

- `useQuery`
- `useMutation`
- invalidation after mutations

So the renderer has two clear state ownership patterns:

- form-local transient state: React Hook Form + `useWatch`
- server state: TanStack Query + tRPC

This separation is technically useful because it avoids mixing:

- mutable form editing concerns
- cached server truth

### How to extend watch-state safely

Preferred rules:

1. if the value comes from the server, keep TanStack Query as the source of truth
2. if the value is form-local, prefer `useWatch(...)` over copied mirror state
3. if the value is cheap to derive, compute it during render
4. avoid `useEffect` whose only job is to synchronize one state value into another

Good pattern:

- watch payment method
- show/hide transfer reference input

Bad pattern:

- `useWatch({ control, name })` and then copy it into `useState`
- or `useEffect(() => setX(watchedField), [watchedField])`

Why the bad pattern is discouraged:

- extra render cycle
- stale synchronization bugs
- duplicated source of truth

## How These Three Concepts Fit Together

The easiest way to think about the desktop architecture is:

- lifecycle decides when the desktop runtime starts, hides, restores, quits, and restarts the embedded server
- IPC is the controlled bridge from renderer to desktop-only capabilities
- watch-state is mostly a renderer concern for local UI/form reactivity, not the main desktop runtime mechanism

Another way to say it:

- lifecycle = process orchestration
- IPC = process communication
- watch-state = UI reactivity

## Practical Extension Guide

### If you need to add a new desktop feature

Ask these questions in order:

1. Is it business logic or OS integration?
2. Does it need to work in browser mode too?
3. Does it need SQLite file access or other Node/Electron APIs?
4. Is the state local form state, server state, or desktop runtime state?

Use this decision table:

| Problem                                     | Preferred extension point        |
| ------------------------------------------- | -------------------------------- |
| CRUD or business rules                      | tRPC router in `packages/server` |
| OS dialog / tray / print / backup / updater | Electron IPC via preload + main  |
| Local form reactivity                       | React Hook Form `useWatch(...)`  |
| Cached server UI state                      | TanStack Query                   |
| DB file replacement or server restart       | Electron main lifecycle helper   |

### Example: adding a new workstation setting

Use this path:

1. add persistence logic in main using `appSettings`
2. register the channel with `handleTrusted(...)`
3. expose method in preload
4. type it in `index.d.ts`
5. consume it from a renderer settings card

### Example: adding a new business operation

Use this path:

1. add a tRPC procedure in `packages/server`
2. call it from the renderer with the tRPC client
3. invalidate relevant queries
4. do not add IPC unless the feature also needs Electron/OS access

## Key Technical Reasons Behind the Current Design

### Why main owns lifecycle

- Electron process lifecycle only exists there
- BrowserWindow, tray, updater, print, and dialogs are main-process concerns
- embedded server restart for backup/restore is only safe from main

### Why preload owns the public desktop bridge

- keeps renderer isolated
- narrows attack surface
- provides typed desktop capabilities

### Why server owns business logic

- shared between desktop, web dev, and standalone server modes
- avoids duplicated rules
- keeps tenant/auth/business constraints centralized

### Why watch-state stays mostly in the renderer

- UI reactivity belongs near the UI
- React Hook Form and TanStack Query already solve most observation needs
- no need for a custom global watcher system

### Why desktop updates use an archived staged feed

- Every release starts at a 10% `stagingPercentage`; operators promote the
  immutable release feed to 50% and 100% through
  `.github/workflows/update-rollout.yml` without rebuilding installers.
- Rewritten `latest*.yml` appcasts are archived on their GitHub Release so
  staged promotion never rebuilds an installer. The promotion workflow emits
  only `mode=normal`; it cannot publish a remote rollback.
- `update-policy.json` comes from the fixed GitHub Pages origin and describes
  rollout intent only. Electron keeps `allowDowngrade=false`, and a
  `safeStorage`-sealed local floor rejects any candidate below the highest
  installed version. A historical `mode=rollback` policy is displayed as a
  manual-recovery notice and never authorizes the client to downgrade.
- `auto-update-history.json` under Electron `userData` uses schema v2. It
  records the installed transition plus the version, timestamp, release fields,
  and SHA-512 identity of a completed download. After restart the download is
  visible but installation stays disabled until `electron-updater` reconfirms
  the same artifact in the current process.
- Emergency rollback is a separate, explicitly approved manual-installer
  operation with backup and post-install validation. It is never controlled
  only by the appcast origin.
- The design remains intentionally incomplete for tenant-level stable/beta
  choice, arbitrary version pinning, and telemetry-triggered automatic
  rollback. Those policies require a real monitored fleet and cannot be
  inferred from local updater state.

## Relevant Source Files

- Main desktop runtime:
  [index.ts](../apps/desktop/src/main/index.ts)
- Auto updater:
  [auto-updater.ts](../apps/desktop/src/main/auto-updater.ts)
- Update policy, floor, and history:
  [update-policy.ts](../apps/desktop/src/main/auto-updater/update-policy.ts) and
  [update-history.ts](../apps/desktop/src/main/auto-updater/update-history.ts),
  plus
  [update-floor-store.ts](../apps/desktop/src/main/auto-updater/update-floor-store.ts)
- Preload bridge:
  [index.ts](../apps/desktop/src/preload/index.ts)
- Preload typings:
  [index.d.ts](../apps/desktop/src/preload/index.d.ts)
- Renderer entry:
  [main.tsx](../apps/web/src/main.tsx)
- Architecture summary:
  [ARCHITECTURE.md](../docs/ARCHITECTURE.md)
- Debugging notes:
  [DEBUGGING.md](../docs/DEBUGGING.md)
