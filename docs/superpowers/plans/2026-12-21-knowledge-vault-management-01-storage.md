# Knowledge Vault 1: Storage and Workspace Compatibility Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade a populated Vault in place and carry its catalog, evidence and authored lessons through workspace export and restore.

**Architecture:** Convert the category reference in place, preserving every topic ID. Extend the existing logical archive, validate by version and replace only the staged Vault for v3. Retain the v1 and v2 restore paths.

**Tech Stack:** Rust, Laravel for Rust, SQLite, `rusqlite`, Serde, `zip`, Inertia and React.

**Spec:** [Knowledge Vault management](../specs/2026-12-21-knowledge-vault-management-design.md) §§1–2, 4–7. First of three; continue with [catalog and matching](2026-12-21-knowledge-vault-management-02-catalog.md).

## Global Constraints

- Use stock SQLite, Rust 1.99 (edition 2024), laravel-rust 0.4.0, Inertia v3, React, TypeScript and Tailwind v4. Keep PostgreSQL behavior unchanged.
- Work on `feat/knowledge-vault-management` in the existing checkout. No additional worktree, push or release.
- Keep the Vault private to workspace administrators. Preserve standalone owner, session, origin and lock checks.
- Preserve existing data through forward migrations. Use disposable databases and fake providers in tests.
- Preserve the CV evaluation contract, scores and application decisions. Only saved job text can substantiate a match.
- Only explicit evaluations and requested generation may call AI. Historical indexing never fetches, calls AI or rescores.
- Keep one subject per identity, one link per subject and pipeline, and one lesson per subject and normalized objective.

## Review Focus

1. Rebuilding `knowledge_topics` can cascade deletes even if its IDs are copied back. Compare actual children before and after upgrade (1).
2. A saved `Other` choice for PHP or Rust must survive the migration, a second launch and legacy import (1, 3).
3. A renamed built-in and a new subject using its former name must receive the correct resources and aliases (3).
4. Missing generation metadata on a generated chapter must fail validation even though manual lessons permit nulls (2, 3).
5. An imported archive must never restart a pending claim, a paused reindex or a scheduled scan (3).

---

## Sequence and file map

Read `AGENTS.md`, then locate the installed docs with `.agents/skills/writing-laravel-rust-apps/scripts/docs-path.sh`. Consult `migrations.md`, `schema.md`, `models.md`, `database.md`, `model-relationships.md` and `testing.md`. Use `src/app.rs`'s existing migration discovery. `src/standalone/database.rs` separately enumerates migration names. `src/standalone/knowledge.rs` owns the portable Vault graph; `backup.rs` and `restore.rs` own archive transport and activation.

Before changing code, record `git status --short --branch` and run the automated checks in [Plan 3, release checks](2026-12-21-knowledge-vault-management-03-handbook.md#release-checks) for a baseline. Use isolated test settings. Diagnose failures before treating them as pre-existing. Each commit below includes only the named task's changes; never stage unrelated work. Finish all three plans before distributing a binary that reads v3.

### Task 1: Convert the schema and preserve current application behavior

**Files**

- Create `database/migrations/2026_12_21_000001_manage_knowledge_vault.rs`.
- Modify `src/standalone/database.rs`, `src/models/knowledge.rs`, `src/models/mod.rs`, `src/services/knowledge/mod.rs`, `src/services/knowledge/tokens.rs`, `src/services/knowledge/context.rs`.
- Modify `src/actions/knowledge.rs`, `src/actions/knowledge_chapters.rs`, `src/support/knowledge.rs`, `src/http/handlers/admin/knowledge.rs`, `src/standalone/knowledge.rs`.
- Test `tests/knowledge.rs`, `tests/local_access.rs`, `tests/workspace_backup.rs`, `tests/workspace_restore.rs`, `tests/standalone_database.rs`.

**Interfaces**

- Consume `key(&str) -> String`, `CATEGORIES: [&str; 7]`, `src/services/knowledge/catalog-v1.json`, `database::initialize(&Paths, &ChildConfig)` and `database::verify_snapshot(&Path)`.
- Produce `KnowledgeCategory { id: i64, name: String, key: String, source_label: Option<String> }` plus timestamps, `KnowledgeTopic.category_id: i64`, `Catalog::category_name(&self, id: i64) -> Option<&str>` and `Catalog::revision(&self) -> i64`. Keep `Catalog::lookup(&self, spelling: &str) -> Option<&KnowledgeTopic>`.
- In `src/services/knowledge/mod.rs` expose `pub(crate) fn legacy_rules(category: &str) -> (bool, bool)` returning `(recognize_versions, professional)` for v2 import and newly discovered suggestions. Freeze the corresponding values in the migration.

- [ ] Add `knowledge_management_upgrade_preserves_graph` in `tests/workspace_restore.rs`. Use a temporary `dest_fixture()` with foreign keys on. Obtain the previous schema by recreating only the fixture's Vault tables with the original catalog, chapter and correction migrations (keep the new migration recorded during this setup). Seed the existing `source_knowledge_archive` data before export, including a manual `Other` choice, review decision, custom alias, shared path, resources, pending/dismissed subjects and ready/pending lessons. Remove only the new migration record and call `database::initialize` twice. Compare ordered data, including IDs, timestamps, content and claims: `assert_eq!(after, before); assert_eq!(reopened, after); assert_eq!(foreign_key_errors(db), 0);`. Verify the upgrade snapshot. Keep `knowledge_category_upgrade_runs_once` on a genuine pre-correction fixture.
- [ ] Add `knowledge_management_schema` in `tests/knowledge.rs`: `assert_eq!(categories.len(), 7); assert_eq!(fallback.name, "Other"); assert!(rust.recognize_versions); assert!(mentoring.professional); assert_eq!(go.seed_key.as_deref(), Some("go"));`. Reject null and unknown category references. Extend `knowledge_postgres_disabled` to cover both new tables.
- [ ] Run `cargo test --locked --test knowledge knowledge_management_schema` and `cargo test --locked --features standalone --test workspace_restore knowledge_management_upgrade`; expect missing fields or missing migration/schema, then confirm the populated fixture reaches the upgrade.
- [ ] Implement `pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()>` for `Driver::Sqlite` only. Append `2026_12_21_000001_manage_knowledge_vault` to `EMBEDDED_MIGRATIONS`. Keep all shipped migrations and seed JSON unchanged.
- [ ] Create `knowledge_categories` with unique name, normalized key and nullable unique `source_label`. Create `knowledge_catalog_state` with one row (`id = 1`), required restricted `fallback_category_id`, `revision = 1`, `run_id = 0`, `after_id = 0`, nullable `through_id` and `run_revision`. Seed the seven labels in original order, resolve Other by name and map existing category strings before removal. Preserve any additional distinct valid labels; abort on ambiguous mapping.
- [ ] Follow `database/migrations/2026_12_13_000001_add_cv_profile_identity.rs` for native SQLite `ALTER TABLE knowledge_topics ADD COLUMN category_id INTEGER NULL REFERENCES knowledge_categories(id) ON DELETE RESTRICT`. Backfill every status and verify the join against the old label. Install `BEFORE INSERT` and `BEFORE UPDATE OF category_id` guards rejecting nulls. Keep foreign keys enabled throughout.
- [ ] Add nullable `seed_key` with a unique partial index on non-null values, nullable `archived_at`, and booleans `recognize_versions`, `professional`, `case_sensitive`, `require_review` defaulting false to topics. Backfill built-in keys from exact canonical seed identities and apply the spec §2 legacy rules from the pre-upgrade label.
- [ ] Add `matched` default true to `knowledge_topic_pipeline`. Add nullable `title`, `edited_at`, `archived_at`, required `authorship` default `generated` and `revision` default 1 to chapters. Set lesson titles from objectives; keep outline titles null.
- [ ] After backfill, drop the old `(status, category, id)` index and `category` column using native SQLite statements. Index `(status, archived_at, category_id, id)`. Verify the new category join covers every topic and `PRAGMA foreign_key_check` returns no rows. Never drop or recreate the populated parent.
- [ ] Update model fields, timestamps, defaults, re-exports and `TopicEvidence`. Load categories and revision with the catalog. Use `category_id` in writes, including `resolve_topic`, `accept_topic` and the inline picker. Join the category name in `src/support/knowledge.rs` for filters, navigation, suggestions and summaries. Preserve the current string prop and form contracts. Read version/professional flags from stored values. Set titles on new generated lessons in the claim path.
- [ ] Keep v2 export/import working on the converted schema: project the category name in export, resolve its ID and initial flags in legacy import, and initialize imported chapter titles from objectives. Adjust raw SQL in `tests/workspace_backup.rs`, `tests/workspace_restore.rs`, `create!` fixtures in `tests/local_access.rs` and `tests/knowledge.rs`, and the old model-field assertions to verify resolved category names. Retain HTTP behavior and all prior assertions about identities and counts.
- [ ] Run `cargo test --locked --test knowledge`, `cargo test --locked --features standalone --test workspace_restore --test workspace_backup --test local_access knowledge` and `cargo test --locked --features standalone --test standalone_database embedded_migrations_match_directory`. Expect the named cases to run, zero failures, a second launch without data changes and no foreign-key violations.
- [ ] Commit `feat: migrate the Vault catalog and lesson metadata in place`.

### Task 2: Validate v3 independently of live data

**Files:** Modify `src/standalone/knowledge.rs` and `tests/workspace_restore.rs`.

**Interfaces**

- Consume `handbook::validate(&Content) -> Result<(), AiError>`, the existing `validate_paths`, `validate_passage`, `validate_observations` and `aggregate_intent` checks.
- Preserve `pub fn validate(records: &Records, version: u32) -> Result<Option<KnowledgeCounts>, StandaloneError>`. Add version to private `validate_vault(records: &Records, vault: &KnowledgeRecords, version: u32) -> Result<KnowledgeCounts, StandaloneError>`.
- v3 uses `KnowledgeRecords.categories: Option<Vec<KnowledgeCategoryRecord>>`, `fallback_category_id: Option<i64>` and `KnowledgeCounts.categories: Option<u64>`. Category records carry `id`, `name`, `source_label`. Topic records keep the exact category name for portable lookup and add `settings: Option<KnowledgeTopicSettings>` with `seed_key`, the four flags and `archived_at`. Add `matched: Option<bool>` on links and `authorship`, `title`, `archived_at`, `edited_at` on chapters. Chapter `model`/`generated_at` become nullable. Archive timestamps use the existing string representation.

- [ ] Add `knowledge_v3_validation` using `valid_v2_records()` as the legacy control. For an explicit v3 graph with an empty category and a manually authored archived lesson assert `assert_eq!(counts.categories, Some(2)); assert_eq!(counts.chapters, 1);`. Assert `assert!(knowledge::validate(&v2, 3).is_err()); assert!(knowledge::validate(&v3, 2).is_err());`.
- [ ] Add `knowledge_v3_rejects_invalid_metadata`: for each duplicate normalized name, invalid fallback, unknown source label, duplicate or unknown seed, orphan category, archived pending subject, unmatched link without decision, forged quote, alias conflict, path cycle, blank title, manual outline, generated lesson missing a model, manual lesson claiming a provider and edited lesson missing edit time, assert `assert!(knowledge::validate(&bad, 3).is_err());`. Keep the genuine v1/v2 fixtures unchanged.
- [ ] Run `cargo test --locked --features standalone --test workspace_restore knowledge_v3`; expect the new valid graph to fail under the v2-only validator.
- [ ] Implement the versioned types and validation. Omit v3-only fields when writing v2 fixtures. Require the full v3 metadata for its applicable records. Enforce positive unique IDs, one fallback, unique built-in identities, exact category membership, canonical alias ownership, valid archived parents and chapter identity across live and archived records. Reject mixed formats and retain unknown-field rejection. Require generated outlines, nonblank original model/date for generated work, and neither for manual work. Keep dormant decisions grounded in the same saved job. Adjust the `KnowledgeCounts` construction in `write_archive` for the new optional field.
- [ ] Run `cargo test --locked --features standalone --test workspace_restore knowledge`; expect v1, v2, v3 validation and existing graph checks green. Keep archive writer and reader versions unchanged until Task 3.
- [ ] Commit `feat: validate managed Vault records in workspace format v3`.

### Task 3: Round-trip the complete catalog through staged restore

**Files:** Modify `src/standalone/backup.rs`, `src/standalone/knowledge.rs`, `src/standalone/restore.rs`, `resources/js/components/admin/settings/BackupPanel.tsx`, `tests/workspace_backup.rs` and `tests/workspace_restore.rs`.

**Interfaces**

- Consume Task 2's `validate`, existing `knowledge_baseline`, `apply_and_commit`, `logical_links`, `ready_chapters` and `effective_votes` test helpers.
- Keep `pub fn export(conn: &Connection) -> Result<KnowledgeRecords, StandaloneError>`. Extend `pub fn import(tx: &Transaction<'_>, vault: &KnowledgeRecords, pipelines: &HashMap<i64, i64>, scans: &HashMap<i64, i64>, version: u32) -> Result<(), StandaloneError>`. Keep `FORMAT = "cv.workspace"` and set `backup::VERSION = 3`.

- [ ] Add `knowledge_v3_round_trip` using the existing staged restore fixture. Rename Rust, release its old spelling, create a custom Rust, delete a different built-in, rename the fallback, keep an empty category, archive a subject and a lesson separately, include a dormant decision, an edited generated lesson and a manual lesson with indented code. Start with an unfinished reindex. Assert `assert_eq!(manifest.version, 3); assert_eq!(restored_catalog, exported_catalog); assert_eq!(logical_links(restored), logical_links(&source_db)); assert_eq!(dest_owner_id(restored), fixture.owner_id); assert_eq!(foreign_key_errors(restored), 0);`. Compare by logical owners after ID remapping. Assert no revived defaults, extra aliases, untrusted resources, claims, resumable runs or enabled schedules.
- [ ] Add `knowledge_v2_preserves_manual_other` through the full ZIP preview and activation flow: `assert_eq!(preview.version, 2); assert_eq!(rust_category, "Other"); assert_eq!(lesson_authorship, "generated");`. Keep v1's empty history test. In the tamper cases encode v3 with valid member digests and invalid graph data. Assert `assert!(restore::inspect(&bad).is_err()); assert_eq!(live_after, live_before);`.
- [ ] In `tests/workspace_backup.rs` extend `knowledge_export_rejects_corrupt_current_rows` and `knowledge_export_excludes_stale_and_pending_rows` for v3. A missing generated model must still satisfy `assert_export_fails_without_artifacts(&fixture);`. Keep the secret-free test. Run `cargo test --locked --features standalone --test workspace_backup --test workspace_restore`; expect v2 output or unsupported v3.
- [ ] Export every category and topic state, all owned aliases, accepted relations including archived owners, valid current extractions/links, dormant decisions and ready chapters. Keep transient state and resource URLs out. Validate export before publication. Update versioned counts, test ZIP helpers and the unknown-version fixture to use a genuinely future version.
- [ ] Accept exactly 1, 2 and 3 during inspection. For v1 keep the seed; for v2 retain baseline merge and category conversion from Task 1. For v3 capture trusted seeded resources by `seed_key` in staging, clear only the staged Vault in dependency order, insert the authoritative catalog, map fallback and category names, remap owners, reattach trusted resources and import the archived graph. Reuse the existing pipeline, scan and extraction maps. Reset local counters, verify exact v3 counts and owner relationships, then use the existing snapshot verification and activation sequence. Keep preview read-only.
- [ ] Update `BackupPanel.tsx` export, preview and confirmation text to distinguish all three versions, including archived content in v3 and the lack of Vault history in v1.
- [ ] Run `cargo test --locked --features standalone --test workspace_backup --test workspace_restore`, `npm run types:check` and `npm run check`. Expect zero failures, no changes to the original live database during staged import and no artifacts from failed exports.
- [ ] Commit `feat: export and restore managed Vault workspaces with legacy imports`.
