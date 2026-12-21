# Knowledge Vault 3: Chapter Authoring and Reader Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let administrators write, edit and move lessons with or without an AI provider and read them using the approved right-hand chapter tree.

**Architecture:** Keep one lesson per subject and objective. Coordinate manual edits with the existing generation claim, expose only the selected body and reuse the existing lesson markup and anchors. Complete the Settings sections from Plan 2.

**Tech Stack:** Laravel for Rust, SQLite, Serde, Inertia v3, React, TypeScript, Tailwind v4, Vite Plus.

**Spec:** [Knowledge Vault management](../specs/2026-12-21-knowledge-vault-management-design.md) §§3–7. Requires [storage](2026-12-21-knowledge-vault-management-01-storage.md) and [catalog and matching](2026-12-21-knowledge-vault-management-02-catalog.md).

## Global Constraints

- Use stock SQLite, Rust 1.99 (edition 2024), laravel-rust 0.4.0, Inertia v3, React, TypeScript and Tailwind v4. Keep PostgreSQL behavior unchanged.
- Work on `feat/knowledge-vault-management` in the existing checkout. No additional worktree, push or release.
- Keep the Vault private to workspace administrators. Preserve standalone owner, session, origin and lock checks.
- Preserve existing data through forward migrations. Use disposable databases and fake providers in tests.
- Preserve the CV evaluation contract, scores and application decisions. Only saved job text can substantiate a match.
- Only explicit evaluations and requested generation may call AI. Historical indexing never fetches, calls AI or rescores.
- Keep one subject per identity, one link per subject and pipeline, and one lesson per subject and normalized objective.

## Review Focus

1. A missing API key leaves a failed attempt occupying the objective. Allow manual takeover and reject a late provider response (1).
2. Two tabs edit in the same second, or a lesson moves to an occupied destination. Preserve the winner and both original lessons on conflict (1).
3. Default input trimming can silently change code indentation on save or move. Verify the bytes through HTTP and workspace restore (1, 4).
4. A renamed lesson still belongs to its outline. Display the new title while preserving previous/next and generation identity (2, 3).
5. A direct link into a collapsed solution or a different chapter must reveal and focus that section without generating content (3, 4).

---

## File map and sequence

Read `AGENTS.md`, the installed `requests.md`, `validation.md`, `middleware.md`, `inertia.md` and `testing.md`. `src/actions/knowledge_chapters.rs` owns writes and claims; `src/services/knowledge/handbook.rs` owns the content format. The read model belongs in `src/support/knowledge.rs`, editor data in `src/support/knowledge_settings.rs`, and navigation in `GuideLayout.tsx`. Preserve the existing generation endpoint, archived-objective response, chapter IDs and `?chapter=` URLs.

### Task 1: Write, edit and move one lesson atomically

**Files:** Create `src/http/handlers/admin/knowledge_lessons.rs`. Modify `src/app.rs`, `src/routes/web.rs`, `src/http/handlers/admin/mod.rs`, `src/http/handlers/admin/requests/knowledge.rs`, `src/actions/knowledge_chapters.rs`, `tests/knowledge.rs` and `tests/local_access.rs`.

**Interfaces**

- Consume Plan 1's `title`, `authorship`, `edited_at`, `archived_at` and `revision`, Plan 2's archive guards, `normalize_objective(Option<&str>) -> Result<Option<String>, &'static str>`, `key`, `Content::Lesson(Lesson)` and `handbook::validate(&Content) -> Result<(), AiError>`.
- `POST /admin/knowledge-vault/lessons` → `knowledge_lessons::store`, `PATCH /admin/knowledge-vault/lessons/{chapter}` → `knowledge_lessons::update`. Both return `laravel::Result<Redirect>` to `/admin/knowledge-vault/topics/{topic_id}?chapter={id}#handbook-chapter-heading` on success.
- `SaveLesson { topic_id: i64, title: String, objective: Sometimes<Option<String>>, revision: Option<i64>, vault_lesson: LessonInput }`. `LessonInput` has explanation, examples, exercise and solution; `ExampleInput` has explanation and optional code. Produce `pub async fn save_lesson(id: Option<i64>, input: SaveLesson) -> laravel::Result<i64>`. The subject picker submits the destination `topic_id`.

- [ ] Add `knowledge_management_manual_lesson` using `database.app(None)` from `chapter_setup`. Save a manual lesson with `code = "    return x\n"`, rename it and reopen the stored content. Assert `assert_eq!(saved.objective_key, key("Vector embeddings")); assert_eq!(saved.title.as_deref(), Some("Vector spaces")); assert_eq!(saved.authorship, "manual"); assert_eq!(example.code.as_deref(), Some("    return x\n")); assert!(saved.model.is_none() && saved.generated_at.is_none()); assert_eq!(calls.load(Ordering::SeqCst), 0);`. Test 160/161 characters, 1/3/4 examples, blank fields, 8,000/8,001 characters and forged author or model.
- [ ] Add `knowledge_management_lesson_conflicts` covering duplicate objective, live and expired attempts, a failed missing-key attempt, a late success and failure, and same-second saves using `app.freeze_time()`. Assert `assert_eq!(winner.revision, initial_revision + 1); assert_eq!(after_late_completion, winner); assert_eq!(rows_for_objective, 1);`. Reuse the synchronization in `knowledge_chapter_lease`; use controlled time for the 240-second boundary.
- [ ] Add `knowledge_management_lesson_move` for a generated lesson. On a pure move assert `assert_eq!(moved.id, original.id); assert_eq!(moved.content, original.content); assert_eq!(moved.authorship, "generated");`. Check source objective availability and destination outline binding, then edit: `assert_eq!(edited.authorship, "edited_generated"); assert_eq!(edited.generated_at, original.generated_at); assert_eq!(edited.model, original.model);`. Reject ready, archived and live-pending conflicts without partial writes. Cover takeover of failed/expired destination rows and a forced failure after clearing an expired slot.
- [ ] Add the Plan 2 endpoint access matrix for both methods, including archived/pending subjects, outline IDs, invalid revisions and a stale source. Run `cargo test --locked --test knowledge knowledge_management_`; expect missing endpoints/fields or incorrect claim ownership. Check that new tests actually ran.
- [ ] Register resource routes with `ensure_knowledge_access` and authenticated `Valid<SaveLesson>` last. Reject unknown keys. Convert the nested input to `Lesson` and share the handbook validator with generation and restore. Apply `TrimStrings::except(["vault_lesson.*"])` in `src/app.rs` to keep code and existing prose intact, retaining normal trimming elsewhere. Return indexed errors such as `vault_lesson.examples.0.code`. Reject blank supplied code; an omitted code field is valid.
- [ ] Implement `save_lesson` as a transaction. On create use the supplied outline objective or initial trimmed title. On edit require the current revision and a live ready lesson, forbid objective changes and compare saved title/content before setting `edited_generated` or `edited_at`. Keep creation time, original model/date and immutable objective key. Guard the final update by ID, revision, state and archive status; report lost races as recoverable form errors.
- [ ] Reuse `CLAIM_EXPIRY_SECONDS` and claim predicates. A manual create can reuse only a failed or expired slot, incrementing `attempt` and clearing generation metadata. For a move, remove only a guarded failed/expired destination attempt in the same transaction, then update the original row. Preserve the unique constraint. Both provider completion paths must still own a pending, unarchived attempt. Never regenerate over a manual or edited ready lesson. Keep existing invalid generated content retry behavior and the 12-title prompt limit. Exclude archived titles and lesson bodies from prompts.
- [ ] Run `cargo test --locked --test knowledge knowledge_management_`, `cargo test --locked --test knowledge knowledge_chapter`, `cargo test --locked --test ai_providers knowledge_handbook` and `cargo test --locked --features standalone --test local_access knowledge`; expect zero failures or unexpected requests.
- [ ] Commit `feat: author and move Vault lessons with guarded generation claims`.

### Task 2: Expose the editor and accurate source attribution

**Files:** Create `resources/js/components/admin/knowledge/ChapterEditor.tsx`. Modify `src/support/knowledge.rs`, `src/support/knowledge_settings.rs`, `src/http/handlers/admin/knowledge_settings.rs`, `src/http/handlers/admin/requests/knowledge.rs`, `resources/js/types.ts`, `resources/js/pages/admin/Knowledge/Settings.tsx`, `resources/js/pages/admin/Knowledge/Show.tsx`, `resources/js/components/admin/knowledge/Handbook.tsx`, `resources/js/components/admin/knowledge/types.ts`, `resources/js/components/admin/knowledge/Handbook.test.tsx`, `resources/js/pages/admin/Knowledge/Settings.test.tsx` and `tests/knowledge.rs`.

**Interfaces:** Extend `SettingsQuery` with `chapter_id: Option<i64>` and `objective: Option<String>`. Use `section=chapters` for the list, `topic_id` for creation and `chapter_id` for editing. Extend `ChapterSummaryView` with `title: Option<String>` and `revision: i64`. Add `title: String`, `revision: i64`, `authorship`, `edited_at: Option<Timestamp>` to `ChapterView`; make `model` and `generated_at` nullable. In TypeScript use `ChapterAuthorship = 'manual' | 'generated' | 'edited_generated'` and matching nullability. `ChapterEditor` takes the selected subject, active subject options, optional initial objective and optional `ChapterView`.

- [ ] Add `knowledge_management_lesson_views` for manual, edited and generated lessons. Assert `page.equals("chapter.title", "Vector spaces").equals("chapter.authorship", "manual").equals("chapter.model", serde_json::Value::Null).equals("outline.objectives.0.chapter_id", id);`. Assert `assert!(!serialized_props.contains("UNSELECTED_BODY"));` for the reader and Settings list. A mismatched subject and chapter returns 404.
- [ ] Add `manual editing works without generation` and `editing generated work preserves attribution` to the existing React tests. Assert `expect(manual).toContain('Manually authored'); expect(manual).not.toContain('Model '); expect(edited).toContain('AI-generated with manual edits'); expect(edited).toContain('knowledge-test'); expect(noKey).toContain('Write chapter');`. Test escaped markup, code and optional example fields. Run `cargo test --locked --test knowledge knowledge_management_lesson_views` and `npm test -- --run Handbook.test.tsx Settings.test.tsx`; expect the manual read path to fail or the editor to be missing.
- [ ] Update `ChapterReadRow`, `chapter_views`, `parseChapter` and TypeScript props together. Validate each source's metadata. Continue linking by objective key, display the title and original attribution, and preserve invalid-content safeguards. Send only the selected valid lesson body. Keep the existing order of the `chapters` response for old clients.
- [ ] Project a 25-row searchable chapter list with subject, title, source, state and revision. Reuse `chapter_views`' validation for the selected editor. Provide write, edit, move, archive and restore links. Link generation to the selected subject's current generation controls, including retry. A GET never initiates generation.
- [ ] Use Inertia `useForm` in `ChapterEditor` with Task 1's payload. Allow 1–3 examples, optional code, explanation, exercise and solution. Default to the chosen subject. Keep the objective read-only on edit. Show field errors, save state and reload guidance on conflicts without discarding the draft. Link Write chapter from the subject overview and unwritten objectives, and Edit from the active lesson. Preserve existing explicit provider controls and missing-provider guidance.
- [ ] Run `cargo test --locked --test knowledge knowledge_management_lesson_views`, `cargo test --locked --test knowledge knowledge_chapter_access`, `npm test -- --run Handbook.test.tsx Settings.test.tsx` and `npm run types:check`; expect green.
- [ ] Commit `feat: edit Vault chapters and show authorship in the handbook`.

### Task 3: Implement Layout A and section navigation

**Files:** Create `resources/js/components/admin/knowledge/ChapterNavigation.tsx` and `resources/js/components/admin/knowledge/ChapterNavigation.test.tsx`. Modify `resources/js/components/admin/knowledge/GuideLayout.tsx`, `resources/js/components/admin/knowledge/Handbook.tsx`, `resources/js/components/admin/knowledge/types.ts`, `resources/js/pages/admin/Knowledge/Show.tsx`, `resources/js/components/admin/knowledge/TopicList.test.tsx`, `resources/js/components/admin/knowledge/Handbook.test.tsx` and `resources/css/app.css`.

**Interfaces:** Add `outline?: OutlineView | null` to `GuideLayoutProps`. Export `orderedLessons(chapters: ChapterSummaryView[], outline: OutlineView | null): ChapterSummaryView[]` from `ChapterNavigation.tsx`. `ChapterNavigation` receives `topicId`, `filters`, ordered `lessons`, `activeChapterId` and `idPrefix`. Use the existing `knowledgeHref(path, filters, { chapter })` and IDs `handbook-chapter-heading`, `handbook-explanation-heading`, `handbook-examples-heading`, `handbook-exercise-heading`, `handbook-solution`.

- [ ] Add `orders ready chapters by outline then creation` with out-of-order IDs and missing, failed, pending, hidden and repeated entries. Assert `expect(orderedLessons(rows, outline).map(x => x.id)).toEqual([21, 11, 31]); expect(orderedLessons([], outline)).toEqual([]);`. Add `links sections with filters and full titles`: `expect(html).toContain('chapter=21#handbook-solution'); expect(html).toContain('company=ACME'); expect(html).toContain('aria-expanded="true"'); expect(html).toContain(longTitle);`. Check no menu for an outline alone and unique disclosure IDs.
- [ ] In `TopicList.test.tsx` verify `expect(html).toContain('Vault Settings'); expect(html).not.toContain('Saved chapters');` on the left. Retain counts, previous/next, retry, escaping and anchor coverage. Run `npm test -- --run ChapterNavigation.test.tsx TopicList.test.tsx Handbook.test.tsx`; expect missing component or old navigation.
- [ ] Remove the chapter block and its unused props from `SubjectNavigation`. Pass the outline through Show. Build one ordered array of valid ready lessons by mapping outline IDs first, then unreferenced lessons in the server's stable ID order. Render the right region only when nonempty. Include Subject overview, chapter links and separate buttons with `aria-expanded` and `aria-controls`. Preserve independent expansion and reveal the active chapter. Truncate visually with full accessible text and a way to read it on focus.
- [ ] Keep subject overview sections available. On chapter selection bring the active lesson into view without scrolling through employer evidence. Use native same-page fragments and Inertia links across chapters. On initial load, chapter navigation and history changes reveal a targeted solution before scrolling and focusing its destination. Reset solution disclosure on other chapter visits. Use a scoped `IntersectionObserver` for active section highlighting and clean it up on navigation. Preserve the existing `#handbook` and previous/next links.
- [ ] Scope CSS to `.knowledge-vault`. Replace the fixed 14rem rail, 2rem gap and 46rem cap with a flexible center and two independently scrollable sticky menus. Base folding on available content width after admin padding. At 1920px target about 1,142px with both menus; at 1366px and 1440px keep at least 736px by folding the chapter menu if needed. At 1280px offer it on demand. On phones use collapsible, keyboard-accessible menus. Keep long code scrollable locally, respect reduced motion and both themes. Leave `AdminLayout.tsx` unchanged.
- [ ] Run `npm test -- --run ChapterNavigation.test.tsx TopicList.test.tsx Handbook.test.tsx`, `npm run check`, `npm run types:check` and `npm run build`. Expect zero failures and a production manifest.
- [ ] Commit `feat: widen the Vault reader and add a collapsible chapter tree`.

### Task 4: Prove the complete workspace journey

**Files:** Extend `tests/knowledge.rs` and `tests/workspace_restore.rs` using the existing release journey and staged restore helpers. Use the real application for the browser checks.

**Interfaces:** Consume the HTTP contracts in Plans 2–3, `counted_chapter_server`, `knowledge_release_query_cost`, `knowledge_release_evidence_cost`, `backup::export` and `restore::inspect`. No new runtime interfaces.

- [ ] Add `knowledge_management_journey`: create Data and AI, add Artificial Intelligence with AI, reindex three already evaluated jobs (one requirement, one title-only, one negation), write Vector embeddings, generate a second lesson with a fake provider, edit, move, archive and restore. Assert `assert_eq!((postings, title_only), (1, 1)); assert_eq!(calls.load(Ordering::SeqCst), 1); assert_eq!(scores_after, scores_before);`. Exercise a large custom catalog and confirm bounded Settings pages without per-row queries.
- [ ] Extend `knowledge_v3_round_trip` with the same authored and edited data saved through application actions in the temporary source database. Assert `assert_eq!(restored_code, "    return x\n"); assert_eq!(restored_model, original_model); assert_eq!(restored_objective_key, original_key);`. Run `cargo test --locked --test knowledge knowledge_management_journey` and `cargo test --locked --features standalone --test workspace_restore knowledge_v3_round_trip`. Diagnose any discrepancy at its owning task and rerun both; expect both to pass.
- [ ] Exercise the real UI in a disposable SQLite workspace at 1920, 1536, 1440, 1366, 1280 and 390px. Record reader widths and verify no horizontal page overflow. Verify keyboard-only search, settings, disclosure controls, full titles on focus, section highlighting, cross-chapter solution links, refresh and Back/Forward, no-chapter layout, mobile folding, long code and both themes. Check that navigation and manual editing cause no generation requests.
- [ ] Run every release check below. Compare against the baseline and report any optional checks that could not run. Fix regressions before declaring success.
- [ ] Commit `test: cover managed Vault evidence and handbook portability` and review the full branch diff against its starting commit. Keep the requested branch checked out.

## Release checks

Use the installed locked dependencies. Run each command separately. Build the frontend before standalone Rust checks because those embed assets.

```sh
npm run build
cargo fmt --check
npm run check
npm run types:check
LARAVEL_BYPASS_ENV_CHECK=1 npm test -- --run
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features standalone -- -D warnings
cargo test --locked
cargo test --locked --features standalone
cargo test --locked --test knowledge knowledge_quality_corpus -- --nocapture
cargo test --locked --test knowledge knowledge_release_ -- --nocapture
npm run build:standalone
git diff --check
```

Require exit status zero, no unexpected skips, 37 original corpus cases with 103 correct tuples, equal index query counts at 25 and 1,000 postings, 3 initial and 25 subsequent evidence rows, a cheaper partial request, and exact totals at 10,000 postings. Confirm the isolated release binary and production assets exist. If a disposable PostgreSQL database ending in `_test` is supplied through `CV_TEST_POSTGRES_URL`, run `cargo test --locked knowledge_postgres` and `cargo test --locked knowledge_scan_postgres` separately with it. Run the SQLite suites without that variable. Distinguish a skipped PostgreSQL check from a verified result.
