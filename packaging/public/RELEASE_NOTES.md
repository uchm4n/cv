## CV __VERSION__

<!-- Maintainer: replace the placeholder highlights below with the reviewed
     changes for this version before publishing this draft. Do not add
     links to private repositories or commits. -->

### Highlights

- _Add the reviewed highlights for this release here._

### Download and verify

Download the binary for your platform from this release, then verify it
against `SHA256SUMS` before installing — see
https://github.com/__REPOSITORY__/blob/__TAG__/INSTALL.md for the exact
commands. `SHA256SUMS` is published in the same release and confirms the
download matches the published asset (detecting corruption or a modified
download); it does not independently prove publisher identity.
`THIRD_PARTY_NOTICES.md` contains the full license texts.

| File | Platform |
| --- | --- |
| `cv-macos-arm64.zip` | macOS, Apple silicon |
| `cv-macos-x64.zip` | macOS, Intel |
| `cv-windows-x64.exe` | Windows x64 |
| `cv-linux-x64` | Linux x86_64 (Ubuntu 22.04+) |
| `cv-linux-arm64` | Linux arm64 (Ubuntu 24.04+) |

### Known limitations

- macOS binaries are ad-hoc signed, not notarized; Windows binaries are
  unsigned. Follow the install notes before overriding an OS warning.
- The Linux arm64 binary requires Ubuntu 24.04 or newer. Linux builds
  need GTK 3 / libappindicator for full tray support and degrade
  gracefully without them.

### Upgrading and recovery

People on older builds must install this updater-enabled release
manually: download the asset for your platform, verify it against
`SHA256SUMS`, quit CV completely, and replace the old app or binary. Your
data stays in place. Create a workspace backup from within the app before
upgrading.

On updater-enabled packaged builds, a newer stable release can be
installed from the app: choose **Update** to download and verify it in
the background, then **Restart to finish** or **Later**. Settings →
About & updates keeps the action available even after **Later**.
Ordinary quitting or restarting never installs an update. If automatic
updates are unavailable, disabled, or the installation location is not
writable, use the manual download link, verify `SHA256SUMS`, quit CV
completely, and install it by hand.

CV never rolls back automatically. If an update or startup fails, CV
keeps a recovery folder with `database.sqlite` and one importable
`profiles/profile-<id>.json` per saved CV. Copy that folder out, quit CV
if it is still running, reinstall CV from the release page, and if an
interrupted database migration still blocks startup, move the old
configuration and data roots (and any custom storage folders) intact to
a safe location before starting fresh.
Restore individual profiles with **Import JSON**; it restores editable
profile content as new profiles, not pipelines, active state, settings,
or credentials. See `INSTALL.md` for per-OS roots, custom storage
overrides, and the exact recovery steps. To return to an older version
manually, download it from its release page; your workspace backup can
be restored from the app.
