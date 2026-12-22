# Knowledge Vault Suggestion Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep both Suggestions lists current with three-day expiry, safe rediscovery, live countdowns and a confirmed global Clean All action.

**Architecture:** Use the original scan creation time to filter review evidence at read and publication time. Run transactional deletion in the existing scheduler and use the same eligibility rules for administrator cleanup. Keep a temporary scan reference for early clears so local replay cannot recreate them.

**Tech Stack:** Laravel for Rust, SQLite, Serde, Inertia v3, React, TypeScript, Tailwind v4, Radix UI and Vite Plus.

**Spec:** [Knowledge Vault: suggestion cleanup](../specs/2026-12-22-knowledge-vault-suggestion-cleanup-design.md)

## Global Constraints

- Work on `feat/knowledge-vault-suggestion-cleanup` in the existing checkout. No additional worktree, push, version bump or release.
- Use Rust 1.99 (edition 2024), laravel-rust 0.4.0, SQLite, Inertia v3, React, TypeScript and Tailwind v4. No new dependencies. Leave PostgreSQL behavior unchanged.
- Retention is fixed at 72 elapsed hours (259,200 seconds). Run cleanup every five minutes. No settings, grace period, cooldown or scheduled `VACUUM`.
- Keep mutations private to workspace administrators. Preserve standalone owner, session, origin and lock checks.
- Preserve jobs, scans, extractions, CV scores, applications, accepted and archived subjects, handbook content, manual decisions and explicit dismissals.
- Cleanup is local. No fetching, AI calls, rescoring or automatic historical reindexing. Test with disposable data only.

## Review Focus

1. **Replay:** rescoring changes `evaluated_at` and reindexing recreates links. Neither can renew a scan; genuinely new jobs can use cached observations (Tasks 1, 3).
2. **Partial expiry:** a subject with both old and fresh evidence survives; two ambiguous matches for one accepted subject age independently (Tasks 1–2).
3. **Concurrency:** an old tab, a concurrent decision, or a same-count replacement must never delete fresh or protected data (Tasks 2–3).
4. **Restart and restore:** scan IDs change during import; cleared jobs stay cleared and the original clock continues (Task 4).
5. **Background tabs:** multiple expiries, an off-page expiry, or a newly extended deadline must reconcile without losing a user's other input or flooding the server (Task 5).

---

## File map and conventions

| Responsibility | Files |
| --- | --- |
| Queue and review lifecycle | `src/support/knowledge.rs`, `src/actions/knowledge.rs`, new `src/actions/knowledge_cleanup.rs`, `src/actions/mod.rs`, `src/console/mod.rs` |
| Page and mutation | `src/http/handlers/admin/knowledge_suggestions.rs`, `src/http/handlers/admin/requests/knowledge.rs`, `src/routes/web.rs` |
| Early clear and portability | New `database/migrations/2026_12_22_000000_create_knowledge_cleared_scans.rs`, `src/standalone/{database,backup,restore}.rs` |
| React | `resources/js/types.ts`, `resources/js/pages/admin/Knowledge/Suggestions.tsx`, new `resources/js/pages/admin/Knowledge/Suggestions.test.tsx` |
| Rust tests | `tests/{knowledge,local_access,workspace_backup,workspace_restore}.rs`; run `tests/standalone_database.rs` |

Read `AGENTS.md`. Locate installed docs with `.agents/skills/writing-laravel-rust-apps/scripts/docs-path.sh`; use `time.md`, `database.md`, `queries.md`, `schema.md`, `scheduling.md`, `validation.md`, `inertia.md` and `testing.md`. Use `#[laravel::test(app = sqlite)]`, `app.freeze_second()`, `app.travel(...)`, `client::fake()` and the existing `evaluated_job`, `indexed_job`, `link` and `finish_reindex_run` fixtures. Keep hosted-only HTTP cases under their existing feature guards. Stage only the named changes for each commit.

### Task 1: Use the original scan clock for both review lists (spec §§1–2)

**Files:** Modify `src/support/knowledge.rs`, `src/actions/knowledge.rs`, `src/http/handlers/admin/knowledge_suggestions.rs`, `resources/js/types.ts`, `tests/knowledge.rs`.

**Interfaces:** In `src/support/knowledge.rs` expose `pub(crate) const RETENTION_SECONDS: i64 = 259_200`, `pub(crate) fn review_links() -> db::Builder` and `pub(crate) fn active_review_links(now: i64) -> db::Builder`. Use UTC Unix seconds throughout the new fields: `Suggestion.expires_at`, `Dispute.expires_at`, `SuggestionsPage.server_now` as `i64`/`number`, `SuggestionsPage.next_expiry` as `Option<i64>`/`number` or `null`. Keep `pending_count() -> laravel::Result<u64>` async and the existing `evaluated_at` excerpt display.

- [ ] Add `knowledge_cleanup_deadlines` using the OpenTofu and ambiguous Go examples in `knowledge_pages_suggestions`. Insert both at `t`, again with distinct jobs at `t + 48h`. At `t + 259_199` assert `page.equals("pending_count", 3).equals("suggestions.0.expires_at", t + 432_000).equals("next_expiry", t + 259_200);`. One second later assert `page.equals("pending_count", 2).equals("suggestions.0.counts.postings", 1).has_count("disputes", 1);`. At `t + 432_000`, assert both lists empty, `next_expiry` null and all Vault page counters zero **before** a sweep.
- [ ] Add `knowledge_cleanup_replay` with saved observations and local requirement anchors. Advance the same scan's `evaluated_at` as a rescore would, reindex and check `assert_eq!(deadline_after, deadline_before);`. After expiry replay with the pending topic removed; assert `assert_eq!(pending_topic_count().await?, 0);` and no new undecided Go link. Preserve accepted Rust evidence, a manual decision, cached observations, `assert_eq!(scan_scores().await?, scores_before);` and `http.assert_sent_count(0);`. Include a new job with identical text that can suggest the term again.
- [ ] Run `cargo test --locked --test knowledge knowledge_cleanup`. Expect missing deadlines and recreated old suggestions.
- [ ] Build `review_links()` on `live_links()` at `src/support/knowledge.rs:466,610–662`. Require `decision IS NULL` for both groups: pending topics excluding `excluded`/`mention`, or accepted topics with `intent = 'review'`. Add the age check in `active_review_links`: `unixepoch(scans.created_at, 'auto') > now - RETENTION_SECONDS`, binding the cutoff from `laravel::now().timestamp().as_second()`. Leave demand and title-only queries alone. Use the same predicate for counts and both lists, with a distinct count of pending topics and one count per accepted match.
- [ ] In `suggestions()` capture one `server_now`, project each scan's creation second and calculate the maximum deadline per pending topic and individual deadlines per dispute. Compute `next_expiry` from the earliest contributing link across **all** pages, including older excerpts of an active subject. Filter before grouping, sorting or slicing. Clamp the two page numbers independently to their current last pages. Expose the new Inertia props and TS fields.
- [ ] In `write_replacement` at `src/actions/knowledge.rs:889–1025` use the transaction's current scan. Pass `allow_suggestions: bool` to `resolve_topic` to skip pending owners and creation of unknown terms when expired. After aggregating findings, skip only undecided `review` links on accepted subjects when ineligible. Retain repeated decisions, archived evidence and regular accepted links. Cover both `replace` and `replace_local` at this common point, including revision retries. Keep `EXTRACTION_CONTRACT` unchanged.
- [ ] Run `cargo test --locked --test knowledge knowledge` and `npm run types:check`. Expect green, including existing reindex, independent pagination and query-count checks.
- [ ] Commit `feat: expire Vault suggestions from original scan times`.

### Task 2: Remove expired records and protect individual decisions (spec §§1–2)

**Files:** Create `src/actions/knowledge_cleanup.rs`; modify `src/actions/mod.rs`, `src/actions/knowledge.rs`, `src/console/mod.rs`, `tests/knowledge.rs`.

**Interfaces:** Consume Task 1's eligibility queries. Export `pub async fn prune_expired() -> laravel::Result<()>` in `actions::knowledge_cleanup`. Keep `review` and `resolve` public signatures and `StaleReview` responses unchanged. Reuse `knowledge_catalog::advance_revision(None)`.

- [ ] Add `knowledge_cleanup_sweep` with a pre-upgrade backlog, mixed-age pending links, old orphan, recent orphan, accepted subject with an unresolved review and ordinary evidence, explicit exclusion, archived topic, dismissal and chapter. Call `prune_expired().await?` directly. Assert `assert_eq!(topic_link_count(renewed.id).await?, 1); assert!(KnowledgeTopic::find(expired.id).await?.is_none()); assert!(link(&old_job, go_id).await?.is_none());`. Check alias removal, unchanged protected rows and extraction IDs. Assert one revision increment for deleted identities, a stale active reindex, no further increment on retry and zero HTTP calls. Also run against the disabled Vault.
- [ ] Add `knowledge_cleanup_stale_reviews`: just at expiry, before pruning, assert `response.assert_status(422).assert_invalid(&["action"]);` for accept/merge/dismiss and `assert_invalid(&["extraction_id"]);` for a stale match. Accept a still-live subject with older excerpts and assert only recent evidence transfers. Use `FileDatabase` for two connections: a committed renewal or review before the sweep survives; a later stale action cannot recreate a deleted record. Force a delete failure with a test-only SQLite trigger and assert `assert_eq!(after, before);`.
- [ ] Run `cargo test --locked --test knowledge knowledge_cleanup`. Expect the missing callback or failing stale-action checks.
- [ ] Implement `prune_expired` with the SQLite `services::knowledge::enabled()?` guard and `db::transaction_with_attempts(3, ...)`. Capture one cutoff per attempt. Use set-based deletes with bound parameters and current ownership predicates. Select pending parents **before** removing expired evidence: require zero live sources and either an expired qualifying source or an old orphan. Read orphan age via `unixepoch(knowledge_topics.created_at, 'auto')` for imported epoch seconds and native timestamp text. Guard every cascade against protected dependents. Remove expired pending links on surviving subjects and overdue undecided reviews. Advance the revision once only for actual subject removals.
- [ ] Guard pending transitions in `review` and accepted match decisions in `resolve` within their existing transactions. Reject expired rows with `stale_review()`; prune the selected pending subject's old links before acceptance/merge. Keep the creation-time fallback for unlinked pending rows and the existing retry behavior for completed actions. Never apply pending review guards to reclaiming an explicit dismissal.
- [ ] Register `schedule.call(crate::actions::knowledge_cleanup::prune_expired).every_five_minutes()` in `src/console/mod.rs` for both builds. Run `cargo run --locked --quiet -- schedule:list` against a disposable configuration; verify the callback has `*/5 * * * *` independently of `sources:fetch`.
- [ ] Run `cargo test --locked --test knowledge` and `cargo test --locked --features standalone --test knowledge`. Expect both suites green, including repeated sweeps and review races.
- [ ] Commit `feat: prune expired Vault reviews every five minutes`.

### Task 3: Confirm and clear the workspace review list atomically (spec §§2–3)

**Files:** Create the migration in the file map; modify `src/standalone/database.rs`, `src/actions/{knowledge,knowledge_cleanup}.rs`, `src/support/knowledge.rs`, the three page and mutation files above, `resources/js/types.ts`, `tests/{knowledge,local_access}.rs`.

**Interfaces:** `DELETE /admin/knowledge-vault/suggestions` → `knowledge_suggestions::destroy(Authenticated<User>, Valid<ClearSuggestions>) -> laravel::Result<Redirect>`. Body `ClearSuggestions { confirmed: bool, snapshot: String }`. Add `cleanup_snapshot: String`/`string` to `SuggestionsPage`. In `knowledge_cleanup` produce `pub async fn clear_all(snapshot: &str) -> laravel::Result<()>`.

- [ ] Add `knowledge_cleanup_clear_all` using `knowledge_pages_independent_dispute_pagination`'s 26 subjects and 26 matches. Confirm from page two with a merge search; assert `page.equals("pagination.total", 26).equals("dispute_pagination.total", 26);` then `after.equals("pending_count", 0);`. Verify a scan contributing to both sections gets one reference. Repeat reindex and rescore before 72 hours: `assert_eq!(pending_topic_count().await?, 0);`. Confirm accepted evidence remains usable, a different scan can rediscover immediately, and after 72 hours a sweep removes the reference without revival.
- [ ] Add `knowledge_cleanup_changed_snapshot`: exchange one item for another with equal totals, renew a subject, expire a match, or review from a second tab. In each case assert `response.assert_status(422).assert_invalid(&["snapshot"]); assert_eq!(after, before);`. Force rollback after reference insertion and check both lists and references. Extend `knowledge_review_access` and `knowledge_review_locked_workspace` for guest redirect, non-admin/disabled 404, standalone lock/origin rejection, false/missing confirmation, invalid snapshot, extra fields, success and a double submission.
- [ ] Run `cargo test --locked --test knowledge knowledge_cleanup` and `cargo test --locked --features standalone --test local_access knowledge_review_locked_workspace`. Expect missing props/route.
- [ ] Add SQLite-only `knowledge_cleared_scans(scan_id INTEGER PRIMARY KEY REFERENCES scans(id) ON DELETE CASCADE)` in the forward migration; append its stem to `EMBEDDED_MIGRATIONS`. Empty on upgrade. Exclude marked scans in Task 1's queue and publication predicates. Delete markers at their scan's original deadline in Task 2's sweep. Keep this check local to suggestion eligibility.
- [ ] Use the existing `services::job_scan::mapping::body_hash` over sorted, serialized `(status, topic_id, pipeline_id, extraction_id, scan_id, deadline)` tuples from **all** active links as a change detector. Derive the token and both totals from the same read snapshot. Recompute using a narrow projection inside the write transaction; exclude pagination, search and the moving clock from the token. A changed or empty set returns `invalid("snapshot", "Suggestions changed. Refresh and confirm again.")`. Authorization stays independent of the token.
- [ ] On a match, retain the validated keys and insert distinct contributing scan IDs before removal. Use the captured keys for deletion because the new markers immediately exclude those scans from `active_review_links`. Recheck status, decision and ownership on write. Share Task 2's guarded deletion logic for the confirmed identities and unresolved links across all pages. If protected dependents prevent a confirmed deletion, roll back and report a conflict. Use SQL subqueries or bounded chunks inside one transaction. Keep explicit **Dismiss** separate. Preserve unrelated scans, including jobs awaiting first indexing.
- [ ] Add the collection DELETE alongside the existing GET. Use authenticated typed input, reject unknown fields, require `confirmed == true` and a 16-character lowercase hex snapshot. Call `ensure_knowledge_access` before the action. Return a redirect to the first Suggestions page with status `Suggestions cleared.` on success. Use the existing validation redirect for Inertia and 422 field errors for JSON.
- [ ] Run `cargo test --locked --test knowledge` and `cargo test --locked --features standalone --test local_access --test standalone_database`. Expect green, including the migration-directory check and access matrix.
- [ ] Commit `feat: clear all Vault suggestions with stale confirmation protection`.

### Task 4: Keep early clears effective across backup and restore (spec §2)

**Files:** Modify `src/standalone/backup.rs`, `src/standalone/restore.rs`, `tests/workspace_backup.rs`, `tests/workspace_restore.rs`.

**Interfaces:** Consume `knowledge_cleared_scans`. Add `ScanRecord.suggestions_cleared: bool` with Serde default `false`, omitted when false. Keep workspace version 3, existing archive counts and strict `KnowledgeRecords` validation.

- [ ] Add `knowledge_cleanup_round_trip` using a recent cleared scan, a live suggestion, and a saved decision. Exercise real export, restore with remapped scan IDs, reopen and reindex. Assert `assert!(exported.scans.iter().any(|s| s.suggestions_cleared)); assert_eq!(restored_deadline, original_deadline); assert_eq!(foreign_key_errors(restored), 0);`. Check the cleared scan by job URL and verify no marker on unrelated jobs. Advance past the original deadline, reopen and sweep twice. Cover v1/v2 and older v3 inputs without the field, and reject a forged non-boolean.
- [ ] Run `cargo test --locked --features standalone --test workspace_restore knowledge_cleanup_round_trip`. Expect a missing field or lost marker.
- [ ] Populate the boolean with a correlated `EXISTS` in `backup::read_records` and add the marker table to `tests/workspace_backup.rs`'s hand-built schema. Reject `true` on versions 1–2 during `restore::validate_records`. Capture the new scan ID before further inserts in `restore.rs:2163–2185`; insert the marker under that ID in the same transaction. Keep `created_at` intact. Verify restored marker counts against flagged scans and let the normal sweep remove overdue markers.
- [ ] Run `cargo test --locked --features standalone --test workspace_backup --test workspace_restore --test standalone_database`. Expect green for snapshots, legacy migrations, malformed archives and round trips.
- [ ] Commit `feat: preserve early suggestion cleanup across workspace restores`.

### Task 5: Show countdown badges and the global confirmation dialog (spec §3)

**Files:** Modify `resources/js/pages/admin/Knowledge/Suggestions.tsx`; create `resources/js/pages/admin/Knowledge/Suggestions.test.tsx`. Reuse `components/ui/{badge,dialog,button}.tsx`, `components/admin/settings/StoragePanel.tsx` and the Radix tooltip pattern in `components/admin/scheduled-scans/columns.tsx`.

**Interfaces:** Consume Tasks 1 and 3's page props and DELETE. Export `expiryLabel(seconds: number): { text: string; tone: 'neutral' | 'amber' | 'red' } | null`, `ExpiryBadge({ expiresAt, now }: { expiresAt: number; now: number })` and `cleanupMessage(subjects: number, matches: number): string` from the page. Both card types receive `now` in seconds.

- [ ] Add `formats expiry boundaries` with `vite-plus/test`: assert `expect(expiryLabel(300)).toEqual({ text: 'Expires in 05:00', tone: 'amber' }); expect(expiryLabel(60)?.tone).toBe('red'); expect(expiryLabel(0)).toBeNull();`. Cover 172800, 21600, 3600, 2100, 301, 61, 1 and negative inputs. Use `renderToStaticMarkup` to check the accessible deadline. Assert `expect(cleanupMessage(1, 26)).toContain('1 pending subject and 26 unresolved matches');`.
- [ ] Run `LARAVEL_BYPASS_ENV_CHECK=1 npm test -- --run Suggestions.test.tsx`. Expect missing exports.
- [ ] Add the badge to `SuggestionCard` and `DisputeCard`. Follow the spec's time thresholds and exact copy. Use tabular digits, a focusable tooltip with the exact local timestamp and an accessible `<time>` value. Keep the first render deterministic for SSR; localize after hydration. Avoid per-second live-region announcements.
- [ ] Implement one page clock seeded from `server_now`, using elapsed time and absolute deadlines. Refresh on visibility return and once per due `next_expiry` via `router.reload`, coalescing simultaneous expiries and deferring during mutations. Preserve state and scroll. Reconcile renewals and page changes with server props; on failure stop retry loops and expose the existing refresh action. Cancel timers and listeners on unmount.
- [ ] Add a controlled dialog beside the page heading. Disable **Clean All** at `pending_count === 0`. Capture `pagination.total`, `dispute_pagination.total` and `cleanup_snapshot` together on open. Use the spec's exact text, singular/plural labels, Cancel and destructive confirmation. Submit `confirmed: true` and the captured snapshot with Inertia `useForm().delete`. Prevent repeat submission. On a stale response require reopening with fresh counts. Announce success and move focus to the status when the trigger becomes disabled.
- [ ] Run `LARAVEL_BYPASS_ENV_CHECK=1 npm test -- --run Suggestions.test.tsx` and `npm run types:check`. Expect all examples green.
- [ ] In a disposable browser workspace, check desktop and 390 px, both themes and keyboard access. Set up simultaneous expiries, an earlier off-page expiry, a renewed subject, a backgrounded tab and an unrelated in-progress form. Verify one refresh per due group, no ticking network requests, preserved input, clamped pagination, stale confirmation, Cancel/Escape, double-click safety and a zero counter after success. Verify a real scheduled sweep with scheduled scans off.
- [ ] Commit `feat: show Vault expiry countdowns and confirm Clean All`.

## Final verification

- [ ] Run `cargo fmt --all -- --check` and `cargo clippy --locked --all-targets -- -D warnings`. Expect exit 0.
- [ ] Run `cargo test --locked`, then `cargo test --locked --features standalone` sequentially. Expect zero failures. Record any unavailable PostgreSQL coverage.
- [ ] Run `LARAVEL_BYPASS_ENV_CHECK=1 npm test -- --run`, `npm run types:check`, `npm run check` and `npm run build:ssr` with the repository's normal local environment. Expect exit 0 for each.
- [ ] Run `git diff --check main...HEAD`, `git status --short --branch` and `git worktree list`. Verify scope, branch, and the original checkout. Stop for review.
