# CV

**Your job search, in one desktop app.** Keep your CV in one place, scan job sites for
new openings, let AI score them against your experience, generate a tailored CV and
cover letter for the jobs worth pursuing, and have AI fill out the application form for
you — you always press the final submit button.

## Demo

<!-- TODO(maintainer): add a short demo GIF or screenshots of the interface and key flows here. -->

## Download

Grab the latest release from the [Releases page](releases/latest) — one self-contained
app per platform, no runtime, database server, or installer to manage:

| Platform | Download |
|---|---|
| macOS (Apple silicon) | `cv-macos-arm64.zip` |
| macOS (Intel) | `cv-macos-x64.zip` |
| Windows (x64) | `cv-windows-x64.exe` |
| Linux (x64) | `cv-linux-x64` |
| Linux (ARM64) | `cv-linux-arm64` |

Verify your download against `SHA256SUMS` in the same release. The binaries are not
signed by Apple or Microsoft (macOS builds are ad-hoc signed, not notarized), so your
system will warn on first launch — [INSTALL.md](INSTALL.md) has the exact steps per
platform, including the macOS “Open Anyway” and terminal options.

**What to expect on first launch**

- Everything runs locally on your computer; your CV data and workspace stay on your
  machine. You need internet access only for features you turn on: job-site scanning,
  AI features you configure, and the optional daily update check.
- The onboarding wizard helps you start: type your CV in manually, import a JSON
  export, or import a text PDF (with your consent, AI can read it into a draft).
- AI features are optional and bring-your-own-key: choose one of 11 provider presets
  (OpenRouter, OpenAI, OpenCode, OpenCode Go, Anthropic, Gemini, Mistral, Groq,
  DeepSeek, xAI, or a custom OpenAI-compatible endpoint) and paste your API key in
  Settings. The key is stored in your operating system's credential store.
- Job scanning and application filling drive a real Chrome window, so Google Chrome
  must be installed on the machine where you run them.

## What CV does

**1. Keep your CV in one place.**
Your CV is structured data in your own local workspace instead of a document you
re-export for every application. CV renders a clean public CV page and a print-ready
PDF from that data. Keep multiple profiles (for example a general CV and a more
focused one) and tailored variants with clear lineage, and pick which profile is
active. You can also add optional intro audio/video to your public page.

**2. Scan job listing sites on a schedule.**
Add the job sites you follow and let CV check them for new openings on a schedule you
control, or scan on demand. A built-in **picker** lets you click the exact elements on
a site you want to track — title, company, description, location, and so on — so CV
works with arbitrary job boards and career pages. For sites that need a login, sign in
once in the dedicated Chrome window and later scans reuse that session. Found jobs
land in your pipeline and on a scan timeline.

**3. See which jobs are worth your time.**
AI reads each job description and evaluates it against your actual CV data, assigning
a score and fit summary so you can prioritize the strong matches. Everything stays in
your pipeline, where you can review, filter, and manage postings.

**4. Tailor your CV and cover letter for a job.**
For an evaluated job, generate a version of your CV tailored to the role and a matching
cover letter — strictly from your real experience, without inventing anything. Each
tailored document is saved with its job, so you can review or edit it before sending.

**5. Let AI fill out the application — you press submit.**
Click Apply on an evaluated job and CV opens the application page in a visible Chrome
window, fills in the form, and attaches your tailored CV and cover letter (generating
them first if needed). If it hits a login, CAPTCHA, or two-factor prompt, it pauses and
waits for you to finish that step, then continues in the same tab. Consent, terms, and
EEO questions are left for you. **It always stops before the final Submit button** so
you can review the application and submit it yourself.

**6. Track everything, privately.**
A local workspace backed by SQLite keeps your profiles, pipelines, scans, tailored
documents, and application runs together. An optional password lock protects access,
the system tray gives quick controls (open dashboard, lock, pause scheduled scans,
quit), and portable ZIP backup/restore moves your workspace between machines. Your
data is yours — no account, no subscription, no cloud lock-in.

## Why it's useful

- **You own it.** Local-first desktop app, your data on your machine, no subscription.
- **AI on your side of the table.** It reads, scores, tailors, and fills forms. You
  decide, and you send.
- **One source of truth.** Your public page, PDF, tailored CVs, and cover letters all
  come from the same CV data.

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

cargo run -- migrate
cargo run -- db:seed
cargo run
# or run everything together
npm run dev
```

Set `ADMIN_EMAIL` and `ADMIN_PASSWORD` before `db:seed`. To seed development
profiles, put `full_stack_developer.json` and/or `ai_developer.json` in
`CV_SEED_DIR` (default: gitignored `private/cvs`). Each file contains only the
editable fields listed in `database/seeders/cv.rs`; its filename determines
the type. Existing profiles are preserved. `CV_TYPE` selects the initial active
profile. Without files, seeding creates only the admin. Standalone installs
do not automatically import these files.

Open `http://127.0.0.1:7000` to view the active CV.

Local services use managed loopback ports in the 7000–7999 range: HTTP 7000,
Reverb 7001, Chrome DevTools 7002, and the Vite dev server 7003 (fixed; Vite
fails with a clear error if 7003 is taken). Upgrading an existing `.env`:
update only the port and host lines to match `.env.example` — `APP_URL`,
`SERVER_HOST`/`SERVER_PORT`, `REVERB_HOST`/`REVERB_PORT` plus
`REVERB_SERVER_HOST`/`REVERB_SERVER_PORT`, and `BROWSER_DEBUG_PORT` — and
leave every secret (`APP_KEY`, `REVERB_APP_SECRET`, API keys) exactly as is.
Explicit values already in your `.env` always win over these defaults.

### Desktop app build

```bash
npm run build
cargo build --release --features standalone
./target/release/cv-rust   # double-click equivalent on every OS
```

Run the binary directly — no `HOME` override or other environment setup
is needed; it uses your normal per-user app directories. The isolated
build from `npm run build:standalone` runs the same way from
`target/standalone-isolated/release/cv-rust` (or `npm run run:standalone`).
Prefixing `HOME=<scratch-dir>` is only for throwaway test instances that
must not touch your real workspace data. When password protection is
enabled, the desktop sign-in asks for the workspace password only — no
email. A first launch with setup incomplete opens the onboarding wizard;
with an active profile it opens the dashboard.

The desktop build runs one supervised local workspace (web, queue,
scheduler, Reverb) bound to loopback, with a system tray as its control
surface: status with the effective port, Open Dashboard/CV/Settings,
scheduled scans and launch-at-startup toggles (the same revision-guarded
settings the web UI writes), the automation browser, Lock, data/logs
folders, Restart, and Quit. Opening always uses a one-use ticket for the
serving generation; with password protection on, tray opens land on the
login page instead. Locking from the tray revokes every session exactly
like the web lock. `--login-startup` is the only launcher switch and
suppresses the automatic browser open on quiet login starts.

Linux builds need GTK 3 and an AppIndicator library at build and run
time (`libgtk-3-dev` and `libayatana-appindicator3-dev`, or
`libappindicator3-dev`, on Debian/Ubuntu) plus a desktop session with
notifications (D-Bus) for alerts. Without an indicator host the app
still runs headless: browser controls, Settings → Restart/Quit, and
relaunching the app to reopen all keep working.

### Release artifacts

Packaging scripts are CI tools only (Python standard library, never a
runtime dependency). After `npm run build` and a release build with
path remapping, package and verify exactly one asset per target:

```bash
export RUSTFLAGS="--remap-path-prefix=$HOME=/__home --remap-path-prefix=$PWD=/__src"
cargo build --release --locked --features standalone --target <rust-triple>
python3 packaging/package.py --target <rust-triple> --version <semver-matching-Cargo.toml> --out dist
python3 packaging/verify_release.py --directory dist --target <rust-triple>
```

| Rust triple | Release asset |
|---|---|
| `x86_64-pc-windows-msvc` | `cv-windows-x64.exe` |
| `aarch64-apple-darwin` | `cv-macos-arm64.zip` |
| `x86_64-apple-darwin` | `cv-macos-x64.zip` |
| `x86_64-unknown-linux-gnu` | `cv-linux-x64` |
| `aarch64-unknown-linux-gnu` | `cv-linux-arm64` |

macOS assets contain only `CV.app` (executable, `Info.plist`, icon,
`LICENSE.md`, and third-party notices generated from `LICENSE.md`, the
font licenses in `public/fonts/`, and the `Cargo.lock` inventory).
`verify_release.py` fails closed on a missing, extra, or canary-bearing
artifact. `package.py` rewrites the few toolchain home-path segments that
rustc path remapping cannot reach with same-length placeholder bytes and
ad-hoc re-signs a real macOS bundle after that rewrite; this is not
Developer ID or Gatekeeper signing.

## AI providers

Hosted configuration uses `AI_PROVIDER`, `AI_MODEL`, `AI_API_KEY`, and the
optional `AI_BASE_URL` override in `.env`. One minimal configuration per
protocol (replace the placeholders; never commit a real key):

```bash
# Chat Completions (OpenRouter default; mistral/groq/deepseek/xai/custom work too)
AI_PROVIDER=openrouter
AI_MODEL=openai/gpt-4o-mini
AI_API_KEY=<openrouter-key>

# Messages (direct Anthropic, Anthropic key and bare Anthropic model id)
AI_PROVIDER=anthropic
AI_MODEL=<anthropic-model-id>
AI_API_KEY=<anthropic-key>

# Gemini (bare model id, no models/ prefix)
AI_PROVIDER=gemini
AI_MODEL=<gemini-model-id>
AI_API_KEY=<google-key>

# Custom OpenAI-compatible endpoint (explicit base required)
AI_PROVIDER=custom
AI_BASE_URL=https://example.com/v1
AI_MODEL=<model-id>
AI_API_KEY=<provider-key>
```

`anthropic` and `openrouter` are different destinations: direct Anthropic sends
an Anthropic key to `api.anthropic.com` with a bare Anthropic model id, while a
Claude model through OpenRouter sends an OpenRouter key to `openrouter.ai` with
a provider-prefixed id such as `anthropic/<model-id>`. The credential, endpoint,
and model identifier are not interchangeable. Clearing `AI_BASE_URL` restores
the selected provider's preset endpoint.

### Provider qualification (manual release checklist)

Automated tests use synthetic local providers only. Before release, run the
connection probe once per advertised service with real credentials but
synthetic prompts only, and record one result row per service. The probe
sends a `{ "ok": true }` generation and one `echo_probe` tool call; never
record secrets, prompts, or real model output.

| Provider | Model | Date | Structured | Tools |
| --- | --- | --- | --- | --- |
| openrouter | | | | |
| openai | | | | |
| opencode | | | | |
| opencode-go | | | | |
| anthropic | | | | |
| gemini | | | | |
| mistral | | | | |
| groq | | | | |
| deepseek | | | | |
| xai | | | | |
| custom | | | | |

## Realtime locally

Redis and the bundled Reverb server power the dashboard's live scan progress
(and the assistant). Start Redis, fill `REVERB_APP_ID`,
`REVERB_APP_KEY`, and `REVERB_APP_SECRET` in `.env` (generate the latter two
with `openssl rand -hex 32`), and keep `BROADCAST_CONNECTION=reverb`,
`QUEUE_CONNECTION=redis`, `CACHE_STORE=redis`, and
`REVERB_MAX_REQUEST_SIZE=100000`. Then run `npm run dev`; it starts the app,
the queue worker, Reverb, and Vite together. `npm run dev:reverb` runs the
Reverb server alone.

## Browser scanning

The scanner uses HTTP first. Set `SCAN_FETCHER=auto` (default) to retry
JavaScript-heavy pages in a real Chrome window. Chrome/Chromium must be
installed, or set `BROWSER_WS_URL` to a remote CDP endpoint.

Normal scans use `BROWSER_WINDOW=minimized`: Chrome is visible but minimized
right away, which is less likely to be treated as headless than an actual
headless launch. Use `headless` on servers without a display.

Chrome is launched without chromiumoxide's `--enable-automation` flag, so it
does not advertise `navigator.webdriver`. That can reduce false bot flags, but
Cloudflare and similar systems may still challenge. No stealth flags are added.

Authenticated sites: run `laravel scan:login <url>`, log in manually in the
visible window, and confirm. The session is stored in the gitignored
`storage/browser-profile` directory and reused by later scans. Treat that
directory as a credential; it contains cookies and session state. Ctrl+C during
login may prevent Chrome from flushing recent cookies.

Only scan sites and accounts whose terms allow automated access.

## Apply with AI

Apply starts a durable run that fills a job application form in the app's
visible Chrome and stops before submit, leaving the final button to you. Open
an evaluated pipeline and click Apply: the request returns immediately (202
Accepted) and the work runs on the `apply` queue. The drawer streams progress
over Reverb and shows a timeline of every step, so a reload loses nothing.

A run that needs you — a login, CAPTCHA, or 2FA — stops and waits up to one
hour; log in (or solve it) in Chrome, then click Resume to continue in the same
tab. After the hour the run is marked cancelled but the tab stays open for you
to finish by hand. An active run can also be cancelled from the drawer; Chrome
stops within one action. Only one application runs at a time per user; a second
Apply returns 409.

The workflow and apply tables are forward-only migrations: run
`laravel migrate`. The worker must consume the apply queue, so `dev:queue` uses
`--queue=default,scans,assistant,apply`.

One Chrome is shared by scans and Apply. It stays open until you close it, so a
filled form survives an app restart, and sessions created with
`laravel scan:login` carry over. Locally it listens on loopback at
`BROWSER_DEBUG_PORT` (default `7002`; `npm run chrome` launches it on that
port with the repo-relative `storage/browser-profile`).

It does not log in or solve CAPTCHA: a run that hits either stops and leaves
the tab to you. Consent, terms, and EEO boxes are left for you and reported.
2FA is prompt-only: the agent never enters a code and leaves any 2FA step to
you. Required fields the candidate data cannot answer, such as a phone number,
are left blank and reported rather than invented. Pages in other languages are
translated internally by the model; there is no second model. Apply needs a
visible browser, so `BROWSER_WINDOW=headless` is rejected unless
`BROWSER_WS_URL` points at a display-capable Chrome.
