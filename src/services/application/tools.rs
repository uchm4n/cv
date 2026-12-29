use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aisdk::core::tools::{Tool, ToolExecute};
use futures::FutureExt;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::models::{ApplyRun, ApplyRunStatus, Pipeline};
use crate::services::application::Documents;
use crate::services::application::browser::{
    ApplyBrowser, ClickIntent, ClickVerdict, FORM_WAIT, FieldValue, UploadOutcome, blocked_reason, click_verdict,
    is_consent_element,
};
use crate::services::application::documents::{self, DocKind};
use crate::services::application::files::ApplyFiles;
use crate::services::application::form::{self, PlannedWrite};
use crate::services::application::{ApplyError, ApplyOutcome, ApplyStatus, end_without_outcome};
use crate::services::job_scan::ai::AiClient;
use crate::support::apply_runs;

pub const MAX_STEPS: usize = 60;
const CANCELLED: &str = "The run was cancelled.";

pub struct RunState {
    pub files: ApplyFiles,
    pub documents: Documents,
    pub pipeline_id: i64,
    pub outcome: Option<ApplyOutcome>,
    pub steps: usize,
    pub posting_url: String,
    pub current_url: Option<String>,
    pub application_started: bool,
    /// A snapshot showed a form, or the application was observed to start.
    pub saw_form: bool,
    pub user_id: u64,
    pub apply_run_id: i64,
    pub cancelled: bool,
    pub ai: Option<Arc<AiClient>>,
    pub system: String,
    pub prepared_cv: Option<String>,
    pub prepared_cover_letter: Option<String>,
    pub required_gaps: Vec<String>,
}

impl RunState {
    pub fn new(files: ApplyFiles) -> Self {
        Self {
            files,
            documents: Documents::default(),
            pipeline_id: 0,
            outcome: None,
            steps: 0,
            posting_url: String::new(),
            current_url: None,
            application_started: false,
            saw_form: false,
            user_id: 0,
            apply_run_id: 0,
            cancelled: false,
            ai: None,
            system: String::new(),
            prepared_cv: None,
            prepared_cover_letter: None,
            required_gaps: Vec::new(),
        }
    }

    pub fn for_run(
        files: ApplyFiles,
        posting_url: String,
        user_id: u64,
        apply_run_id: i64,
        pipeline_id: i64,
        documents: Documents,
    ) -> Self {
        Self {
            files,
            documents,
            pipeline_id,
            outcome: None,
            steps: 0,
            posting_url,
            current_url: None,
            application_started: false,
            saw_form: false,
            user_id,
            apply_run_id,
            cancelled: false,
            ai: None,
            system: String::new(),
            prepared_cv: None,
            prepared_cover_letter: None,
            required_gaps: Vec::new(),
        }
    }

    /// The first outcome wins, so a late tool, timeout, or guard cannot overwrite it.
    pub fn set_outcome(&mut self, outcome: ApplyOutcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
        }
    }
}

/// One gate per phase, shared with the tools. aisdk runs callbacks in a detached producer, so a
/// callback retained past the phase end must see a closed gate and refuse to act.
#[derive(Clone, Debug, Default)]
pub struct PhaseGate(Arc<AtomicBool>);

impl PhaseGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn stopper(&self) -> PhaseStop {
        PhaseStop(self.clone())
    }
}

/// Closes its gate when dropped, so every exit path out of a phase stops the tools.
pub struct PhaseStop(PhaseGate);

impl Drop for PhaseStop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

type Browser = Arc<Mutex<ApplyBrowser>>;
type State = Arc<Mutex<RunState>>;

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct SnapshotInput {}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ClickInput {
    #[serde(rename = "ref")]
    pub reference: u32,
    #[serde(default)]
    pub intent: Option<ClickIntent>,
    #[serde(default)]
    pub generation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct FillFieldsInput {
    pub fields: Vec<FieldValue>,
    #[serde(default)]
    pub generation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct FillFormInput {
    #[serde(default)]
    pub generation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct UploadInput {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub kind: String,
    #[serde(default)]
    pub generation: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct PrepareDocumentInput {
    pub kind: DocKind,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
struct DoneInput {
    status: ApplyStatus,
    message: String,
}

/// A ref is only safe to act on when the action carries the generation of the current snapshot.
pub fn generation_matches(generation: Option<&str>, latest: Option<&str>) -> bool {
    matches!(
        (generation, latest),
        (Some(generation), Some(latest)) if !latest.is_empty() && generation == latest
    )
}

pub fn tools(browser: Browser, state: State, gate: PhaseGate) -> Vec<Tool> {
    let context = laravel::context::Context::current().expect("apply tools run in a workflow step");

    vec![
        Tool {
            name: "snapshot".into(),
            description: "Snapshot the current page: URL, title, visible text, and interactive elements with stable refs. Call this after every navigation and before acting on a page.".into(),
            input_schema: schema_for!(SnapshotInput),
            execute: ToolExecute::from_async({
                let browser = browser.clone();
                let state = state.clone();
                let gate = gate.clone();
                let context = context.clone();

                move |_context, _input| {
                    let browser = browser.clone();
                    let state = state.clone();
                    let gate = gate.clone();
                    let context = context.clone();

                    async move {
                        guarded_tool(
                            state.clone(),
                            "snapshot",
                            context.clone(),
                            context
                            .scope(async move {
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(error) = step_budget(&state).await {
                                    return Ok(error);
                                }

                                let (target_id, snapshot) = {
                                    let mut browser = browser.lock().await;
                                    let target_id = browser.target_id();
                                    (target_id, browser.snapshot().await)
                                };

                                match snapshot {
                                    Ok(snapshot) => {
                                        {
                                            let mut state = state.lock().await;
                                            state.current_url = Some(snapshot.url.clone());
                                            state.saw_form |= snapshot.has_form;
                                            state.required_gaps = form::required_gaps(&snapshot);
                                        }

                                        if let Some(reason) = blocked_reason(&snapshot) {
                                            state.lock().await.set_outcome(ApplyOutcome {
                                                status: ApplyStatus::NeedsHuman,
                                                message: reason.clone(),
                                            });

                                            persist_tab(&state, &target_id, &snapshot.url).await;

                                            record(
                                                &state,
                                                format!("Needs you: {reason}"),
                                                Some(snapshot.url.clone()),
                                            )
                                            .await;

                                            Ok(error_json(reason))
                                        } else {
                                            Ok(json_string(&snapshot))
                                        }
                                    }
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        Ok(error_json(error))
                                    }
                                }
                            }),
                        )
                        .await
                    }
                }
            }),
        },
        Tool {
            name: "click".into(),
            description: "Click a control by its reference from the latest snapshot, passing that snapshot's generation. intent is required: open_application opens the application from the posting, advance_step moves through the application. Final submit controls are blocked and must be left for the human. Returns a fresh snapshot.".into(),
            input_schema: schema_for!(ClickInput),
            execute: ToolExecute::from_async({
                let browser = browser.clone();
                let state = state.clone();
                let gate = gate.clone();
                let context = context.clone();

                move |_context, input| {
                    let browser = browser.clone();
                    let state = state.clone();
                    let gate = gate.clone();
                    let context = context.clone();

                    async move {
                        guarded_tool(
                            state.clone(),
                            "click",
                            context.clone(),
                            context
                            .scope(async move {
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(error) = step_budget(&state).await {
                                    return Ok(error);
                                }

                                let input = match serde_json::from_value::<ClickInput>(input) {
                                    Ok(input) => input,
                                    Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                                };

                                let (started_before, posting_url, apply_run_id) = {
                                    let state = state.lock().await;
                                    (
                                        state.application_started,
                                        state.posting_url.clone(),
                                        state.apply_run_id,
                                    )
                                };

                                let result = {
                                    let mut browser = browser.lock().await;
                                    let (Some(element), Some(snapshot)) = (
                                        browser.element(input.reference).cloned(),
                                        browser.last_snapshot(),
                                    ) else {
                                        return Ok(error_json("Unknown ref; take a snapshot again."));
                                    };

                                    if !generation_matches(
                                        input.generation.as_deref(),
                                        Some(snapshot.generation.as_str()),
                                    ) {
                                        return Ok(error_json("Take a snapshot again."));
                                    }

                                    if is_consent_element(&element) {
                                        return Ok(error_json("Consent and legal choices are left for the human."));
                                    }

                                    if let ClickVerdict::Block(reason) =
                                        click_verdict(&element, input.intent, started_before, snapshot)
                                    {
                                        return Ok(error_json(reason));
                                    }

                                    let label: String = element.label.chars().take(120).collect();
                                    let apply = element.apply;
                                    let before_target = browser.target_id();
                                    let clicked = browser.click(input.reference).await;
                                    let after_target = browser.target_id();

                                    clicked.map(|snapshot| (apply, before_target, after_target, snapshot, label))
                                };

                                match result {
                                    Ok((apply, before_target, after_target, snapshot, label)) => {
                                        let just_started = {
                                            let mut state = state.lock().await;

                                            // An OpenApplication click can open the form in place,
                                            // so a marked apply control also starts the application.
                                            let just_started = !started_before
                                                && (apply
                                                    || (snapshot.url != posting_url && snapshot.has_form));

                                            state.application_started |= just_started;
                                            state.saw_form |= snapshot.has_form || just_started;
                                            state.current_url = Some(snapshot.url.clone());
                                            state.required_gaps = form::required_gaps(&snapshot);
                                            just_started
                                        };

                                        let blocked = blocked_reason(&snapshot);

                                        if after_target != before_target || blocked.is_some() {
                                            persist_tab(&state, &after_target, &snapshot.url).await;
                                        }

                                        if apply_run_id > 0
                                            && just_started
                                            && let Err(error) =
                                                apply_runs::set_application_started(apply_run_id, true).await
                                        {
                                            tracing::warn!(%error, "apply run application_started could not be persisted");
                                        }

                                        record(&state, format!("Clicked \"{label}\""), Some(snapshot.url.clone())).await;

                                        if let Some(reason) = blocked {
                                            state.lock().await.set_outcome(ApplyOutcome {
                                                status: ApplyStatus::NeedsHuman,
                                                message: reason.clone(),
                                            });

                                            Ok(error_json(reason))
                                        } else {
                                            Ok(json_string(&snapshot))
                                        }
                                    }
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        Ok(error_json(error))
                                    }
                                }
                            }),
                        )
                        .await
                    }
                }
            }),
        },
        Tool {
            name: "fill_fields".into(),
            description: "Fill fields by reference from the latest snapshot, passing that snapshot's generation. Text and select fields take a value; checkboxes and radios take checked. Consent, password, and file inputs are refused.".into(),
            input_schema: schema_for!(FillFieldsInput),
            execute: ToolExecute::from_async({
                let browser = browser.clone();
                let state = state.clone();
                let gate = gate.clone();
                let context = context.clone();

                move |_context, input| {
                    let browser = browser.clone();
                    let state = state.clone();
                    let gate = gate.clone();
                    let context = context.clone();

                    async move {
                        guarded_tool(
                            state.clone(),
                            "fill_fields",
                            context.clone(),
                            context
                            .scope(async move {
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(error) = step_budget(&state).await {
                                    return Ok(error);
                                }

                                let input = match serde_json::from_value::<FillFieldsInput>(input) {
                                    Ok(input) => input,
                                    Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                                };

                                let report = {
                                    let mut browser = browser.lock().await;

                                    if !generation_matches(
                                        input.generation.as_deref(),
                                        browser.last_snapshot().map(|snapshot| snapshot.generation.as_str()),
                                    ) {
                                        return Ok(error_json("Take a snapshot again."));
                                    }

                                    browser
                                        .fill_fields(&input.fields)
                                        .await
                                        .map(|report| {
                                            let gaps = browser
                                                .last_snapshot()
                                                .map(form::required_gaps)
                                                .unwrap_or_default();
                                            (report, gaps)
                                        })
                                };

                                match report {
                                    Ok((report, gaps)) => {
                                        let current_url = {
                                            let mut state = state.lock().await;
                                            state.required_gaps = gaps;
                                            state.current_url.clone()
                                        };
                                        record(&state, format!("Filled {} fields", report.filled), current_url).await;

                                        Ok(serde_json::json!({
                                            "ok": true,
                                            "filled": report.filled,
                                            "errors": report.errors,
                                        })
                                        .to_string())
                                    }
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        Ok(error_json(error))
                                    }
                                }
                            }),
                        )
                        .await
                    }
                }
            }),
        },
        Tool {
            name: "fill_form".into(),
            description: "Wait for the application form, build one complete plan for the whole form, fill and verify every field, and return the filled count, unresolved fields, and a fresh snapshot. Pass the latest snapshot's generation. Use once after reaching the form and preparing documents.".into(),
            input_schema: schema_for!(FillFormInput),
            execute: ToolExecute::from_async({
                let browser = browser.clone();
                let state = state.clone();
                let gate = gate.clone();
                let context = context.clone();

                move |_context, input| {
                    let browser = browser.clone();
                    let state = state.clone();
                    let gate = gate.clone();
                    let context = context.clone();

                    async move {
                        guarded_tool(
                            state.clone(),
                            "fill_form",
                            context.clone(),
                            context.scope(async move {
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(error) = step_budget(&state).await {
                                    return Ok(error);
                                }

                                let input = match serde_json::from_value::<FillFormInput>(input) {
                                    Ok(input) => input,
                                    Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                                };

                                {
                                    let browser = browser.lock().await;

                                    if !generation_matches(
                                        input.generation.as_deref(),
                                        browser.last_snapshot().map(|snapshot| snapshot.generation.as_str()),
                                    ) {
                                        return Ok(error_json("Take a snapshot again."));
                                    }
                                }

                                let (target_id, snapshot) = {
                                    let mut browser = browser.lock().await;
                                    let target_id = browser.target_id();
                                    (target_id, browser.wait_for_form(FORM_WAIT).await)
                                };

                                let snapshot = match snapshot {
                                    Ok(snapshot) => snapshot,
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        return Ok(error_json(error));
                                    }
                                };

                                {
                                    let mut state = state.lock().await;
                                    state.current_url = Some(snapshot.url.clone());
                                    state.saw_form |= snapshot.has_form;
                                    state.required_gaps = form::required_gaps(&snapshot);
                                }

                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(reason) = blocked_reason(&snapshot) {
                                    state.lock().await.set_outcome(ApplyOutcome {
                                        status: ApplyStatus::NeedsHuman,
                                        message: reason.clone(),
                                    });

                                    persist_tab(&state, &target_id, &snapshot.url).await;

                                    record(
                                        &state,
                                        format!("Needs you: {reason}"),
                                        Some(snapshot.url.clone()),
                                    )
                                    .await;

                                    return Ok(error_json(reason));
                                }

                                if !form::has_planner_fields(&snapshot) {
                                    return Ok(error_json("No form fields are visible on this page yet."));
                                }

                                let (ai, system, prepared_cv, prepared_cover_letter) = {
                                    let state = state.lock().await;
                                    (
                                        state.ai.clone(),
                                        state.system.clone(),
                                        state.prepared_cv.clone(),
                                        state.prepared_cover_letter.clone(),
                                    )
                                };

                                let Some(ai) = ai else {
                                    return Ok(error_json("AI is not available for form planning."));
                                };

                                let mut planner_system = system;
                                if let Some(text) = prepared_cv {
                                    planner_system.push_str("\n\nPREPARED CV TEXT:\n");
                                    planner_system.push_str(&text);
                                }
                                if let Some(text) = prepared_cover_letter {
                                    planner_system.push_str("\n\nPREPARED COVER LETTER TEXT:\n");
                                    planner_system.push_str(&text);
                                }

                                let plan = match form::plan_form(&ai, &planner_system, &snapshot).await {
                                    Ok(plan) => plan,
                                    Err(error) => {
                                        if let Some(error) = inactive_error(&state, &gate).await {
                                            return Ok(error);
                                        }
                                        record(&state, "Form plan failed", Some(snapshot.url.clone())).await;
                                        return Ok(error_json(format!(
                                            "The form plan could not be prepared: {error}"
                                        )));
                                    }
                                };

                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                let validated = form::validate_plan(&snapshot, plan);
                                let needed: HashSet<DocKind> = validated
                                    .writes
                                    .iter()
                                    .filter_map(|write| match write {
                                        PlannedWrite::Upload { kind, .. } => Some(*kind),
                                        _ => None,
                                    })
                                    .collect();
                                let mut uploads: HashMap<DocKind, PathBuf> = HashMap::new();

                                for kind in needed {
                                    if let Ok(path) = resolved_upload_path(&state, kind).await {
                                        uploads.insert(kind, path);
                                    }
                                }

                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                let executed = {
                                    let mut browser = browser.lock().await;
                                    let check_state = state.clone();
                                    let check_gate = gate.clone();
                                    form::execute_plan(&mut browser, &snapshot, validated, &uploads, move || {
                                        let state = check_state.clone();
                                        let gate = check_gate.clone();
                                        async move { inactive_error(&state, &gate).await.is_some() }
                                    })
                                    .await
                                };

                                match executed {
                                    Ok(result) if result.cancelled => Ok(error_json(CANCELLED)),
                                    Ok(result) => {
                                        {
                                            let mut state = state.lock().await;
                                            state.current_url = Some(result.snapshot.url.clone());
                                            state.saw_form |= result.snapshot.has_form;
                                            state.required_gaps = form::required_gaps(&result.snapshot);
                                        }

                                        record(
                                            &state,
                                            format!("Filled {} fields", result.filled),
                                            Some(result.snapshot.url.clone()),
                                        )
                                        .await;

                                        Ok(serde_json::json!({
                                            "ok": true,
                                            "filled": result.filled,
                                            "unresolved": result.unresolved,
                                            "snapshot": result.snapshot,
                                        })
                                        .to_string())
                                    }
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        Ok(error_json(error))
                                    }
                                }
                            }),
                        )
                        .await
                    }
                }
            }),
        },
        prepare_document_tool(state.clone(), gate.clone()),
        Tool {
            name: "upload".into(),
            description: "Upload the CV or cover letter PDF prepared by prepare_document to a file input reference from the latest snapshot, passing that snapshot's generation. kind is cv or cover_letter.".into(),
            input_schema: schema_for!(UploadInput),
            execute: ToolExecute::from_async({
                let browser = browser.clone();
                let state = state.clone();
                let gate = gate.clone();
                let context = context.clone();

                move |_context, input| {
                    let browser = browser.clone();
                    let state = state.clone();
                    let gate = gate.clone();
                    let context = context.clone();

                    async move {
                        guarded_tool(
                            state.clone(),
                            "upload",
                            context.clone(),
                            context
                            .scope(async move {
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                if let Some(error) = step_budget(&state).await {
                                    return Ok(error);
                                }

                                let input = match serde_json::from_value::<UploadInput>(input) {
                                    Ok(input) => input,
                                    Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                                };

                                let kind = match input.kind.as_str() {
                                    "cv" => DocKind::Cv,
                                    "cover_letter" => DocKind::CoverLetter,
                                    _ => return Ok(error_json("kind must be cv or cover_letter.")),
                                };

                                let path = match resolved_upload_path(&state, kind).await {
                                    Ok(path) => path,
                                    Err(error) => return Ok(error_json(error)),
                                };

                                // Rendering a pinned document may take a while; a stopped phase or
                                // a cancelled run must not upload it.
                                if let Some(error) = inactive_error(&state, &gate).await {
                                    return Ok(error);
                                }

                                let uploaded = {
                                    let mut browser = browser.lock().await;

                                    if !generation_matches(
                                        input.generation.as_deref(),
                                        browser.last_snapshot().map(|snapshot| snapshot.generation.as_str()),
                                    ) {
                                        return Ok(error_json("Take a snapshot again."));
                                    }

                                    browser.upload(input.reference, &path).await
                                };

                                match uploaded {
                                    Ok(UploadOutcome::Uploaded) => {
                                        let current_url = state.lock().await.current_url.clone();
                                        let step = match kind {
                                            DocKind::Cv => "Uploaded the CV",
                                            DocKind::CoverLetter => "Uploaded the cover letter",
                                        };
                                        record(&state, step, current_url).await;

                                        Ok(serde_json::json!({ "ok": true }).to_string())
                                    }
                                    Ok(UploadOutcome::Detached) => Ok(error_json(
                                        "The file input is no longer on the page; take a snapshot again.",
                                    )),
                                    Err(error) => {
                                        record_fatal(&state, &error).await;
                                        Ok(error_json(error))
                                    }
                                }
                            }),
                        )
                        .await
                    }
                }
            }),
        },
        done_tool(state.clone(), gate),
    ]
}

pub fn prepare_document_tool(state: State, gate: PhaseGate) -> Tool {
    let context = laravel::context::Context::current().expect("apply tools run in a workflow step");

    Tool {
        name: "prepare_document".into(),
        description: "Prepare the CV or cover letter for this application and return its text plus a ready upload for file inputs. Use the text for cover-letter or resume text fields. Call it after the application form is reached: prepare the cv always, and the cover_letter only when the form shows a cover-letter or proposal field.".into(),
        input_schema: schema_for!(PrepareDocumentInput),
        execute: ToolExecute::from_async(move |_context, input| {
            let context = context.clone();
            let state = state.clone();
            let gate = gate.clone();

            async move {
                guarded_tool(
                    state.clone(),
                    "prepare_document",
                    context.clone(),
                    context
                    .scope(async move {
                        if let Some(error) = inactive_error(&state, &gate).await {
                            return Ok(error);
                        }

                        if let Some(error) = step_budget(&state).await {
                            return Ok(error);
                        }

                        let input = match serde_json::from_value::<PrepareDocumentInput>(input) {
                            Ok(input) => input,
                            Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                        };

                        let (pipeline_id, base_cv_id) = {
                            let state = state.lock().await;
                            (state.pipeline_id, state.documents.base_cv_id)
                        };

                        let Some(base_cv_id) = base_cv_id else {
                            return Ok(error_json("The application has no evaluated base CV."));
                        };

                        let pipeline = match Pipeline::query()
                            .with(Pipeline::scan)
                            .find_or_fail(pipeline_id)
                            .await
                        {
                            Ok(pipeline) => pipeline,
                            Err(error) => return Ok(error_json(error)),
                        };

                        let prepared = match input.kind {
                            DocKind::Cv => documents::ensure_cv(&pipeline, base_cv_id).await,
                            DocKind::CoverLetter => {
                                documents::ensure_cover_letter(&pipeline, base_cv_id).await
                            }
                        };

                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(error) => {
                                let message = format!("The document could not be prepared: {error}");
                                state.lock().await.set_outcome(ApplyOutcome {
                                    status: ApplyStatus::Failed,
                                    message: message.clone(),
                                });
                                record(&state, "Document preparation failed", None).await;

                                return Ok(error_json(message));
                            }
                        };

                        // Generation can take a while. A phase stopped or cancelled meanwhile must
                        // not store the document or append a late timeline step.
                        if let Some(error) = inactive_error(&state, &gate).await {
                            return Ok(error);
                        }

                        {
                            let mut state = state.lock().await;

                            match prepared.kind {
                                DocKind::Cv => {
                                    state.documents.tailored_cv_id = Some(prepared.document_id);
                                    state.documents.cv_pdf = prepared.upload.clone();
                                    state.prepared_cv = Some(prepared.text.clone());
                                }
                                DocKind::CoverLetter => {
                                    state.documents.cover_letter_id = Some(prepared.document_id);
                                    state.documents.cover_letter_pdf = prepared.upload.clone();
                                    state.prepared_cover_letter = Some(prepared.text.clone());
                                }
                            }
                        }

                        // ensure_cv returns the pinned base id when the pipeline has no tailored CV.
                        let step = match prepared.kind {
                            DocKind::Cv if prepared.document_id == base_cv_id => "Used profile CV",
                            DocKind::Cv => "Reused tailored CV",
                            DocKind::CoverLetter if prepared.reused => "Reused cover letter",
                            DocKind::CoverLetter => "Generated cover letter",
                        };
                        let current_url = state.lock().await.current_url.clone();
                        record(&state, step, current_url).await;

                        Ok(serde_json::json!({
                            "kind": input.kind,
                            "document_id": prepared.document_id,
                            "reused": prepared.reused,
                            "text": prepared.text,
                            "upload_available": prepared.upload.is_some(),
                        })
                        .to_string())
                    }),
                )
                .await
            }
        }),
    }
}

pub fn done_tool(state: State, gate: PhaseGate) -> Tool {
    let context = laravel::context::Context::current().expect("apply tools run in a workflow step");

    Tool {
        name: "done".into(),
        description: "Finish the run with status ready, needs_human, or failed and a short message for the human. Always call this before you stop.".into(),
        input_schema: schema_for!(DoneInput),
        execute: ToolExecute::from_async(move |_context, input| {
            let context = context.clone();
            let state = state.clone();
            let gate = gate.clone();

            async move {
                guarded_tool(
                    state.clone(),
                    "done",
                    context.clone(),
                    context
                    .scope(async move {
                        if let Some(error) = inactive_error(&state, &gate).await {
                            return Ok(error);
                        }

                        let input = match serde_json::from_value::<DoneInput>(input) {
                            Ok(input) => input,
                            Err(error) => return Ok(error_json(format!("invalid tool input: {error}"))),
                        };

                        let (saw_form, application_started, steps, required_gaps) = {
                            let state = state.lock().await;
                            (
                                state.saw_form,
                                state.application_started,
                                state.steps,
                                state.required_gaps.clone(),
                            )
                        };

                        let outcome = if steps >= MAX_STEPS {
                            let message = end_without_outcome(&*state.lock().await).message;

                            ApplyOutcome {
                                status: ApplyStatus::Failed,
                                message,
                            }
                        } else if input.status == ApplyStatus::Ready && !(saw_form && application_started) {
                            return Ok(error_json(
                                "The application form has not been observed yet. Take a snapshot and keep working before reporting ready.",
                            ));
                        } else if input.status == ApplyStatus::Ready && !required_gaps.is_empty() {
                            return Ok(error_json(format!(
                                "Required fields are still empty: {}. Fill them or call done with needs_human.",
                                required_gaps.join(", ")
                            )));
                        } else {
                            ApplyOutcome {
                                status: input.status.clone(),
                                message: input.message.clone(),
                            }
                        };

                        let (status, message) = (outcome.status.clone(), outcome.message.clone());
                        state.lock().await.set_outcome(outcome);

                        let current_url = state.lock().await.current_url.clone();
                        record(
                            &state,
                            format!("Done: {} - {message}", status_label(status)),
                            current_url,
                        )
                        .await;

                        Ok(serde_json::json!({ "ok": true }).to_string())
                    }),
                )
                .await
            }
        }),
    }
}

/// Runs one tool body, turning a panic into a sanitized tool failure instead of a stream error.
/// The unwind branch restores the tool's Laravel context explicitly: aisdk runs callbacks in a
/// detached task, so `laravel::now()` in a timeline write would panic again without it.
pub async fn guarded_tool<F>(
    state: State,
    name: &str,
    context: laravel::context::Context,
    future: F,
) -> aisdk::core::tools::ToolOutput
where
    F: std::future::Future<Output = aisdk::core::tools::ToolOutput> + Send,
{
    match AssertUnwindSafe(future).catch_unwind().await {
        Ok(output) => output,
        Err(_) => {
            let step = format!("Tool {name} failed unexpectedly");
            let state = state.clone();

            context
                .scope(async move {
                    let current_url = state.lock().await.current_url.clone();
                    record(&state, step, current_url).await;
                })
                .await;

            Ok(error_json("The tool failed unexpectedly."))
        }
    }
}

/// Refuses side effects unless the phase is live and the durable run still accepts work.
/// A failed status read refuses too: a retained callback must fail closed.
pub async fn ensure_active(gate: &PhaseGate, apply_run_id: i64) -> Result<(), String> {
    if gate.is_stopped() {
        return Err(error_json(CANCELLED));
    }

    if apply_run_id <= 0 {
        return Ok(());
    }

    match ApplyRun::find(apply_run_id).await {
        Ok(Some(run)) if matches!(run.status, ApplyRunStatus::Running | ApplyRunStatus::Queued) => Ok(()),
        Ok(_) => Err(error_json(CANCELLED)),
        Err(error) => {
            tracing::warn!(%error, "apply run status check failed");
            Err(error_json("The run state could not be checked; refusing the action."))
        }
    }
}

/// Refuses a tool call when the phase is over or the durable run no longer accepts work.
async fn inactive_error(state: &Mutex<RunState>, gate: &PhaseGate) -> Option<String> {
    let apply_run_id = state.lock().await.apply_run_id;

    match ensure_active(gate, apply_run_id).await {
        Ok(()) => None,
        Err(error) => {
            if apply_run_id > 0 && apply_runs::cancelled(apply_run_id).await.unwrap_or(false) {
                state.lock().await.cancelled = true;
            }

            Some(error)
        }
    }
}

/// Resolves the file the upload tool should attach: a rendered pinned document first (rendered on
/// demand from its stored row, never regenerated), then the legacy prepared files.
pub async fn resolved_upload_path(state: &State, kind: DocKind) -> Result<std::path::PathBuf, String> {
    let (documents, files, pipeline_id, base_cv_id) = {
        let state = state.lock().await;
        (
            state.documents.clone(),
            state.files.clone(),
            state.pipeline_id,
            state.documents.base_cv_id,
        )
    };

    let prepared = match kind {
        DocKind::Cv => documents.cv_pdf.clone(),
        DocKind::CoverLetter => documents.cover_letter_pdf.clone(),
    };

    if let Some(path) = prepared
        && tokio::fs::metadata(&path).await.is_ok()
    {
        return Ok(path);
    }

    let pinned = match kind {
        DocKind::Cv => documents.tailored_cv_id.is_some(),
        DocKind::CoverLetter => documents.cover_letter_id.is_some(),
    };

    if pinned {
        let Some(base_cv_id) = base_cv_id else {
            return Err("The application has no evaluated base CV.".into());
        };

        let pipeline = Pipeline::query()
            .with(Pipeline::scan)
            .find_or_fail(pipeline_id)
            .await
            .map_err(|error| error.to_string())?;

        let prepared = match kind {
            DocKind::Cv => documents::ensure_cv(&pipeline, base_cv_id).await,
            DocKind::CoverLetter => documents::ensure_cover_letter(&pipeline, base_cv_id).await,
        }
        .map_err(|error| format!("The document could not be prepared: {error}"))?;

        let Some(path) = prepared.upload.clone() else {
            return Err("Prepare the document first.".into());
        };

        {
            let mut state = state.lock().await;

            match kind {
                DocKind::Cv => {
                    state.documents.tailored_cv_id = Some(prepared.document_id);
                    state.documents.cv_pdf = Some(path.clone());
                }
                DocKind::CoverLetter => {
                    state.documents.cover_letter_id = Some(prepared.document_id);
                    state.documents.cover_letter_pdf = Some(path.clone());
                }
            }
        }

        return Ok(path);
    }

    let Some(path) = documents::upload_path(&documents, &files, kind) else {
        return Err("Prepare the document first.".into());
    };

    if tokio::fs::metadata(path).await.is_err() {
        return Err("Prepare the document first.".into());
    }

    Ok(path.to_path_buf())
}

async fn step_budget(state: &Mutex<RunState>) -> Option<String> {
    {
        let mut state = state.lock().await;
        state.steps += 1;
    }

    (state.lock().await.steps >= MAX_STEPS).then(|| error_json("Step budget exhausted. Call done."))
}

/// Persists the owned tab before any handoff, so Resume finds the page the human sees.
async fn persist_tab(state: &Mutex<RunState>, target_id: &str, url: &str) {
    let run_id = state.lock().await.apply_run_id;

    if run_id > 0
        && let Err(error) = apply_runs::touch_tab(run_id, target_id, Some(url)).await
    {
        tracing::warn!(%error, "apply run tab could not be persisted");
    }
}

/// Appends a timeline step for a run, releasing the state lock before the database write.
async fn record(state: &Mutex<RunState>, step: impl Into<String>, url: Option<String>) {
    let (run_id, step) = {
        let state = state.lock().await;
        (state.apply_run_id, step.into())
    };

    if run_id > 0
        && let Err(error) = apply_runs::record_step(run_id, step, url).await
    {
        tracing::warn!(%error, "apply run step could not be recorded");
    }
}

fn status_label(status: ApplyStatus) -> &'static str {
    match status {
        ApplyStatus::Ready => "ready",
        ApplyStatus::NeedsHuman => "needs_human",
        ApplyStatus::Failed => "failed",
    }
}

/// A browser failure ends the run as `failed` unless a guard outcome already exists.
async fn record_fatal(state: &Mutex<RunState>, error: &ApplyError) {
    if let ApplyError::Browser(message) = error {
        state.lock().await.set_outcome(ApplyOutcome {
            status: ApplyStatus::Failed,
            message: message.clone(),
        });
    }
}

fn json_string(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(error_json)
}

fn error_json(message: impl std::fmt::Display) -> String {
    serde_json::json!({
        "ok": false,
        "error": message.to_string(),
    })
    .to_string()
}
