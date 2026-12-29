# Apply Form Plan — Design

**Date:** 2026-12-29
**Status:** Approved

## Intent

Apply sometimes cannot identify the fields on an application form, stalls until a
human steps in, or fills only one field (the cover letter) and stops. The page is
read as a loose list of DOM controls and the agent then spends its step budget
choosing fields one at a time. Replace that guessing with one complete form
plan: read every field on the current form accurately, ask the AI once to map
every field to an answer, execute the plan in code, verify the result, and
report exactly what was left for the human.

The first iteration is DOM-only. Screenshots, vision models, and specialized
decision models are deferred until this proves insufficient.

## Goals

1. The AI receives an accurate, complete picture of the current form: each
   control's real HTML attributes, accessible label, section, options, required
   state, current value, and visibility.
2. One structured AI call produces a complete field-to-answer plan for the whole
   form, using the existing applicant/CV/cover letter/job context and rules.
3. The server validates the plan and executes it with the existing fill/upload
   primitives, then reads every field back to confirm the value stuck.
4. Virtual DOM re-renders, hidden-but-real controls, ARIA comboboxes, and
   deferred rendering are handled with bounded waits and relocation.
5. A run cannot report `ready` while required fields are visibly empty; the
   agent reports exact unresolved fields instead.
6. Existing agent loop, workflow phases, Resume, submit/consent/password guards,
   and UI stay unchanged.

## Non-Goals

- Screenshot or vision analysis; Jev or another extra model.
- Multi-step wizard redesign (forms are one page after a redirect; the existing
  advance-step capability remains for existing multi-step cases).
- Cross-origin iframes and closed shadow roots.
- Canvas-rendered forms.
- Sending, submitting, or checking consent/EEO fields.
- DB, workflow, or frontend changes.

## Anti-Goals

- Never invent values not present in the applicant/CV/cover letter/job context.
- Never let the planner or executor bypass consent, password, CAPTCHA, login,
  submit, or final-action guards.
- Never report a field as filled when the value was written to a detached node
  or did not persist in the DOM.
- Never wait unbounded for a field or stream; every wait has a deadline.

## Constraints

- No new dependencies; reuse `AiClient::generate` (structured output, existing
  provider protocols), `fill_fields`/`set_text`/`set_select`/`set_checked`,
  `upload`, `resolved_upload_path`, `blocked_reason`, `is_consent_element`,
  `click_verdict`, and the existing `RunState`/tool harness.
- Existing `PageSnapshot`/`Element` JSON stays backward compatible
  (`#[serde(default)]` for new fields; old snapshots still deserialize).
- Open shadow DOM and same-origin iframes are traversed by `snapshot.js`; refs
  resolve to elements in any of those roots through a page-side registry.
- Commands run via `mise exec -- cargo ...`; browser tests are `#[ignore]` and
  require Chrome plus nip.io DNS.
- `fill_form` performs one planning call per invocation; conditional fields that
  appear afterwards are handled by a later snapshot/`fill_form` call from the
  agent.
- All waits bounded: form readiness ~8 seconds, DOM quiet ~1 second, combobox
  options ~2 seconds.

## Approaches Considered

### A — DOM one-shot plan (chosen)

Enrich the DOM snapshot into a real form inventory, make one structured AI call
to map every field, execute and verify in code. Reuses the existing stack,
adds no model or cost beyond one call. Blind spots are controls whose meaning
only exists visually or in inaccessible frames; those are reported unresolved
for now.

### B — Screenshot-first vision

Screenshot the form with numbered ref boxes and let a vision model map fields.
Closest to what a human sees, but needs a second vision-capable model, image
support in the SDK, and per-run cost; does not fix fill mechanics or iframe
access on its own.

### C — Hybrid DOM + vision fallback

Approach A as the spine, vision only for fields the DOM cannot name. Deferred
until A proves insufficient; the `fill_form` boundary makes adding a vision
fallback later straightforward.

## Design

### Flow

The agent still opens the posting, clicks the apply entry, and reaches the form.
After `prepare_document` (CV always; cover letter when asked), it calls the new
`fill_form` tool once with the latest snapshot's generation. Inside that one
bounded call:

1. Wait for the form to render and stabilize (`ApplyBrowser::wait_for_form`).
2. Fresh snapshot → build the form inventory prompt (fields grouped by form and
   section, each with `ref`, compact HTML descriptor, label, nearby text,
   section, group label, name, required, hidden, value, checked, options, plus
   the existing visible page text).
3. One `AiClient::generate::<FormPlan>` call: system = existing apply system
   prompt (applicant/CV/cover letter/job + rules) + prepared document text if
   generated + planner instructions; user = inventory.
4. `validate_plan`: map plan entries onto snapshot controls in snapshot order,
   ignore consent/password controls entirely, canonicalize select values
   against options, reject invalid actions/types, report uncovered controls and
   skipped fields as `unresolved` (each with ref, label, reason).
5. `execute_plan`: for each write, confirm the ref is connected; if the node
   was replaced, re-snapshot and relocate by identity/order; write through the
   existing primitives; wait for DOM quiet; read back (relocating again if the
   node was replaced by the write); retry once; report failures as unresolved.
   Uploads use the existing `resolved_upload_path`; a missing document becomes
   unresolved "Prepare the document first.".
6. Return `{ ok, filled, unresolved, snapshot }` with a fresh snapshot and
   generation for the agent's next action.

The agent reviews unresolved fields, fills any leftovers with existing
`fill_fields`/`upload` where sensible, advances only when needed, and stops
before the final submit. `prepare_document` starts storing prepared texts in
`RunState` so the planner sees a cover letter generated during the run.

### Snapshot / inventory

- `snapshot.js` recursively traverses the document, open shadow roots, and
  same-origin iframe documents. Each candidate gets `data-apply-ref` and an
  entry in `window.__applyRefs` (rebuilt per snapshot); `window.__applyResolve`
  returns the element only when `isConnected`.
- New `Element` fields (serde default): `html` (compact descriptor such as
  `<input type="email" name="email" autocomplete="email" required>`), `section`
  (nearest heading within the form), `dom_id`, `hidden`, `form_index`.
- Visibility: visible controls plus hidden-but-rendered controls (opacity 0,
  clipped, 1px, offscreen) marked `hidden: true`; controls in `display:none` /
  hidden subtrees are excluded, except file inputs which stay usable while
  hidden. Non-native `role=combobox`/`select` controls report their visible
  current value.
- Labels keep existing resolution plus section heading; options stay native
  select option texts (ARIA combobox options are read after opening).
- Size respects existing bounds: label 160 chars, descriptor 240 chars, page
  text 12,000 chars.

### Waits and virtual DOM resilience

- `wait_for_form(max_wait)`: polls snapshots until blocked (password/CAPTCHA),
  or `has_form` with fields and a stable signature across consecutive polls;
  returns the last snapshot at the deadline.
- `wait_until_quiet(idle, max_wait)`: snapshot installs a childList MutationObserver
  (`window.__applySeq`) on every traversed root; this waits for the sequence to
  stay unchanged for `idle`. Used after each write to let React/VDOM settle.
- Action scripts resolve refs through `window.__applyResolve` (not
  `document.querySelector`), use the element's owner-document realm prototypes
  and events, and refuse disconnected nodes. `upload` resolves the file input
  to a CDP `objectId` via `Runtime.evaluate`, so shadow/iframe inputs work.
- `relocate_reference(original, fresh, ref)`: matches by form index, kind, tag,
  name, dom id, label, group label, and section, using occurrence order among
  identical keys. Used when a ref is disconnected after re-render.
- `choose_option(ref, value)`: for non-native comboboxes, clicks to open, polls
  visible `role=option` labels (bounded ~2s), picks an exact normalized match,
  clicks it, and lets verification read the visible text back. No match is
  unresolved, never silently skipped.

### Guard against partial runs

- `fill_form` counts only writes that read back correctly.
- `form::required_gaps(snapshot)` lists empty visible required controls,
  excluding consent/EEO/password controls and file inputs, grouping radios.
- The snapshot, click, and fill_form tools store the latest gaps in `RunState`.
  `done(ready)` is refused while gaps remain and names them; the agent fills
  leftovers or calls `done(needs_human)` naming the exact fields.
- Individual `fill_fields`/`click`/`upload` stay available for leftovers and
  unusual controls; all existing guards are untouched.

### Files

- `src/services/application/snapshot.js` — traversal, registry, descriptors,
  sections, hidden flag, form index, mutation observer, option helpers.
- `src/services/application/browser.rs` — new `Element` fields, ref resolution,
  owner-realm action scripts, upload by objectId, `wait_for_form`,
  `wait_until_quiet`, `element_is_connected`, `read_field`, `choose_option`.
- `src/services/application/form.rs` (new) — inventory prompt, `FormPlan` types,
  `plan_form`, `validate_plan`, `relocate_reference`, `execute_plan`,
  `required_gaps`.
- `src/services/application/prompts/plan.md` (new) — planner instructions.
- `src/services/application/tools.rs` — `fill_form` tool + `RunState` fields
  (AI handle, system prompt, prepared texts, required gaps), prepare_document
  stores text, snapshot/click update gaps, done guard.
- `src/services/application/mod.rs` — register `form`, seed `RunState` in
  `run_phase`.
- `src/services/ai.rs` — derive `Clone` for `AiClient` so `RunState` can hold it.
- `src/services/application/prompts/apply.md` — flow/tool/outcome updates.
- `tests/application.rs` (and `Element` literal default fields in
  `tests/apply_runs.rs`) — unit, browser-local, and fake-provider tests.

## Testing

- Local browser pages (`LocalFixture`, ignored Chrome tests): shadow DOM and
  same-origin iframe refs and upload, detached-node refusal, descriptor and
  hidden controls, deferred render wait, quiet wait, VDOM re-render relocation
  and verification failure, ARIA combobox selection, end-to-end `fill_form`
  tool with a fake provider.
- Pure tests: plan validation (coverage, consent/password exclusion, select
  canonicalization, invalid actions), inventory contents, relocation, required
  gaps, done guard, prompt contents, prepared-document state.
- Fake-provider test (`tests/support/ai_http.rs`): one planner request carries
  the inventory and plan instructions, parses the structured plan.

## Out of Scope / Follow-ups

- Vision/screenshot fallback and specialized models if approach A still fails
  on real sites.
- Cross-origin iframe traversal via CDP execution contexts.
- Closed shadow roots.
