use std::time::Duration;

use laravel::prelude::*;
use laravel::validation::InvalidInput;
use serde::Serialize;

use crate::config::services::{RuntimePaths, local_config_dir, local_generation};
use crate::http::handlers::admin::requests::settings::ServiceAction;
use crate::http::handlers::admin::settings::resolved_paths;
use crate::models::{LocalWorkspace, User};
use crate::services::browser::{BrowserHandle, BrowserSettings, BrowserWindow, owned_browser};
use crate::standalone::backup::BackupSummary;
use crate::standalone::control::{Action, Control};
use crate::standalone::restore;
use crate::standalone::settings::Settings;
use crate::standalone::storage::StorageKind;

/// Accepted service/browser operation. `id` is an opaque accepted
/// operation identifier; control actions are fire-and-forget through
/// the supervisor inbox, browser actions report their real outcome.
#[derive(Serialize)]
pub struct ServiceActionAccepted {
    pub id: String,
    pub action: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_running: Option<bool>,
}

fn operation_id() -> laravel::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| laravel::Error::new(500, std::io::Error::other("random generation failed")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn detected() -> Option<std::path::PathBuf> {
    chromiumoxide::detection::default_executable(Default::default()).ok()
}

fn browser_settings(settings: &Settings) -> laravel::Result<BrowserSettings> {
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let paths = resolved_paths(settings, &runtime);
    let executable = settings.browser_executable.clone().or_else(detected);
    Ok(BrowserSettings {
        window: BrowserWindow::parse(settings.browser_window.as_str())
            .map_err(|message| laravel::Error::new(500, std::io::Error::other(message)))?,
        profile_dir: paths.browser_profile,
        executable,
        ws_url: None,
        debug_port: settings.ports.chrome,
        timeout: Duration::from_secs(settings.browser_timeout_seconds.max(1) as u64),
        settle: Duration::from_millis(settings.browser_settle_ms as u64),
        no_sandbox: false,
        user_agent: None,
    })
}

async fn browser_action(action: &str, settings: &Settings) -> laravel::Result<Json<ServiceActionAccepted>> {
    let id = operation_id()?;
    let browser = browser_settings(settings)?;
    match action {
        "detect-browser" => {
            let found = detected();
            let running = owned_browser(&browser).await.unwrap_or(None).is_some();
            let status = if found.is_some() { "detected" } else { "missing" };
            Ok(Json(ServiceActionAccepted {
                id,
                action: action.to_string(),
                status: status.to_string(),
                message: if found.is_some() {
                    None
                } else {
                    Some(
                        "No Chrome/Chromium was detected. Install Chrome or Chromium; HTTP scanning and the CV editor still work."
                            .to_string(),
                    )
                },
                executable: browser
                    .executable
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                detected_executable: found.map(|path| path.to_string_lossy().into_owned()),
                browser_running: Some(running),
            }))
        }
        "test-browser" | "open-browser" => {
            if browser.executable.is_none() {
                return Ok(Json(ServiceActionAccepted {
                    id,
                    action: action.to_string(),
                    status: "missing".to_string(),
                    message: Some(
                        "No Chrome/Chromium was detected. Install Chrome or Chromium, then try again; nothing was launched."
                            .to_string(),
                    ),
                    executable: None,
                    detected_executable: detected().map(|path| path.to_string_lossy().into_owned()),
                    browser_running: Some(false),
                }));
            }
            match BrowserHandle::open(&browser).await {
                Ok(handle) => {
                    let message = match action {
                        "open-browser" => match handle.new_page("about:blank").await {
                            Ok(page) => {
                                let _ = handle.show(&page).await;
                                None
                            }
                            Err(error) => Some(format!("Browser opened but the profile page failed: {error}")),
                        },
                        _ => match handle.pages().await {
                            Ok(_) => None,
                            Err(error) => Some(format!("Browser connected but listing pages failed: {error}")),
                        },
                    };
                    Ok(Json(ServiceActionAccepted {
                        id,
                        action: action.to_string(),
                        status: "ok".to_string(),
                        message,
                        executable: browser
                            .executable
                            .as_ref()
                            .map(|path| path.to_string_lossy().into_owned()),
                        detected_executable: detected().map(|path| path.to_string_lossy().into_owned()),
                        browser_running: Some(true),
                    }))
                }
                Err(error) => Ok(Json(ServiceActionAccepted {
                    id,
                    action: action.to_string(),
                    status: "failed".to_string(),
                    message: Some(format!(
                        "The dedicated browser could not be opened: {error}. HTTP scanning and the editor still work."
                    )),
                    executable: browser
                        .executable
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                    detected_executable: detected().map(|path| path.to_string_lossy().into_owned()),
                    browser_running: Some(false),
                })),
            }
        }
        _ => unreachable!("allowlisted by caller"),
    }
}

/// Public-safe view of the supervisor's pending restore preview: the
/// server-issued binding (id, digest, revision) plus counts/date and
/// warnings. The chosen source path never leaves the supervisor.
#[derive(Serialize)]
pub struct RestorePreviewView {
    pub id: String,
    pub digest: String,
    pub version: u16,
    pub created_at: String,
    pub uncompressed_size: u64,
    pub revision: u64,
    pub summary: BackupSummary,
    pub warnings: Vec<String>,
}

fn restore_preview_dir() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let config = local_config_dir()?;
    let generation = local_generation()?;
    if !crate::standalone::control::valid_generation_id(&generation) {
        return None;
    }
    let dir = config
        .join(crate::standalone::control::GENERATIONS_DIR)
        .join(generation);
    Some((config, dir))
}

fn current_settings(config: &std::path::Path) -> laravel::Result<Settings> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(laravel::Error::new(500, error)),
    }
}

pub async fn restore_preview(Authenticated(user): Authenticated<User>) -> laravel::Result<Json<RestorePreviewView>> {
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    let Some((config, dir)) = restore_preview_dir() else {
        laravel::abort!(404);
    };
    let Some(pending) = restore::load_pending(&dir)
        .map_err(|_| laravel::Error::new(409, std::io::Error::other("restore preview is no longer valid")))?
    else {
        laravel::abort!(404);
    };
    if pending.owner_id != user.id {
        laravel::abort!(403);
    }
    if pending.settings_revision != current_settings(&config)?.revision {
        laravel::abort!(409);
    }
    Ok(Json(RestorePreviewView {
        id: pending.preview_id,
        digest: pending.digest,
        version: pending.archive_version,
        created_at: pending.created_at,
        uncompressed_size: pending.uncompressed_size,
        revision: pending.settings_revision,
        summary: pending.summary,
        warnings: pending.warnings,
    }))
}

async fn confirm_restore(user: &User, input: &ServiceAction) -> laravel::Result<Json<ServiceActionAccepted>> {
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    // Replacing the whole workspace is a credential-level act: while
    // password protection is on, the current password must be
    // re-entered (same gate as the password settings themselves).
    if workspace.password_enabled
        && !matches!(&input.current_password, Some(current) if laravel::hash::check(current.as_str(), &user.password).await)
    {
        let mut errors = InvalidInput::new();
        errors.add("current_password", "The password is incorrect.");
        return Err(errors.into());
    }
    let (Some(preview_id), Some(digest), Some(revision)) = (&input.preview_id, &input.digest, input.revision) else {
        let mut errors = InvalidInput::new();
        errors.add(
            "digest",
            "Preview confirmation requires the preview id, digest, and revision.",
        );
        return Err(errors.into());
    };
    let Some((config, dir)) = restore_preview_dir() else {
        laravel::abort!(404);
    };
    let settings = current_settings(&config)?;
    // Binding check server-side: the stored preview must belong to
    // this owner, still match the current settings revision, and
    // equal the id/digest/revision the caller confirmed against.
    let pending = restore::verify_pending(&dir, user.id, settings.revision)
        .map_err(|_| laravel::Error::new(409, std::io::Error::other("restore preview is no longer valid")))?;
    if pending.preview_id != *preview_id || pending.digest != *digest || pending.settings_revision != revision {
        laravel::abort!(409);
    }
    if Control::new(config).send(Action::ConfirmRestore).is_err() {
        laravel::abort!(503);
    }
    Ok(Json(ServiceActionAccepted {
        id: operation_id()?,
        action: "confirm-restore".to_string(),
        status: "accepted".to_string(),
        message: None,
        executable: None,
        detected_executable: None,
        browser_running: None,
    }))
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<ServiceAction>,
) -> laravel::Result<Json<ServiceActionAccepted>> {
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }

    let action = input.action.trim();
    if action == "confirm-restore" {
        return confirm_restore(&user, &input).await;
    }
    let config = crate::config::services::local_config_dir();

    // Dismissing is a pure persisted-state write in the supervisor's
    // config root; the supervisor reads the same file for tray/status.
    if action == "dismiss-update" {
        let Some(config) = config else {
            laravel::abort!(404);
        };
        if crate::standalone::updates::dismiss(&config).is_err() {
            laravel::abort!(500);
        }
        return Ok(Json(ServiceActionAccepted {
            id: operation_id()?,
            action: action.to_string(),
            status: "accepted".to_string(),
            message: None,
            executable: None,
            detected_executable: None,
            browser_running: None,
        }));
    }

    let control_action = match action {
        "restart" => Some(Action::Restart),
        "check-updates" => Some(Action::CheckUpdates),
        "quit" => Some(Action::Quit),
        "open-dashboard" => Some(Action::OpenDashboard),
        "lock" => Some(Action::Lock),
        "open-logs" => Some(Action::OpenLogs),
        "export-workspace" => Some(Action::ExportWorkspace),
        "inspect-workspace" => Some(Action::InspectWorkspace),
        "clear-cache" => Some(Action::ClearCache),
        _ if action.starts_with("move-") || action.starts_with("open-") => {
            let kind = match &action[5..] {
                "data" => Some(StorageKind::Data),
                "database" => Some(StorageKind::Database),
                "browser_profile" => Some(StorageKind::BrowserProfile),
                "cache" => Some(StorageKind::Cache),
                "documents" => Some(StorageKind::Documents),
                _ => None,
            };
            kind.map(if action.starts_with("move-") {
                Action::Relocate
            } else {
                Action::OpenStorage
            })
        }
        _ => None,
    };

    if matches!(action, "detect-browser" | "test-browser" | "open-browser") {
        let Some(config) = config else {
            laravel::abort!(404);
        };
        let settings = match Settings::load(&config) {
            Ok(settings) => settings,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(error) => return Err(laravel::Error::new(500, error)),
        };
        return browser_action(action, &settings).await;
    }

    let Some(control_action) = control_action else {
        let mut errors = InvalidInput::new();
        errors.add("action", "Unknown service action.");
        return Err(errors.into());
    };

    if action == "lock" {
        LocalWorkspace::lock_owner().await?;
    }

    let Some(config) = config else {
        laravel::abort!(404);
    };
    // No live supervisor generation is an honest 503, never a fake
    // accepted success.
    if Control::new(config).send(control_action).is_err() {
        laravel::abort!(503);
    }

    Ok(Json(ServiceActionAccepted {
        id: operation_id()?,
        action: action.to_string(),
        status: "accepted".to_string(),
        message: None,
        executable: None,
        detected_executable: None,
        browser_running: None,
    }))
}
