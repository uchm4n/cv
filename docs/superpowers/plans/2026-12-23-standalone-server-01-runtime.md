# Standalone Server 01 — Runtime and Enrollment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Boot a password-enrolled, foreground Linux instance with fixed local service ports, child readiness and graceful termination.

**Architecture:** Keep the marked updater/child dispatch in `src/main.rs` and the existing standalone supervision loop. Carry an optional immutable server configuration through every generation; use a short Laravel scope for offline password setup. This phase is local-only: keep the web boundary closed to ordinary traffic until Plan 02.

**Tech Stack:** Rust, Laravel for Rust, SQLite, `url`, `console`, `signal-hook`, existing child IPC.

**Spec:** [Standalone server design §§1–2](../specs/2026-12-23-standalone-server-design.md)

## Global Constraints

- Rust 1.99, edition 2024, laravel-rust 0.4.0, SQLite, Inertia v3, React, TypeScript, Tailwind v4 and Vite Plus.
- Keep the `standalone` feature, hosted PostgreSQL behavior, desktop defaults, release targets and workspace formats. No new service database, queue broker or frontend runtime.
- Linux `--server` only. One unprivileged owner, one active supervisor per config root. No application root privileges, public debug socket, arbitrary command or remote file picker.
- No server, Cloudflare, tag, push or publication action without separate authorization. Use isolated local fixtures and synthetic data.

## Review Focus

- An origin containing a path normalized away by `Url::parse` must still be rejected (1).
- A cancelled first enrollment or a pre-existing desktop DB must never become publicly servable (2).
- A second launch must neither redeem a ticket nor disturb the active owner (2, 4).
- Chrome may keep `49739` across a legitimate restart; it cannot force HTTP/Reverb fallback (3).
- A stop during a pending restart or blocked admission must never start another generation (4).

---

### File map and prerequisites

After owner approval, work in the selected implementation checkout. First record `git status --short --branch`; leave unrelated files alone. Run `npm run build` before standalone Cargo commands; `build.rs` requires a fresh Vite manifest. Run `cargo test --locked --features standalone --test standalone_process` for the baseline. Use an isolated unprivileged Linux runner for process tests; set temporary `HOME` and all XDG directories on spawned commands only. Read the installed `configuration.md`, `console.md`, `hashing.md`, `authentication.md`, `queries.md` and `testing.md`. In all plans, assertion blocks describe focused test bodies; surrounding fixtures are named in each step. A green run must execute the named tests; zero tests is a failure. Commit commands assume a clean index and only the named task changes.

`server.rs` owns validated launch inputs and enrollment. `supervisor.rs` owns the existing account lock, layers of startup, child readiness and stop sequence. `child.rs` translates each run to a constrained child configuration. `StandaloneBoot` exposes the result to Laravel. Keep `Settings` portable; never persist the service origin there.

### Task 1: Define the launch contract

**Files:** Create `src/standalone/server.rs`; modify `src/standalone/mod.rs`, `src/standalone/supervisor.rs` (`run`, `SupervisorOpts`); test inline and in `tests/standalone_process.rs`.

**Interfaces:** Consume `std::env::args_os().skip(1)`. Produce `Launch::{Desktop { login_startup: bool }, Server, SetPassword}`, `parse(args: &[OsString]) -> Result<Launch, StandaloneError>`, `ServerConfig::parse(public: &str, browser: Option<&str>, credentials: Option<&str>) -> Result<ServerConfig, StandaloneError>` and `ServerConfig { origin: Url, remote_browser: Option<Url>, credentials: Backend }` with `Backend::{Os, File}`. Use `Option<ServerConfig>` on supervisor options, default `None`.

- [ ] **1. Write `server_launch_matrix` and `server_origin_is_exact`.** Use `OsString` slices for the parser. Cover no args, `--login-startup`, both accepted server forms and every duplicate, bare `--set-password`, mixed desktop/server, positional framework command, non-UTF-8 and unsupported OS case. Assert that normal desktop runs ignore `CV_SERVER_URL`. On Linux:

```rust
assert_eq!(parse(&["--server".into()]).unwrap(), Launch::Server);
assert_eq!(parse(&["--server".into(), "--set-password".into()]).unwrap(), Launch::SetPassword);
assert!(parse(&["--server".into(), "--login-startup".into()]).is_err());
let cfg = ServerConfig::parse("https://CV.example.com:443/", None, None).unwrap();
assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
assert_eq!(cfg.credentials, Backend::Os);
for bad in ["http://cv.example.com", "https://cv.example.com/a/..", "https://a@b.example",
            "https://cv.example.com:8443", "https://*.example.com", "https://127.0.0.1",
            "https://cv.example.com?x", "https://cv.example.com#x", "https://cv.example.com\\x"] {
    assert!(ServerConfig::parse(bad, None, None).is_err());
}
```

- [ ] **2. Red:** `cargo test --locked --features standalone --lib server_`. Expect missing launch/config types.
- [ ] **3. Implement grammar and configuration.** Match exact argument lists; reject invalid combinations with exit `2` and generic usage. Read `CV_SERVER_URL`, `CV_REMOTE_BROWSER_URL` and `CV_SERVER_CREDENTIALS` only in the server branch. Reject unsafe raw authority/path delimiters before URL normalization and require distinct DNS origins. Use `origin().ascii_serialization()` as the canonical string. Preserve the original desktop path and internal command dispatch. Until Task 4, recognized server invocations return a closed error without starting the tray.
- [ ] **4. Green:** repeat step 2; also `cargo test --locked --features standalone --test standalone_process`. Verify all previous invalid child/launcher cases remain closed; update usage-string expectations only where necessary.
- [ ] **5. Commit:** `git add src/standalone/{mod,server,supervisor}.rs tests/standalone_process.rs` then `git commit -m "feat: parse explicit standalone server invocations and origins"`.

### Task 2: Enroll and reset an owner without a web listener

**Files:** Modify `Cargo.toml`, `Cargo.lock`, `src/standalone/{server,supervisor,database}.rs`, `src/models/local_workspace.rs`; test in `tests/standalone_database.rs`, `tests/standalone_process.rs` and `server.rs`.

**Interfaces:** Consume `Roots::discover()`, `Paths::resolve`, `acquire_account_lock`, `settings::ensure_installation`, `database::initialize(&Paths, &ChildConfig)` and the `update_app`/`update_runtime` scope pattern. Produce `server::valid_password(value: &str) -> bool`, `LocalWorkspace::set_server_password(password: &laravel::hash::Password) -> laravel::Result<()>`, `server::require_owner(paths: &Paths, installation_id: &str) -> Result<(), StandaloneError>` and `supervisor::set_server_password(roots: Roots) -> Result<(), StandaloneError>`.

- [ ] **1. Write `server_password_boundaries`, `server_enrollment_is_offline` and `server_reset_revokes_old_sessions`.** Use an unseeded SQLite owner, a stored old session, an isolated XDG home and a Linux PTY for the real binary. Exercise mismatch, Ctrl+C, EOF, redirected stdin, pre-existing desktop state, interrupted enrollment, invalid owner, wrong marker, locked account and DB write failure. Assert the old password survives failed resets. Capture output and search generated files for the synthetic password.

```rust
assert!(!valid_password(&"x".repeat(14)));
assert!(valid_password(&"x".repeat(15)));
assert!(valid_password(&"é".repeat(36)));
assert!(!valid_password(&"é".repeat(37)));
assert!(!valid_password(" trailing space "));
assert!(!output.contains("unique-test-password"));
assert_eq!(new_epoch, old_epoch + 1);
assert_eq!(remaining_owner_sessions, 0);
assert!(server::require_owner(&paths, &installation_id).is_ok());
```

- [ ] **2. Red:** `cargo test --features standalone server_password` and `cargo test --features standalone --test standalone_process server_`. Expect missing policy or CLI initialization failure.
- [ ] **3. Implement offline safety.** Add `console 0.16.6` as a Linux-only optional direct dependency activated by `standalone` (already locked). Require stdin and prompt terminal to be TTYs, check non-root, lock the config, refuse unresolved maintenance, and read twice with `Term::read_secure_line` and echo restoration on cancellation. Never forward the password into `child::run`, a dotenv, command arguments or an ordinary loggable struct. Use the existing asset/bootstrap paths with liveness and PID registration through initialization only; do not start serving roles, credential IPC or update checks.
- [ ] **4. Define crash-safe enrollment.** For a new root require `InstallationState::New`, no existing database or user workspace and no pending recovery. Record a private `server-enrolling.json` intent before bootstrap; bind it to the generated installation id before DB creation. An interrupted retry requires that intent, matching identity when assigned, default paths, empty application content and no prior desktop history. Otherwise refuse and preserve files. An enrolled reset requires matching `server-owner.json` and a healthy existing DB. Block the desktop startup path for either marker. Never infer eligibility just from `password_enabled`.
- [ ] **5. Apply the password inside `app.scope`.** With the existing singleton owner, use `laravel::hash::Password` and the model password assignment, clear remember state, enable protection, increment epoch and delete owner sessions in one transaction. Factor the transaction body from `rotate_epoch` if needed; avoid two separate commits. Purge old ticket material, atomically store `{version:1, installation_id}` at `server-owner.json`, remove completed intent. `require_owner` verifies marker/version/id, singleton and enabled admin credential read-only. Never regenerate a missing established key. CLI exits `0` only on durable success.
- [ ] **6. Green:** `cargo test --locked --features standalone --test standalone_database`, `cargo test --locked --features standalone --test standalone_process server_` and `cargo test --locked --features standalone --lib server_`. Verify PTY echo restored after cancellation, no listeners and identical installation id after reset.
- [ ] **7. Commit:** `git add Cargo.toml Cargo.lock src/standalone/{server,supervisor,database}.rs src/models/local_workspace.rs tests/{standalone_database,standalone_process}.rs` then `git commit -m "feat: enroll a standalone server owner offline"`.

### Task 3: Propagate mode and prove each fixed-port boot

**Files:** Modify `src/standalone/{supervisor,child,ports}.rs`, `src/config/services.rs`, `src/app.rs`, `src/http/middleware/local_origin.rs`; test `tests/standalone_ports.rs`, `tests/local_access.rs` and the inline supervisor tests.

**Interfaces:** Consume `Option<ServerConfig>` from Task 1. Produce `ChildConfig::with_server(self, cfg: &ServerConfig, installation_id: &str) -> Self`, `StandaloneBoot { server: bool, remote_browser_url: Option<String>, .. }`, `config::services::server_mode() -> bool` (false for hosted), and `select_server_ports(excluded: &BTreeSet<u16>) -> Result<Ports, StandaloneError>`.

- [ ] **1. Write `server_overrides_survive_respawn`, `server_proof_before_admission_only`, `server_services_ignore_busy_cdp`.** Hold each default service port in a serialized, isolated Linux network namespace or use deterministic exclusions. Inspect generated role and descendant payloads for the following assertions; verify desktop still rejects forwarded headers and has dynamic fallback.

```rust
assert_eq!(select_server_ports(&BTreeSet::from([49739])).unwrap().all(), [49737, 49738, 49739]);
assert!(select_server_ports(&BTreeSet::from([49737])).is_err());
assert!(select_server_ports(&BTreeSet::from([49738])).is_err());
assert_eq!(env["APP_URL"], "https://cv.example.com");
assert_eq!(env["REVERB_HOST"], "127.0.0.1");
assert_eq!(env["REVERB_APP_ALLOWED_ORIGINS"], "cv.example.com");
assert_eq!(env["SESSION_SECURE_COOKIE"], "true");
assert!(!locator.contains("AI_API_KEY"));
```

- [ ] **2. Red:** `cargo test --locked --features standalone server_`. Expect absent override/selection methods or a canonical proof failure.
- [ ] **3. Pin ports at `spawn_generation`.** Probe and re-probe only `49737/49738` in server mode. Preserve the Chrome number for later verified adoption. Apply `with_server` **after** `try_with_ports`; use `ChildConfig::with_env` replacement semantics to avoid duplicate keys. Set `STANDALONE_SERVER=true`, optional `STANDALONE_REMOTE_BROWSER_URL`, canonical `APP_URL`, production, strict secure server cookie from §2, explicit 120-minute database sessions and Reverb hostname. Keep bind and publisher on loopback, `APP_DEBUG=false`, current database drivers, AI stripping, queue names and generation markers. Add `XAUTHORITY` to the platform allowlist. Reapply mode in `boot`, `spawn_next_generation`, retry, migration helpers and respawn. Check Task 2's marker before initialization of an established installation and the owner again before spawning services.
- [ ] **4. Bind readiness to the correct child.** Thread the validated authority into `await_readiness` and `boot_proof_matches_at`; retain the desktop wrapper. Connect to loopback only. In `src/app.rs` trust the configured canonical host for server mode. Restrict pre-admission `GET /local/boot-proof` to one matching Host, no forwarding fields, the expected local peer and active boot nonce. Refuse ordinary traffic with `503` until the full proxy admission policy in Plan 02. A wrong nonce, redirects, stalled roles or a dead worker during recovery must tear down the attempt without publication.
- [ ] **5. Green:** repeat step 2, then `cargo test --locked --features standalone --test standalone_ports --test local_access`. Check that the provisional test never writes a session.
- [ ] **6. Commit:** `git add src/standalone/{child,ports,supervisor}.rs src/config/services.rs src/app.rs src/http/middleware/local_origin.rs tests/{standalone_ports,local_access}.rs` then `git commit -m "feat: keep fixed server endpoints through generation changes"`.

### Task 4: Run the foreground loop and honor process signals

**Files:** Modify `Cargo.toml`, `Cargo.lock`, `src/standalone/{supervisor,control,server}.rs`, `tests/support/standalone.rs`, `tests/standalone_process.rs`.

**Interfaces:** Consume `Supervisor::start_inner`, `process_pending`, `monitor_children`, `begin_drain`, `poll_drain`, `shutdown`. Produce `run_server(roots: Roots, cfg: ServerConfig) -> ExitCode` and `Action::allowed_on_server(self) -> bool`. Keep the desktop `run()` entry point.

- [ ] **1. Write `server_foreground_lifecycle`, `server_second_launch_is_inert`, `server_sigterm_wins_over_restart`.** Use the existing `CARGO_BIN_EXE_cv-rust` fixture with isolated roots, no `DISPLAY` or session bus, and a prepared marker. Exercise SIGINT and SIGTERM, startup failure and repeated HTTP child death. Simulate an Apply admission lock during shutdown; release it and observe drain order. Test every forbidden `Action` through the actual inbox.

```rust
assert_eq!(role_names, ["reverb", "http", "queue", "scheduler"]);
assert_eq!(second.status.code(), Some(1));
assert_eq!(queued_opens, 0);
assert!(!Action::OpenDashboard.allowed_on_server());
assert!(!Action::Quit.allowed_on_server());
assert_eq!(drain_order, ["scheduler", "queue", "http", "reverb"]);
assert_eq!(exit.code(), Some(0));
assert!(remaining_role_pids.is_empty());
```

- [ ] **2. Red:** `cargo test --locked --features standalone --test standalone_process server_ -- --test-threads=1`. Expect failure to remain alive or to drain.
- [ ] **3. Wire the foreground path.** Promote already locked `signal-hook 0.3.18` to an optional Linux `standalone` dependency. Register atomic TERM/INT flags before boot. Check them during readiness and the existing 200 ms monitor tick, never doing I/O in signal context. Run the loop on the main thread, dropping the unused status receiver; suppress `startup::refresh_registration`, GUI calls and tray notifications. Preserve the post-boot update completion seam for Plan 05. Maintain child monitoring, status file and update checks without a logged-in session.
- [ ] **4. Restrict control and termination.** Allow internal retry, service restart, metadata check, download and dismissal. Plan 03 adds HTTP-side password confirmation for service restart; Plan 04 enables the existing restore-confirm action after verified upload and transfer polling; Plan 05 enables verified server installation. Deny all other inbox actions by default; internal process signals bypass the user action gate. Keep restart/lock rules for protected operations. Cancel pending restart on signal; wait for child shutdown using role grace periods, release liveness handles and verify descendants before exit. Mark forced/incomplete drains for Plan 05. Exit `1` for exhausted HTTP recovery and expose degraded secondary roles.
- [ ] **5. Green:** repeat step 2 and run `cargo test --locked --features standalone --test standalone_services --test tray_controls` and `cargo clippy --locked --all-targets --features standalone -- -D warnings`. Require real Linux lifecycle cases, no open action, no orphan worker, no new packages beyond promoted locked dependencies. Check the non-Linux build matrix before release.
- [ ] **6. Commit:** `git add Cargo.toml Cargo.lock src/standalone/{supervisor,control,server}.rs tests/support/standalone.rs tests/standalone_process.rs` then `git commit -m "feat: supervise standalone services in the foreground on Linux"`.

**Exit:** The private process and boot proof work. Continue with [Plan 02](2026-12-23-standalone-server-02-access.md) before allowing any regular server request.
