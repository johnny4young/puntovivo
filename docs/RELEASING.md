# Releasing Puntovivo

**Language:** [Español](./es/RELEASING.md) · English

How a version reaches the GitHub Release, the desktop update feed and the
website, which steps run on their own, and where the author has to say yes.
Note content rules live in [Human-first release notes](./releases/README.md);
release-candidate evidence lives in
[Testing and Release Validation](./TESTING.md#release-candidate-additions);
field recovery after a bad update lives in
[Operations runbooks](./OPERATIONS-RUNBOOKS.md#update-rollback).

## What runs on its own

| Stage                                                                                | Who                       | Workflow                                                    |
| ------------------------------------------------------------------------------------ | ------------------------- | ----------------------------------------------------------- |
| Release PR: version bump in the four `package.json` files plus `CHANGELOG.md`        | automatic, every push     | `.github/workflows/release-please.yml`                      |
| `Curated release notes` status on the Release PR                                     | automatic, every push     | `.github/workflows/release-please.yml`                      |
| Merge the Release PR                                                                 | **author**                | —                                                           |
| Tag plus a published (non-draft) GitHub Release                                      | automatic on merge        | `.github/workflows/release-please.yml`                      |
| Release body replaced by the curated Spanish and English notes                       | automatic on merge        | `scripts/publish-human-release-notes.mjs`                   |
| Money-flow E2E on the tag, web archive, signed installers, update feed at 10 percent | automatic on merge        | `.github/workflows/release.yml` (called as `workflow_call`) |
| Promote the feed to 50 or 100 percent                                                | **author**                | `.github/workflows/update-rollout.yml`                      |
| Marketing site                                                                       | automatic on site changes | `.github/workflows/deploy-web.yml`                          |

Merging the Release PR is the public step: the tag and the GitHub Release exist
seconds later, the installers attach while the run continues, and the update
feed reaches 10 percent of registers when the run ends. Every package is
`"private": true`; nothing is published to a package registry.

## Routine release, step by step

### 1. Agree on the version

release-please proposes the next version from the Conventional Commits since
the last tag and keeps one open Release PR from the branch
`release-please--branches--main--components--puntovivo`. Read the proposal:

```sh
gh pr list --head release-please--branches--main--components--puntovivo --json number,title,url
```

Confirm the version with the author. Forcing a different version has not been
done in this repository's history; ask the author before attempting it.

### 2. Prepare the release on main

Through a normal PR into `main`, before the Release PR merges:

1. Write `docs/es/releases/vX.Y.Z.md` first, then its English mirror
   `docs/releases/vX.Y.Z.md`, following
   [Human-first release notes](./releases/README.md). The first line must be
   `# Puntovivo vX.Y.Z — <title>`, both files need their four required headings,
   and each needs at least 120 words.
2. Check every claim against `docs/PROJECT-STATUS.md` and update that file when
   the release changes it.
3. Use a `docs(release): ...` commit. That type is hidden in
   `release-please-config.json`, so it does not appear in the changelog.
4. Do not edit `CHANGELOG.md` by hand while a Release PR is open.

The notes belong on `main`, not on the Release PR branch, which release-please
rewrites; the publishing job checks out the tag, so a note added after the merge
never reaches the release.

### 3. Run the gates on the release commit

- Wait for the `Curated release notes` status on the Release PR to be
  `success`. It is posted after each push to `main`.
- The Release PR's own CI is held as `action_required` because its commits come
  from `github-actions[bot]`. Approve the run under Actions and wait for it to
  pass. `main` requires no status checks, so nothing blocks the merge for you.
- Locally, from the Release PR head: `pnpm run ci:release` and
  `pnpm run test:e2e:web:prerelease`.
- When the cycle changed first-run setup, recovery codes, sign-in, the user
  menu, the header, Spanish chrome copy, or desktop packaging, run the real
  packaged desktop smoke before merging: locally with
  `pnpm --filter @puntovivo/desktop run package:desktop` followed by
  `node scripts/run-desktop-smoke.mjs --against-packaged apps/desktop/out-builder --renderer`,
  or by dispatching `.github/workflows/build-desktop.yml` with
  `validate_only=false` for the exact commit (see step 5). Do not rely on
  `validate_only=true`: that mode skips packaging and never runs
  `scripts/lib/packaged-first-use-journey.mjs`.
- Which [release-candidate additions](./TESTING.md#release-candidate-additions)
  a routine release must complete: ask the author.

### 4. Check the prerequisites

Names only; never print or copy the values.

- Repository secrets for macOS signing and notarization: `APPLE_CERT_P12_BASE64`,
  `APPLE_CERT_PASSWORD`, `APPLE_ID`, `APPLE_ID_PASSWORD`, `APPLE_TEAM_ID`.
  Without the certificate pair the macOS build is ad-hoc signed, smoke-tested
  and **not uploaded**: the release ships without a macOS installer and without
  `latest-mac.yml`.
- Repository secrets for the website: `CLOUDFLARE_API_TOKEN`,
  `CLOUDFLARE_ACCOUNT_ID`.
- Repository variable `PRODUCTION_API_URL`, passed to the web archive build as
  `VITE_API_URL`. Whether it must be set: ask the author.
- The `github-pages` environment serves the update feed.
- Everything else uses the run's `GITHUB_TOKEN`; no personal token is needed.
- Locally: `gh` signed in with write access, Node from `.nvmrc`, and the pnpm
  version in the root `packageManager` field.

`gh secret list` and `gh variable list` show which names exist.

### 5. Optional: build the candidate before merging

`.github/workflows/build-desktop.yml` packages and smoke-tests an exact commit
without publishing anything. Its inputs:

| Input           | Meaning                                                   |
| --------------- | --------------------------------------------------------- |
| `candidate_sha` | full 40-character commit SHA                              |
| `linux`         | build on `ubuntu-latest` (default on)                     |
| `mac`           | macOS 15 and 26 arm64; billed at ten times the Linux rate |
| `win`           | build on `windows-latest`                                 |
| `soak`          | 20-minute desktop soak on Windows                         |
| `validate_only` | skip packaging; faster, no artifacts                      |
| `harness`       | self-test the target-hardware harness (needs `win`)       |

```sh
gh workflow run build-desktop.yml --ref main -f candidate_sha=<sha> -f win=true
```

macOS runners are shared with other repositories; select only the platforms the
change needs.

### 6. Stop for the author's explicit OK

Do not merge the Release PR without it. Show the author:

- the version and the Release PR link;
- the two note files on `main` and the `Curated release notes` status;
- the CI, `ci:release` and prerelease E2E results, plus any candidate build;
- whether the macOS signing secrets are present.

### 7. Publish

The author merges the Release PR. Past Release PRs were merged with a merge
commit. That push to `main` starts the
`.github/workflows/release-please.yml` run that creates the tag and the GitHub
Release, then:

1. `curate-release-notes` replaces the generated body with the Spanish note
   followed by the English one in a collapsed block.
2. `build-artifacts` calls `.github/workflows/release.yml` with the tag:
   - `e2e-web` runs the prerelease money flows on `refs/tags/vX.Y.Z`;
   - `release-web` builds `apps/web` and uploads `puntovivo-web-vX.Y.Z.zip`;
   - `release-desktop` packages Linux, macOS and Windows, smoke-tests each
     package and uploads the installer and its blockmap;
   - `publish-feed` rewrites the `latest*.yml` feeds to the release downloads,
     writes `update-policy.json` at 10 percent, attaches them to the release and
     deploys them to GitHub Pages.

### 8. Watch the run

```sh
gh run list --workflow release-please.yml --limit 1
gh run watch <run-id>
```

`publish-feed` needs every `release-desktop` leg, so one failing platform keeps
the feed unpublished. The installers already uploaded stay on the release.

- **Workflow-only failure** (the YAML or a runner tool, not the tagged code):
  fix it through a PR into `main`, then rebuild the existing tag. A dispatch
  uses the workflow from `main` and checks out the code of the tag. This is
  how v1.21.0 recovered from a Windows packaging failure.

  ```sh
  gh workflow run release.yml --ref main -f tag=vX.Y.Z -f rollout_percentage=10
  ```

  The inputs are `tag` and `rollout_percentage` (`10`, `50` or `100`). Uploads
  use `--clobber`, so a rebuild replaces assets with the same name. Dispatching
  is a public action: get the author's OK first.

- **Failure in the tagged code**: the tag cannot change. Land a `fix:` on
  `main` and release the next patch.
- **Curated notes job failed**: from a checkout of the tag, with the author's
  OK, run `node scripts/publish-human-release-notes.mjs vX.Y.Z`.

### 9. Verify the live release

```sh
gh release view vX.Y.Z --json isDraft,isPrerelease,assets --jq '{isDraft,isPrerelease,assets:[.assets[].name]}'
curl -fsS https://johnny4young.github.io/puntovivo/update-policy.json
curl -fsS https://johnny4young.github.io/puntovivo/latest.yml | head -3
```

- The release is neither draft nor prerelease and carries ten assets:
  `puntovivo-web-vX.Y.Z.zip`, `Puntovivo-X.Y.Z-linux-x86_64.AppImage`,
  `Puntovivo-X.Y.Z-mac-arm64.zip` and `Puntovivo-X.Y.Z-win-x64.exe` (the last
  two with a `.blockmap`), `latest.yml`, `latest-mac.yml`, `latest-linux.yml`
  and `update-policy.json`.
- The body starts with `# Puntovivo vX.Y.Z — `.
- `update-policy.json` on Pages shows the new `targetVersion` and
  `rolloutPercentage` 10; each `latest*.yml` shows the new `version` and
  `stagingPercentage`.
- https://puntovivo.app shows the new version. The site reads the latest
  release in the browser, so no redeploy is needed. The `release` trigger of
  `.github/workflows/deploy-web.yml` does not fire for releases created by
  `github-actions[bot]`, which is every release-please release.
- `main` carries the new version in `.release-please-manifest.json` and
  `CHANGELOG.md`.

### 10. Promote the rollout

Each step needs the author's OK; when to advance is the author's call.

```sh
gh workflow run update-rollout.yml --ref main -f target_tag=vX.Y.Z -f rollout_percentage=50
gh workflow run update-rollout.yml --ref main -f target_tag=vX.Y.Z -f rollout_percentage=100
```

The inputs are `target_tag` and `rollout_percentage` (`10`, `50` or `100`). The
workflow republishes the feed archived on the release; it never rebuilds an
installer. Verify `update-policy.json` again afterwards.

### 11. Afterwards

- On Windows and Linux an update waits for an administrator to press
  **Restart to install**; see
  [Operations runbooks](./OPERATIONS-RUNBOOKS.md#update-rollback).
- `.github/workflows/build-desktop.yml` holds `PREVIOUS_RELEASE` and
  `PREVIOUS_ELECTRON` as the baseline for
  `scripts/verify-safe-storage-upgrade.mjs`, which fails closed when neither
  Electron nor `apps/desktop/src/main/db-key-store.ts` differs from it. Leave
  both unchanged after routine releases; bump them only in a PR that upgrades
  Electron or changes `apps/desktop/src/main/db-key-store.ts`.
- Remove the worktree and branch of the notes PR. release-please owns the
  Release PR branch.

## Rolling back

- **No remote downgrade.** A register never installs a lower version, and
  `.github/workflows/update-rollout.yml` has no rollback mode. Recovering a
  register is the manual-installer procedure in
  [Operations runbooks](./OPERATIONS-RUNBOOKS.md#update-rollback).
- **Fix forward** is the normal path: land the `fix:` on `main` and release the
  next patch.
- **Stopping the spread:** `.github/workflows/update-rollout.yml` accepts any
  tag that has an archived feed, so publishing the previous tag's feed would
  stop registers that have not updated yet. It has never been used that way;
  ask the author first.
- **Deleting a tag or a GitHub Release** has never been done, and release-please
  reads both; ask the author.
- **Website**: deploys are independent of releases. Rolling one back: ask the
  author.
