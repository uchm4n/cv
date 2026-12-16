# CV

**Your CV and job-search command center** 
==
Keep your CV in one place, scan job sites for
new openings, let AI score them against your experience, generate a tailored CV and
cover letter for the jobs worth pursuing, and have AI fill out the application form for you.
You always press the final submit button.

## Demo
https://github.com/user-attachments/assets/91bafa38-8e54-43eb-8128-7bf94357b368

## Download

Grab the latest release from the [Releases page](../../releases) — one self-contained
app per platform, no runtime, database server, or installer to manage:

| Platform | Download |
|---|---|
| macOS (Apple silicon) | `cv-macos-arm64.zip` |
| macOS (Intel) | `cv-macos-x64.zip` |
| Windows (x64) | `cv-windows-x64.exe` |
| Linux (x64) | `cv-linux-x64` |
| Linux (ARM64) | `cv-linux-arm64` |

The binaries are not
signed by Apple or Microsoft (macOS builds are ad-hoc signed, not notarized), so your
system will warn on first launch — [INSTALL.md](INSTALL.md) has the exact steps per
platform, including the macOS “Open Anyway” and terminal options.

## Updating

Builds from this release onward can update themselves from the configured GitHub
release. When a newer stable version is shown, choose **Update** to download and verify
it in the background, keep working, then choose **Restart to finish** or **Later**.
**Later** hides the toast for that version but leaves the action in **Settings → About
& updates**. Ordinary quitting, restarting, or relaunching never installs an update;
only **Restart to finish** authorizes installation. People on older builds without the updater must install this updater-enabled
release manually: download the asset for your platform, verify it against
`SHA256SUMS`, quit CV completely, and replace the old app or binary.

If automatic updates are unavailable, disabled, or the installation location is not
writable, use the manual download link in Settings or on the
[Releases page](../../releases) and install it by hand: verify `SHA256SUMS`, quit CV
completely, and replace the old app or binary. `SHA256SUMS` is published in the same GitHub release and
confirms the download matches the published asset (it detects corruption or a
modified download); it is not an independent signature of the publisher, because
macOS builds are not notarized and Windows builds are unsigned.

CV does not roll back automatically. If an update or startup fails, CV keeps a
recovery folder containing a SQLite copy and one importable `cv.profile` JSON file per
saved CV. Copy that folder out, quit CV completely if it is still running, reinstall
CV from the release page, and if an interrupted database migration still blocks
startup, move the old configuration and data roots (and any custom storage folders)
intact to a safe place before starting fresh. Restore individual profiles with
**Import JSON**: it restores editable profile content as new profiles, not pipelines,
active state, settings, or credentials.
[INSTALL.md](INSTALL.md) lists the per-OS roots, custom storage overrides, and exact
recovery steps.

**What to expect on first launch**

- Everything runs locally on your computer. Your CV data and workspace stay on your
  machine. You need internet access only for features you turn on: job-site scanning,
  AI features you configure, and the optional daily update check.
- The onboarding wizard helps you start: type your CV in manually, import a JSON
  export, or import a text PDF (with your consent, AI can read it into a draft).
- For AI features you have to bring-your-own-key: choose one of 11 provider presets
  (OpenRouter, OpenAI, OpenCode, OpenCode Go, Anthropic, Gemini, Mistral, Groq,
  DeepSeek, xAI, or a custom OpenAI-compatible endpoint) and paste your API key in
  Settings. The key is stored in your operating system's credential store.
- Job scanning and application filling drive a real Chrome window, so Google Chrome
  must be installed on the machine where you run them.

## What CV does

- Keep your CV in one place

- Scan job listing sites on a schedule

- See which jobs are worth your time

- Tailor your CV and cover letter for a job

- Let AI fill out the application. It always stops before the final Submit button

- Track everything, privately

## Why it's useful

- **You own it.** Local-first desktop app, your data on your machine, no subscription.
- **AI on your side of the table.** It reads, scores, tailors, and fills forms. You
  decide, and you send.
- **One source of truth.** Your public page, PDF, tailored CVs, and cover letters all
  come from the same CV data.


---

## Tech stack

- **Rust** on **Laravel for Rust** — routing, ORM, migrations, queues
- **Jinja templates and plain CSS** for the public CV page
- **ironpress** for HTML to PDF, in-process, no headless browser
- **SQLite** locally (desktop app), Postgres for hosted deployments
- **React, Inertia and Tailwind** for the admin/editor UI

## Build and run from source

### Hosted / development setup

```bash
cp .env.example .env

npm install
npm run dev

# OR 
cargo run -- migrate
cargo run -- db:seed
cargo run --quiet -- schedule:work
cargo run

```

Set `ADMIN_EMAIL` and `ADMIN_PASSWORD` before `db:seed`. To seed development
profiles.

Open `http://127.0.0.1:49737` to view the active CV.

Local services use managed loopback ports in the dynamic/private range
49152–65535: HTTP 49737, Reverb 49738, and Chrome DevTools 49739. The Vite dev
server uses 7003 (development only; fixed; Vite fails with a clear error if 7003
is taken). Upgrading an existing `.env`: update only the port and host lines to
match `.env.example`

### Desktop app build

```bash
npm run build
cargo build --release --features standalone
./target/release/cv-rust   # double-click equivalent on every OS
```

Linux builds need GTK 3 and an AppIndicator library at build and run
time (`libgtk-3-dev` and `libayatana-appindicator3-dev`, or
`libappindicator3-dev`, on Debian/Ubuntu) plus a desktop session with
notifications (D-Bus) for alerts. Without an indicator host the app
still runs headless: browser controls, Settings → Restart/Quit, and
relaunching the app to reopen all keep working.


## AI providers

Hosted configuration uses `AI_PROVIDER`, `AI_MODEL`, `AI_API_KEY`, and the
optional `AI_BASE_URL` override in `.env`. One minimal configuration per
protocol (replace the placeholders; never commit a real key):

```bash
# Examples: 

# Major AI providers, mistral/groq/deepseek/xai/ and custom works too
AI_PROVIDER=openrouter
AI_MODEL=openai/gpt-4o-mini
AI_API_KEY=<openrouter-key>

```

## Realtime locally

Redis and the bundled Reverb server power the dashboard's live scan progress
and the **AI assistant**. Start Redis, fill `REVERB_APP_ID`,
`REVERB_APP_KEY`, and `REVERB_APP_SECRET` in `.env` (generate the latter two
with `openssl rand -hex 32`), and keep `BROADCAST_CONNECTION=reverb`,
`QUEUE_CONNECTION=redis`, `CACHE_STORE=redis`, and
`REVERB_MAX_REQUEST_SIZE=100000`. 
Then run `npm run dev`; it starts the app,
the queue worker, Reverb, and Vite together. 
`npm run dev:reverb` runs the
Reverb server alone.

## Browser scanning

The scanner uses HTTP first. Set `SCAN_FETCHER=auto` (default) to retry
JavaScript-heavy pages in a real Chrome window. Chrome/Chromium must be
installed, or set `BROWSER_WS_URL` to a remote CDP endpoint.

Authenticated sites: run `laravel scan:login <url>`, log in **manually** in the
visible window, and confirm. The session is stored in the gitignored
`storage/browser-profile` directory and reused by later scans. Treat that
directory as a credential; it contains cookies and session state. Ctrl+C during
login may prevent Chrome from flushing recent cookies.

Only scan sites and accounts whose terms allow automated access.

## Apply with AI

Apply starts a **durable** run that fills a job application form in the app's
visible Chrome and stops before submit, leaving the final button to you. Open
an evaluated pipeline and click Apply: the request returns immediately (202
Accepted) and the work runs on the `apply` queue. The drawer streams progress
over Reverb and shows a timeline of every step, so a reload loses nothing.


One Chrome is shared by scans and Apply. It stays open until you close it, so a
filled form survives an app restart, and sessions created with
`laravel scan:login` carry over.
