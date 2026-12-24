use laravel::prelude::*;
use laravel::validation::{InvalidInput, ValidRequest};
use serde::Serialize;

use crate::config::services::{RuntimePaths, local_config_dir, local_generation};
use crate::http::handlers::admin::requests::settings::ServiceAction;
use crate::http::handlers::admin::settings::resolved_paths;
use crate::models::{LocalSession, LocalWorkspace, User};
use crate::services::browser::{BrowserHandle, BrowserSettings, owned_browser};
use crate::standalone::backup::BackupSummary;
use crate::standalone::control::{Action, Control};
use crate::standalone::restore;
use crate::standalone::settings::Settings;
use crate::standalone::storage::StorageKind;
use crate::standalone::transfer::{TransferError, TransferStore};
use crate::standalone::updates::{self, Phase, ReleaseKey, Target};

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
    let debug_port = laravel::config().section::<crate::config::services::Scan>().debug_port;
    crate::standalone::settings::automation_browser_settings(settings, paths.browser_profile, debug_port)
        .map_err(|message| laravel::Error::new(500, std::io::Error::other(message)))
}

async fn server_browser_action(
    action: &str,
    id: String,
    browser: &BrowserSettings,
) -> laravel::Result<Json<ServiceActionAccepted>> {
    if action == "test-browser"
        && let Some(config) = crate::config::services::local_config_dir()
    {
        // Explicit Test browser resets the supervisor's browser retry
        // backoff and requests an immediate health check.
        let _ = Control::new(config).send(Action::Retry);
    }
    let accepted = |status: &str, message: Option<String>, running: bool| {
        Json(ServiceActionAccepted {
            id: id.clone(),
            action: action.to_string(),
            status: status.to_string(),
            message,
            executable: None,
            detected_executable: None,
            browser_running: Some(running),
        })
    };
    let executable_ready = browser.executable.as_ref().is_some_and(|path| path.is_file());
    if !executable_ready {
        return Ok(accepted(
            "missing",
            Some(
                "No Chrome/Chromium was detected. Install Chrome or Chromium, then try again; HTTP scanning and the CV editor still work."
                    .to_string(),
            ),
            false,
        ));
    }
    if crate::config::services::server_display().is_none() {
        return Ok(accepted(
            "unavailable",
            Some(
                "No server display is configured. Start the display service, then retry; HTTP scanning and the editor still work."
                    .to_string(),
            ),
            false,
        ));
    }
    if action == "detect-browser" {
        let running = owned_browser(browser).await.unwrap_or(None).is_some();
        return Ok(accepted("detected", None, running));
    }
    match BrowserHandle::open(browser).await {
        Ok(handle) => {
            let failed = match action {
                "open-browser" => handle.show_existing_or_blank().await.is_err(),
                _ => handle.pages().await.is_err(),
            };
            let message = if failed {
                Some(
                    "The automation browser did not complete the manual check. Check the server display and retry; HTTP scanning and the editor still work."
                        .to_string(),
                )
            } else if action == "open-browser" {
                Some(
                    "Opened the server browser profile. Open remote Chrome on the server display, sign in manually, then retry the blocked scan or Apply run; submitting applications stays manual."
                        .to_string(),
                )
            } else {
                None
            };
            Ok(accepted(if failed { "failed" } else { "ok" }, message, true))
        }
        Err(_) => Ok(accepted(
            "failed",
            Some(
                "The automation browser is unavailable. Check the server display and retry; HTTP scanning and the editor still work."
                    .to_string(),
            ),
            false,
        )),
    }
}

async fn browser_action(action: &str, settings: &Settings) -> laravel::Result<Json<ServiceActionAccepted>> {
    let id = operation_id()?;
    let browser = match browser_settings(settings) {
        Ok(browser) => browser,
        Err(_) if crate::config::services::server_mode() => {
            return Ok(Json(ServiceActionAccepted {
                id,
                action: action.to_string(),
                status: "unavailable".to_string(),
                message: Some(
                    "The automation browser is unavailable. Check the server display and retry; HTTP scanning and the editor still work."
                        .to_string(),
                ),
                executable: None,
                detected_executable: None,
                browser_running: Some(false),
            }));
        }
        Err(error) => return Err(error),
    };
    if crate::config::services::server_mode() {
        return server_browser_action(action, id, &browser).await;
    }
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
                        "open-browser" => handle.show_existing_or_blank().await.err(),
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

fn transfer_http_error(error: TransferError) -> laravel::Error {
    let status = match error {
        TransferError::NotFound
        | TransferError::InvalidId
        | TransferError::InvalidGeneration
        | TransferError::GenerationMissing
        | TransferError::Expired => StatusCode::NOT_FOUND,
        TransferError::RevisionConflict | TransferError::Conflict | TransferError::Active => StatusCode::CONFLICT,
        TransferError::InvalidInput | TransferError::PasswordRequired => StatusCode::UNPROCESSABLE_ENTITY,
        TransferError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        TransferError::InsufficientSpace => StatusCode::INSUFFICIENT_STORAGE,
        TransferError::Corrupt | TransferError::Unsafe | TransferError::Storage(_) => StatusCode::SERVICE_UNAVAILABLE,
    };
    laravel::Error::new(status, std::io::Error::other(error.code()))
}

pub async fn restore_preview(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Json<RestorePreviewView>> {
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
    if crate::config::services::server_mode() {
        let metadata = std::fs::symlink_metadata(&pending.source)
            .map_err(|_| laravel::Error::new(409, std::io::Error::other("restore preview is no longer valid")))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(laravel::Error::new(
                409,
                std::io::Error::other("restore preview is no longer valid"),
            ));
        }
        let Some(generation) = local_generation() else {
            laravel::abort!(404);
        };
        let Some(audience) = LocalSession::current(&request) else {
            laravel::abort!(404);
        };
        let store = TransferStore::new(&config, &generation).map_err(transfer_http_error)?;
        let revision = pending.settings_revision;
        let bound = store
            .ready_import_for_source(
                &pending.source,
                workspace.user_id,
                &audience,
                workspace.session_epoch,
                revision,
            )
            .map_err(transfer_http_error)?;
        if bound.is_none() {
            laravel::abort!(404);
        }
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

async fn confirm_restore(
    user: &User,
    input: &ServiceAction,
    request: &Request,
) -> laravel::Result<Json<ServiceActionAccepted>> {
    let workspace = LocalWorkspace::owner().await?;
    let server = crate::config::services::server_mode();
    if workspace.user_id != user.id {
        if server {
            laravel::abort!(404);
        }
        laravel::abort!(403);
    }
    if server {
        if let Some(config) = local_config_dir() {
            match restore::pending_credential_cleanup(&config) {
                Ok(Some(_)) => {
                    return Err(laravel::Error::new(
                        409,
                        std::io::Error::other("old workspace credential cleanup is pending"),
                    ));
                }
                Err(_) => {
                    return Err(laravel::Error::new(
                        503,
                        std::io::Error::other("restore maintenance state is unavailable"),
                    ));
                }
                Ok(None) => {}
            }
        }
        let Some(password) = input.current_password.as_deref() else {
            let mut errors = InvalidInput::new();
            errors.add(
                "current_password",
                "Enter your current password to restore the workspace.",
            );
            return Err(errors.into());
        };
        let password = laravel::hash::Password::from(password);
        crate::http::middleware::confirm_owner_password(user, &password).await?;
    } else if workspace.password_enabled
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
    let transfer_id = if server {
        let Some(transfer_id) = input.transfer_id.as_deref().filter(|id| !id.is_empty()) else {
            let mut errors = InvalidInput::new();
            errors.add(
                "transfer_id",
                "Restore confirmation requires the workspace transfer id.",
            );
            return Err(errors.into());
        };
        Some(transfer_id)
    } else {
        None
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
    if let Some(transfer_id) = transfer_id {
        let Some(generation) = local_generation() else {
            laravel::abort!(404);
        };
        let Some(audience) = LocalSession::current(request) else {
            laravel::abort!(404);
        };
        let store = TransferStore::new(&config, &generation).map_err(transfer_http_error)?;
        let slot = store.slot_paths(transfer_id).map_err(transfer_http_error)?;
        if slot.upload_zip != pending.source {
            laravel::abort!(409);
        }
        // Atomic once-only claim binds the exact login, epoch, revision and
        // preview source before the supervisor is signalled.
        store
            .claim_ready_import_for(
                transfer_id,
                workspace.user_id,
                &audience,
                workspace.session_epoch,
                settings.revision,
                &pending.source,
            )
            .map_err(transfer_http_error)?;
        let source = pending.source.clone();
        let expected_digest = pending.digest.clone();
        let digest_ok = tokio::task::spawn_blocking(move || {
            restore::file_digest(&source)
                .map(|digest| digest == expected_digest)
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
        if !digest_ok {
            let _ = store.fail_restore(transfer_id, "restore_failed");
            let _ = restore::clear_pending(&dir);
            let _ = restore::store_maintenance_outcome(&config, &restore::restore_failed_outcome());
            laravel::abort!(409);
        }
        if Control::new(config).send(Action::ConfirmRestore).is_err() {
            let _ = store.release_restore_claim(transfer_id);
            laravel::abort!(503);
        }
        return Ok(Json(ServiceActionAccepted {
            id: operation_id()?,
            action: "confirm-restore".to_string(),
            status: "accepted".to_string(),
            message: None,
            executable: None,
            detected_executable: None,
            browser_running: None,
        }));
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

fn update_version_key(input: &ServiceAction) -> laravel::Result<ReleaseKey> {
    match input.update_version.as_deref().and_then(updates::release_key) {
        Some(key) => Ok(key),
        None => {
            let mut errors = InvalidInput::new();
            errors.add("update_version", "A valid update version is required.");
            Err(errors.into())
        }
    }
}

fn shown_release(config: &std::path::Path, key: ReleaseKey) -> Option<(String, Target)> {
    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let slug = updates::configured_repository(runtime.release_repository.as_deref())?;
    let current = updates::current_version()?;
    let target = Target::current()?;
    let state = updates::load_state(config);
    let notice = updates::available_notice(&state, &slug, &current, target)?;
    (updates::release_key(&notice.version) == Some(key)).then_some((notice.version, target))
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    input: ValidRequest<ServiceAction>,
) -> laravel::Result<Json<ServiceActionAccepted>> {
    let action = input.action.trim();
    let server = crate::config::services::server_mode();
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        if server && action == "confirm-restore" {
            laravel::abort!(404);
        }
        laravel::abort!(403);
    }

    if action == "confirm-restore" {
        if server && !Action::ConfirmRestore.allowed_on_server() {
            laravel::abort!(403);
        }
        return confirm_restore(&user, &input, input.request()).await;
    }
    if server
        && (matches!(
            action,
            "quit"
                | "force-quit"
                | "open-dashboard"
                | "open-logs"
                | "export-workspace"
                | "inspect-workspace"
                | "clear-cache"
                | "install-update"
        ) || ((action.starts_with("move-") || action.starts_with("open-")) && action != "open-browser"))
    {
        laravel::abort!(403);
    }
    let config = crate::config::services::local_config_dir();

    let control_action = match action {
        "restart" => Some(Action::Restart),
        "check-updates" => Some(Action::CheckUpdates),
        "dismiss-update" => Some(Action::DismissUpdate(update_version_key(&input)?)),
        "download-update" => {
            let key = update_version_key(&input)?;
            let Some(config) = config.as_deref() else {
                laravel::abort!(404);
            };
            if shown_release(config, key).is_none() {
                laravel::abort!(409);
            }
            Some(Action::DownloadUpdate(key))
        }
        "install-update" => {
            let key = update_version_key(&input)?;
            let Some(config) = config.as_deref() else {
                laravel::abort!(404);
            };
            let Some((version, target)) = shown_release(config, key) else {
                laravel::abort!(409);
            };
            let ready = matches!(
                updates::load_state(config).phase,
                Phase::Ready(stage) if stage.version == version && stage.asset == target.asset_name()
            );
            if !ready {
                laravel::abort!(409);
            }
            Some(Action::InstallUpdate(key))
        }
        "quit" => Some(Action::Quit),
        "open-dashboard" => Some(Action::OpenDashboard),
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

    if server {
        if !control_action.allowed_on_server() {
            laravel::abort!(403);
        }
        if control_action == Action::Restart {
            let Some(password) = input.current_password.as_deref() else {
                let mut errors = InvalidInput::new();
                errors.add("current_password", "Enter your current password to restart services.");
                return Err(errors.into());
            };
            let password = laravel::hash::Password::from(password);
            crate::http::middleware::confirm_owner_password(&user, &password).await?;
        }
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
