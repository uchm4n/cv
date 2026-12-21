# Knowledge Vault: catalog management, contextual matching and chapter authoring

2026-12-21 · Design approved in conversation · Implementation pending

Implementation order: [1. Storage and workspace compatibility](../plans/2026-12-21-knowledge-vault-management-01-storage.md) · [2. Catalog and matching](../plans/2026-12-21-knowledge-vault-management-02-catalog.md) · [3. Authoring and reader](../plans/2026-12-21-knowledge-vault-management-03-handbook.md)

## Purpose

An administrator should be able to add a skill today, find where employers actually asked for it, and write a handbook that remains useful after the jobs disappear. The existing Vault already collects evidence, reviews suggestions and generates lessons. This change gives the administrator control of the catalog and the saved lessons while protecting that work across upgrades.

For example, create a **Data and AI** category and an **Artificial Intelligence** subject with alias **AI**. Choose whether to search older evaluations. Open a job's exact words from the subject overview, write “Vector embeddings” without a provider, and jump to its worked example from the chapter menu. Moving the subject to another category must leave the chapter, employer counts and review decisions intact.

## Global constraints

- Use stock SQLite, Rust 1.99 (edition 2024), laravel-rust 0.4.0, Inertia v3, React, TypeScript and Tailwind v4. Keep PostgreSQL behavior unchanged.
- Work on `feat/knowledge-vault-management` in the existing checkout. No additional worktree, push or release.
- Keep the Vault private to workspace administrators. Preserve standalone owner, session, origin and lock checks.
- Preserve existing data through forward migrations. Use disposable databases and fake providers in tests.
- Preserve the CV evaluation contract, scores and application decisions. Only saved job text can substantiate a match.
- Only explicit evaluations and requested generation may call AI. Historical indexing never fetches, calls AI or rescores.
- Keep one subject per identity, one link per subject and pipeline, and one lesson per subject and normalized objective.

All administrators of one workspace share the catalog, handbook and decisions. Changes to the public CV, job fetching, scheduling, the scoring prompt, learning-path editing, resource URL editing and a separate outline designer are outside this project. No new search service, external index, editor dependency or AI provider is needed.

## Approaches and decisions

| Decision | Options considered | Selected behavior and reason |
| --- | --- | --- |
| Catalog changes | Future scans only, automatic history refresh, explicit refresh | **Optional local reindex.** The administrator controls the cost and timing while retaining access to history. |
| Titles | Combine with demand, hide, or show separately | **Separate title-only list.** A job title can be useful even when it asserts no qualification. |
| New and ambiguous terms | Automatic rules alone or optional overrides | **Automatic with advanced controls.** Admins can address technologies with ambiguous spellings without changing code. |
| Chapters | Generated only or full authoring | **Full manual and generated authoring.** Existing generated work remains editable with its source attribution. |
| Navigation | A: expandable chapters with section links; B: grouped lists with sections for the active chapter | **A.** Direct section access justified the 47px difference in reader width in the desktop preview. |
| Removal | Confirmed immediate deletion or recoverable archive | **Archive first** for subjects and lessons. A second, explicit operation permanently removes them. Reassign category contents before deletion. |
| Upgrades | Keep every old column or convert the schema in place | **Schema changes are allowed; preserve existing data.** The upgrade must work on an already populated installation. |

The implementation choices below specify defaults and conflict behavior for review. The visual measurements come from the interactive mockup. Verify them in the application before release.

## 1. Vault Settings

Keep the existing admin entry, subject search, All subjects, Suggestions and collapsible categories. Place **Vault Settings** at the bottom of the subject navigation. It opens four sections:

| Section | Administrator actions |
| --- | --- |
| Categories | List including empty categories, create, rename, select fallback, delete with reassignment |
| Subjects | Find by name or alias, create, edit, move, configure matching, reclaim a dismissed suggestion, archive, reindex |
| Chapters | Find by subject or title, write, request generation, edit, move, archive |
| Archive | Inspect impact, restore or permanently delete subjects and individual lessons |

Use the existing admin UI, keyboard-operable forms and inline field errors. Retain entered values on invalid or stale submissions. Disable duplicate submission while saving. Settings must include subjects with zero demand and use bounded lists; loading a list must never serialize every lesson body or job description.

### Categories

Seed **Languages**, **Frameworks and runtimes**, **Databases**, **Infrastructure**, **Engineering practices**, **Professional skills** and **Other** once. A category has a stable ID, unique normalized name and optional original built-in label. One category is the fallback, initially Other. Renaming it keeps its role. Choose another existing fallback before deleting it.

An empty category can be removed with confirmation. For a nonempty category, show the affected count and require another existing destination. Move every member, including pending, dismissed and archived subjects, and delete the category in one transaction. Reject a missing, stale or self destination. Never delete subjects as a side effect of this operation.

Built-in defaults and provider category hints refer to the original label. Resolve that label to its current category, then use the fallback if the original was removed or the hint is unknown. Treat a provider's `Other` as an unspecified hint because the observation validator maps unknown labels to `Other`. Reusing a deleted label for a custom category does not grant it the original role. For example, the existing PHP default follows a renamed Languages category. Never overwrite an administrator's saved category on rescan or restore. Allow any current category when accepting suggestions. Keep the existing category picker and filters working.

### Subjects and aliases

One accepted subject has a stable ID, a display name, a category and one required canonical spelling. Show the canonical spelling once. Additional aliases are editable. Keep the old name as an alias on rename by default; allow opting out. A case-only rename updates the displayed spelling. Preserve IDs, evidence, decisions, paths, reviewed resources and chapters.

Use the existing `key()` normalization (NFC, collapsed whitespace, lowercase, NFC). Limit new category names to 1–64 Unicode characters and new subject names and spellings to 1–96, after trimming. Reject empty, duplicate, unusable or conflicting spellings with a field error. Keep one global alias owner across accepted, pending, dismissed and archived subjects, including in case-sensitive mode. Enforce uniqueness in the database. Do not silently transfer a spelling.

For a conflict, identify the owner and link to edit, review or restore as applicable. A dismissed suggestion can be explicitly reclaimed in place as an accepted subject or merged into an active subject as an alias. Dismissal previously deleted its links. Explain that fresh matching or an optional reindex can recover supporting text still present in saved jobs. A pending suggestion continues through the existing review flow.

## 2. Matching and evidence

### Matching settings

The normal form only needs name, category and aliases. Under **Advanced matching**:

| Control | Behavior |
| --- | --- |
| Recognize versions | Capture a separate numeric suffix such as `Spring Boot 3.2`, or an attached version on a single token such as `C++17`. With it off, plain `Spring Boot` can still match before a number, without reporting a version. Never split a literal longer name first. |
| Case-sensitive matching | Compare the actual job spelling with the configured spelling, preserving case after NFC and horizontal whitespace normalization. Apply to each alias separately. Search and collision detection stay case-insensitive. |
| Require contextual review | Route a potential positive description match to review before it counts, even when a provider suggests an intent. Preserve clear exclusions, ordinary incidental mentions and the separate title rule. An administrator's decision resolves the job/subject pair. |

Implementation defaults: new manually created subjects start with all three controls off. An explicit demand cue still counts under normal automatic matching. Migrate the current version behavior of Languages, Frameworks and runtimes, Databases and Infrastructure and the current implicit responsibility rule for Professional skills. For new suggestions derive those initial rules from the classified source, before any move. Preserve the built-in technical-sense rules for Go, Rust, C and R through stable identity. Editing a folder or moving a subject never retunes these rules.

Use the same catalog and classifier for direct evaluations, scheduled evaluations, rescans, cached observations, local hints and history. Match the longest valid complete phrase, preserving technical punctuation, Unicode source offsets, field, heading, version and alternative group. A rejected spelling cannot reappear via an observation or shorter substring. Never send the full catalog to a provider. Preserve the existing cap of five distinct passages per link and retain decisive evidence.

Use the saved title and full description, including text beyond the scorer's prompt limit. Require an exact supporting quotation. Keep required, alternative, preferred and responsibility counts distinct. Contradictions or unresolved sense go to Suggestions with no vote. An excluded, historical, benefits-only or incidental mention supplies no demand. Do not propagate demand across learning paths.

| Saved text, with the example subject configured | Expected result |
| --- | --- |
| `AI and Artificial Intelligence required.` | One required posting, exact supporting text |
| `Required: AI or Python` | One alternative vote for each with the same choice group |
| `AI is a plus.` / `You will build AI tools.` | Preferred / responsibility |
| `No AI experience required.` / `Benefits: AI training budget` | Zero demand |
| `Jira`, `paid leave`, `email`, `OpenAI`, `AIOps` | No match on the alias `AI` alone |
| `ai required.` with case-sensitive `AI` | No match, including with a cached hint |
| `Spring Boot 3.2 required.` with version recognition and review enabled | Review with version 3.2 and quote; zero votes until resolved |
| `We launch in spring.` / `go the extra mile` | Zero demand |
| Title `AI Engineer`, description `Build internal tools.` | One title-only result; zero demand |

### Title-only matches

On the subject overview show **Title-only matches** separately, with employer, original title, evaluation date and the existing job detail action. Use current evaluated links for accepted active subjects. Require a title mention and no description passage for this subject. Exclude disputed or excluded links. A job with description demand appears once in the demand list. A neutral description occurrence disqualifies the job from the title-only list as well.

Reuse company and role filtering and preserve search/category/scope navigation. Use an independent page of 25 rows, newest evaluation first with a deterministic pipeline ID tie-breaker. Keep demand totals, company counts, sidebar counters, rankings and infinite-scroll pagination unchanged. A subject with only title matches remains reachable through All subjects.

### Optional local reindex

Keep **Index saved jobs** for missing or outdated extractions. A separate **Reindex saved jobs** action in Settings explains that it revisits all eligible saved evaluations against the current catalog, including already indexed jobs. A catalog save alone never launches it. Offer it after a subject or alias change and after reclaim or restore.

Use the current evaluated pipeline and scan, including valid low-scoring evaluations. Exclude fetched, failed, skipped, deleted and superseded work. Process at most 100 pipelines per request in ascending ID order. Capture an upper ID at start. Keep one resumable run per workspace; show progress, allow pause by stopping requests, resume after reload, and report failure with retry. No worker needs to remain running.

Use saved text, grounded cached observations when available and existing requirement names as local hints where appropriate. A completed empty observation list is valid. Revalidate quotes, ignore CV-side evidence, and never repair history by fetching. Keep the scoring cache contract independent of catalog edits.

Commit each job's replacement and progress atomically. Recheck the current scan, text, catalog revision and run cursor. A stale request cannot overwrite newer work or advance the cursor. On an administrative catalog change, offer restart against the new revision. A malformed payload leaves the old links and retry position intact. Repeated runs converge on identical logical results.

**Decision lifetime:** a manual decision follows the subject ID and the same saved title and description. A newly added alias on the same job does not revoke an exclusion. Read current decisions at publication. If an alias removal eliminates a match, retain the decision with its original evidence outside live counts, reusable if the same subject matches again. Title-only evidence never earns a vote. Changed source text invalidates previous decisions. Preserve archived links for unchanged jobs through extraction replacement; job changes and deletions may invalidate them.

## 3. Reading a handbook

```text
Admin        Subjects             Main reader                Chapters
Dashboard    ▾ Data and AI        Vector embeddings           ▸ AI fundamentals
Scans          AI                 Explanation                 ▾ Vector embeddings
Vault          Machine Learning   Worked example                  Explanation
CV Editor    ▸ Languages          Exercise                        Worked example
             ▸ Infrastructure     ▸ Solution                      Exercise
             Vault Settings                                       Solution
                                                             ▸ Semantic search
```

Preserve the global admin layout, colors, typography, light and dark themes, search, filters and collapsible subject navigation. Remove the centered 46rem content cap and reduce gaps inside the Vault. Keep useful width for code and examples. The approved A preview at 1920px had approximately 1,142px of reading space with all menus visible, versus 736px previously. Use that as a target. At 1366px and 1440px protect the previous reading width by shrinking or folding menus. At 1280px and on phones the chapter menu can open on demand. No page-wide horizontal scrolling.

Show an independently scrollable right-hand **Chapters** menu only when the subject has a readable, active, saved lesson. Include Subject overview, then outline lessons in outline order and other saved lessons in stable creation order. No duplicate chapter block in the left sidebar. Truncate long titles visually and expose the full title to assistive technology and keyboard users.

Separate the chapter link from its disclosure button. Multiple chapters can expand independently. Open the active chapter and highlight the visible section. Link directly to **Explanation**, **Worked example**, **Exercise** and **Solution**, including in another chapter. Deep-linking to a solution reveals it; other visits leave it collapsed initially. Preserve filters, browser history, active focus, previous/next navigation, outline generation and retries. Loading a page, opening an unwritten objective or following a link never calls the provider.

## 4. Writing and moving chapters

Use one editor from Settings and the subject page. Provide **Write chapter** without provider credentials and retain explicit **Generate chapter** and outline generation when configured. Edit any active ready lesson, including generated lessons. A lesson contains:

- Title and initial learning objective, each 1–160 Unicode characters. A new standalone lesson defaults its objective to the initial title. An outline entry supplies its own objective.
- Explanation, 1–3 worked examples each with explanation and optional code, exercise and solution. Use the existing handbook validator: required prose is nonblank, each prose or supplied code field is at most 8,000 Unicode characters. Preserve code indentation and line breaks.
- A visible source label: **Manually authored**, **AI-generated** or **AI-generated with manual edits**. Keep the original model and generation date on generated work. A title or content change marks generated work edited. A pure move does not change authorship.

Render untrusted content as escaped text and code. Keep reviewed external resources under application control. The server owns authorship, timestamps, attempt state and identity. Renaming a lesson changes its display title only. The original objective key still links it to the outline and prevents duplicate generation.

Move a lesson atomically to an active accepted subject, preserving its ID, content, attribution and objective. Link it to the destination's matching outline objective if present, otherwise list it as standalone. The old objective becomes available again. Redirect to the new subject and chapter; a mismatched topic/chapter URL cannot expose another subject's content.

| Existing destination for this objective | Behavior |
| --- | --- |
| Ready | Generation reopens it. Manual creation or move reports a conflict. Editing requires the current revision. |
| Archived | Offer restore; never overwrite or regenerate. |
| Live pending attempt | Reject competing writers. Preserve the current 240-second claim window. |
| Failed or expired attempt | Allow manual creation or move to take over atomically. Invalidate late provider responses. |

Preserve explicit retry for failed generation and invalid generated content. Stale edits report a conflict with a reload path, retaining the unsaved form. Never hold a write transaction across a provider call.

## 5. Archive, restore and permanent deletion

Archive accepted subjects and ready lessons independently. Archiving a subject hides it from navigation, search, paths, metrics, review, generation and new matching. Keep its aliases reserved to suppress rediscovery. Preserve its relationships, resources, current evidence and chapters. Block archival while a live generation claim exists; invalidate expired claims before archival.

Archiving an individual lesson frees its reading space but reserves its objective. Restore the parent first. Restoring a subject reveals lessons that were previously active and leaves separately archived lessons hidden. An archived subject's inaccessible chapters cannot be edited or moved through direct URLs.

Permanent deletion is available only from Archive. Show the target name and counts of affected aliases, links, resources, relations, outlines and lessons, including separately archived children. Require explicit confirmation and recheck the target, revision and impact inside the transaction. Reject stale confirmation. Purge only owned records and incident relations. Never delete related subjects, job history, scores or shared extractions. A released spelling may later reappear as a suggestion.

## 6. Storage and portability

Implementation choices:

- Add a forward SQLite migration after the category correction. Preserve primary keys, all three review statuses, user category choices, exact aliases, resources, relations, evidence, decisions, timestamps, chapter contents and generation claims. Never reseed an existing workspace. Use native in-place alterations where rebuilding a parent could cascade deletes. Abort on an unmapped or ambiguous relationship.
- Give categories stable IDs. Keep built-in identities independent of editable names. Store matching flags and archive state separately from review status, and lesson titles and authorship separately from generation state. Use revisions for stale writes. Database constraints remain the final guard against duplicate aliases and objectives.
- Register the migration in the standalone embedded list. Keep its verified pre-upgrade snapshot and recovery behavior. Test the actual migration on populated old tables, then start the upgraded database again.
- Export `cv.workspace` **v3** with the complete category and subject catalog, fallback, matching options, aliases, built-in identities, archive state, paths, valid current evidence, decisions and ready lessons/outlines including manual content and edits. Omit transient claims, reindex progress and secrets. Restore vetted resources from the shipped catalog using stable identity.
- Import v1 with fresh defaults and no Vault history. Import v2 with its previous validation and seed-merge behavior, preserving manual category choices, applying migration defaults and treating valid lessons as generated. A v3 catalog is authoritative in the staged database: omitted seeds and removed aliases stay removed. Never match renamed built-ins by display name. Remap IDs and validate the complete graph, counts, quotes, content and attribution before activation. Leave the destination owner, credentials and live workspace protected on failure.

## 7. Acceptance and release

1. Upgrade and reopen a populated database with unchanged logical data and no foreign-key errors. Restore genuine v1/v2 fixtures and round-trip a modified v3 workspace. Reject corrupt input without touching the live installation.
2. Exercise every management operation as an administrator and deny unauthenticated, non-admin, disabled and locked access. Exercise stale saves, alias collisions, overlapping generation, rollback and restore conflicts.
3. Preserve all 37 hand-labelled cases in `tests/fixtures/knowledge/jobs.json`: 33 positive cases, 103 expected tuples, zero false positives, false negatives, wrong intents, duplicates or unsupported quotations. Add independent cases for dynamic subjects, punctuation, casing, versions, ambiguity, negation and exact quotes across direct, scheduled, repeated and historical processing.
4. Verify 100-item batches, interruption, retry, concurrent changes and idempotence with zero additional provider or fetch requests. Verify title-only pagination separately. Keep the index query count independent of posting count, the three-row demand preview, 25-row partial loads and the 10,000-posting check.
5. In a disposable workspace, complete the example journey with and without a provider. Verify both themes, keyboard navigation, focus, deep links, narrow screens, long titles and code overflow. Record real viewport measurements.
6. Run formatting, strict Clippy, standard and standalone Rust suites, frontend tests, lint, type checks, production frontend and standalone builds. Record baseline and final results, skipped optional environments and any regressions. A passing mockup cannot replace these checks.

The builder can choose exact CSS breakpoints, internal helper names beyond the plan interfaces and validation copy. Changes that would discard existing data or alter the agreed behavior require review.
