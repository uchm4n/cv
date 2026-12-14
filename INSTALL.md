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
3. The app is ad-hoc signed but **not notarized by Apple** (CV is an
   independent open-source project without an Apple Developer Program
   subscription). On first launch macOS will block it with *“Apple could
   not verify CV is free of malware that may harm your Mac or compromise
   your privacy.”* Only after verifying the SHA-256 digest above, allow it:

   - **System Settings:** open **System Settings → Privacy & Security**,
     scroll to the Security section, click **Open Anyway** next to the
     blocked CV message, and confirm. (On macOS 15 Sequoia and newer,
     launch the app once, dismiss the warning, then use Open Anyway within
     an hour.)
   - **Terminal (alternative):** remove the quarantine flag macOS attached
     to the download, then open the app normally:
     ```bash
     xattr -dr com.apple.quarantine /Applications/CV.app
     ```

   Verify the ad-hoc signature itself if you want:
   `codesign --verify --deep --strict /Applications/CV.app` (expected to
   print nothing and exit 0). Do not disable Gatekeeper globally, and do
   not bypass the block if the digest in step 1 did not match.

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
