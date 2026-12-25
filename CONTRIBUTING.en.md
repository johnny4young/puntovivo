# Contributing to Puntovivo

**Language:** [Español](./CONTRIBUTING.md) · English

Thanks for your interest in Puntovivo. This guide covers the essentials for
working on the codebase.

## Development setup

Requirements: Node.js `>=26.13.1`, pnpm `11.29.1` (via Corepack; Node 25+ no longer bundles it:
`npm install --global corepack`).

```bash
corepack enable
pnpm install --frozen-lockfile
pnpm --filter @puntovivo/desktop run native:ensure:electron   # verify the bundled Node-API prebuild loads under Electron
```

`better-sqlite3-multiple-ciphers` and `argon2` ship Node-API prebuilds, so nothing is
rebuilt from source; the last command only proves the prebuild loads under
Electron. If it fails, see
[Troubleshooting](./docs/TROUBLESHOOTING.md#1-native-module-fails-to-load). The
[README](./README.en.md) lists the development commands.

## Commit conventions

This repo uses [Conventional Commits](https://www.conventionalcommits.org/):
`feat:`, `fix:`, `refactor:`, `docs:`, `build:`, `chore:`, `ci:`, `test:`,
`perf:`. Scope with the module name, e.g. `feat(products):`, `fix(auth):`.

Versioning and the changelog are automated from these commit types by
release-please, so accurate types matter.

## Checks before opening a PR

Run the CI gate for the area you touched (these are the same commands CI runs):

| Area                                       | Command                      |
| ------------------------------------------ | ---------------------------- |
| `apps/web` (React / TypeScript)            | `pnpm run ci:web`            |
| `packages/server` (backend)                | `pnpm run ci:server`         |
| `apps/desktop/src/main` (Electron main)    | `pnpm run ci:desktop`        |
| `e2e/web`, login, sales or inventory flows | `pnpm run test:e2e:web`      |
| `e2e/electron` or the Electron bootstrap   | `pnpm run test:e2e:electron` |

Each runs typecheck + lint + test (and build for web/desktop). A change that
touches both frontend and backend should pass both `ci:web` and `ci:server`.
The two end-to-end suites run locally only. Any user-facing UI change also needs
a live web or Electron smoke in addition to tests.

## Pull requests

- Keep one logical change per PR.
- Make sure the relevant CI gate passes locally.
- All user-facing strings must be internationalized (English + Spanish);
  Spanish copy follows the [product copy register](#product-copy-register).
- A bot reviews every outside PR and issue first and comments with anything
  missing; see [contribution triage](./.github/triage/REVIEW.md).
- New public guides need English and Spanish versions with reciprocal language links.
  Register pairs in `docs/translations.json` and run
  `node scripts/check-documentation-translations.mjs`; see
  [documentation language rules](./docs/TRANSLATIONS.md).

## Product copy register

Every user-visible Spanish string in the application (interface, errors,
receipts, printed and exported documents) uses neutral Latin American Spanish
and addresses the user as usted. Never use voseo or tú forms in new copy.

- Imperatives, verbs and possessives: Seleccione una sede. Ingrese el código.
  Su sesión expiró. ¿Qué desea hacer?
- Labels that are nouns or infinitives stay as they are: Guardar, Cobrar,
  Compra.

## Contribution licensing

Puntovivo is dual-licensed under [GNU AGPLv3](./LICENSE) and a [commercial license](./COMMERCIAL-LICENSE.md). By submitting a contribution, you grant the copyright holder a perpetual, irrevocable, worldwide, non-exclusive, royalty-free, sublicensable copyright and patent license to use, modify, redistribute, and relicense your contribution as part of Puntovivo (including under AGPLv3 and commercial licenses).

## Reporting security issues

Please do not open public issues for security vulnerabilities. See
[SECURITY](./docs/SECURITY.md) for how to report responsibly.
