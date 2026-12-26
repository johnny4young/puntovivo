# POS Hardware

**Language:** English · [Español](./es/HARDWARE-POS.md)

Puntovivo keeps hardware effects outside the sale transaction. A completed sale
is durable before printing, drawer, scanner, or terminal work is attempted.
Hardware failures are queued, observable, and recoverable.

## Current support boundary

| Device or transport         | Current state                                                                                       |
| --------------------------- | --------------------------------------------------------------------------------------------------- |
| System printer              | Implemented through the Electron print boundary.                                                    |
| ESC/POS over TCP            | Implemented with target validation and failure reporting.                                           |
| Direct USB ESC/POS          | Not implemented; configuration must not claim support.                                              |
| Direct serial ESC/POS       | Not implemented; configuration must not claim support.                                              |
| RJ11 drawer through ESC/POS | Implemented where the selected printer transport supports the drawer pulse.                         |
| Serial scale                | Desktop app reads continuous, Toledo 8217 and ENQ scales per computer; typed weight stays.          |
| USB HID barcode scanner     | Implemented as keyboard-wedge input with cashier focus protection.                                  |
| Phone camera                | Retail barcode reads in the phone browser, with a bundled decoder and torch; frames stay on device. |
| Manual payment terminal     | Implemented as a recorded manual tender path.                                                       |
| Provider terminal SDK/API   | Adapter seam exists; no provider is production-qualified.                                           |
| Hub-client local bridge     | Implemented as a renderer-to-main IPC bridge that dispatches bytes locally without database access. |

## Architecture

- Device configuration and status are tenant and site scoped.
- The hardware outbox records retryable effects and terminal states.
- Renderer code never opens sockets or native devices directly.
- Electron preload exposes narrow invoke/handle APIs; main owns local transport.
- A hub-client bridge may print or open a drawer locally, but it cannot write
  sales, cash, inventory, fiscal, journal, or sync tables.
- Printer or drawer failure must not roll back a committed sale.
- Test and diagnostic actions must be auditable and role protected.

## Main implementation areas

- `packages/server/src/services/peripherals/` — contracts, registry, worker,
  transports, target policy, and drivers.
- `packages/server/src/db/schema/hardware.ts` — peripheral and hardware-outbox
  persistence.
- `apps/desktop/src/main/peripherals/` — local bridge and Electron transport.
- `apps/desktop/src/main/ipc/peripherals.ts` — IPC registration and validation.
- `apps/desktop/src/main/scale/` and `ipc/scale*.ts` — serial scale protocols,
  reader and per-computer selection ([ADR-0039](./architecture/0039-serial-scale-reader.md)).
- `apps/web/src/features/peripherals/` — administrative configuration and tests.

## Physical qualification gate

A device is supported only after a release candidate proves:

1. print, cut, drawer pulse, reconnect, timeout, and duplicate-job behavior;
2. cashier-speed scans, focus restoration, and duplicate-scan handling;
3. power loss and application restart with pending hardware work;
4. safe fallbacks that preserve the sale and tell the operator what failed;
5. model, firmware, operating system, connection type, and recovery steps in a
   maintained support matrix;
6. terminal cancellation, timeout, duplicate response, and offline-risk policy
   for every payment provider advertised as supported.

Follow the release-candidate checks in [TESTING.md](./TESTING.md). Remaining
hardware and payment gates are summarized in
[PROJECT-STATUS.md](./PROJECT-STATUS.md).

## Community hardware matrix

The statuses below keep community field reports separate from formal physical
qualification:

- **Qualified (release candidate)**: passed all six qualification criteria above
  with reproducible evidence. No model holds this status yet.
- **Community-reported**: tested in a store or bench setup by an operator or
  technician and documented in
  [GitHub Discussions #863](https://github.com/johnny4young/puntovivo/discussions/863).
  Does not constitute commercial certification.
- **Reports wanted**: common models in Latin American stores whose transport is
  already implemented and where field reports are welcome.

| Category | Common reference models | Transport / protocol | Status | Notes |
| --- | --- | --- | --- | --- |
| 80 mm thermal printer | Epson TM-T20III, Epson TM-T88V | ESC/POS over TCP or system printer | Reports wanted | Validate auto-cut, RJ11 pulse, and network reconnect. |
| Budget 58/80 mm thermal printer | Xprinter XP-58, Xprinter XP-80 / XP-N160II | System printer or ESC/POS over TCP | Reports wanted | Verify printable width (48 mm / 72 mm) and Spanish accents. |
| Cash drawer | Standard RJ11 drawer attached to an ESC/POS printer | Drawer pulse through ESC/POS printer | Reports wanted | Confirm kick fires only on authorized cash events. |
| Barcode scanner | Generic 1D/2D USB HID and Honeywell / Zebra HID scanners | USB HID keyboard-wedge input | Reports wanted | Test rapid consecutive scans and focus return on `/sales`. |
| Serial scale | Continuous-stream, Toledo 8217, or ENQ scales | Serial port in the desktop app | Reports wanted | Verify stable weight reads and manual weight fallback. |

To add or update a model in this table, reply in
[GitHub Discussions #863](https://github.com/johnny4young/puntovivo/discussions/863)
with the brand, exact model, firmware (if known), connection type, operating
system, Puntovivo version, tested actions, and failure recovery steps.
