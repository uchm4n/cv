# Installing CV

## 1. Verify your download

Every release includes `SHA256SUMS`. After downloading the binary for your
platform and `SHA256SUMS` into the same directory, verify the digest:

- macOS: `shasum -a 256 -c SHA256SUMS`
- Linux: `sha256sum -c SHA256SUMS`
- Windows (PowerShell): `Get-FileHash .\cv-windows-x64.exe -Algorithm SHA256`
  and compare with the `cv-windows-x64.exe` line in `SHA256SUMS`.

Do not install a binary whose digest does not match.

## 2. Install per platform

### macOS (arm64 or Intel)

1. Unzip `cv-macos-<arch>.zip`.
2. Move `CV.app` to `/Applications`.
3. The app is ad-hoc signed but **not notarized**. On first launch macOS
   may block it: right-click the app and choose **Open**, or allow it under
   **System Settings → Privacy & Security**. Do not disable Gatekeeper
   globally.

### Windows x64

1. Run `cv-windows-x64.exe`. It is **unsigned**, so SmartScreen may show a
   warning; choose **More info → Run anyway** only after verifying the
   SHA-256 digest above.

### Linux x64 / arm64

1. `chmod +x cv-linux-<arch>`
2. Run `./cv-linux-<arch>`.
3. Requirements: GTK 3 and libappindicator runtime libraries for full
   system-tray support (the app still runs without them, with reduced tray
   functionality). The x64 binary targets Ubuntu 22.04+; the arm64 binary
   was built on Ubuntu 24.04 and requires Ubuntu 24.04+ (newer glibc).

## 3. First run

CV runs locally and talks to the network only for features you configure
(for example AI providers you add yourself) plus an optional daily check
for new releases from this repository (disable it in Settings). Create a workspace backup
from the app before replacing an existing installation with a newer
download; upgrades are manual — download a new binary, verify it, and
replace the old one.
