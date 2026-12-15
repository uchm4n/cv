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
commands. `THIRD_PARTY_NOTICES.md` contains the full license texts.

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

### Upgrading and rollback

Back up your workspace from within the app before upgrading. To roll
back, reinstall the previous version's binary from its release page;
your backup can be restored from the app.
