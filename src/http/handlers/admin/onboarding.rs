use laravel::inertia::{self, Page};
use laravel::prelude::*;
use laravel::validation::InvalidInput;

use crate::config::services::Ai;
use crate::http::handlers::admin::requests::onboarding::UpdateOnboarding;
use crate::http::handlers::admin::service_actions::maintenance_http_error;
use crate::models::{LocalWorkspace, OnboardingStep, User};
use crate::services::ai::AiClient;
use crate::standalone::server::MaintenanceLock;

/// Session key holding the live wizard attempt nonce. The nonce lives
/// only in the owner's session (never in the persisted checkpoint):
/// minting a fresh one on reopen invalidates every historic form.
pub(crate) const ATTEMPT_KEY: &str = "onboarding_attempt";

pub(crate) fn ensure_attempt(session: &Session) -> String {
    match session.get::<String>(ATTEMPT_KEY) {
        Some(attempt) if !attempt.is_empty() => attempt,
        _ => mint_attempt(session),
    }
}

pub(crate) fn mint_attempt(session: &Session) -> String {
    let attempt = laravel::str::random(64);
    session.put(ATTEMPT_KEY, attempt.clone());
    attempt
}

pub(crate) fn clear_attempt(session: &Session) {
    session.forget(ATTEMPT_KEY);
}

/// Server-side view of "AI is already configured", shared by the
/// checkpoint transitions and the wizard profile save so a PDF-branch
/// user (who had to configure AI to generate the draft) skips the AI
/// step without trusting any client hint.
pub(crate) fn ai_configured() -> bool {
    let ai = laravel::config().section::<Ai>().clone();
    AiClient::new(&ai).is_ok()
}

async fn owner_workspace(user: &User) -> laravel::Result<LocalWorkspace> {
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    Ok(workspace)
}

pub(crate) fn field_error(field: &str, message: &str) -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add(field, message);
    errors.into()
}

/// The server-derived target for one action. `next` walks the steps in
/// order (Profile goes straight to Browser when AI is already set);
/// `skip` from Welcome is the full skip to Complete, from later steps
/// it skips just that step; `finish` completes from Preferences;
/// `reopen` restarts a completed workspace at Welcome.
fn target(
    expected: OnboardingStep,
    action: &str,
    branch: Option<&str>,
    configured: bool,
) -> laravel::Result<OnboardingStep> {
    let after_profile = if branch == Some("pdf") || configured {
        OnboardingStep::Browser
    } else {
        OnboardingStep::Ai
    };
    match action {
        "next" => Ok(match expected {
            OnboardingStep::Welcome => OnboardingStep::Profile,
            OnboardingStep::Profile => after_profile,
            OnboardingStep::Ai => OnboardingStep::Browser,
            OnboardingStep::Browser => OnboardingStep::Preferences,
            OnboardingStep::Preferences | OnboardingStep::Complete => OnboardingStep::Complete,
        }),
        "skip" => Ok(match expected {
            OnboardingStep::Welcome | OnboardingStep::Preferences => OnboardingStep::Complete,
            OnboardingStep::Profile => after_profile,
            OnboardingStep::Ai => OnboardingStep::Browser,
            OnboardingStep::Browser => OnboardingStep::Preferences,
            OnboardingStep::Complete => OnboardingStep::Complete,
        }),
        "finish" => match expected {
            OnboardingStep::Preferences | OnboardingStep::Complete => Ok(OnboardingStep::Complete),
            _ => Err(field_error("action", "Finish setup from the final step.")),
        },
        "back" => Ok(match expected {
            OnboardingStep::Welcome | OnboardingStep::Complete => expected,
            OnboardingStep::Profile => OnboardingStep::Welcome,
            OnboardingStep::Ai => OnboardingStep::Profile,
            OnboardingStep::Browser => OnboardingStep::Ai,
            OnboardingStep::Preferences => OnboardingStep::Browser,
        }),
        "reopen" => match expected {
            OnboardingStep::Complete => Ok(OnboardingStep::Welcome),
            _ => Err(field_error("action", "Only a completed setup can be reopened.")),
        },
        _ => Err(field_error("action", "Choose a known setup action.")),
    }
}

pub async fn show(Authenticated(user): Authenticated<User>, session: Session) -> laravel::Result<Page> {
    let workspace = owner_workspace(&user).await?;
    let wizard_attempt = (!workspace.onboarding_step.is_complete()).then(|| ensure_attempt(&session));
    let panels = crate::http::handlers::admin::settings::panels_for(&user).await?;
    let browser_detected = if crate::config::services::server_mode() {
        // On the server, only Chrome with a configured display is usable; the
        // browser panel/onboarding copy separately reports missing Chrome vs display.
        panels.settings.browser.state.as_deref() == Some("ready")
    } else {
        panels.settings.browser.executable.is_some() || panels.settings.browser.detected_executable.is_some()
    };

    Ok(inertia::render(
        "admin/Onboarding",
        inertia::props! {
            step => workspace.onboarding_step,
            wizard_attempt,
            aiConfigured => ai_configured(),
            browserDetected => browser_detected,
            panels,
        },
    ))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    session: Session,
    Valid(input): Valid<UpdateOnboarding>,
) -> laravel::Result<Redirect> {
    let _workspace = owner_workspace(&user).await?;
    let _maintenance = if crate::config::services::server_mode() {
        let Some(config) = crate::config::services::local_config_dir() else {
            laravel::abort!(404);
        };
        Some(MaintenanceLock::try_acquire(&config).map_err(maintenance_http_error)?)
    } else {
        None
    };
    match input.branch.as_deref() {
        None | Some("pdf" | "json" | "manual" | "scratch") => {}
        Some(_) => return Err(field_error("branch", "Choose a known profile branch.")),
    }
    let next = target(
        input.expected_step,
        &input.action,
        input.branch.as_deref(),
        ai_configured(),
    )?;
    let advanced = LocalWorkspace::advance(user.id, input.expected_step, next).await?;
    if !advanced {
        return Ok(Redirect::back().with("status", "Setup has already moved on. Refresh to see the current step."));
    }

    Ok(match input.action.as_str() {
        "reopen" => {
            mint_attempt(&session);
            Redirect::to("/admin/onboarding")
        }
        _ if next.is_complete() => {
            clear_attempt(&session);
            Redirect::to("/admin")
        }
        _ => Redirect::to("/admin/onboarding"),
    })
}
