# 7-day store pilot

**Language:** English · [Español](./es/PILOT-7-DAYS.md)

This one-page guide helps store owners, managers, and accountants evaluate
Puntovivo over **7 days in parallel**, without turning off or changing their
current point-of-sale system.

> **Scope boundary**: use this pilot to validate checkout speed, cash
> accountability, site-owned stock, receipts, and day close. As documented in
> [PROJECT-STATUS.md](./PROJECT-STATUS.md), production fiscal certification and
> physical hardware qualification are still open gates, so the pilot runs
> alongside your active fiscal operation.

## Before you start (15 minutes)

1. Install the desktop app on a test workstation or start the local stack
   following the [README](../README.en.md#quick-start) and the
   [login guide](./LOGIN_GUIDE.md).
2. Create a trial business (or import a representative sample of 30 to 100
   products from CSV).
3. Store your five administrator recovery codes in a safe place.
4. If you plan to test a thermal printer, USB scanner, or serial scale, review
   the current support boundary in [HARDWARE-POS.md](./HARDWARE-POS.md).

## 7-day parallel plan

| Day | Operational goal | What to verify |
| --- | --- | --- |
| **Day 1** | Minimal setup and sample catalog | Business profile, taxes, 30–100 real products with barcodes and prices, and one active site. |
| **Day 2** | Fast checkout at the register | Scan items on `/sales` or `/touch`, test quantity (`Alt+C`), discount (`Alt+D`), suspended sales, and cash checkout with suggested change. |
| **Day 3** | Payment methods and receipts | Record QR transfers, split tenders, and credit sales with in-register payments; deliver printed or operator-controlled WhatsApp receipts. |
| **Day 4** | Inventory, purchasing, and returns | Record a purchase with an attached receiving document, a receipt-based return, and check site stock and movement history. |
| **Day 5** | Shift handoff and guided day close | Run a mid-day handoff with blind denomination counts, close the day from `Hoy`, and share the owner summary. |
| **Day 6** | Offline operation and recovery | Disconnect the workstation from the internet, complete 5 sales, reconnect, and run an encrypted backup plus a restore drill. |
| **Day 7** | Accountant review and decision | Export sales, day-close, and profitability reports; compare totals against your current POS and note concrete gaps. |

## Day-7 sign-off checklist

- [ ] Register staff could ring up sales and give change without getting stuck or checking docs.
- [ ] Guided day-close expected balance matched counted cash and received transfers.
- [ ] An encrypted backup was created and verified through a restore drill.
- [ ] Your accountant reviewed the reports and available export formats.
- [ ] Every tested peripheral (printer, drawer, scanner, or scale) was documented.

## Share results and ask for help

- **Questions during the pilot**: post in [GitHub Discussions (Q&A)](https://github.com/johnny4young/puntovivo/discussions/categories/q-a).
- **Tested hardware**: share your model, connection, and outcome in the [community POS hardware thread](https://github.com/johnny4young/puntovivo/discussions/863).
- **Reproducible bugs or setup issues**: check [TROUBLESHOOTING.md](./TROUBLESHOOTING.md) or open a [bug report](https://github.com/johnny4young/puntovivo/issues/new/choose).
