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
use crate::standalone::restore::{self, MaintenanceOutcome};
use crate::standalone::server::{MaintenanceError, MaintenanceLock, MaintenanceOperation};
use crate::standalone::settings::Settings;
use crate::standalone::storage::StorageKind;
use crate::standalone::transfer::{TransferError, TransferStore};
use crate::standalone::updates::{self, Phase, ReleaseKey, Target};

pub(crate) fn maintenance_http_error(error: MaintenanceError) -> laravel::Error {
    let status = match error {
        MaintenanceError::Busy => StatusCode::CONFLICT,
        MaintenanceError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    laravel::Error::new(status, std::io::Error::other(error.code()))
}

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

/// Sanitized server maintenance state: the last known restore outcome
/// (key/message only, never paths or secrets) and whether a claimed
/// restore/update operation is still pending. Read-only and available
/// while maintenance is in progress.
#[derive(Serialize)]
pub struct ServerMaintenanceView {
    pub last_result: Option<MaintenanceOutcome>,
    pub pending: Option<&'static str>,
    pub credential_cleanup_pending: bool,
}

pub async fn server_maintenance(Authenticated(user): Authenticated<User>) -> laravel::Result<Response> {
    if !crate::config::services::server_mode() {
        laravel::abort!(404);
    }
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    let Some(config) = local_config_dir() else {
        laravel::abort!(404);
    };
    let last_result = restore::load_maintenance_outcome(&config)
        .map_err(|_| laravel::Error::new(503, std::io::Error::other("maintenance result unavailable")))?;
    let pending = MaintenanceLock::read_operation_marker(&config)
        .map_err(maintenance_http_error)?
        .map(MaintenanceOperation::key);
    let credential_cleanup_pending = restore::pending_credential_cleanup(&config)
        .map_err(|_| laravel::Error::new(503, std::io::Error::other("restore maintenance state is unavailable")))?
        .is_some();
    Ok(Json(ServerMaintenanceView {
        last_result,
        pending,
        credential_cleanup_pending,
    })
    .into_response()
    .with_header("cache-control", "private, no-store"))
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

#[derive(Debug)]
enum ClaimConfirmFailure {
    Transfer(TransferError),
    Conflict,
    DigestMismatch,
}

struct RestoreClaimGuard<'a> {
    store: &'a TransferStore,
    id: String,
    active: bool,
}

impl Drop for RestoreClaimGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.store.release_restore_claim(&self.id);
        }
    }
}

/// Synchronous post-validation unit run on a blocking task: claim Ready,
/// verify the source digest, deliver ConfirmRestore, and leave the slot
/// terminal/released on every failure. Because it has no async awaits and
/// owns the claim guard, dropping the HTTP request future cannot strand a
/// Restoring slot.
#[allow(clippy::too_many_arguments)]
fn claim_and_send_restore(
    config: std::path::PathBuf,
    generation: String,
    pending_dir: std::path::PathBuf,
    source: std::path::PathBuf,
    expected_digest: String,
    transfer_id: String,
    owner_id: u64,
    audience: String,
    epoch: i64,
    revision: u64,
    maintenance: MaintenanceLock,
) -> Result<(), ClaimConfirmFailure> {
    let store = TransferStore::new(&config, &generation).map_err(ClaimConfirmFailure::Transfer)?;
    let slot = store.slot_paths(&transfer_id).map_err(ClaimConfirmFailure::Transfer)?;
    if slot.upload_zip != source {
        return Err(ClaimConfirmFailure::Conflict);
    }
    store
        .claim_ready_import_for(&transfer_id, owner_id, &audience, epoch, revision, &source)
        .map_err(ClaimConfirmFailure::Transfer)?;
    let mut guard = RestoreClaimGuard {
        store: &store,
        id: transfer_id.clone(),
        active: true,
    };
    let digest_ok = restore::file_digest(&source)
        .map(|digest| digest == expected_digest)
        .unwrap_or(false);
    if !digest_ok {
        if store.fail_restore(&transfer_id, "restore_failed").is_ok() {
            guard.active = false;
            let _ = restore::clear_pending(&pending_dir);
            let _ = restore::store_maintenance_outcome(&config, &restore::restore_failed_outcome());
        } else if store.release_restore_claim(&transfer_id).is_ok() {
            guard.active = false;
        }
        return Err(ClaimConfirmFailure::DigestMismatch);
    }
    if Control::new(config.clone()).send(Action::ConfirmRestore).is_err() {
        if store.release_restore_claim(&transfer_id).is_ok() {
            guard.active = false;
        }
        return Err(ClaimConfirmFailure::Transfer(TransferError::Storage(
            std::io::Error::other("restore confirmation unavailable"),
        )));
    }
    guard.active = false;
    maintenance.persist_marker();
    Ok(())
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
            MaintenanceLock::check_idle(&config).map_err(maintenance_http_error)?;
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
    let maintenance = if server {
        Some(
            MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Restore)
                .map_err(maintenance_http_error)?,
        )
    } else {
        None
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
        let config_for_task = config.clone();
        let pending_dir = dir.clone();
        let source = pending.source.clone();
        let expected_digest = pending.digest.clone();
        let transfer_id = transfer_id.to_owned();
        let owner_id = workspace.user_id;
        let epoch = workspace.session_epoch;
        let revision = settings.revision;
        let maintenance = maintenance.expect("server restore holds maintenance lock");
        let outcome = tokio::task::spawn_blocking(move || {
            claim_and_send_restore(
                config_for_task,
                generation,
                pending_dir,
                source,
                expected_digest,
                transfer_id,
                owner_id,
                audience,
                epoch,
                revision,
                maintenance,
            )
        })
        .await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(ClaimConfirmFailure::Transfer(error))) => return Err(transfer_http_error(error)),
            Ok(Err(ClaimConfirmFailure::Conflict)) => laravel::abort!(409),
            Ok(Err(ClaimConfirmFailure::DigestMismatch)) => laravel::abort!(409),
            Err(_) => laravel::abort!(503),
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
    let config = crate::config::services::local_config_dir();
    if server
        && matches!(
            action,
            "restart" | "check-updates" | "dismiss-update" | "download-update" | "install-update"
        )
        && let Some(config) = config.as_deref()
    {
        MaintenanceLock::check_idle(config).map_err(maintenance_http_error)?;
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
        ) || ((action.starts_with("move-") || action.starts_with("open-")) && action != "open-browser"))
    {
        laravel::abort!(403);
    }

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
        if server && matches!(action, "test-browser" | "open-browser") {
            MaintenanceLock::check_idle(&config).map_err(maintenance_http_error)?;
        }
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
        if matches!(control_action, Action::Restart | Action::InstallUpdate(_)) {
            let Some(password) = input.current_password.as_deref() else {
                let mut errors = InvalidInput::new();
                let message = if control_action == Action::Restart {
                    "Enter your current password to restart services."
                } else {
                    "Enter your current password to install the update."
                };
                errors.add("current_password", message);
                return Err(errors.into());
            };
            let password = laravel::hash::Password::from(password);
            crate::http::middleware::confirm_owner_password(&user, &password).await?;
        }
    }

    let Some(config) = config else {
        laravel::abort!(404);
    };
    let _maintenance = if server {
        Some(MaintenanceLock::try_acquire(&config).map_err(maintenance_http_error)?)
    } else {
        None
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::transfer::{TransferState, TransferStore};
    use std::time::{Duration, Instant};

    struct Fixture {
        _dir: tempfile::TempDir,
        config: std::path::PathBuf,
        generation: String,
        id: String,
        audience: String,
        source: std::path::PathBuf,
        digest: String,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("config");
        let generation = "restore-claim-generation-0001".to_string();
        let generation_dir = config.join("generations").join(&generation);
        std::fs::create_dir_all(generation_dir.join("inbox")).expect("generation dir");
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
        )
        .expect("sysinfo");
        let started = system
            .process(sysinfo::Pid::from(std::process::id() as usize))
            .expect("own process")
            .start_time();
        std::fs::write(
            generation_dir.join("generation.json"),
            serde_json::json!({
                "version": 1,
                "generation": generation,
                "owner_pid": std::process::id(),
                "owner_started": started,
            })
            .to_string(),
        )
        .expect("generation marker");
        std::fs::write(config.join("active-generation"), format!("{generation}\n")).expect("active generation");
        let audience = "a".repeat(32);
        let bytes = b"restore-archive-bytes".to_vec();
        let store = TransferStore::new(&config, &generation).expect("store");
        let view = store
            .begin_import(1, &audience, 0, 0, bytes.len() as u64)
            .expect("begin import");
        let view = store.append(&view.id, 0, &bytes).expect("append");
        let source = store.slot_paths(&view.id).expect("slot").upload_zip;
        let digest = restore::file_digest(&source).expect("digest");
        store.complete_import(&view.id).expect("ready");
        Fixture {
            _dir: dir,
            config,
            generation,
            id: view.id,
            audience,
            source,
            digest,
        }
    }

    fn inbox_count(config: &std::path::Path, generation: &str) -> usize {
        std::fs::read_dir(config.join("generations").join(generation).join("inbox"))
            .map(|entries| entries.filter_map(Result::ok).count())
            .unwrap_or(0)
    }

    #[test]
    fn claim_and_send_finalizes_digest_mismatch_and_delivery_failure() {
        let success = fixture();
        let maintenance = MaintenanceLock::try_begin_operation(&success.config, MaintenanceOperation::Restore)
            .expect("maintenance marker");
        claim_and_send_restore(
            success.config.clone(),
            success.generation.clone(),
            success.config.join("generations").join(&success.generation),
            success.source.clone(),
            success.digest.clone(),
            success.id.clone(),
            1,
            success.audience.clone(),
            0,
            0,
            maintenance,
        )
        .expect("claim and send");
        assert_eq!(
            MaintenanceLock::read_operation_marker(&success.config).expect("marker"),
            Some(MaintenanceOperation::Restore)
        );
        let store = TransferStore::new(&success.config, &success.generation).expect("store");
        assert_eq!(store.view(&success.id).expect("view").state, TransferState::Restoring);
        assert_eq!(inbox_count(&success.config, &success.generation), 1);

        let mismatch = fixture();
        let maintenance = MaintenanceLock::try_begin_operation(&mismatch.config, MaintenanceOperation::Restore)
            .expect("maintenance marker");
        let result = claim_and_send_restore(
            mismatch.config.clone(),
            mismatch.generation.clone(),
            mismatch.config.join("generations").join(&mismatch.generation),
            mismatch.source.clone(),
            "0".repeat(64),
            mismatch.id.clone(),
            1,
            mismatch.audience.clone(),
            0,
            0,
            maintenance,
        );
        assert!(matches!(result, Err(ClaimConfirmFailure::DigestMismatch)));
        let store = TransferStore::new(&mismatch.config, &mismatch.generation).expect("store");
        let view = store.view(&mismatch.id).expect("view");
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("restore_failed"));
        assert_eq!(
            restore::load_maintenance_outcome(&mismatch.config)
                .expect("outcome")
                .expect("stored")
                .key,
            "restore_failed"
        );
        assert_eq!(inbox_count(&mismatch.config, &mismatch.generation), 0);
        assert_eq!(
            MaintenanceLock::read_operation_marker(&mismatch.config).expect("marker"),
            None,
            "failed claim clears the persisted operation marker"
        );

        let unavailable = fixture();
        std::fs::write(unavailable.config.join("active-generation"), "bad-generation").expect("break control");
        let maintenance = MaintenanceLock::try_begin_operation(&unavailable.config, MaintenanceOperation::Restore)
            .expect("maintenance marker");
        let result = claim_and_send_restore(
            unavailable.config.clone(),
            unavailable.generation.clone(),
            unavailable.config.join("generations").join(&unavailable.generation),
            unavailable.source.clone(),
            unavailable.digest.clone(),
            unavailable.id.clone(),
            1,
            unavailable.audience.clone(),
            0,
            0,
            maintenance,
        );
        assert!(matches!(result, Err(ClaimConfirmFailure::Transfer(_))));
        let store = TransferStore::new(&unavailable.config, &unavailable.generation).expect("store");
        assert_eq!(
            store.view(&unavailable.id).expect("view").state,
            TransferState::Ready,
            "Control delivery failure releases the claim back to Ready"
        );
        assert_eq!(inbox_count(&unavailable.config, &unavailable.generation), 0);
    }

    #[test]
    fn dropped_blocking_handle_still_completes_claim_digest_and_delivery() {
        let fixture = fixture();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let config = fixture.config.clone();
            let generation = fixture.generation.clone();
            let generation_dir = config.join("generations").join(&generation);
            let source = fixture.source.clone();
            let digest = fixture.digest.clone();
            let id = fixture.id.clone();
            let audience = fixture.audience.clone();
            let maintenance = MaintenanceLock::try_begin_operation(&config, MaintenanceOperation::Restore)
                .expect("maintenance marker");
            let handle = tokio::task::spawn_blocking(move || {
                claim_and_send_restore(
                    config,
                    generation,
                    generation_dir,
                    source,
                    digest,
                    id,
                    1,
                    audience,
                    0,
                    0,
                    maintenance,
                )
            });
            drop(handle);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if inbox_count(&fixture.config, &fixture.generation) == 1 {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "dropped blocking task still delivers restore"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let store = TransferStore::new(&fixture.config, &fixture.generation).expect("store");
        assert_eq!(store.view(&fixture.id).expect("view").state, TransferState::Restoring);
        assert_eq!(inbox_count(&fixture.config, &fixture.generation), 1);
    }
}
