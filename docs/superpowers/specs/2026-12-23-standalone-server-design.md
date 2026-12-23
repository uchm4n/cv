# CV standalone server mode

2026-12-23 · Design for owner review · Baseline `d002a64` / `v0.1.17`

## What changes for the owner

Run one copy of CV continuously on Ubuntu. The laptop can be switched off. A visitor can read the active CV and download its PDF. The owner can sign in from a normal HTTPS browser to manage the workspace, restore a desktop backup, watch scans, review applications and install the next release. When a site needs a person, a second protected browser tab shows the **same Chrome profile and display** the automation uses. The owner completes authentication, reviews answers and decides whether to submit.

The initial move starts from the owner's exported workspace ZIP. The existing hosted service keeps serving visitors during staging. Success means a cold reboot, a logged-out scheduled run, a real browser reconnect and an upgrade rehearsal have all worked. Seeing a dashboard once is insufficient.

### Reading order

| Order | Deliverable | Exit condition |
|---|---|---|
| 1 | [Launcher, password and lifecycle](../plans/2026-12-23-standalone-server-01-runtime.md) | A private Linux process boots safely and drains under signals. |
| 2 | [HTTPS, accounts and realtime](../plans/2026-12-23-standalone-server-02-access.md) | A test proxy serves the public CV and a password-only owner dashboard with private WSS. |
| 3 | [Chrome, credentials and autonomous work](../plans/2026-12-23-standalone-server-03-automation.md) | Automation survives logout, display interruption and service restarts. |
| 4 | [Browser workspace transfers](../plans/2026-12-23-standalone-server-04-workspace.md) | An existing ZIP can be inspected, restored and exported safely over HTTP. |
| 5 | [Updates, Linux rehearsal and release](../plans/2026-12-23-standalone-server-05-updates-release.md) | The same Linux artifact passes both modes and an upgrade under real Supervisor. |
| 6 | [Owner-local deployment runbook](../plans/2026-12-23-standalone-server-06-deployment.md) | Approved, reversible installation, restore, proxy cutover and observation. Keep host inventory out of public Git. |

Plans 3 and 4 share the settings and control surfaces; apply in order. No intermediate build is ready for public exposure. Each plan names the tests for its part of this design.

## Decisions and boundaries

**Chosen by the owner:** one downloadable binary per existing platform, desktop by default, optional `--server`, Ubuntu with Supervisor, public CV plus password-protected `/admin` on the same domain, graphical persistent Chrome on TigerVNC, a separate Cloudflare Access + Tunnel VNC hostname, browser backup/restore, Settings updates and a staged transition. Keep Valet Nginx and ordinary proxied DNS for the main site. Only the two existing CV-related Valet files may be edited there. Add dedicated Supervisor program definitions. The owner manages Cloudflare.

**Proposed engineering defaults for review:** Linux-only server entry point; a dedicated unprivileged account and fresh XDG roots; explicit HTTPS origins and credential backend supplied at startup; enrollment via a hidden terminal prompt; 15-character minimum for server passwords; per-login private realtime channels; 8 MiB sequential upload chunks; a same-PID Linux update with manual recovery after an ambiguous migration; an isolated test proxy before cutover. Concrete values below are proposed contracts. Runtime facts such as installed packages, free ports, Cloudflare features and the service account name require verification.

**Authorization:** writing or approving these documents grants no remote permission. Do not run anything on the server, including read-only checks, forwarding, service status, package queries, test requests, edits, reloads or reboots, without specific permission for that operation. The prior two file reads have been used. No account changes, DNS changes, release publication or pushes are implied. Keep the owner's untracked files intact.

### Approaches considered

1. **Extend the standalone supervisor — selected.** It already owns SQLite initialization, embedded assets, process liveness, the owner, backup and GitHub update state. Add mode-specific admission, controls and update handoff at those boundaries. Cost: one Linux binary still needs the desktop stack's linked libraries even when no tray starts.
2. **Continue deploying the hosted development build.** Already supports public web routing and proxy trust, but lacks the standalone workspace, supervised helpers and release update path. Maintaining two production environments would defeat portable ZIP migration and one-click updates.
3. **Wrap the desktop launcher in a virtual screen and proxy its port.** This keeps native dialogs, passwordless tickets, dynamic ports, private CV routes, loopback origin checks and a detached updater. It cannot provide the requested web security or lifecycle. The virtual screen is useful for Chrome alone.

The remote access choice is deliberately narrow: use Access-rendered VNC over an outbound Tunnel for the display. Retain the current HTTPS reverse proxy for CV and existing key-based SSH for emergency maintenance. Migrating other hostnames or replacing Nginx belongs to later work.

### Global constraints

- Rust 1.99, edition 2024, laravel-rust 0.4.0, SQLite, Inertia v3, React, TypeScript, Tailwind v4 and Vite Plus.
- Keep the `standalone` feature, hosted PostgreSQL behavior, desktop defaults, release targets and workspace formats. No new service database, queue broker or frontend runtime.
- Linux `--server` only. One unprivileged owner, one active supervisor per config root. No application root privileges, public debug socket, arbitrary command or remote file picker.
- No server, Cloudflare, tag, push or publication action without separate authorization. Use isolated local fixtures and synthetic data.

Never send passwords, provider keys, connector tokens, application secrets, cookies, session IDs, CDP endpoints, ephemeral paths or archive contents to logs, error pages, telemetry or public props. A session cookie goes only to its intended browser; credentials entered by the owner go only to their intended endpoint. Protect session-bearing pages, error responses and transfer responses from caching. Follow the installed framework guides from `.agents/skills/writing-laravel-rust-apps/scripts/docs-path.sh`.

**Outside scope:** multi-user registration, hosted-database replication, continuous desktop sync, multi-node HA, paid Cloudflare products, automated CAPTCHA solving, automatic final submission, domain-wide firewall changes, a bespoke VNC client, new release channels and automatic unattended installs. The builder may choose private helper names, test fixture layout and component styling within the repository's conventions. Changing a trust boundary, recovery policy, exposure or cost requires owner review.

## 1. Process and configuration

```text
Visitor or owner → Cloudflare proxied DNS → Valet Nginx / HTTPS :443
                                          ├─ HTTP + /broadcasting/auth → 127.0.0.1:49737
                                          └─ WSS /app/{key}           → 127.0.0.1:49738

Owner → Access (exact identity + MFA) → browser-rendered VNC
      → Cloudflare Tunnel ← outbound cloudflared → 127.0.0.1:5901 → Xvnc :1 + WM
                                                                        ↑
Ubuntu supervisord                                                     Chrome
  ├─ cv-xvnc: foreground Xvnc :1                                         ↑
  ├─ cv-wm: lightweight window manager on :1                             │
  └─ cv-server: cv --server ── profile lock + verified CDP 127.0.0.1:49739 ┘
       ├─ HTTP child and private credential IPC
       ├─ Reverb child; server-side publisher stays on loopback
       ├─ queue:work and schedule:work with existing child commands
       └─ embedded assets, SQLite, documents, media, logs, restore and update state
```

Ubuntu Supervisor owns the foreground parent. CV's Rust `Supervisor` owns the four roles and one-shot helpers. Xvnc and the window manager are separate supervised processes because the window manager cannot outlive the display. `cloudflared` is a separate boot service. Do not run extra cron, queue, Reverb or Chrome daemons for this workspace.

| Invocation | Contract |
|---|---|
| `cv` | Existing desktop lifecycle, auto-open policy, process handoff and tray. |
| `cv --login-startup` | Existing quiet desktop behavior. |
| `cv --server --set-password` | Offline initialization/reset under the service account with a TTY and exclusive lock. Exit after saving. |
| `cv --server` | Linux foreground run; no native registration, tray, notification, launch ticket, native dialog or auto-open dashboard. |
| `cv --server --recover-update` | Offline preview using the preserved previous executable after a server update halted. `--restore-data` authorizes the destructive recovery described in §5. |
| Other combinations | Nonzero, generic usage; reject duplicates, values, unrelated framework commands and mixing modes. Preserve marked child/updater entry points ahead of launcher parsing. |

### Startup inputs

| Launcher environment | Validation and consumers |
|---|---|
| `CV_SERVER_URL=https://cv.example.com` | Required for serving. One absolute HTTPS DNS origin on default 443. Allow a single trailing `/` and canonicalize the host. Reject credentials, path, query, fragment, wildcard, IP, empty host, control characters, non-default port and ambiguous input. Derive `APP_URL`, Host, Origin, WSS and cookie policy. |
| `CV_REMOTE_BROWSER_URL=https://browser.example.com` | Optional, same grammar, different host. Omission hides the link and identifies manual access as unconfigured. Never take the URL from a route, scan or ZIP. |
| `CV_SERVER_CREDENTIALS=os` or `file` | Default `os`; select `file` explicitly following a failed headless OS-store rehearsal. No silent downgrade. |
| `HOME`, `USER`, `LOGNAME`, `PATH`, optional XDG roots, `DISPLAY=:1`, `XAUTHORITY` | Set explicitly for the service. Use the same roots for CLI recovery, updates and all children. Missing display degrades Chrome alone. |

Read operator inputs once in the launcher. Propagate validated settings through `ChildConfig` and typed `StandaloneBoot` fields; an HTTP header, a backup preference, a project `.env` or inherited `CV_SERVER_URL` without the CLI flag cannot enable server behavior. `--set-password` uses the same roots without requiring DNS, a running display or an available AI provider. No deployment-specific hostname in compiled code.

Use `Roots::discover` / `Paths::resolve`: `~/.config/cv`, `~/.local/share/cv`, `~/.local/state/cv/logs`, `~/.cache/cv` on default Linux. Keep secrets and ephemeral state outside `public/`. Use private umask `0077`. Keep the executable in its own owner-writable directory; the service account may replace only its own installation. Keep Valet, Supervisor, connector credentials and unrelated projects outside that account's write permissions.

### Startup and termination order

1. Reject a privileged Linux launch, invalid config or conflicting account lock. Never send a desktop `Open` action on a second server invocation. A desktop process targeting an enrolled service root must refuse with guidance to use a separate account/root.
2. Under the existing account lock, check interrupted installation state, previous process identity and liveness. Resolve the restore/storage journals before resolving live data paths. Prepare assets, installation secrets and the database using the existing bootstrap/snapshot path. Refuse missing established secrets, missing established DB, unknown schema or ambiguous journal.
3. Enrollment is a private `server-owner.json` containing only `{version:1, installation_id}` written atomically **after** a successful CLI password transaction. Require the matching marker, enabled owner password and valid singleton owner before starting any serving role, including on an internal restart or a provisional restore. Existing desktop passwords alone cannot accidentally publish a workspace. Reject enrollment of an existing desktop workspace with data; use a fresh service home and restore the ZIP. Repeating initialization after an interrupted first run may reuse only the verified empty bootstrap.
4. Pin HTTP `49737` and Reverb `49738` with fallback disabled. An occupied service port aborts before publication. Check Chrome `49739` separately: a previously verified Chrome may still be listening; an unrelated listener makes browser functions unavailable. No alternate ports, no killing unknown listeners.
5. Preserve current generation/attempt liveness, PID registration and 30-second post-migration readiness deadline. Probe `GET /local/boot-proof` over loopback with the **canonical Host**, no forwarded headers, only before admission. Check the expected nonce digest; never expose the nonce or proof externally. Check Reverb and both worker ready files, run interrupted Apply recovery, recheck children, commit provisional state, then publish the attempt. Until publication, all ordinary traffic gets `503` before any session write. Workers wait for that attempt. A bare TCP connection alone cannot prove the HTTP child is ours.
6. Run the existing monitor, control inbox, lock checks, update cadence and restart budgets in the foreground without an accumulating UI channel. Browser supervision is independent of owner session status. Preserve the current 1/2/4 second service retry budget per 60 seconds. After exhaustion, fail the parent for a failed HTTP role; expose degraded secondary roles with a retry path and sanitized logs. A held account lock or startup failure never produces a second owner.
7. On SIGTERM/SIGINT, refuse new admissions, stop scheduler and queue intake, finish the Apply admission critical section, drain HTTP and Reverb, reap helpers and verify descendants. Use the existing role deadlines including up to 35 minutes for the queue. Serialize shutdown with export/import and installation. Shutdown wins before an irreversible boundary; after it, finish journaling and stop at a recoverable point. Distinguish intentional exit `0`, startup/runtime failure `1` and usage/config error `2`. A normal stop leaves a verified detached Chrome available while Xvnc runs. Stop the display explicitly for maintenance that must terminate Chrome.

## 2. Authentication, HTTP and realtime

### Owner credentials

Use the current singleton `local_workspaces` row and `User` with the existing bcrypt configuration. The offline command runs the usual initialization and a short application scope; the framework child stdin already carries config, so the **launcher** reads the hidden password twice on a real terminal. No CLI argument, environment, piped input, plaintext persistence or default. Reject cancellation, mismatch, fewer than 15 Unicode characters, more than 72 UTF-8 bytes, NUL, newline and leading/trailing whitespace that would change under framework normalization. Preserve internal spaces and exact accepted bytes. Keep desktop's 6–72 byte policy.

Change the hash, enable protection, invalidate remember state and increment the epoch in a single DB transaction; delete prior owner sessions, revoke tickets and mark enrollment. A reset requires a stopped service and control of its OS account. A crash before enrollment completion remains closed to serving and permits a verified retry. Settings password change requires current password, the same new-password rules and confirmation; preserve only the requesting session with a fresh stamp and realtime audience. Logout revokes owner sessions. Never register password disablement in server mode.

Keep password-only `/admin/login`, no email field, no remember-me, no passwordless handoff. Use generic failure messages, database-backed limits of 5 attempts per client per minute and 30 per minute across the login endpoint, `429` with retry guidance. Count atomically before hashing. Apply a separate 5/minute per-owner limit to password reconfirmation. No sensitive request fields in redirects, old input or validation reports. Database sessions: host-only, path `/`, `Secure`, `HttpOnly`, `SameSite=Strict`, session cookie named `__Host-cv_<first 16 installation id characters>`, close-expiring, 120-minute idle lifetime. Keep framework CSRF validation and its readable token separate. Require current password again for ZIP export, destructive restore, provider key/endpoint changes, restart and installation. Never pass the confirmation to a supervisor message.

### External routing

| Surface | Server behavior |
|---|---|
| `GET/HEAD /`, `/cv.pdf` | Render only the active CV. With no active CV use the hosted `503` outcome, with no owner onboarding redirect. Expose no owner props, draft identifiers, private previews or inactive profiles. |
| `GET/HEAD /intro.mp3`, `/intro.mp4` | Serve only the exact configured files, retaining safe range/download behavior. Missing file: `404`. |
| Required built assets, fonts, favicons | Read-only embedded assets. Cache immutable fingerprinted assets only. No listing, source map, arbitrary storage or runtime paths. |
| `/admin/login` | Guest GET/POST with CSRF on POST and exact Origin. Preserve intended same-origin admin destinations; otherwise use the onboarding/dashboard rule. |
| `/admin` and all remaining admin routes | Authenticated current owner and matching session epoch. HTML guests go to login, JSON guests receive `401`, foreign accounts `403`, revoked sessions lose access. |
| `/broadcasting/auth` | HTTP application, authenticated current owner + valid login audience, CSRF and exact Origin. Guests, stale or mismatched subscriptions denied. |
| `/app/{key}` | Only WebSocket GET upgrades forwarded to Reverb with exact HTTPS Origin; preserve query. Public key alone grants no private subscription. |
| `/local/*`, `/api/version`, `/up`, `/apps/*`, debug, metrics, other hosts | Unavailable externally. Explicit proxy denies as well as application restrictions. No proxy route to CDP, VNC or the publishing API. |

Keep `APP_DEBUG=false`, use production configuration. Trust only `127.0.0.1` as the application proxy. Nginx must select the canonical vhost, reject unexpected Host, overwrite `Host`, `X-Forwarded-Proto: https`, and a single `X-Forwarded-For` from the verified client address. Remove `Forwarded`, forwarded host/port/prefix and extraneous client-IP headers. Accept Cloudflare's client-IP assertion only when the connecting peer is verified against Cloudflare's published ranges. Otherwise use the peer address. Avoid trusting user-provided chains or `*`. Enforce a single exact canonical Host and HTTPS evidence before session handling; reject missing, duplicate or contradictory values. Cross-origin mutations including login and upload require `403`; safe navigation may omit Origin. Keep desktop's exact loopback authority and rejection of forwarded headers.

Set `Cache-Control: private, no-store` on administration, auth, polling, previews, downloads and errors; bypass edge cache for those paths. Keep existing frame restrictions (`'self'` only for CV preview and sandboxed picker page, `'none'` elsewhere). Never serve collected third-party HTML with script or same-origin privileges in the admin origin. Validate the picker sandbox and sanitization in live browser tests. Retain `nosniff`, strict HTTPS redirects and safe referrers. Canonical redirects for aliases are limited to the four public read paths, with queries dropped; reject admin, mutation and WebSocket traffic there.

### Realtime isolation

`REVERB_SERVER_HOST` and the publisher stay `127.0.0.1`, port `49738`, internal HTTP. Set `REVERB_APP_ALLOWED_ORIGINS` to the exact DNS hostname. Emit escaped runtime Echo meta fields for the browser: public key, canonical host, explicit port `443`, scheme `https`. `realtimeOptions` needs that explicit number. Keep `/broadcasting/auth` on the web child. Proxy only `/app/<single-key-segment>` and require exact Origin, Upgrade and HTTP/1.1.

Existing private channels authorize at subscription time. A stale socket can ignore a client-side lock event. In server mode issue a random 128-bit lowercase hex **audience** per successful login, stored alongside `local_session_epoch` in the database session. Share the audience only with that authenticated session. Use server-only channel names `server.scan-runs.{audience}`, `server.assistant.{audience}` and `server.apply-runs.{audience}`; these cannot collide with the existing `scan-runs.{user}` patterns. The audience is a subscription key, not authentication by itself: check the authenticated owner, active owner row, epoch, expired session rows, and that the requested audience is present in this request's current session. Publish private frames only to distinct unexpired, current-epoch audiences using the same session lifetime and stored JSON interpretation as the supervisor's lock check. Missing, malformed or unreadable state yields zero recipients. Capture old audiences before revocation for best-effort `LocalLock`. A frame already in flight can arrive; later publications exclude the revoked login. Jobs persist results even with zero listeners. Keep hosted/desktop channel names and events unchanged.

## 3. Autonomous work and operator controls

### Chrome and human intervention

- Run a persistent foreground TigerVNC virtual session `:1` bound to loopback `5901`, with authenticated VNC, X authority and a small window manager usable without a logged-in desktop. Disable X11 TCP, autologout on viewer disconnect, terminal launchers and unnecessary clipboard/file transfer. Keep Chrome's sandbox enabled. Avoid `-ac`, `SecurityTypes=None`, `--no-sandbox`, public WebSocket debugging or general desktop credentials.
- CV owns the automation profile. Reuse `BrowserHandle`, the interprocess identity lock, PID + start time, profile, executable, port and observed browser ID checks. Validate before adoption and never attach to a foreign listener. Force visible mode and local CDP `127.0.0.1:49739` even if an archive prefers headless/minimized. Preserve HTTP-only fetch selection. Pass only necessary platform/display environment, including `XAUTHORITY`, to Chrome; remove app keys, IPC/config markers and descriptors.
- Start or verify once immediately after admission and then every 30 seconds with one bounded check at a time. On repeated failure cap retries at one per five minutes; allow immediate **Test browser**. A missing display, unsupported Chrome, locked profile or occupied port reports a recoverable state. HTTP CV, sign-in, queue and HTTP-only scans stay available. Browser work fails visibly; a down Tunnel alone does not affect local automation.
- On recognized sign-in walls or visible challenge pages, keep the existing job failure/attention state. Link to the remote browser beside the affected source, scan or Apply run. A completed scan's temporary tab may already be closed: show the original validated site link for manual navigation in remote Chrome. Never claim that a scan tab remains open. Do not loop retries or send a challenge to an AI solver. For Apply `needs_human` preserve Resume/Cancel and the same tab when still valid. For `ready`, the human reviews and submits manually. A lost Apply tab or interrupted run requires fresh explicit intent.
- The desktop viewer can be closed independently. Cookies persist only as long as the site and local profile permit. Use a dedicated service profile without personal sync. Logging out of CV revokes CV access; ending Access/VNC is a separate action. A VNC session is equivalent to control of the account running Chrome. Loopback alone does not isolate other processes on the host; this design assumes a trusted single-owner Ubuntu host. If other local accounts or services are untrusted, isolate on a separate VM before deployment.

### AI provider credentials

Reuse `CredentialStore`, `CredentialBackend`, `account_for`, owner-checked IPC, `apply_submission` and revision pinning. Prefer unattended OS storage verified following a cold boot. Explicit `file` uses `~/.config/cv/credentials/<sha256(account)>`, owner-only directory `0700`, regular files `0600`, atomic private writes, no symlink traversal, no account strings in file names. This fallback stores plaintext protected by Unix permissions. It offers no protection against root, same-UID access, VNC account compromise or unencrypted disk copies. Exclude it from workspace exports and application recovery bundles.

Use a single selected backend for reads, writes, state and deletes. Persist the selected backend in an owner-only installation marker after the first saved credential. A later startup with a different selection must not look in the new backend and call an existing reference absent: mark credentials unavailable, keep both stores untouched, and explain that the original selection must be restored to remove the old key before switching. Never fall back to a session key in server mode. Failure or locked storage displays **Unavailable**, retains the reference and permits the CV to serve with AI disabled. Empty key input preserves an available key only at the same provider + normalized endpoint. Confirm provider destination and key changes with the owner password. Reject unsafe provider URLs before saving or testing. Only web and queue receive a resolved AI key through the existing private startup pipe. Clear references on restore, invalidate stale jobs and remove a superseded secret only after durable success. Do not delete the previous workspace's key during provisional cutover. Explicit backend changes require re-entry and deliberate retirement of the old credential.

### Settings and onboarding

```text
Settings → Browser & scanner                  Server · Display :1
Chrome  Running                  [Test browser]  [Open remote browser ↗]
If blocked: Finish sign-in in remote Chrome, then retry this scan.

Settings → Workspace backup
[Download workspace ZIP]   [Choose ZIP…]   Uploading 48 / 132 MiB [Cancel]
Preview: version · creation date · counts · size · warnings
[Replace this workspace…] → confirm current password and consequences

Settings → Network & services
Public origin · secure WebSocket endpoint · role health · [Restart services…]
Settings → Security             Password required · [Change password]
```

Share `server_mode` and an optional trusted `remote_browser_url` only in the appropriate runtime context. Use a normal external anchor with `target="_blank" rel="noopener noreferrer"`; no token, source URL or login state in the link. Use existing keyboard-accessible dialogs, visible field labels, recoverable error messages and live status. Keep backup accessible from first-run onboarding before a profile or AI key exists. Keep contact, scans, AI, worker concurrency, fetch mode/timeouts, security and update preferences. Show server-managed fields read-only. Hide login startup, desktop notifications, auto-open, window mode, executable paths, port editing/fallback, filesystem open/move, native backup operations, reset-to-desktop-defaults, clear-cache and quit. Enforce equivalent restrictions in the request handlers and supervisor inbox. Reject forbidden field submissions even in a mixed form before any partial write. Preserve settings revision checks. A password change, a failed provider save, and an offline browser must all have clear status.

## 4. Workspace transfer contract

Reuse the `cv.workspace` ZIP writer (v3) and validator (v1–v3). Freeze their semantics: 2 MiB manifest, 128 MiB records, 10,000 members, 2 GiB expanded data, existing path/type/count/digest and Knowledge Vault checks. A separate server transport cap of **2 GiB + 16 MiB** allows ZIP overhead. No archive format change. Reject excessive size or insufficient disk space explicitly; never raise a global proxy limit to accommodate a ZIP.

Use a single private transfer slot under the configuration root (`transfers/`), not inside a generation directory that restore replaces, and a short exclusive file lock for metadata mutations. A 32-character random lowercase hex ID identifies the slot. Bind it to generation, owner, login audience, epoch, kind and settings revision; keep the record through the restore generation switch so its result can be observed and cleaned safely. Keep paths, timestamps, progress and bytes private. Only that session can query, append, preview, confirm or download. A path from the caller is never accepted. Use same-origin HTTP, the authenticated web group and CSRF on mutations. No multipart parser on unrelated routes. `202` means accepted; only a ready record means complete.

| Method and path | Body / response |
|---|---|
| `POST /admin/workspace-transfers` | `{kind:"export",current_password}` or `{kind:"import",size}`. `202 {id,kind,state,offset,size}`. Reject any active operation with `409`. |
| `POST /admin/workspace-transfers/{id}/chunks` | Multipart `offset` and `chunk` using `Blob.slice`. Exact next offset; 8 MiB except final remainder; 9 MiB request cap. `200` with authoritative progress, `202` on final accepted chunk. |
| `GET /admin/workspace-transfers/current` | Return the active slot for this owner and login, if any, so a reloaded page can cancel and restart instead of waiting for expiry. A slot is never resumed from a reselected file without an explicit new upload. |
| `GET /admin/workspace-transfers/{id}` | Same safe fields plus optional error code. States `uploading`, `preparing`, `inspecting`, `ready`, `restoring`, `failed`, `cancelled`, `committed`. Never serialize a filesystem path. |
| `GET /admin/workspace-transfers/{id}/download` | Ready export only. Stream `application/zip` attachment `cv-workspace-YYYY-MM-DD.zip`, `private, no-store`. Allow a retry by the same session during the retention window. |
| `DELETE /admin/workspace-transfers/{id}` | Cancel or remove a completed transfer, `204`; return `409` after confirmation. Drain an owned helper before deleting its files. |
| `GET /admin/service-actions/restore-preview` | Reuse `RestorePreviewView` counts, warnings, id, digest, revision and date after the same binding checks. |
| `POST /admin/service-actions` | `action:"confirm-restore"` with preview id, digest, revision and current password. Atomically claim once. Return the existing acceptance envelope and expect reconnection. |

On a lost chunk response, read authoritative progress; resume with the same selected file and current page only. No blind append or cross-session partial resume. Enforce total bytes against metadata on every write; truncate an uncommitted tail to the last durable offset or fail safely if shorter. Use `413` for oversized requests, `422` invalid input/archive, `409` conflicts, `404` missing/foreign/expired handles, `507` insufficient space and `503` unavailable helper. Expire inactive uploads and ready/failed results after 30 minutes. Cap preparation at 35 minutes. Sweep abandoned processes/files at startup and on a one-minute cadence. Protect confirmed restore material until journal resolution. Never delete unknown files or follow links.

Perform ZIP generation/inspection outside the HTTP timeout and supervisor tick using tracked, bounded helpers. Keep the existing snapshot and export command. Revalidate the archived file on confirmation and before apply, including owner, epoch, revision, preview id, exact digest and available space. Lock out conflicting maintenance, settings changes and second confirmations. Return to a coherent state on cancellation or failure. Filesystem space must cover incoming bytes, a consistent snapshot and staged data on each affected volume. A snapshot or journal error stops the operation before changing live paths.

**Restore:** keep the existing provisional database/document/media switch and boot verification. Restore portable content including supported Vault data; retain destination owner/password, enrollment, install secrets, operator configuration and local profile location. Drop prior sessions, increment the epoch, clear provider credential and session references, keep scheduled sources and the global scan switch off. Keep the destination's old credential intact during provisional cutover so rollback still has a working workspace; only after the restored generation is admitted delete that old installed credential and its cleanup record (retrying safely if the backend is unavailable). Exclude the browser profile, passwords, connector state, installation files and AI secrets from the ZIP. Archived `credential_ref` values are never resolved. Existing server browser cookies are separate from backups; the first migration starts with an empty profile. Reapply the visible/port/server overrides after reading any archive preferences. A wrong password, changed file, failed migration or failed first boot leaves the prior workspace active or a recoverable journal with no traffic. Show the final outcome after fresh sign-in. Portable backups contain private CV and application documents; protect downloaded ZIPs accordingly.

## 5. Upgrades and recovery

Preserve the protected tag → verified five artifacts → draft → human verification and publication workflow. Keep `CV_RELEASE_REPOSITORY` baked into release builds, current stable selection, opt-out, 24-hour metadata cadence, rate-limit backoff, allowlisted download destinations and `SHA256SUMS` verification. Matching a digest from the same release detects corruption; release publisher and GitHub account security remain part of the trust boundary. No new automatic download/install, privileged updater, alternate slug or shell command from HTTP.

### Server installation state machine

1. `Ready(stage)` → authenticated **Install** with current password and exact displayed release version. Check busy state, live session, version, target, installation id, permissions, disk, asset and absence of other maintenance. Recheck after the existing drain and descendants check. An expired authorization before replacement cancels the operation. Never replace after a forced/incomplete queue drain.
2. Save and verify the existing SQLite recovery snapshot and importable profile JSON. Preserve the old executable in its private `.cv-update-<id>` sibling directory as `previous` and record its digest. Ensure regular owner-controlled files, same filesystem, safe parent, no symlink and valid executable mode. Sync recovery artifacts before replacement.
3. Persist a versioned private server-update journal separate from desktop update state, with the `Install`, old digest and step `prepared`. Atomically rename the verified candidate over the existing path. Sync both directories. Record `replaced`. Preserve the existing supervisor PID with `CommandExt::exec` of that exact path, `--server` and the one-use internal attempt id. Retain an explicit allowlist of operator environment and stdio, never application/provider secrets; close worker IPC, liveness descriptors and the account lock on exec. The new program reacquires the account lock and verifies attempt, owner PID/start time, executable bytes, version, paths and snapshot. If the candidate dies and Supervisor restarts it, that restart has no one-use environment: only the exact installed candidate running in `--server` mode may resume its journal after reacquiring the lock, verifying bytes/version/paths and confirming the recorded previous owner is gone. A resume never resets the recorded step or gains another automatic rollback. A desktop launch, a previous executable or an ordinary launch with any mismatch refuses to start a generation. Use the ordinary desktop helper only on desktop.
4. Mark `migrating` before the first migration. Use `initialize_for_update`; never silently create a fresh DB. Validate owner, boot proof, worker health and recovery before opening intake. Record `admitting` immediately before the active-attempt marker; `Installed` only after admission. Keep cleanup retryable and scoped to this attempt. Clean confirmed recovery files through the existing cleanup path; a separate operator backup survives.
5. The browser may see `502/503/504` during drain. Show **Restarting**, bounded retries, then sign-in or actual version/status from `/admin/update`. A disconnect is never success. Long-running operations may require returning later. Successful updates preserve owner, data, AI credentials, browser profile, server flags and scheduler settings. Prove the PID is still managed by Supervisor.

| Interruption | Recovery contract |
|---|---|
| Before replacement | Keep old executable and DB; fail the action and resume existing generation where safe. |
| `prepared` or `replaced`, interrupted before migration | If the new process can verify the failure, restore the old image atomically at most once and restart in server mode. If it cannot start at all, leave recovery to the operator: stop the Supervisor program and run `--server --recover-update` from the preserved previous executable. That command restores the image only after finding no migration marker and matching installation, image digests and pending paths. Unknown bytes halt. |
| Matching same-process handoff | Permit only the verified candidate to continue. A normal boot with an attempt environment alone never proves an upgrade. |
| Migration, startup or ambiguous admission failed | Halt with private recovery evidence. Preserve current DB including sidecars, old image, snapshot, paths and phase. Require a specific recovery decision; never run an old binary against a new schema or overwrite possible post-admission writes. |
| `Installed` with cleanup error | Serve confirmed version, retain cleanup marker and retry on next boot; refuse another install until cleanup is safe. |

Use a strict state reader for server boot. A corrupt installation record must never become the default idle state. Automatic rollback never runs once migration may have begun. `--recover-update --restore-data` requires the service stopped and running from the verified preserved executable. It preserves the failed DB and sidecars, verifies the old image, snapshot and installation binding, stages the old DB and checks SQLite integrity before switching the paths atomically. It then resets the attempt for a normal start. If admission may have occurred, reconcile newer writes with the owner before permitting that command. Keep the failed copy for investigation. There are no reverse migrations.

## 6. Infrastructure, migration and acceptance

### Cloudflare

Leave the existing main proxied DNS in place. Verify edge-to-origin Full (strict) TLS, WebSockets, HTTPS redirects and cache exclusions. Network-level origin isolation is not a requirement of this rollout: someone who reaches the origin directly with the canonical hostname over valid TLS reaches the same Nginx and application and must still pass the same password, CSRF, Origin, session and rate checks. Direct requests never inherit Cloudflare's client-IP trust. Do not assume proxied DNS hides the origin IP. Preserve any existing firewall or origin-certificate enforcement; adding mTLS, IP allowlists, moving to Tunnel or changing the firewall is separate, explicitly approved infrastructure work. No system-wide Nginx, TLS, firewall or router changes in this project. Verify direct requests with forged forwarding headers at the named vhost.

For the separate remote-browser hostname, the owner configures Zero Trust → self-hosted **public hostname**, whole subdomain, browser rendering **VNC**, explicit Allow for the exact email, required MFA, default deny, no Bypass or Service Auth. Proposed eight-hour session controls new connections and refresh, **not the duration of an already active viewer**. Configure Access before publishing the Tunnel TCP route to `127.0.0.1:5901`. Protect the token separately from CV and keep raw VNC, X11 and DevTools private. Keep SSH key access for maintenance. No Tunnel for the main site or unrelated services in this phase.

Target **$0 incremental** for a single user. [Zero Trust pricing](https://www.cloudflare.com/plans/sase-zero-trust/) and [Tunnel availability](https://developers.cloudflare.com/tunnel/) support the free-tier target; verify browser rendering and required MFA in the actual account before approving costs. [General browser documentation](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/non-http/browser-rendering/) requires the Access email prefix to match the server username. The [VNC tutorial](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/use-cases/vnc-browser-rendering/) demonstrates a VNC password. Plan for both; prove the identity and TigerVNC security negotiation on a disposable session. If no safe identity matches or a paid feature is required, pause for a decision. Never loosen MFA or VNC authentication. Cloudflare terminates the browser-facing connection; the owner must accept that trust boundary.

### Rollout gates

| Gate | Evidence required before proceeding |
|---|---|
| Local | Hosted and standalone Rust suites, frontend checks and synthetic workspace tests, including hostile inputs and interrupted operations. |
| Disposable Linux | Same release binary under Supervisor with no desktop login; link dependencies, clean boot, HTTPS/WSS, persistent browser, >100 MB archive, signal/drain, two-version update, interrupted update and rollback. |
| Account and host | Separately approved inventory, exact architecture and paths, free plan/identity proof, secure display, restorable backups and approved diff confined to the allowed files and new program definitions. |
| Parallel staging | Old listener `7070` still serving. Restore the owner ZIP into isolated new roots. Use a private test proxy with the final canonical origin and an isolated browser; no public staging host. Compare active CV, PDF, media, history and Vault counts. Re-enter key, sign into sites, verify manual review, no duplicate scheduled work. |
| Cutover | Owner approves the public data and maintenance window. Stop overlapping producers, reconcile edits since export, back up current configs and validate the exact diff. Proxy HTTP `49737` and WSS `49738`; validate config, reload and test from outside. Keep old process available for rollback. |
| Observation | Verify unauthorized denial and owner flow, one logged-out scan, reconnect, no duplicate work, a separately approved reboot, service status and disk/log health. Retire the old deployment only after owner acceptance and explicit permission. |

**Rollback trigger:** any admin bypass, incorrect public data, credential exposure, restore mismatch, broken subscriptions, failed job recovery or inability to manage the process. Pause new writes/jobs, preserve new data, restore only the known previous proxy configuration, validate, reload and verify the old path. If reverting after new writes, make an explicit reconciliation decision. Keep the new workspace and the original ZIP untouched. A failed VNC trial should leave the existing site undisturbed.

### Definition of done

- [ ] The same Linux release runs in both modes; hosted, macOS, Windows and ordinary Linux desktop behavior still pass.
- [ ] No public admin access before enrollment, correct protection behind HTTPS, no direct public service ports, no secret in an archive or error.
- [ ] A guest can access only intended public content. A current owner can edit and review; a revoked owner receives no subsequent private event.
- [ ] Scheduled work and AI evaluation complete with zero owner sessions. Human verification, Apply review and final submission remain human-controlled.
- [ ] Compatible ZIPs round-trip through the browser; a failed restore never leaves a mixed workspace.
- [ ] Production-like Linux upgrade and recovery are demonstrated; Supervisor retains ownership. Deployment, rollback and reboot each have evidence and explicit authorization.
