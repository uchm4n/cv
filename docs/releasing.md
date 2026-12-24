# Releasing CV binaries

Publication is deliberately boring: a protected tag in this public
repository triggers verified builds, and a single protected `publish`
job creates a **draft** release in this same repository. A maintainer
downloads the draft assets, verifies them, and publishes the release by
hand. Nothing publishes from a pull request, a routine push, or a
`workflow_dispatch` run. End users download anonymously, and the app's
update check polls this repository's latest release (the repository
slug is baked into release binaries at compile time).

## Provisioning (one-time, maintainer only)

The workflow fails closed until all of these exist. None of it is
created by CI.

1. **Repository variable.** Settings → Secrets and variables → Actions
   → *Variables* tab → New repository variable:
   `CV_RELEASE_REPOSITORY` = `uchm4n/cv` (this repository's slug; the
   final component must be `cv`). Release builds bake this variable
   into the binaries at compile time (the `build` job sets it from
   this variable, so both the Unix and PowerShell cargo steps inherit
   it); an unset variable ⇒ the value is empty at compile time, the
   baked slug fails validation and falls through to the runtime
   environment, and shipped binaries therefore have update checks
   unavailable (fail-safe, no requests are made).
2. **Canaries secret.** `CV_PRIVATE_CANARIES` (Settings → Secrets and
   variables → Actions → *Secrets* tab): UTF-8 text, one private
   marker per line; blank lines and `#` comments are ignored, and
   **entries shorter than 4 characters are silently dropped** by the
   verifier's loader — use long random markers (16+ characters). On
   tag runs the build fails closed with `canary-material-missing` when
   the secret is unset, empty, or every entry is dropped, so provision
   it before the first release tag. Recovery: fix the secret, then
   Actions → the failed tag run → *Re-run all jobs* (a re-run preserves
   the original tag-push event, so the publish path is evaluated again
   unchanged).
3. **Environment protection — create this BEFORE the first release
   tag.** Settings → Environments → New environment named `release`.
   ⚠️ A workflow that references a not-yet-created environment causes
   GitHub to auto-create it **without any protection rules**, and the
   manual approval below would silently not happen. Create it first,
   then configure it:
   - *Required reviewers*: add yourself (manual approval before the
     publish job runs).
   - *Deployment branches and tags*: choose **Selected branches and
     tags**, *Add rule* → *Tag* → pattern `v*.*.*`. This also stops
     branch or dispatch deployments from ever requesting the
     environment outside release tags.
4. **Tag protection (recommended).** Settings → *Rules* → Rulesets →
   New ruleset: name it e.g. `release-tags`, set the target to **Tags**,
   *Tag name pattern* `v*.*.*` (Include), enable the creation/update/
   deletion restrictions, and add yourself under *Bypass list* so you
   can still push release tags. The workflow also enforces the shape
   itself: only a strict `vX.Y.Z` tag whose version equals the
   `Cargo.toml` package version can publish.

## Cutting a release

1. Bump the version and tag with the release script (clean tree on
   `main` required):

   ```sh
   npm run release            # patch: 0.1.0 -> 0.1.1
   npm run release -- minor   # 0.1.0 -> 0.2.0
   npm run release -- major   # 0.1.0 -> 1.0.0
   npm run release -- --dry-run   # preview only, writes nothing
   ```

   The script updates `Cargo.toml` and the `cv-rust` entry in
   `Cargo.lock`, commits just those files (`chore: release vX.Y.Z`),
   tags, and pushes branch + tag. Run the full test suites before
   cutting.
2. The tag push runs the `verify` job, five `build` jobs, and the
   Ubuntu `server-rehearsal` job. Tag runs require canary material and
   the complete license-notices generation; any failure stops the
   release (failures include `canary-material-missing` and
   `notices-incomplete`, which names any crate whose license text could
   not be sourced). `server-rehearsal` downloads `cv-linux-x64`, builds
   a temporary next-version release from the same checkout, and runs
   the isolated headless Linux server lifecycle under Supervisor and
   loopback Nginx; `publish` waits for it, so a failed rehearsal blocks
   publication.
3. Approve the `release` environment deployment when prompted. The
   publish job then:
   - validates the tag shape, the `VERSION` attested by the verify
     job, and the `CV_RELEASE_REPOSITORY` slug (shape + `cv` name);
   - downloads the five build artifacts **by exact name** plus the
     release collateral (notices, notes template, verifier) — no
     private checkout, no wildcard uploads;
   - runs with the workflow's own `GITHUB_TOKEN` scoped by job-level
     `permissions: contents: write` (the only write permission in the
     workflow; every other job stays read-only);
   - verifies this repository is public, matches the configured slug,
     and has no existing release for the tag (it never overwrites);
   - generates `SHA256SUMS` over the five platform binaries (sorted by
     final filename), re-verifies every digest, and uploads exactly
     seven assets to a **draft** release: the five binaries,
     `SHA256SUMS`, and `THIRD_PARTY_NOTICES.md`.
4. Download the draft assets, verify `SHA256SUMS`, run the acceptance
   record below, fill in the release-notes highlights, and publish the
   release **manually** in the GitHub UI.

## Rollback

- **Draft not yet published:** delete the draft. Nothing was
  announced; the release tag stays (delete the tag too only if you are
  abandoning that version entirely — never reuse a version number).
- **Already published:** never overwrite release assets. Delete (or
  unpublish) the bad release and publish a corrective patch release.
  Upgrades are user-initiated (manual or in-app), and CV never rolls back
  automatically: a bad release only affects people who installed it.
  Failed self-update attempts retain the recovery folder and point to the
  recovery steps in `INSTALL.md`; workspace backups (created in-app)
  restore independently.

## Final acceptance record

For each actual final artifact, record the following before advertising
that target. Missing evidence blocks advertising the target; mocked API
coverage must be distinguished from voluntary live tests.

| Evidence | macOS arm64 | macOS x64 | Windows x64 | Linux x64 | Linux arm64 |
| --- | --- | --- | --- | --- | --- |
| OS/version + CPU | | | | | |
| File SHA-256 (matches `SHA256SUMS`) | | | | | |
| Signature state | ad-hoc re-signed at packaging; not notarized | ad-hoc re-signed at packaging; not notarized | unsigned | n/a (no signing) | n/a (no signing) |
| Clean launch | | | | | |
| Offline manual / JSON / PDF | | | | | |
| Opt-in AI capability (mocked vs live) | | | | | |
| Chrome install / missing cases | | | | | |
| Background scans | | | | | |
| Authenticated realtime | | | | | |
| Password lock across tabs | | | | | |
| Restart | | | | | |
| Cancelled Apply recovery | | | | | |
| Backup restore | | | | | |
| Update notice + manual upgrade on previous app data | | | | | |
| Localhost conflict, non-admin Windows account, Linux no-tray fallback | | | | | |
| Failure rollback | | | | | |

After standalone verification, retest the hosted site and CLI from a
normal (non-standalone) build.

## Self-update acceptance record

This local, ignored section records self-update evidence before a target
is advertised. Missing evidence blocks advertising that target; never
rehearse against a public release.

Procedure for each target, on a disposable OS account and staged fixtures
(never the real user account or executable):

1. Build two disposable source copies with increasing versions in
   `Cargo.toml` and `Cargo.lock`, the same non-empty compiled
   `CV_RELEASE_REPOSITORY`, the workflow's native release build commands,
   and `packaging/package.py`.
2. Run the packaged rehearsal from the old-version source copy (or any
   checkout whose compiled package version is strictly below
   `CV_TEST_NEXT_VERSION`, because `prepare` requires the next release to
   be newer than the test binary) with the old packaged executable and
   next packaged asset. The launch clears inherited environment
   variables, so both packaged builds must carry the non-empty compiled
   `CV_RELEASE_REPOSITORY` slug:

   ```sh
   CV_TEST_OLD_EXE=... CV_TEST_NEXT_ASSET=... CV_TEST_NEXT_VERSION=... \
     cargo test --locked --features standalone --test standalone_process \
     update_release_rehearsal -- --ignored
   ```

   The test copies the old install unit privately, stages and seeds the
   real next asset with fake HTTP and computed `SHA256SUMS` before
   launching the old build, saves a late edit, sends
   `Action::InstallUpdate` for the successful update, and expects the new
   generation to open and clean up. It then sends `Action::InstallUpdate`
   a second time with a wrong expected version and verifies the failed
   startup retains an importable recovery folder. Windows uses the
   native rehearsal below because `tests/support/standalone.rs` isolates
   Unix homes only.
3. Perform two successive upgrades of locally packaged versions and
   record the target and versions: close and reopen the tab, **Later**,
   retry a corrupt download, deny write permission, restart with a pending
   migration, preserve custom storage paths and login startup, confirm
   native failure actions and JSON import, then verify no
   successful-update files accumulate.

| Target | Artifact | Status |
| --- | --- | --- |
| macOS arm64 (host) | `cv-macos-arm64.zip` | Automated packaged rehearsal passed 2026-12-17 on macOS 27.2.1 arm64: old `0.1.3` (`35b550b872314c4b73dba64e6dc6353dd00c55849fd849ce0a8f934abb647206`) → next `0.1.4` (`f9c9a7e676ceb9d263de90c0e084926b36991da9a70fd5ff0848a264ee73a9ca`). Saved profile summary persisted, manual backup preserved, successful recovery removed; wrong-expected-version startup failed and retained `database.sqlite` plus importable profile JSON. The interactive desktop checklist (tab close/reopen, Later, corrupt-download retry, denied write permission, pending publication/migration restart, custom paths/login startup, native failure dialog buttons) was not run in a live session and remains unverified. |
| macOS x64 | `cv-macos-x64.zip` | Unverified — not run |
| Windows x64 | `cv-windows-x64.exe` | Unverified — not run |
| Linux x64 | `cv-linux-x64` | Unverified — not run |
| Linux arm64 | `cv-linux-arm64` | Unverified — not run |

## Linux server release rehearsal and recovery

Every release tag runs the `server-rehearsal` CI job on Ubuntu 22.04.
It downloads the built `cv-linux-x64` artifact, builds a second
temporary next-patch release with the configured
`CV_RELEASE_REPOSITORY`, and runs `scripts/server-rehearsal.sh` in an
unprivileged account with isolated XDG roots and test-only TLS for
loopback `cv.test`/`browser.test` fixtures. Headless checks cover
offline password enrollment, the four supervised services, HTTPS public
CV/PDF/media, exact Host/forwarding boundary and direct-origin forged
`CF-Connecting-IP` rate limiting, password login with CSRF and secure
cookies, private WSS subscribe/reconnect/revocation, a scheduled scan
with no admin session, >100 MB workspace transfer with a dropped
response, a real staged update to the second build under the same
Supervisor PID, crash-before-run recovery with the preserved previous
executable, post-migration interruption refusing automatic rollback and
offline snapshot restore preserving the failed database, and private
storage/log permissions. It installs nothing outside the disposable
runner and uses no production hostname, credential, firewall, TLS, or
Cloudflare configuration.

The CI job is intentionally headless: it does not exercise TigerVNC,
graphical Chrome rendering, or Cloudflare Access. Those remain a
mandatory manual pre-release gate for Linux server mode.

### Mandatory manual graphical/Cloudflare checklist (unchecked blocks publication)

Run against the exact candidate Linux server artifact on a disposable
Linux VM/container with a faithful TigerVNC display, Chrome, and a test
Cloudflare Access session. Never use a production host, real user data,
or published credentials.

- [ ] Record the evidence identity:
      - Date:
      - Tag/version:
      - Release asset and SHA-256:
      - TigerVNC and Chrome versions:
      - Cloudflare Access test policy/identity:
- [ ] TigerVNC and Chrome are reachable only through the intended
      loopback paths and Access-protected hostname; X11 and DevTools are
      not externally exposed, and VNC authentication/MFA are enforced.
- [ ] With no desktop login, the service boots in `--server` mode,
      Chrome launches in visible mode on the TigerVNC display, browser
      health is observed, and the browser profile persists across
      reconnect and update.
- [ ] Public CV/PDF/media, password login, admin editing, private
      realtime subscription/reconnect/revocation, scheduled work with
      no admin session, >100 MB workspace export/restore, and one real
      Settings update succeed through the public HTTPS origin.
- [ ] Observed outcome and evidence link are recorded:
      - Outcome:
      - Evidence/run link:

Unchecked boxes or missing date/digest block publication for that
release. Do not cite the headless `server-rehearsal` job as graphical
TigerVNC, Chrome, or Cloudflare Access evidence.

### Offline recovery procedure (server updates)

Use this only when a failed server update refuses to start or automatic
rollback cannot run. Never trigger recovery from the web UI and never
run it while Supervisor is serving.

1. Stop the Supervisor program as the service account (for example
   `supervisorctl stop cv-server`) and confirm the supervisor and its
   children have exited. Keep the account's `HOME`, `XDG_*`, `TMPDIR`,
   and `CV_SERVER_*` environment and keep installation paths unchanged.
2. Run the preserved previous executable as that account with
   `--server --recover-update`. The preview verifies the installation,
   paths, digests, snapshot, and recovery evidence and reports the
   recorded step, whether migration was recorded, and whether admission
   may have occurred. It never mutates files or data.
3. Only when the preview requires data recovery and admission may not
   have occurred, run the same preserved previous executable with
   `--server --recover-update --restore-data`. `--restore-data`
   authorizes restoring both the previous executable and the verified
   database snapshot; no other flag restores data.
4. If preview or recovery reports admission uncertainty, do not run
   `--restore-data`: preserve the failed state and reconcile possible
   newer writes through a compatible running release first.
5. Failed database copies and candidate executables remain under the
   owner-private `backups/update/<stage-id>/recovery/` evidence tree;
   preserve them for investigation. After successful recovery, start
   Supervisor and verify the service, public CV, and admin login.

Automatic rollback is limited to verified pre-migration/pre-admission
failures. A candidate that cannot enter the app leaves the journal for
this offline procedure, and failures after the migration marker never
auto-roll back.

### Linux server smoke evidence

Record the headless job result and the manual graphical checklist for
each published Linux server release. Missing evidence blocks
advertising Linux server mode for that target.

| Evidence | Linux x64 | Linux arm64 |
| --- | --- | --- |
| `server-rehearsal` CI run URL + result | | n/a — not covered by CI |
| Release artifact SHA-256 + date | | |
| Manual graphical TigerVNC/Chrome/Cloudflare checklist date + digest | | |
| Local/disposable rehearsal result + date | | |
| Observed limitations | | |

## Local dry run (no credentials, no upload)

```sh
python3 -m unittest discover -s packaging
# Package + verify one target, then rehearse the final inventory:
python3 packaging/package.py --target aarch64-apple-darwin \
  --version "$(python3 -c "import tomllib; print(tomllib.load(open('Cargo.toml','rb'))['package']['version'])")" \
  --out dist
python3 packaging/verify_release.py --directory dist --target aarch64-apple-darwin
# Generate the publish-collateral notices (complete mode fails closed):
python3 packaging/package.py --generate-notices THIRD_PARTY_NOTICES.md
```

## Known limitations

- macOS: ad-hoc signing only (no Developer ID, no notarization), because
  packaging re-signs the patched binary ad hoc. Windows/Linux binaries
  are unsigned. No signing claim is made anywhere in the release copy.
- Linux arm64 is built on `ubuntu-24.04-arm`, so it requires Ubuntu
  24.04+; do not advertise a 22.04 floor for that target until a 22.04
  ARM build exists. Linux x64 targets Ubuntu 22.04+.
- macOS x64 is cross-built from an Apple silicon runner; it needs a
  native Intel launch report before being advertised.
- License texts are included verbatim as shipped: Rust crates from
  `Cargo.lock`, JavaScript packages from `node_modules` (present after
  `npm ci`; the collateral step therefore runs after dependency
  installation), and the fonts. Entries that ship no license file (for
  example `r-efi`, whose `LGPL-2.1-or-later` option has no file in the
  crate) use the canonical SPDX text harvested from a single-license
  sibling, noted per entry; `packaging/licenses/LGPL-2.1-or-later.txt`
  is the canonical GNU text vendored for that fallback. Any crate or
  package that cannot be sourced at all fails the complete-notices
  gate and is named in the failure (`npm:<name>@<version>` for
  JavaScript packages).
