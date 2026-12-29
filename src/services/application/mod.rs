pub mod browser;
pub mod documents;
pub mod files;
pub mod form;
pub mod prompt;
pub mod tabs;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ::url::Url;
use aisdk::core::{LanguageModelStreamChunkType, Message, StreamTextResponse, UserMessage};
use futures::StreamExt;
use tokio::sync::Mutex;

use crate::models::ApplyRun;
use crate::services::ai::{STREAM_INCOMPLETE, StreamWatch, stream_failed_message};
use crate::services::application::browser::{ApplyBrowser, ensure_visible};
use crate::services::application::files::ApplyFiles;
use crate::services::application::tabs::TabResolution;
use crate::services::application::tools::{MAX_STEPS, PhaseGate, RunState, tools};
use crate::services::browser::{BrowserHandle, BrowserSettings};
use crate::services::job_scan::ai::{AiClient, AiError};
use crate::support::apply_runs;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Documents {
    pub base_cv_id: Option<u64>,
    pub tailored_cv_id: Option<u64>,
    pub cover_letter_id: Option<u64>,
    pub cv_pdf: Option<PathBuf>,
    pub cover_letter_pdf: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStatus {
    Ready,
    NeedsHuman,
    Failed,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ApplyOutcome {
    pub status: ApplyStatus,
    pub message: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ApplySession {
    pub posting_url: String,
    pub url: String,
    pub target_id: Option<String>,
    pub application_started: bool,
    pub system: String,
    pub files: ApplyFiles,
    #[serde(default)]
    pub documents: Documents,
    #[serde(default)]
    pub last_blocker: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ApplyPhase {
    pub outcome: ApplyOutcome,
    pub session: ApplySession,
    pub cancelled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("This pipeline has no scan evaluation yet.")]
    MissingEvaluation,
    #[error("No CV. Add one in the CV editor.")]
    NoCv,
    #[error("The generated documents belong to a different CV profile. Regenerate them for the evaluated profile.")]
    ProfileMismatch,
    #[error("An application is already running.")]
    AlreadyRunning { run_id: Option<i64> },
    #[error("This job has already been applied to.")]
    AlreadyApplied,
    #[error("Apply needs a visible Chrome window. Set BROWSER_WINDOW=visible or minimized.")]
    Headless,
    #[error("Only public http(s) URLs are supported.")]
    NonPublicUrl,
    #[error("The application tab was closed. Start Apply again.")]
    TabClosed,
    #[error("More than one page looks like your application. Close the extra tabs in Chrome, then click Resume.")]
    AmbiguousTabs,
    #[error("{0}")]
    Browser(String),
    #[error("{0}")]
    Ai(String),
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for ApplyError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

impl From<AiError> for ApplyError {
    fn from(error: AiError) -> Self {
        Self::Ai(error.to_string())
    }
}

pub const AMBIGUOUS_TABS_SERVER_MESSAGE: &str = "More than one page looks like your application. Close the extra tabs in Chrome, then reload this page to verify the application tab.";

/// Ambiguous-tab guidance for the active surface: desktop keeps the Resume
/// instruction, while server owners reload to re-verify the hidden Resume button.
pub fn ambiguous_tabs_message() -> String {
    if crate::config::services::server_mode() {
        AMBIGUOUS_TABS_SERVER_MESSAGE.to_string()
    } else {
        ApplyError::AmbiguousTabs.to_string()
    }
}

pub const MAX_APPLY_TIME: Duration = Duration::from_secs(8 * 60);

const START_INSTRUCTION: &str = "Fill the application for this job. Start with a snapshot, open the application form from the posting, then prepare the documents. Stop before the final submit.";

const RESUME_INSTRUCTION: &str = "The human finished the blocking step. Take a snapshot first and continue the same application. Do not start over. Stop before the final submit.";

pub fn resume_instruction(last_blocker: Option<&str>) -> String {
    match last_blocker {
        Some(blocker) => format!(
            "{RESUME_INSTRUCTION} Previous blocker: {}. Check whether it is still present before acting.",
            blocker.trim().trim_end_matches('.')
        ),
        None => RESUME_INSTRUCTION.to_string(),
    }
}

/// Read-only verification that a resume still has its live application tab.
/// Connects only to an existing verified browser path; never launches Chrome.
pub async fn verify_live_tab(
    settings: &BrowserSettings,
    saved_target: Option<&str>,
    last_url: Option<&str>,
    posting_url: &str,
) -> Result<TabResolution, String> {
    let Some(handle) = BrowserHandle::open_existing(settings).await? else {
        return Ok(TabResolution::Missing);
    };
    let tabs = handle.tabs().await?;
    Ok(tabs::resolve(saved_target, last_url, posting_url, &tabs))
}

/// Bounded, non-mutating variant for GET/detail rendering. It never replaces
/// the process-global browser host and caps waiting at one second.
pub async fn verify_live_tab_readonly(
    settings: &BrowserSettings,
    saved_target: Option<&str>,
    last_url: Option<&str>,
    posting_url: &str,
) -> Result<TabResolution, String> {
    let Some(tabs) = BrowserHandle::read_existing_tabs(settings, Duration::from_secs(1)).await? else {
        return Ok(TabResolution::Missing);
    };
    Ok(tabs::resolve(saved_target, last_url, posting_url, &tabs))
}

pub async fn run_phase(
    ai: &AiClient,
    settings: &BrowserSettings,
    mut session: ApplySession,
    resume: bool,
    apply_run_id: i64,
    user_id: u64,
) -> Result<ApplyPhase, ApplyError> {
    ensure_visible(settings)?;

    let posting_url = Url::parse(&session.posting_url).map_err(|_| ApplyError::NonPublicUrl)?;

    let row = if apply_run_id > 0 {
        ApplyRun::find(apply_run_id).await?
    } else {
        None
    };

    let pipeline_id = row.as_ref().map_or(0, |run| run.pipeline_id);

    // A resumed phase, or a legacy session without a pin, rebuilds document ids from the
    // pipeline; an earlier phase's PDF paths may be stale.
    if pipeline_id > 0 && (resume || session.documents.base_cv_id.is_none()) {
        session.documents = documents::reload(pipeline_id, session.documents.base_cv_id).await?;
    }

    let pre_state = RunState::for_run(
        session.files.clone(),
        session.posting_url.clone(),
        user_id,
        apply_run_id,
        pipeline_id,
        session.documents.clone(),
    );

    if apply_run_id > 0 && apply_runs::cancelled(apply_run_id).await? {
        return Ok(ApplyPhase {
            outcome: end_without_outcome(&pre_state),
            session,
            cancelled: true,
        });
    }

    let saved_target = row
        .as_ref()
        .and_then(|run| run.target_id.clone())
        .or_else(|| session.target_id.clone());

    let last_url = row
        .as_ref()
        .and_then(|run| run.current_url.clone())
        .or_else(|| Some(session.url.clone()));

    let browser = if resume {
        let handle = BrowserHandle::open(settings).await.map_err(ApplyError::Browser)?;
        let tabs = handle.tabs().await.map_err(ApplyError::Browser)?;

        let target = match tabs::resolve(
            saved_target.as_deref(),
            last_url.as_deref(),
            &session.posting_url,
            &tabs,
        ) {
            TabResolution::Missing => {
                return Ok(needs_human(session, ApplyError::TabClosed.to_string()));
            }
            TabResolution::Ambiguous => {
                return Ok(needs_human(session, ambiguous_tabs_message()));
            }
            TabResolution::Saved => saved_target.clone().unwrap_or_default(),
            TabResolution::Continuation(target) => target,
        };

        match ApplyBrowser::attach(settings, &target, &posting_url).await {
            Ok(browser) => browser,
            Err(ApplyError::TabClosed) => {
                return Ok(needs_human(session, ApplyError::TabClosed.to_string()));
            }
            Err(error) => return Err(error),
        }
    } else {
        ApplyBrowser::open(settings, &posting_url).await?
    };

    let browser = Arc::new(Mutex::new(browser));

    {
        let browser = browser.lock().await;
        session.target_id = Some(browser.target_id());
        session.url = browser.last_url().unwrap_or_else(|| session.url.clone());
    }

    let resumed = browser.lock().await.resumed();

    if apply_run_id > 0 {
        apply_runs::touch_tab(
            apply_run_id,
            session.target_id.as_deref().unwrap_or(""),
            Some(session.url.as_str()),
        )
        .await?;
    }

    if resumed {
        session.application_started =
            row.as_ref().is_some_and(|run| run.application_started) || session.application_started;

        let (last_url, has_form) = {
            let browser = browser.lock().await;
            (
                browser.last_url(),
                browser.last_snapshot().is_some_and(|snapshot| snapshot.has_form),
            )
        };

        if has_form
            && last_url
                .as_deref()
                .is_some_and(|url| !tabs::same_page_url(url, &session.posting_url))
        {
            session.application_started = true;

            if apply_run_id > 0 {
                apply_runs::set_application_started(apply_run_id, true).await?;
            }
        }
    } else {
        session.application_started = false;

        if apply_run_id > 0 {
            apply_runs::set_application_started(apply_run_id, false).await?;
        }
    }

    if apply_run_id > 0 {
        let step = if !resume {
            "Opened the posting"
        } else if resumed {
            "Resumed the application"
        } else {
            "Opened the posting again"
        };

        apply_runs::record_step(apply_run_id, step, Some(session.url.clone())).await?;
    }

    let mut state = RunState::for_run(
        session.files.clone(),
        session.posting_url.clone(),
        user_id,
        apply_run_id,
        pipeline_id,
        session.documents.clone(),
    );
    state.application_started = session.application_started;
    state.saw_form = session.application_started;
    state.ai = Some(Arc::new(ai.clone()));
    state.system = session.system.clone();
    let state = Arc::new(Mutex::new(state));

    let instruction = if resume {
        resume_instruction(session.last_blocker.as_deref())
    } else {
        START_INSTRUCTION.to_string()
    };

    let gate = PhaseGate::new();
    let _stopper = gate.stopper();

    let run = tokio::time::timeout(MAX_APPLY_TIME, async {
        let tools = tools(browser.clone(), state.clone(), gate.clone());

        let response = ai
            .stream_chat(
                session.system.clone(),
                vec![Message::User(UserMessage::new(instruction))],
                tools,
            )
            .await?;

        consume_phase_stream(response, state.clone()).await
    })
    .await;

    gate.stop();

    if let Ok(Err(error)) = run {
        return Err(error);
    }

    let outcome = {
        let state = state.lock().await;

        state.outcome.clone().unwrap_or_else(|| end_without_outcome(&state))
    };

    {
        let mut state = state.lock().await;
        state.set_outcome(outcome.clone());
        session.application_started = state.application_started;
        session.documents = state.documents.clone();
    }

    {
        let browser = browser.lock().await;
        session.url = browser.last_url().unwrap_or_else(|| session.url.clone());
        session.target_id = Some(browser.target_id());
    }

    let cancelled = {
        let cancelled = state.lock().await.cancelled;
        cancelled || (apply_run_id > 0 && apply_runs::cancelled(apply_run_id).await?)
    };

    Ok(ApplyPhase {
        outcome,
        session,
        cancelled,
    })
}

/// Consumes one Apply phase stream until a tool reports the outcome, the run is
/// cancelled, or the stream fails. A stream that ends without a terminal event
/// and without an outcome is interrupted: it must not be treated as a clean
/// finish, and the phase gate stopping afterwards refuses late tool callbacks.
pub async fn consume_phase_stream(
    mut response: StreamTextResponse,
    state: Arc<Mutex<RunState>>,
) -> Result<(), ApplyError> {
    let mut watch = StreamWatch::default();
    let mut stream_failed = false;

    {
        let stream = &mut response.stream;
        while let Some(chunk) = stream.next().await {
            if let Err(error) = watch.observe(&chunk) {
                return Err(ApplyError::Ai(error.into()));
            }

            match chunk {
                LanguageModelStreamChunkType::ToolCallEnd(_) => {
                    let state = state.lock().await;
                    if state.outcome.is_some() || state.cancelled {
                        break;
                    }
                }
                LanguageModelStreamChunkType::Failed(_) => {
                    stream_failed = true;
                    break;
                }
                LanguageModelStreamChunkType::Incomplete(_) => {
                    return Err(ApplyError::Ai(STREAM_INCOMPLETE.into()));
                }
                _ => {}
            }
        }
    }

    if stream_failed {
        return Err(ApplyError::Ai(stream_failed_message(&response).await));
    }

    if let Err(error) = watch.finish() {
        let state = state.lock().await;
        if state.outcome.is_none() && !state.cancelled {
            return Err(ApplyError::Ai(error.into()));
        }
    }

    Ok(())
}

fn needs_human(session: ApplySession, message: String) -> ApplyPhase {
    ApplyPhase {
        outcome: ApplyOutcome {
            status: ApplyStatus::NeedsHuman,
            message,
        },
        session,
        cancelled: false,
    }
}

/// The agent hung up without reporting an outcome. That is a technical failure, not a request
/// for the human: a stream EOF, a tool panic, or an exhausted step budget must say so.
pub fn end_without_outcome(state: &RunState) -> ApplyOutcome {
    let message = if state.steps >= MAX_STEPS {
        "The agent used its step budget without reporting an outcome."
    } else {
        "The agent stopped without reporting an outcome. Check the tab in Chrome before starting again."
    };

    ApplyOutcome {
        status: ApplyStatus::Failed,
        message: message.into(),
    }
}
