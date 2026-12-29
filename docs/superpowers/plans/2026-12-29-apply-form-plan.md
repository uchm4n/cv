# Apply Form Plan Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace field-by-field AI guessing in Apply with one complete DOM form inventory, one structured AI planning call for every field, deterministic fill/verify in code, and a hard guard against reporting `ready` with empty required fields.

**Architecture:** `snapshot.js` gains recursive traversal (open shadow DOM + same-origin frames), a connected-node ref registry, richer control descriptors, and a MutationObserver quiet signal. A new `form.rs` builds the planner prompt, validates the structured `FormPlan`, relocates refs across VDOM re-renders, and executes writes through the existing `ApplyBrowser` primitives while verifying read-back. A new `fill_form` tool wires planning + execution into the existing agent loop and `RunState`; the `done` tool refuses `ready` while `run_state.required_gaps` is non-empty.

**Tech Stack:** Rust, Laravel for Rust workflow tools, `aisdk` structured generation (`AiClient::generate`), `chromiumoxide` CDP, vanilla JS page scripts, `schemars`.

**Spec:** `docs/superpowers/specs/2026-12-29-apply-form-plan-design.md`

## Global Constraints

- No new dependencies, no vision/screenshot/Jev integration, no DB/workflow/frontend changes.
- Never write consent/legal/EEO/password controls; never submit the application; final-submit guards stay intact.
- Existing `PageSnapshot`/`Element` JSON stays backward compatible: every new serde field uses `#[serde(default)]`.
- Scope of traversal: document, open shadow roots, same-origin iframe documents. Cross-origin iframes and closed shadow roots are excluded.
- Every wait is bounded: form readiness at most ~8s, DOM quiet at most ~1s, combobox options at most ~2s.
- Open shadow DOM and same-origin frames are accessed from the top-frame JS via `ownerDocument`/`defaultView`; action scripts never rely on top-document `querySelector` for refs.
- Commands run from repo root via `mise exec -- cargo ...`. Browser tests are `#[ignore = "requires Chrome ..."]` and run with `-- --ignored --exact`.

## Review Focus

- A page renders its form after initial load (deferred/SPA render): `fill_form` must wait for and snapshot the rendered fields, not plan an empty page (Task 3).
- React/VDOM replaces a field node between or during writes: a write to a detached node must not count as filled; the field is relocated and verified on the new node, otherwise reported unresolved (Tasks 1 and 5).
- Visually hidden real controls (opacity-0/clipped checkbox, native select, file input) are offered to the planner with `hidden: true`, while controls inside `display:none`/inactive sections are excluded (Task 2).
- The planner returns a missing ref, an unknown ref, an option not in the select list, or tries to fill a consent/password control: validation must never write guarded controls, must canonicalize matching options, and must report uncovered/invalid fields (Task 4).
- A required visible field stays empty (e.g. salary or work authorization) or a custom combobox option does not exist: the run must end as `needs_human` naming it rather than `ready`, and unmatched combobox choices must be unresolved (Tasks 6 and 7).

---

### Task 1: Universal ref resolution, connected-node actions, shadow/frame upload

**Files:**
- Modify: `src/services/application/snapshot.js`
- Modify: `src/services/application/browser.rs`
- Test: `tests/application.rs`

**Interfaces:**
- Produces in page JS after any snapshot:
  - `window.__applyRefs: Map<number, Element>`
  - `window.__applyResolve(ref: number): Element | null` — looks up the current map entry and returns it only when `isConnected`.
- `ApplyBrowser::snapshot(&mut self) -> Result<PageSnapshot, ApplyError>` unchanged signature; elements in open shadow roots and same-origin iframe documents now receive refs.
- `ApplyBrowser::fill_fields`, `click`, `upload` unchanged signatures; they resolve refs through `window.__applyResolve`, reject disconnected nodes, and `upload` works for refs outside the main document.

- [ ] **Step 1: Write the failing browser tests in `tests/application.rs`**

Add a helper next to `LocalFixture` (after its `impl` block):

```rust
async fn eval_in_apply_page(
    browser: &app::services::application::browser::ApplyBrowser,
    settings: &app::services::browser::BrowserSettings,
    script: &str,
) -> serde_json::Value {
    let handle = app::services::browser::BrowserHandle::open(settings).await.unwrap();
    let target = browser.target_id();
    let page = handle
        .pages()
        .await
        .unwrap()
        .into_iter()
        .find(|page| page.target_id().as_ref() == target.as_str())
        .expect("apply page");
    page.evaluate_expression(script)
        .await
        .unwrap()
        .into_value()
        .unwrap()
}
```

Add these tests:

```rust
#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn refs_resolve_inside_shadow_roots_and_same_origin_frames(_app: Application) {
    use std::time::Duration;
    use app::services::application::browser::{ApplyBrowser, FieldValue};

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <div id="host"></div>
        <iframe id="frame" srcdoc="<form><input name='frame_email' aria-label='Email'></form>"></iframe>
        <input name="main_name" aria-label="Full name">
    </form><script>
        document.getElementById('host').attachShadow({mode:'open'}).innerHTML =
            '<input name="shadow_name" aria-label="Shadow name">';
    </script></body></html>"#;

    let fixture = LocalFixture::start("refs-roots", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let mut snapshot = browser.snapshot().await.unwrap();
    for _ in 0..20 {
        if snapshot.elements.iter().any(|e| e.name.as_deref() == Some("frame_email")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        snapshot = browser.snapshot().await.unwrap();
    }

    let by_name = |name: &str| {
        snapshot
            .elements
            .iter()
            .find(|element| element.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing {name} field: {snapshot:?}"))
            .reference
    };
    let fields = [
        FieldValue { reference: by_name("main_name"), value: Some("Main".into()), checked: None },
        FieldValue { reference: by_name("shadow_name"), value: Some("Shadow".into()), checked: None },
        FieldValue { reference: by_name("frame_email"), value: Some("frame@example.com".into()), checked: None },
    ];
    let report = browser.fill_fields(&fields).await.unwrap();
    assert_eq!(report.filled, 3, "all roots fill: {:?}", report.errors);
    assert!(report.errors.is_empty());

    assert_eq!(
        eval_in_apply_page(&browser, &fixture.settings, "document.getElementById('host').shadowRoot.querySelector('input').value").await,
        "Shadow"
    );
    assert_eq!(
        eval_in_apply_page(&browser, &fixture.settings, "document.getElementById('frame').contentDocument.querySelector('input').value").await,
        "frame@example.com"
    );
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn a_replaced_virtual_dom_node_is_not_reported_as_filled(_app: Application) {
    use app::services::application::browser::{ApplyBrowser, FieldValue};

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <input id="first" name="first_name" aria-label="First name">
    </form></body></html>"#;

    let fixture = LocalFixture::start("refs-detached", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let field = snapshot.elements.iter().find(|e| e.name.as_deref() == Some("first_name")).unwrap();
    let reference = field.reference;

    eval_in_apply_page(
        &browser,
        &fixture.settings,
        "document.getElementById('first').replaceWith(document.getElementById('first').cloneNode())",
    )
    .await;

    let report = browser
        .fill_fields(&[FieldValue { reference, value: Some("Ana".into()), checked: None }])
        .await
        .unwrap();
    assert_eq!(report.filled, 0, "a detached node is never filled");
    assert!(!report.errors.is_empty());
    assert_eq!(
        eval_in_apply_page(&browser, &fixture.settings, "document.querySelector('[name=first_name]').value").await,
        ""
    );
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn upload_sets_a_file_inside_a_shadow_root(_app: Application) {
    use app::services::application::browser::ApplyBrowser;

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <div id="host"></div>
    </form><script>
        document.getElementById('host').attachShadow({mode:'open'}).innerHTML =
            '<input type="file" name="resume" aria-label="Resume">';
    </script></body></html>"#;

    let fixture = LocalFixture::start("upload-shadow", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let file = snapshot.elements.iter().find(|e| e.kind == "file").expect("file input");

    let path = std::env::temp_dir().join(format!("cv-rust-apply-shadow-{}.pdf", std::process::id()));
    std::fs::write(&path, b"%PDF-1.4\n%%EOF\n").unwrap();
    browser.upload(file.reference, &path).await.unwrap();
    assert_eq!(
        eval_in_apply_page(
            &browser,
            &fixture.settings,
            "document.getElementById('host').shadowRoot.querySelector('input[type=file]').files.length"
        )
        .await,
        1
    );
    let _ = std::fs::remove_file(path);
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `mise exec -- cargo test --locked --test application refs_resolve_inside_shadow_roots_and_same_origin_frames -- --ignored --exact`
Expected: FAIL — shadow/iframe fields are absent from the snapshot.
Run: `mise exec -- cargo test --locked --test application a_replaced_virtual_dom_node_is_not_reported_as_filled -- --ignored --exact`
Expected: FAIL — `report.filled` is 1 because the detached node is still written.

- [ ] **Step 3: Implement traversal, registry, and owner-realm action lookup**

In `snapshot.js`:
- Walk roots recursively: `document`, then for each element with an open `shadowRoot` walk it, and for each `iframe`/`frame` element try `contentDocument` (catch access errors). Rebuild `window.__applyRefs = new Map()` each snapshot.
- Collect candidates in traversal order via the same `SELECTOR`, skip disabled; `data-apply-ref` stays assigned on each element (in its own document).
- Set `window.__applyResolve = (ref) => { const el = window.__applyRefs.get(ref); return el && el.isConnected ? el : null; }` before returning.

In `browser.rs`:
- Add a private JS snippet helper `const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'))` inline in the action scripts (`click` fallback, `set_text`, `set_select`, `set_checked`, and the `is_file` check used by `upload`). Every script returns false/error when resolve returns null.
- In `set_text`, use `const win = el.ownerDocument.defaultView;`, `win.HTMLTextAreaElement.prototype` / `win.HTMLInputElement.prototype`, and `new win.Event('input', { bubbles: true })` / `'change'`; in `set_select` use `el.ownerDocument.defaultView` realm events; in `set_checked` call `el.click()` via resolve.
- In `upload`, replace `page.find_element(selector)`/`backend_node_id` with:
  1. Verify the element exists, is connected, and is `HTMLInputElement` with `type === 'file'` via resolve.
  2. Call `page.execute(EvaluateParams::builder().expression(format!("window.__applyResolve({reference})")).return_by_value(false).build()?)` using `chromiumoxide::cdp::js_protocol::runtime::EvaluateParams`.
  3. Read `object_id` from the returned remote object and build `SetFileInputFilesParams::builder().file(absolute).object_id(object_id).build()?`, then `self.page.execute(params).await`.
  Error with the existing messages when missing/not a file.

- [ ] **Step 4: Run tests to verify they pass**

Run the three commands from Step 2. Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/services/application/snapshot.js src/services/application/browser.rs tests/application.rs
git commit -m "feat: resolve apply refs across shadow DOM, frames, and re-renders"
```

---

### Task 2: Rich form descriptors, sections, hidden controls, and form grouping

**Files:**
- Modify: `src/services/application/snapshot.js`
- Modify: `src/services/application/browser.rs`
- Test: `tests/application.rs`
- Test: `tests/apply_runs.rs`

**Interfaces:**
- `Element` gains, with `#[serde(default)]`:
  - `pub html: String`
  - `pub section: Option<String>`
  - `pub dom_id: Option<String>`
  - `pub hidden: bool`
  - `pub form_index: u32`
- `snapshot.js` returns matching JSON keys: `html`, `section`, `dom_id`, `hidden`, `form_index`.

- [ ] **Step 1: Write the failing tests and update existing literals**

Update `el()` in `tests/application.rs` and the `Element { ... }` literal in `tests/apply_runs.rs` to include `html: String::new(), section: None, dom_id: None, hidden: false, form_index: 0`.

Extend `old_snapshots_deserialize_with_empty_context` to assert the new fields default empty (`html == ""`, `section.is_none()`, `dom_id.is_none()`, `!hidden`, `form_index == 0`).

Add a browser test:

```rust
#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn snapshot_describes_form_controls_for_planning(_app: Application) {
    use app::services::application::browser::ApplyBrowser;

    const PAGE: &str = r#"<!doctype html><html><body><form id="application">
        <h2>Contact details</h2>
        <fieldset><legend>Identity</legend>
            <label>First name <input id="first_name" name="first_name" autocomplete="given-name" placeholder="First name" required></label>
        </fieldset>
        <div><input type="checkbox" id="news" name="news" style="position:absolute;opacity:0;width:1px;height:1px"><label for="news">Send me updates</label></div>
        <div role="combobox" aria-label="Country" aria-expanded="false">Ukraine</div>
        <select name="country" required><option value="">Choose</option><option value="UA">Ukraine</option></select>
        <div style="display:none"><input name="hidden_subtree" aria-label="Hidden"></div>
        <button type="button">Next</button>
    </form></body></html>"#;

    let fixture = LocalFixture::start("snapshot-describe", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();

    let first = snapshot.elements.iter().find(|e| e.name.as_deref() == Some("first_name")).unwrap();
    assert!(first.html.starts_with("<input"), "descriptor: {}", first.html);
    assert!(first.html.contains("name=\"first_name\""));
    assert!(first.html.contains("autocomplete=\"given-name\""));
    assert!(first.html.contains("required"));
    assert_eq!(first.section.as_deref(), Some("Contact details"));
    assert_eq!(first.group_label.as_deref(), Some("Identity"));
    assert_eq!(first.dom_id.as_deref(), Some("first_name"));
    assert!(!first.hidden);
    assert_ne!(first.form_index, 0);

    let news = snapshot.elements.iter().find(|e| e.name.as_deref() == Some("news")).unwrap();
    assert!(news.hidden, "opacity-0 control is reported hidden, not dropped");
    assert_eq!(news.kind, "checkbox");
    assert!(news.label.contains("Send me updates"));
    assert_eq!(news.dom_id.as_deref(), Some("news"));
    assert_eq!(news.form_index, first.form_index);

    let combo = snapshot.elements.iter().find(|e| e.kind == "select" && e.tag != "select").unwrap();
    assert_eq!(combo.label, "Country");
    assert_eq!(combo.value.as_deref(), Some("Ukraine"));

    let country = snapshot.elements.iter().find(|e| e.name.as_deref() == Some("country")).unwrap();
    assert!(country.html.contains("<select"));
    assert!(country.html.contains("name=\"country\""));
    assert!(country.html.contains("required"));
    assert_eq!(country.options, vec!["Choose", "Ukraine"]);

    assert!(
        snapshot.elements.iter().all(|e| e.name.as_deref() != Some("hidden_subtree")),
        "controls in a display:none subtree are excluded"
    );
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `mise exec -- cargo test --locked --test application snapshot_describes_form_controls_for_planning -- --ignored --exact`
Expected: FAIL — compile error for missing `Element` fields, then missing snapshot values.

- [ ] **Step 3: Implement snapshot annotations**

In `snapshot.js`:
- `rendered(el)`: walk ancestors (crossing `getRootNode().host`) in the element's own window; false when any ancestor has `display:none`, `visibility:hidden/collapse`, `[hidden]`, or `inert`. Compute rect and computed style; a control is `hidden = true` when rendered but visually hidden (`opacity` 0 on self or ancestors, rect width/height 0, or clipped ≤ 1px). Include visible controls, hidden-but-rendered controls, and all file inputs (existing hidden-file behavior); exclude controls in a hidden subtree unless file.
- `sectionOf(el)`: walk ancestors up to the owning form (or 4 ancestors without a form); return the nearest heading (`h1`-`h6`, `[role=heading]`) text of the ancestor or its preceding siblings, capped 160. Keep existing `group_label` (`fieldset` legend / group role / heading fallback) unchanged.
- `html` descriptor builder: `<tag` plus explicit attributes when present (typed inputs include resolved `type`; then `name`, `id`, `autocomplete`, `placeholder`, `inputmode`, `pattern`, `minlength`, `maxlength`, `min`, `max`, `step`, `accept`, `multiple`, `required`, `readonly`, `disabled`, `role`; escape `"`, truncate each value to 80 and whole string to 240), closing `>`.
- `form_index`: map form owner element (`el.form || el.closest('form')`) to encounter-order indexes starting at 1; `0` when no owner.
- Non-native selects (`kind === 'select' && tag !== 'select'`) get `value` from `aria-valuetext`, then trimmed innerText, capped 120.
- Add `html`, `section`, `dom_id`, `hidden`, `form_index` to each serialized element.

In `browser.rs`: add the five fields to `Element` with `#[serde(default)]`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `mise exec -- cargo test --locked --test application snapshot_describes_form_controls_for_planning -- --ignored --exact`
Run: `mise exec -- cargo test --locked --test application old_snapshots_deserialize_with_empty_context`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/services/application/snapshot.js src/services/application/browser.rs tests/application.rs tests/apply_runs.rs
git commit -m "feat: describe apply form controls for planning"
```

---

### Task 3: Bounded waits for form readiness and DOM quiet

**Files:**
- Modify: `src/services/application/snapshot.js`
- Modify: `src/services/application/browser.rs`
- Test: `tests/application.rs`

**Interfaces:**
- `pub const FORM_WAIT: Duration = Duration::from_secs(8);` in `browser.rs`.
- `ApplyBrowser::wait_for_form(&mut self, max_wait: Duration) -> Result<PageSnapshot, ApplyError>` — polls snapshots until blocked (password/CAPTCHA), or the snapshot has at least one field-like element (`text,email,tel,url,textarea,select,checkbox,radio,file,password`) and the same `form_signature()` on two consecutive polls; returns the last snapshot at the deadline.
- `ApplyBrowser::wait_until_quiet(&self, idle: Duration, max_wait: Duration) -> Result<(), ApplyError>` — reads `window.__applySeq` (0 if absent), polls every 50ms until the value is unchanged for `idle`, or returns at `max_wait`.
- `snapshot.js` installs `window.__applySeq` and one childList `MutationObserver` (subtree `true`) on every traversed root's document element each snapshot; observer callbacks increment `__applySeq`.

- [ ] **Step 1: Write the failing browser tests**

```rust
#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn wait_for_form_waits_for_a_deferred_render(_app: Application) {
    use std::time::Duration;
    use app::services::application::browser::ApplyBrowser;

    const PAGE: &str = r#"<!doctype html><html><body><div id="root"></div><script>
        setTimeout(() => {
            document.getElementById('root').innerHTML =
                '<form><input name="email" aria-label="Email" required><button type="button">Next</button></form>';
        }, 1200);
    </script></body></html>"#;

    let fixture = LocalFixture::start("wait-form", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let started = std::time::Instant::now();
    let snapshot = browser.wait_for_form(Duration::from_secs(4)).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(900), "wait_for_form returned before the deferred form rendered");
    assert!(snapshot.has_form);
    assert!(snapshot.elements.iter().any(|e| e.name.as_deref() == Some("email")));
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn wait_for_form_is_bounded_without_a_form(_app: Application) {
    use std::time::{Duration, Instant};
    use app::services::application::browser::ApplyBrowser;

    let fixture = LocalFixture::start("wait-none", vec![("/apply", "<p>Nothing here</p>")]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let started = Instant::now();
    let snapshot = browser.wait_for_form(Duration::from_millis(250)).await.unwrap();
    assert!(!snapshot.has_form);
    assert!(started.elapsed() < Duration::from_secs(2), "wait is bounded");
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn wait_until_quiet_waits_for_a_delayed_dom_mutation(_app: Application) {
    use std::time::Duration;
    use app::services::application::browser::ApplyBrowser;

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <input name="first" aria-label="First">
    </form></body></html>"#;

    let fixture = LocalFixture::start("wait-quiet", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    browser.snapshot().await.unwrap();
    eval_in_apply_page(
        &browser,
        &fixture.settings,
        "setTimeout(() => document.body.insertAdjacentHTML('beforeend', '<input name=\"late\" aria-label=\"Late\">'), 80)",
    )
    .await;
    browser.wait_until_quiet(Duration::from_millis(100), Duration::from_secs(1)).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    assert!(
        snapshot.elements.iter().any(|e| e.name.as_deref() == Some("late")),
        "quiet wait did not return before the delayed mutation: {snapshot:?}"
    );
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `mise exec -- cargo test --locked --test application wait_ -- --ignored`
Expected: compile failure (`wait_for_form` / `wait_until_quiet` missing).

- [ ] **Step 3: Implement waits and observer**

In `snapshot.js`, before returning: collect every root document walked into an array (`document` plus shadow roots' owner documents and same-origin frame documents); disconnect any previous `window.__applyObserver`; set `window.__applySeq = window.__applySeq || 0`; create `window.__applyObserver = new MutationObserver(() => { window.__applySeq += 1; })` and observe `document.documentElement` with `{ childList: true, subtree: true }` for each root's document element (dedupe documents).

In `browser.rs`:
- Add `FORM_WAIT`.
- `form_signature(&self) -> String` on `PageSnapshot` using `url`, `has_form`, `has_password`, `has_captcha`, and each element's `(kind, tag, name, label, html, hidden, form_index, required, value, checked, options.len())` joined; never includes `generation`.
- `wait_for_form`: deadline loop; call `self.snapshot().await?`; return immediately on password/captcha; return when there is at least one element whose kind is one of `text,email,tel,url,textarea,select,checkbox,radio,file,password` and signature equals the previous poll's signature; sleep 150ms between polls; return last snapshot at deadline.
- `wait_until_quiet`: deadline loop; evaluate `window.__applySeq || 0` as `u64`; track `(last_seq, since)`; when seq changes reset `since`; return when seq unchanged for `idle`; sleep 50ms; return at deadline.

- [ ] **Step 4: Run tests to verify they pass**

Run: `mise exec -- cargo test --locked --test application wait_ -- --ignored`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add src/services/application/snapshot.js src/services/application/browser.rs tests/application.rs
git commit -m "feat: wait for apply forms and DOM quiet with bounded deadlines"
```

---

### Task 4: Form inventory, planner contract, and plan validation

**Files:**
- Create: `src/services/application/form.rs`
- Create: `src/services/application/prompts/plan.md`
- Modify: `src/services/application/mod.rs` (add `pub mod form;`)
- Test: `tests/application.rs`

**Interfaces:**
- Produces in `form.rs`:
  - `pub const PLAN_PROMPT: &str = include_str!("prompts/plan.md");`
  - `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)] #[serde(rename_all = "snake_case")] pub enum PlanAction { Fill, Check, Upload, Skip }`
  - `pub struct PlanField { #[serde(rename = "ref")] pub reference: u32, pub action: PlanAction, #[serde(default)] pub value: Option<String>, #[serde(default)] pub checked: Option<bool>, #[serde(default)] pub reason: Option<String> }` with the same derives.
  - `pub struct FormPlan { pub fields: Vec<PlanField> }` with the same derives.
  - `#[derive(Clone, Debug, PartialEq)] pub enum PlannedWrite { Text { reference: u32, value: String }, Select { reference: u32, value: String }, Check { reference: u32, checked: bool }, Upload { reference: u32, kind: DocKind } }`
  - `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)] pub struct UnresolvedField { #[serde(rename = "ref")] pub reference: u32, pub label: String, pub reason: String }`
  - `#[derive(Clone, Debug, Default)] pub struct ValidatedPlan { pub writes: Vec<PlannedWrite>, pub unresolved: Vec<UnresolvedField> }`
  - `pub fn inventory_prompt(snapshot: &PageSnapshot) -> String`
  - `pub async fn plan_form(ai: &AiClient, system: &str, snapshot: &PageSnapshot) -> Result<FormPlan, AiError>`
  - `pub fn validate_plan(snapshot: &PageSnapshot, plan: FormPlan) -> ValidatedPlan`

- [ ] **Step 1: Write the failing unit and fake-provider tests**

Add to `tests/application.rs`:

```rust
#[laravel::test]
async fn form_plan_validation_filters_guards_and_canonicalizes_options(_app: Application) {
    use app::services::application::browser::{Element, PageSnapshot};
    use app::services::application::documents::DocKind;
    use app::services::application::form::{FormPlan, PlanAction, PlanField, PlannedWrite, validate_plan};

    fn field(reference: u32, kind: &str, tag: &str, name: &str, label: &str) -> Element {
        let mut e = el(label, tag, false, 7, false);
        e.reference = reference;
        e.kind = kind.into();
        e.name = Some(name.into());
        e.html = format!("<{tag} name=\"{name}\">");
        e
    }
    let mut snapshot = snap(true);
    let mut first = field(1, "text", "input", "first_name", "First name");
    first.required = true;
    let mut country = field(2, "select", "select", "country", "Country");
    country.options = vec!["Choose".into(), "Ukraine".into(), "Poland".into()];
    let news = field(3, "checkbox", "input", "news", "News");
    let resume = field(4, "file", "input", "resume", "Resume");
    let agree = field(5, "checkbox", "input", "agree", "I agree to the privacy policy");
    let salary = field(6, "text", "input", "salary", "Salary expectation");
    let mut password = field(7, "password", "input", "pw", "Password");
    password.kind = "password".into();
    snapshot.elements = vec![first, country, news, resume, agree, salary, password];

    let plan = FormPlan {
        fields: vec![
            PlanField { reference: 1, action: PlanAction::Fill, value: Some("Ana".into()), checked: None, reason: None },
            PlanField { reference: 2, action: PlanAction::Fill, value: Some(" ukraine ".into()), checked: None, reason: None },
            PlanField { reference: 3, action: PlanAction::Check, value: None, checked: Some(true), reason: None },
            PlanField { reference: 4, action: PlanAction::Upload, value: Some("cv".into()), checked: None, reason: None },
            PlanField { reference: 5, action: PlanAction::Fill, value: Some("yes".into()), checked: None, reason: None },
            PlanField { reference: 6, action: PlanAction::Skip, value: None, checked: None, reason: Some("Not in the CV.".into()) },
            PlanField { reference: 7, action: PlanAction::Fill, value: Some("secret".into()), checked: None, reason: None },
            PlanField { reference: 99, action: PlanAction::Fill, value: Some("ghost".into()), checked: None, reason: None },
        ],
    };
    let validated = validate_plan(&snapshot, plan);

    assert_eq!(
        validated.writes,
        vec![
            PlannedWrite::Text { reference: 1, value: "Ana".into() },
            PlannedWrite::Select { reference: 2, value: "Ukraine".into() },
            PlannedWrite::Check { reference: 3, checked: true },
            PlannedWrite::Upload { reference: 4, kind: DocKind::Cv },
        ]
    );
    assert!(validated.unresolved.iter().any(|u| u.reference == 6 && u.reason == "Not in the CV."));
    assert!(validated.unresolved.iter().any(|u| u.reference == 99));
    assert!(
        validated.unresolved.iter().all(|u| u.reference != 5 && u.reference != 7),
        "consent and password controls are never writes or unresolved noise"
    );
}

#[laravel::test]
async fn form_plan_validation_reports_missing_invalid_and_unmatched_fields(_app: Application) {
    use app::services::application::browser::Element;
    use app::services::application::form::{FormPlan, PlanAction, PlanField, validate_plan};

    fn field(reference: u32, kind: &str, tag: &str, name: &str, label: &str) -> Element {
        let mut e = el(label, tag, false, 7, false);
        e.reference = reference;
        e.kind = kind.into();
        e.name = Some(name.into());
        e
    }
    let mut snapshot = snap(true);
    let mut country = field(2, "select", "select", "country", "Country");
    country.options = vec!["Choose".into(), "Ukraine".into()];
    snapshot.elements = vec![
        field(1, "text", "input", "first_name", "First name"),
        country,
        field(3, "checkbox", "input", "news", "News"),
        field(4, "file", "input", "resume", "Resume"),
    ];
    let plan = FormPlan {
        fields: vec![
            PlanField { reference: 2, action: PlanAction::Fill, value: Some("Mars".into()), checked: None, reason: None },
            PlanField { reference: 3, action: PlanAction::Fill, value: Some("yes".into()), checked: None, reason: None },
            PlanField { reference: 4, action: PlanAction::Upload, value: Some("photo".into()), checked: None, reason: None },
        ],
    };
    let validated = validate_plan(&snapshot, plan);
    assert!(validated.writes.is_empty());
    let reason = |reference: u32| validated.unresolved.iter().find(|u| u.reference == reference).unwrap().reason.clone();
    assert_eq!(reason(1), "Not covered by the form plan.");
    assert_eq!(reason(2), "No matching option.");
    assert!(reason(3).contains("Checkbox or radio"));
    assert!(reason(4).contains("cv or cover_letter"));
}

#[laravel::test]
async fn form_inventory_carries_field_descriptors_for_the_planner(_app: Application) {
    use app::services::application::form::inventory_prompt;

    let mut snapshot = snap(true);
    snapshot.text = "Apply now".into();
    let mut first = el("First name", "input", false, 1, false);
    first.kind = "text".into();
    first.name = Some("first_name".into());
    first.html = "<input type=\"text\" name=\"first_name\" required>".into();
    first.section = Some("Contact details".into());
    first.required = true;
    let mut checkbox = el("Send me updates", "input", false, 1, false);
    checkbox.reference = 2;
    checkbox.kind = "checkbox".into();
    checkbox.name = Some("news".into());
    checkbox.hidden = true;
    let mut next = el("Next", "button", false, 0, false);
    next.reference = 3;
    snapshot.elements = vec![first, checkbox, next];

    let prompt = inventory_prompt(&snapshot);
    assert!(prompt.contains("FORM INVENTORY"), "{prompt}");
    assert!(prompt.contains("<input type=\\\"text\\\" name=\\\"first_name\\\" required>"), "{prompt}");
    assert!(prompt.contains("\"label\": \"First name\""), "{prompt}");
    assert!(prompt.contains("\"section\": \"Contact details\""), "{prompt}");
    assert!(prompt.contains("\"hidden\": true"), "{prompt}");
    assert!(!prompt.contains("\"label\": \"Next\""), "buttons are not planner fields: {prompt}");
    assert!(prompt.contains("Apply now"), "visible page text is included");
}

#[laravel::test]
async fn form_planner_sends_the_inventory_and_parses_a_structured_plan(_app: Application) -> laravel::Result<()> {
    use app::config::services::{Ai, AiProvider};
    use app::services::application::form::plan_form;
    use app::services::job_scan::ai::AiClient;
    use std::time::Duration;

    let content = r#"{"fields":[{"ref":1,"action":"fill","value":"Ana Silva"}]}"#;
    let (base_url, request) = support::ai_http::serve_ok(support::ai_http::chat_completion_body(content));
    let client = AiClient::new(&Ai {
        provider: AiProvider::OpenCodeGo,
        api_key: Some("oc_sk_test".into()),
        model: "kimi-k3".into(),
        base_url: Some(format!("{base_url}/v1")),
        reasoning_effort: None,
        session_id: None,
    })
    .unwrap();

    let mut snapshot = snap(true);
    let mut first = el("First name", "input", false, 1, false);
    first.kind = "text".into();
    first.name = Some("first_name".into());
    first.html = "<input type=\"text\" name=\"first_name\">".into();
    snapshot.elements = vec![first];

    let plan = plan_form(&client, "SYSTEM RULES", &snapshot).await.unwrap();
    assert_eq!(plan.fields.len(), 1);
    assert_eq!(plan.fields[0].reference, 1);
    assert_eq!(plan.fields[0].value.as_deref(), Some("Ana Silva"));

    let captured = request.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(captured.path, "/v1/chat/completions");
    let body = captured.body.to_string();
    assert!(body.contains("SYSTEM RULES"), "{body}");
    assert!(body.contains("FORM INVENTORY"), "{body}");
    assert!(body.contains("first_name"), "{body}");
    Ok(())
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `mise exec -- cargo test --locked --test application form_plan`
Expected: compile failure (`form` module / functions missing).

- [ ] **Step 3: Write `prompts/plan.md` and implement `form.rs`**

`prompts/plan.md` must state:
- Title/role: form planner; you receive one JSON form inventory for a single-page application form and return one decision per field; you cannot call tools and the agent tool workflow above is not yours.
- Return exactly one entry for every fillable/password field `ref` in the inventory (no extra refs). For radio groups/checkbox groups, mark the chosen option with `check` + `checked: true` and the others with `check` + `checked: false` (no write, no gap).
- Actions: `fill` with a `value` for text/textarea/select; `check` with `checked` for checkbox/radio; `upload` with `value` `"cv"` or `"cover_letter"` only for file inputs; `skip` with a `reason` only when the field needs the human or cannot be answered (salary, work authorization, visa, notice period, demographic/EEO, missing fact).
- Values come only from the applicant block, CV, cover letter, job, and field-mapping rules in the system prompt. Never invent. Select values must match one of the field's `options` exactly. File uploads only use prepared documents (`upload_available`/prepared text present).
- Never plan values for consent, terms, privacy, certification, EEO, demographic, or password controls.

In `form.rs`:
- `inventory_prompt`: include header `FORM INVENTORY (JSON):`, a JSON array of `{ form_index, fields: [...] }` groupings (iterate snapshot elements in order; include kinds `text,email,tel,url,textarea,select,checkbox,radio,file,password`; each field: `ref`, `html`, `kind`, `label`, `nearby`, `section`, `group_label`, `name`, `required`, `hidden`, `value`, `checked`, `options`), then `VISIBLE PAGE TEXT:\n{snapshot.text}`. Serialize with `serde_json::to_string_pretty`.
- `plan_form`: `let system = format!("{}\n\n{}", system, PLAN_PROMPT.trim()); ai.generate::<FormPlan>(&system, inventory_prompt(snapshot)).await`.
- `validate_plan`: iterate snapshot field-like elements in order (excluding button/link/other). Skip consent (`is_consent_element`) and `kind == "password"` entirely. Build map of first plan entry per ref. Missing entry → unresolved `"Not covered by the form plan."`; `Skip` → unresolved with plan reason or `"Left for the human."`; `Fill`: text-like with non-empty trimmed value → `Text`, empty → unresolved `"The plan returned an empty value."`; select: native `tag == "select"` matches an option case-insensitively with collapsed whitespace and writes the canonical option text or unresolved `"No matching option."`; non-native select writes the value; checkbox/radio → unresolved `"Checkbox or radio needs checked, not a value."`; file → unresolved `"File fields need upload, not a value."`; other kinds → unresolved `"The plan action does not apply to this field."`. `Check`: checkbox/radio with `checked: Some(true)` → `Check` write, `Some(false)` → no write/no unresolved, `None` or other kind → unresolved. `Upload`: file with value `cv`/`cover_letter` (trim/lowercase) → `Upload`; otherwise unresolved `"Upload must be cv or cover_letter."` or `"Upload does not apply to this field."`. Unknown plan refs not in the snapshot → unresolved `{ reference, label: "Unknown field", reason: "The plan refers to a control that is not on the page." }`. Unresolved entries use element `label` (fallback to `"Field {ref}"` if empty).

- [ ] **Step 4: Run tests to verify they pass**

Run: `mise exec -- cargo test --locked --test application form_`
Expected: PASS (4 tests).

- [ ] **Step 5: Commit**

```bash
git add src/services/application/form.rs src/services/application/prompts/plan.md src/services/application/mod.rs tests/application.rs
git commit -m "feat: add apply form inventory planner and plan validation"
```

---

### Task 5: Field read-back, relocation, and verified plan execution

**Files:**
- Modify: `src/services/application/browser.rs`
- Modify: `src/services/application/form.rs`
- Modify: `src/services/application/documents.rs` (derive `Hash` on `DocKind`)
- Test: `tests/application.rs`

**Interfaces:**
- Produces in `browser.rs`:
  - `#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)] pub struct FieldState { pub connected: bool, pub value: Option<String>, pub checked: Option<bool>, pub selected_text: Option<String>, pub file_count: u32 }`
  - `ApplyBrowser::element_is_connected(&self, reference: u32) -> Result<bool, ApplyError>`
  - `ApplyBrowser::read_field(&self, reference: u32) -> Result<FieldState, ApplyError>`
- Produces in `form.rs`:
  - `pub fn relocate_reference(original: &PageSnapshot, fresh: &PageSnapshot, reference: u32) -> Option<u32>`
  - `#[derive(Clone, Debug)] pub struct ExecutedPlan { pub filled: usize, pub unresolved: Vec<UnresolvedField>, pub snapshot: PageSnapshot }`
  - `pub async fn execute_plan(browser: &mut ApplyBrowser, original: &PageSnapshot, plan: ValidatedPlan, uploads: &std::collections::HashMap<DocKind, std::path::PathBuf>) -> Result<ExecutedPlan, ApplyError>`
  - `DocKind` gains `Hash` so it can key the upload map.

- [ ] **Step 1: Write the failing tests**

```rust
#[laravel::test]
async fn relocate_reference_matches_identity_and_rejects_changed_controls(_app: Application) {
    use app::services::application::browser::{Element, PageSnapshot};
    use app::services::application::form::relocate_reference;

    fn field(reference: u32, kind: &str, name: &str, label: &str) -> Element {
        let mut e = el(label, "input", false, 1, false);
        e.reference = reference;
        e.kind = kind.into();
        e.name = Some(name.into());
        e
    }
    let mut original = snap(true);
    original.elements = vec![
        field(1, "text", "first_name", "First name"),
        field(2, "email", "email", "Email"),
    ];
    let mut fresh = snap(true);
    fresh.elements = vec![
        field(1, "text", "middle_name", "Middle name"),
        field(2, "text", "first_name", "First name"),
        field(3, "email", "email", "Email"),
    ];
    assert_eq!(relocate_reference(&original, &fresh, 1), Some(2));
    assert_eq!(relocate_reference(&original, &fresh, 2), Some(3));

    let mut changed = fresh.clone();
    changed.elements[2].kind = "tel".into();
    changed.elements[2].label = "Phone".into();
    assert_eq!(relocate_reference(&original, &changed, 2), None);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn execute_plan_relocates_fields_after_a_virtual_dom_rerender(_app: Application) {
    use std::collections::HashMap;
    use app::services::application::browser::ApplyBrowser;
    use app::services::application::documents::DocKind;
    use app::services::application::form::{PlannedWrite, ValidatedPlan, execute_plan};

    const PAGE: &str = r#"<!doctype html><html><body><form id="f"></form><script>
        const state = { first: '', second: '', country: '', news: false };
        const root = document.getElementById('f');
        function render() {
            root.innerHTML = `
                <input name="first" aria-label="First name" value="${state.first}">
                <input name="second" aria-label="Last name" value="${state.second}">
                <select name="country" aria-label="Country"><option value="">Choose</option><option value="UA">Ukraine</option></select>
                <input type="checkbox" name="news" aria-label="News" ${state.news ? 'checked' : ''}>`;
            root.querySelector('[name=first]').addEventListener('input', e => { state.first = e.target.value; render(); });
            root.querySelector('[name=second]').addEventListener('input', e => { state.second = e.target.value; });
            root.querySelector('[name=country]').addEventListener('change', e => { state.country = e.target.value; });
            root.querySelector('[name=news]').addEventListener('change', e => { state.news = e.target.checked; });
        }
        render();
    </script></body></html>"#;

    let fixture = LocalFixture::start("exec-relocate", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let reference = |name: &str| snapshot.elements.iter().find(|e| e.name.as_deref() == Some(name)).unwrap().reference;
    let plan = ValidatedPlan {
        writes: vec![
            PlannedWrite::Text { reference: reference("first"), value: "Ana".into() },
            PlannedWrite::Text { reference: reference("second"), value: "Silva".into() },
            PlannedWrite::Select { reference: reference("country"), value: "Ukraine".into() },
            PlannedWrite::Check { reference: reference("news"), checked: true },
        ],
        unresolved: vec![],
    };
    let executed = execute_plan(&mut browser, &snapshot, plan, &HashMap::<DocKind, std::path::PathBuf>::new()).await.unwrap();
    assert_eq!(executed.filled, 4, "unresolved: {:?}", executed.unresolved);
    assert!(executed.unresolved.is_empty());
    let value = |name: &str| executed.snapshot.elements.iter().find(|e| e.name.as_deref() == Some(name)).unwrap().value.clone();
    assert_eq!(value("first").as_deref(), Some("Ana"));
    assert_eq!(value("second").as_deref(), Some("Silva"));
    assert_eq!(value("country").as_deref(), Some("UA"));
    let news = executed.snapshot.elements.iter().find(|e| e.name.as_deref() == Some("news")).unwrap();
    assert!(news.checked);
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}

#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn execute_plan_reports_fields_that_do_not_keep_their_value(_app: Application) {
    use std::collections::HashMap;
    use app::services::application::browser::ApplyBrowser;
    use app::services::application::documents::DocKind;
    use app::services::application::form::{PlannedWrite, ValidatedPlan, execute_plan};

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <input name="sticky" aria-label="Sticky" oninput="this.value=''">
        <input type="file" name="resume" aria-label="Resume">
    </form></body></html>"#;

    let fixture = LocalFixture::start("exec-verify", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let reference = |name: &str| snapshot.elements.iter().find(|e| e.name.as_deref() == Some(name)).unwrap().reference;
    let plan = ValidatedPlan {
        writes: vec![
            PlannedWrite::Text { reference: reference("sticky"), value: "Ana".into() },
            PlannedWrite::Upload { reference: reference("resume"), kind: DocKind::Cv },
        ],
        unresolved: vec![],
    };
    let executed = execute_plan(&mut browser, &snapshot, plan, &HashMap::<DocKind, std::path::PathBuf>::new()).await.unwrap();
    assert_eq!(executed.filled, 0);
    let reason = |name: &str| {
        let element = snapshot.elements.iter().find(|e| e.name.as_deref() == Some(name)).unwrap();
        executed.unresolved.iter().find(|u| u.reference == element.reference).unwrap().reason.clone()
    };
    assert!(reason("sticky").contains("did not keep"), "{:?}", executed.unresolved);
    assert_eq!(reason("resume"), "Prepare the document first.");
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `mise exec -- cargo test --locked --test application relocate_reference_`
Expected: compile failure (missing types/functions).

- [ ] **Step 3: Implement read-back, relocation, and execution**

In `browser.rs`:
- `FieldState` and `read_field`: evaluate a JS IIFE using `window.__applyResolve(ref)`; return `{connected:false, ...defaults}` when null; else `value` when `typeof el.value === 'string'`; `checked` for checkbox/radio; `selected_text` for native select (selected option text trimmed) or non-native combobox (`aria-valuetext` then trimmed innerText, 200 chars); `file_count` for file inputs (`el.files.length`); `value` null for file inputs.
- `element_is_connected`: evaluate `!!window.__applyResolve(ref)`.

In `form.rs`:
- `relocate_reference`: key = `(form_index, kind, tag, name, dom_id, label, group_label, section)`. Find original element by ref. Count the original's occurrence index among elements sharing its key (`0`-based); find elements in fresh with the same key; return the nth occurrence's reference, or `None` if fewer occurrences exist. Ignore empty-vs-None distinctions consistently by comparing the stored fields directly.
- `execute_plan`:
  - Keep `current = original.clone()`, pending writes in order; `unresolved` starts with `plan.unresolved`.
  - Keep a `current` snapshot matching every pending write's ref. Whenever a fresh snapshot is taken, if `fresh.url != current.url`, mark that write and all remaining writes unresolved `"The page changed while filling the form."` and stop; otherwise relocate every remaining write's reference from `current` to `fresh` (writes whose relocation fails become unresolved `"The field changed on the page and could not be found again."`), then set `current = fresh`.
  - Before each write: if `!browser.element_is_connected(ref).await?`, take a fresh snapshot and apply the relocation rule above before writing.
  - Execute one write with a helper that performs it through existing `fill_fields`/`upload`, then `browser.wait_until_quiet(Duration::from_millis(120), Duration::from_millis(1000)).await?`, then reads back. If the read reports `!connected`, take a fresh snapshot and apply the relocation rule (which may also update remaining pending refs), then read the relocated ref. Verify: `Text` value equals expected; `Select` `selected_text` trimmed equals expected (native) or contains expected (non-native); `Check` `checked == Some(expected)`; `Upload`: `uploads.get(&kind)` present → `browser.upload(ref, path)`, verify `file_count >= 1`, missing → unresolved `"Prepare the document first."` (no retry). On verification failure retry once after relocate/snapshot; after retry remainder unresolved with `"The field did not keep the value."` (text/select/check) or `"The file was not attached."`. Count `filled` only after verified success.
  - At the end take `let snapshot = browser.snapshot().await?;` and return `ExecutedPlan { filled, unresolved, snapshot }`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `mise exec -- cargo test --locked --test application relocate_reference_`
Run: `mise exec -- cargo test --locked --test application execute_plan_ -- --ignored`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add src/services/application/browser.rs src/services/application/form.rs tests/application.rs
git commit -m "feat: verify apply plan writes and relocate fields after re-renders"
```

---

### Task 6: ARIA combobox selection

**Files:**
- Modify: `src/services/application/snapshot.js`
- Modify: `src/services/application/browser.rs`
- Modify: `src/services/application/form.rs`
- Test: `tests/application.rs`

**Interfaces:**
- `snapshot.js` exposes:
  - `window.__applyOptions(): string[]` — trimmed text of visible `[role=option]` elements across traversed roots.
  - `window.__applyPickOption(text: string): boolean` — clicks the visible `[role=option]` whose collapsed, case-insensitive text equals the argument; returns whether one was clicked.
- `ApplyBrowser::choose_option(&mut self, reference: u32, value: &str) -> Result<bool, ApplyError>` — clicks the combobox via resolved ref, polls `window.__applyOptions()` every 100ms up to 2s until non-empty, normalizes candidate/value (trim, collapse whitespace, lowercase), returns `Ok(false)` when no exact match, otherwise calls `window.__applyPickOption(matched)` and returns its boolean.
- `execute_plan` uses `choose_option` for `Select` writes whose current element has `kind == "select"` and `tag != "select"`; `Ok(false)` becomes unresolved `"No matching option on the page."`.

- [ ] **Step 1: Write the failing browser test**

```rust
#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn execute_plan_picks_an_aria_combobox_option_and_reports_unknown_ones(_app: Application) {
    use std::collections::HashMap;
    use app::services::application::browser::ApplyBrowser;
    use app::services::application::documents::DocKind;
    use app::services::application::form::{PlannedWrite, ValidatedPlan, execute_plan};

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <div role="combobox" aria-label="Country" tabindex="0" aria-expanded="false">Choose</div>
        <ul id="menu" role="listbox" hidden>
            <li role="option">Ukraine</li><li role="option">Poland</li>
        </ul>
    </form><script>
        const combo = document.querySelector('[role=combobox]');
        const menu = document.getElementById('menu');
        combo.addEventListener('click', () => {
            menu.hidden = !menu.hidden;
            combo.setAttribute('aria-expanded', String(!menu.hidden));
        });
        menu.addEventListener('click', (event) => {
            if (!event.target.matches('[role=option]')) return;
            combo.textContent = event.target.textContent;
            combo.setAttribute('aria-expanded', 'false');
            menu.hidden = true;
        });
    </script></body></html>"#;

    let fixture = LocalFixture::start("aria-combo", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let combo = snapshot.elements.iter().find(|e| e.kind == "select").expect("combobox");
    assert_eq!(combo.tag, "div");
    let empty = HashMap::<DocKind, std::path::PathBuf>::new();

    let ok = execute_plan(
        &mut browser,
        &snapshot,
        ValidatedPlan {
            writes: vec![PlannedWrite::Select { reference: combo.reference, value: "Ukraine".into() }],
            unresolved: vec![],
        },
        &empty,
    )
    .await
    .unwrap();
    assert_eq!(ok.filled, 1, "unresolved: {:?}", ok.unresolved);
    let state = browser.read_field(combo.reference).await.unwrap();
    assert_eq!(state.selected_text.as_deref(), Some("Ukraine"));

    // The page was re-snapshotted; use the fresh ref for the unmatched attempt.
    let fresh = ok.snapshot.clone();
    let combo = fresh.elements.iter().find(|e| e.kind == "select").expect("combobox");
    let miss = execute_plan(
        &mut browser,
        &fresh,
        ValidatedPlan {
            writes: vec![PlannedWrite::Select { reference: combo.reference, value: "Mars".into() }],
            unresolved: vec![],
        },
        &empty,
    )
    .await
    .unwrap();
    assert_eq!(miss.filled, 0);
    assert!(miss.unresolved[0].reason.contains("No matching option"), "{:?}", miss.unresolved);
    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `mise exec -- cargo test --locked --test application execute_plan_picks_an_aria_combobox_option -- --ignored --exact`
Expected: FAIL — write cannot fill a non-native select (`filled == 0`).

- [ ] **Step 3: Implement option helpers and `choose_option`**

In `snapshot.js`: define helpers on `window.__applyOptions` and `window.__applyPickOption` that walk the same roots and test visibility (`isVisible`) and role `option`; normalize with `(text || '').replace(/\s+/g, ' ').trim().toLowerCase()`.

In `browser.rs`: implement `choose_option` as specified; click the combobox via resolve/`.click()`; poll options with 100ms sleep and 2s deadline; on unmatched return `Ok(false)` (leave menu open? click the combobox again or press Escape to close before returning false — call `.click()` on resolved combobox once more to close). For matched call `__applyPickOption`.

In `form.rs::execute_plan`: in the Select branch, if the element's `tag != "select"`, call `browser.choose_option(ref, &value)`; on `Ok(false)` unresolved `"No matching option on the page."`; on `Ok(true)` verify via `read_field.selected_text` contains the value (case-insensitive normalized) with the existing retry/failure rules.

- [ ] **Step 4: Run test to verify it passes**

Run the command from Step 2. Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/services/application/snapshot.js src/services/application/browser.rs src/services/application/form.rs tests/application.rs
git commit -m "feat: fill ARIA combobox fields in apply form plans"
```

---

### Task 7: `fill_form` tool, required-gap guard, and prompt flow

**Files:**
- Modify: `src/services/ai.rs` (derive `Clone` on `AiClient`)
- Modify: `src/services/application/form.rs` (add `required_gaps`)
- Modify: `src/services/application/browser.rs` (`fill_fields` reflects successful writes in `last` snapshot)
- Modify: `src/services/application/tools.rs`
- Modify: `src/services/application/mod.rs` (`run_phase` seeds RunState)
- Modify: `src/services/application/prompts/apply.md`
- Test: `tests/application.rs`

**Interfaces:**
- `AiClient` derives `Clone`.
- `RunState` adds:
  - `pub ai: Option<Arc<AiClient>>`
  - `pub system: String`
  - `pub prepared_cv: Option<String>`
  - `pub prepared_cover_letter: Option<String>`
  - `pub required_gaps: Vec<String>`
  initialized empty/`None` in `RunState::new` and `RunState::for_run`.
- `form::required_gaps(snapshot: &PageSnapshot) -> Vec<String>`:
  include required elements whose kind is `text,email,tel,url,textarea,select,checkbox,radio` (not file, not consent via `is_consent_element`, not password); text/select counts when `value` is `None` or whitespace-only; checkbox when `!checked`; radio groups keyed by `(form_index, name)` (or `group_label` when name is absent) count once when no radio in the group is checked, label = `group_label` or the radio label; dedupe labels preserving snapshot order; label fallback `Field {ref}`.
- `FillFormInput { #[serde(default)] pub generation: Option<String> }` in `tools.rs`.
- New tool `fill_form` in `tools()` returning JSON `{"ok":true,"filled":N,"unresolved":[{"ref":..,"label":..,"reason":..}],"snapshot":{...PageSnapshot...}}` or the existing `{"ok":false,"error":"..."}` shape.
- `prepare_document` stores `prepared.text` in `state.prepared_cv` / `state.prepared_cover_letter`.
- `snapshot` and `click` tools set `state.required_gaps = form::required_gaps(&snapshot)` after a successful snapshot/click.
- `ApplyBrowser::fill_fields` updates the `value`/`checked` of each successfully written element in `self.last` (same generation, no new snapshot); the `fill_fields` tool then recomputes `state.required_gaps` from `browser.last_snapshot()` so leftover manual fills clear gaps for `done(ready)`.
- `done` refuses `ready` while `state.required_gaps` is non-empty with message containing `"Required fields are still empty: "` followed by `", "`-joined labels.

- [ ] **Step 1: Write the failing tests**

Add pure tests:

```rust
#[laravel::test]
async fn required_gaps_lists_empty_required_answerable_controls(_app: Application) {
    use app::services::application::browser::Element;
    use app::services::application::form::required_gaps;

    fn field(reference: u32, kind: &str, name: &str, label: &str) -> Element {
        let mut e = el(label, "input", false, 1, false);
        e.reference = reference;
        e.kind = kind.into();
        e.name = Some(name.into());
        e.required = true;
        e
    }
    let mut snapshot = snap(true);
    let mut filled = field(2, "email", "email", "Email");
    filled.value = Some("ana@example.com".into());
    let mut select = field(3, "select", "country", "Country");
    select.value = None;
    let mut consent = field(4, "checkbox", "", "I agree to the privacy policy");
    consent.checked = true;
    let mut yes = field(5, "radio", "availability", "Yes");
    yes.group_label = Some("Availability".into());
    let mut no = field(6, "radio", "availability", "No");
    no.group_label = Some("Availability".into());
    let mut file = field(7, "file", "resume", "Resume");
    file.kind = "file".into();
    snapshot.elements = vec![
        field(1, "text", "first_name", "First name"),
        filled,
        select,
        consent,
        yes,
        no,
        file,
    ];
    assert_eq!(required_gaps(&snapshot), vec!["First name", "Country", "Availability"]);
}
```

Extend `prepare_document_tool_reuses_an_existing_tailored_cv` to assert:

```rust
assert!(state.lock().await.prepared_cv.as_deref().is_some_and(|text| text.contains("Manual edit")));
```

Add the done-guard test next to `done_ready_requires_an_observed_started_form`:

```rust
#[laravel::test]
async fn done_ready_refuses_unfilled_required_fields(_app: Application) -> laravel::Result<()> {
    use std::sync::Arc;
    use tokio::sync::Mutex;
    use app::services::application::ApplyStatus;
    use app::services::application::files::ApplyFiles;
    use app::services::application::tools::{PhaseGate, RunState, done_tool};

    let (run, user, pipeline) = queued_apply_run().await?;
    let state = Arc::new(Mutex::new(RunState::for_run(
        ApplyFiles { cv: "/tmp/cv.pdf".into(), cover_letter: None },
        pipeline.url.clone(),
        user.id,
        run.id,
        pipeline.id,
        Default::default(),
    )));
    {
        let mut state = state.lock().await;
        state.application_started = true;
        state.saw_form = true;
        state.required_gaps = vec!["Salary expectation".into()];
    }
    let tool = done_tool(state.clone(), PhaseGate::new());
    let output = tool
        .execute
        .call(aisdk::core::tools::ToolContext::default(), json!({"status": "ready", "message": "done"}))
        .await
        .unwrap();
    assert!(output.contains("\"ok\":false"), "{output}");
    assert!(output.contains("Required fields are still empty: Salary expectation"), "{output}");
    assert!(state.lock().await.outcome.is_none());

    state.lock().await.required_gaps.clear();
    tool.execute
        .call(aisdk::core::tools::ToolContext::default(), json!({"status": "ready", "message": "done"}))
        .await
        .unwrap();
    assert_eq!(state.lock().await.outcome.as_ref().unwrap().status, ApplyStatus::Ready);
    Ok(())
}
```

Extend `the_apply_prompt_teaches_intents_and_documents` with `assert!(prompt.contains("fill_form"));`.

Add the end-to-end tool test:

```rust
#[laravel::test]
#[ignore = "requires Chrome and DNS for nip.io"]
async fn fill_form_plans_and_fills_the_whole_form_with_one_ai_call(_app: Application) -> laravel::Result<()> {
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;
    use app::config::services::{Ai, AiProvider};
    use app::services::application::browser::ApplyBrowser;
    use app::services::application::files::ApplyFiles;
    use app::services::application::tools::{PhaseGate, RunState, tools};
    use app::services::job_scan::ai::AiClient;

    const PAGE: &str = r#"<!doctype html><html><body><form>
        <h2>Contact details</h2>
        <label>First name <input name="first_name" required></label>
        <label>Email <input type="email" name="email" required></label>
        <label>Phone <input name="phone" required></label>
        <button type="button">Next</button>
    </form></body></html>"#;

    let fixture = LocalFixture::start("fill-form", vec![("/apply", PAGE)]);
    let mut browser = ApplyBrowser::open(&fixture.settings, &fixture.url("/apply")).await.unwrap();
    let snapshot = browser.snapshot().await.unwrap();
    let reference = |name: &str| snapshot.elements.iter().find(|e| e.name.as_deref() == Some(name)).unwrap().reference;

    let plan = json!({"fields": [
        {"ref": reference("first_name"), "action": "fill", "value": "Ana Silva"},
        {"ref": reference("email"), "action": "fill", "value": "ana@example.com"}
    ]})
    .to_string();
    let (base_url, request) = support::ai_http::serve_ok(support::ai_http::chat_completion_body(&plan));
    let client = AiClient::new(&Ai {
        provider: AiProvider::OpenCodeGo,
        api_key: Some("oc_sk_test".into()),
        model: "kimi-k3".into(),
        base_url: Some(format!("{base_url}/v1")),
        reasoning_effort: None,
        session_id: None,
    })
    .unwrap();

    let mut state = RunState::new(ApplyFiles { cv: "/tmp/cv.pdf".into(), cover_letter: None });
    state.application_started = true;
    state.posting_url = fixture.url("/apply").to_string();
    state.current_url = Some(snapshot.url.clone());
    state.system = "You fill job applications.".into();
    state.ai = Some(Arc::new(client));
    let state = Arc::new(Mutex::new(state));
    let browser = Arc::new(Mutex::new(browser));
    let tool = tools(browser.clone(), state.clone(), PhaseGate::new())
        .into_iter()
        .find(|tool| tool.name == "fill_form")
        .expect("fill_form tool");

    let stale = tool
        .execute
        .call(aisdk::core::tools::ToolContext::default(), json!({"generation": "stale"}))
        .await
        .unwrap();
    assert!(stale.contains("Take a snapshot again."), "{stale}");

    let output = tool
        .execute
        .call(aisdk::core::tools::ToolContext::default(), json!({"generation": snapshot.generation}))
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output)?;
    assert_eq!(value["ok"], true, "{output}");
    assert_eq!(value["filled"], 2, "{output}");
    let unresolved = value["unresolved"].as_array().unwrap();
    assert_eq!(unresolved.len(), 1, "{output}");
    assert_eq!(unresolved[0]["label"], "Phone", "{output}");
    assert_eq!(unresolved[0]["reason"], "Not covered by the form plan.", "{output}");
    assert_eq!(value["snapshot"]["elements"].as_array().unwrap().iter()
        .find(|e| e["name"] == "first_name").unwrap()["value"], "Ana Silva");
    assert_eq!(value["snapshot"]["elements"].as_array().unwrap().iter()
        .find(|e| e["name"] == "email").unwrap()["value"], "ana@example.com");
    assert_eq!(state.lock().await.required_gaps, vec!["Phone".to_string()]);

    // A leftover field filled by the agent through fill_fields clears the gap.
    let phone_ref = value["snapshot"]["elements"].as_array().unwrap().iter()
        .find(|e| e["name"] == "phone").unwrap()["ref"].clone();
    let generation = value["snapshot"]["generation"].clone();
    let fill_fields = tools(browser.clone(), state.clone(), PhaseGate::new())
        .into_iter()
        .find(|tool| tool.name == "fill_fields")
        .expect("fill_fields tool");
    let output = fill_fields
        .execute
        .call(
            aisdk::core::tools::ToolContext::default(),
            json!({"fields": [{"ref": phone_ref, "value": "+380501112233"}], "generation": generation}),
        )
        .await
        .unwrap();
    assert!(output.contains("\"filled\":1"), "{output}");
    assert!(state.lock().await.required_gaps.is_empty());

    let captured = request.recv_timeout(Duration::from_secs(5)).unwrap();
    let body = captured.body.to_string();
    assert!(body.contains("FORM INVENTORY"), "{body}");
    assert!(body.contains("first_name"), "{body}");

    drop(browser);
    app::services::browser::BrowserHandle::shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&fixture.settings.profile_dir);
    Ok(())
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `mise exec -- cargo test --locked --test application required_gaps_`
Run: `mise exec -- cargo test --locked --test application done_ready_refuses_unfilled_required_fields`
Expected: compile failure (`required_gaps` / `prepared_cv` / `fill_form` missing).

- [ ] **Step 3: Implement RunState, `fill_form`, guard, and prompt updates**

In `ai.rs`: add `#[derive(Clone)]` to `AiClient`.

In `mod.rs::run_phase`: before wrapping `state` in `Arc<Mutex<_>>`, set `state.ai = Some(Arc::new(ai.clone())); state.system = session.system.clone();`.

In `form.rs`: implement `required_gaps` per the Interfaces rules.

In `browser.rs`: in `fill_fields`, remember which refs were written successfully and, after the loop, update those elements in `self.last` (`value = Some(value)` for text/select, `checked = checked` for checkables) without changing the generation.

In `tools.rs`:
- Add the RunState fields and initialize in `new`/`for_run`.
- In `prepare_document_tool`, in the same state lock that stores document ids/paths, set `prepared_cv` / `prepared_cover_letter` from `prepared.text.clone()`.
- In `snapshot` and `click` success paths, update `state.required_gaps = crate::services::application::form::required_gaps(&snapshot)` while updating `current_url`/`saw_form`.
- In `fill_fields`, after a successful report, recompute `state.required_gaps` from `browser.last_snapshot()` (the same browser lock, before releasing it) and store it on state.
- Add `fill_form` tool:
  - `FillFormInput`; description explains wait → one plan for the whole form → fill+verify → returns fresh snapshot; pass latest generation; use once after reaching the form and preparing documents.
  - Guarded execution identical to `fill_fields` (`inactive_error`, `step_budget`, parse input, `generation_matches` against `browser.last_snapshot().generation` before work).
  - Take `(target_id, snapshot) = { let mut b = browser.lock().await; (b.target_id(), b.wait_for_form(browser::FORM_WAIT).await) }`; handle `Err` like `snapshot` does (`record_fatal` + error JSON).
  - If `blocked_reason(&snapshot)` returns a reason: set outcome `NeedsHuman` with reason, `persist_tab`, record `Needs you: {reason}`, return `error_json(reason)` (same as snapshot tool).
  - If the snapshot has no planner field elements (inventory empty) → return `error_json("No form fields are visible on this page yet.")`.
  - Read `ai`, `system`, prepared texts from state; if `ai` is `None` → `error_json("AI is not available for form planning.")`. Build planner system: `system` plus `PREPARED CV TEXT:\n...` / `PREPARED COVER LETTER TEXT:\n...` when present. Call `form::plan_form(&ai, &planner_system, &snapshot).await`; on error return `error_json(format!("The form plan could not be prepared: {error}"))` and record the step `"Form plan failed"`.
  - `let validated = form::validate_plan(&snapshot, plan);` collect needed `DocKind`s from `Upload` writes; for each call `resolved_upload_path(&state, kind).await` and store `Ok(path)` in a `HashMap<DocKind, PathBuf>` (ignore errors; execution reports `"Prepare the document first."`).
  - Lock browser and run `form::execute_plan(&mut browser, &snapshot, validated, &uploads).await`; on `Err(ApplyError::Browser(_))` use `record_fatal` + error JSON; other errors return error JSON.
  - On success, update state: `current_url = Some(result.snapshot.url.clone())`, `saw_form |= result.snapshot.has_form`, `required_gaps = form::required_gaps(&result.snapshot)`; record timeline step `format!("Filled {} fields", result.filled)` with URL; return `{"ok":true,"filled":result.filled,"unresolved":result.unresolved,"snapshot":result.snapshot}` JSON.
  - Register the tool in `tools()` (after `fill_fields`).
- `done` guard: in `done_tool`, capture `required_gaps` with the existing state read; if `input.status == ApplyStatus::Ready` and gaps remain, return `error_json(format!("Required fields are still empty: {}. Fill them or call done with needs_human.", gaps.join(", ")))` before setting any outcome.

In `prompts/apply.md`:
- Tools: add `fill_form` description (waits for the form, builds one complete plan, fills and verifies every field, returns filled count, unresolved fields, fresh snapshot).
- Flow: after snapshotting the form and calling `prepare_document` (CV; cover letter when asked), call `fill_form` once with the latest generation; review unresolved + fresh snapshot; use `fill_fields`/`upload` only for leftovers; call `fill_form` again only if new fields appeared. Never press final submit.
- Outcomes: `ready` only when no visible required field is empty (the tool refuses otherwise); otherwise `needs_human` listing exact fields, including required answers the data does not provide.

- [ ] **Step 4: Run tests to verify they pass**

Run: `mise exec -- cargo test --locked --test application required_gaps_`
Run: `mise exec -- cargo test --locked --test application done_ready_refuses_unfilled_required_fields`
Run: `mise exec -- cargo test --locked --test application fill_form_plans_and_fills_the_whole_form_with_one_ai_call -- --ignored --exact`
Run: `mise exec -- cargo test --locked --test application the_apply_prompt_teaches_intents_and_documents`
Expected: PASS.

- [ ] **Step 5: Full verification**

Run: `mise exec -- cargo fmt`
Run: `mise exec -- cargo clippy --all-targets`
Run: `mise exec -- cargo test --locked`
Expected: fmt clean, clippy no new warnings, all tests pass (ignored Chrome tests not run by default).

- [ ] **Step 6: Commit**

```bash
git add src/services/ai.rs src/services/application/form.rs src/services/application/tools.rs src/services/application/mod.rs src/services/application/prompts/apply.md tests/application.rs
git commit -m "feat: add apply fill_form tool with whole-form planning and required-field guard"
```
