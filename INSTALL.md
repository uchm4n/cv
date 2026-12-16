# Installing CV

## 1. Verify your download

Every release includes `SHA256SUMS`. After downloading the binary for your
platform and `SHA256SUMS` into the same directory, verify the digest:

- macOS: `shasum -a 256 -c SHA256SUMS`
- Linux: `sha256sum -c SHA256SUMS`
- Windows (PowerShell): `Get-FileHash .\cv-windows-x64.exe -Algorithm SHA256`
  and compare with the `cv-windows-x64.exe` line in `SHA256SUMS`.

Do not install a binary whose digest does not match. `SHA256SUMS` is published
in the same GitHub release, so a matching digest confirms the download matches
the published release asset and detects corruption or a modified download; it
does not independently prove who published the binary, since macOS builds are
ad-hoc signed but not notarized and Windows builds are unsigned. Treat the
configured GitHub release as the source.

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
for new releases from this repository (disable it in Settings). Create a
workspace backup from the app before upgrading.

## 4. Updating

People on older builds without the updater must perform the first
updater-enabled upgrade manually: download the asset for your platform,
verify it against `SHA256SUMS`, quit CV completely, and replace the old
app or binary. Your data stays in its storage roots.

Once a packaged build contains the updater and its configured release
repository, CV checks at most once a day and Settings → About & updates
can check now. When a newer stable version is shown, choose **Update** to
download and verify it in the background, then **Restart to finish** to
drain running work, install the expected version, and reopen the same
workspace. **Later** hides the toast for that version without hiding the
action in Settings. Ordinary quitting, restarting, or relaunching never
installs an update; only **Restart to finish** does.

If update checks are disabled, the build has no configured release
repository, or the installation location is not writable, use the manual
download link in Settings or on the release page, verify `SHA256SUMS`,
quit CV completely, and replace the old app or binary by hand.

## 5. Recovery and storage roots

Before replacing the installation, an update attempt keeps a recovery
folder under the backups root (by default
`<data root>/backups/update/<attempt-id>/`) with a local SQLite
copy `database.sqlite` and one importable `profiles/profile-<id>.json` per
saved CV. CV never rolls back automatically; successful updates clean up
only their generated files and keep your own backups and exports.

If an update or startup fails:

1. Quit CV if it is still running, and copy the recovery folder to a safe
   place. The native failure message also shows the recovery folder path
   and a **Download CV** link.
2. Quit CV if it is still running, then reinstall CV from the release
   page, verifying `SHA256SUMS`.
3. If an interrupted database migration still blocks startup after
   reinstalling, quit CV and move the old configuration root and data root
   intact to a safe location, along with any custom storage folders listed
   below. Do not delete them. Launch CV to start with a fresh workspace.
4. Restore individual profiles with **Import JSON** in setup or the CV
   Editor, choosing files from `profiles/` inside the copied recovery
   folder. Import JSON restores editable profile content as new profiles;
   it does not restore pipelines, scans, active state, settings, or
   credentials. The `database.sqlite` recovery copy is a local copy, not a
   workspace ZIP; do not upload recovery files.

Default per-OS roots:

| OS | Configuration root | Data root | Cache root | Logs root |
| --- | --- | --- | --- | --- |
| macOS | `~/Library/Application Support/CV/config` | `~/Library/Application Support/CV/data` | `~/Library/Caches/CV` | `~/Library/Logs/CV` |
| Linux | `${XDG_CONFIG_HOME:-~/.config}/cv` | `${XDG_DATA_HOME:-~/.local/share}/cv` | `${XDG_CACHE_HOME:-~/.cache}/cv` | `${XDG_STATE_HOME:-~/.local/state}/cv/logs` |
| Windows | `%LOCALAPPDATA%\CV\config` | `%LOCALAPPDATA%\CV\data` | `%LOCALAPPDATA%\CV\cache` | `%LOCALAPPDATA%\CV\logs` |

The default data root contains `database.sqlite`, `backups/`, `documents/`,
`intro_media/`, and `browser-profile/`. Custom storage overrides live in
the configuration root's `settings.json` under `paths` (`data`, `cache`,
`logs`, `database`, `browser_profile`, `documents`, `media`, `backups`);
Settings → Storage can move data, database, cache, browser profile, and
documents while pinning the new locations. If you used any custom
override, preserve and move that folder with the old roots during step 3.
