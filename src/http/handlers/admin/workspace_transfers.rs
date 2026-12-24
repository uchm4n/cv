use std::path::{Path, PathBuf};

use laravel::http::NoContent;
use laravel::prelude::*;
use laravel::validation::{InvalidInput, ValidRequest};

use crate::config::services::{local_config_dir, local_generation};
use crate::http::handlers::admin::requests::workspace_transfers::{BeginWorkspaceTransfer, UploadWorkspaceChunk};
use crate::http::handlers::admin::service_actions::maintenance_http_error;
use crate::models::{LocalSession, LocalWorkspace, User};
use crate::standalone::server::MaintenanceLock;
use crate::standalone::settings::Settings;
use crate::standalone::transfer::{MAX_CHUNK_BYTES, TransferError, TransferState, TransferStore, TransferView};

struct Caller {
    owner_id: u64,
    audience: String,
    epoch: i64,
    revision: u64,
    config: PathBuf,
    generation: String,
}

impl Caller {
    fn store(&self) -> Result<TransferStore, TransferError> {
        TransferStore::new(&self.config, &self.generation)
    }
}

fn settings_revision(config: &Path) -> laravel::Result<u64> {
    match Settings::load(config) {
        Ok(settings) => Ok(settings.revision),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(laravel::Error::new(500, error)),
    }
}

async fn caller(user: &User, request: &Request) -> laravel::Result<Caller> {
    if !crate::config::services::server_mode() {
        laravel::abort!(404);
    }
    let workspace = LocalWorkspace::owner().await?;
    if workspace.user_id != user.id {
        laravel::abort!(403);
    }
    let Some(audience) = LocalSession::current(request) else {
        laravel::abort!(404);
    };
    let Some(config) = local_config_dir() else {
        laravel::abort!(404);
    };
    let Some(generation) = local_generation() else {
        laravel::abort!(404);
    };
    let revision = settings_revision(&config)?;
    Ok(Caller {
        owner_id: user.id,
        audience,
        epoch: workspace.session_epoch,
        revision,
        config,
        generation,
    })
}

fn invalid_field(field: &str, message: &str) -> laravel::Error {
    let mut errors = InvalidInput::new();
    errors.add(field, message);
    errors.into()
}

fn transfer_status(error: &TransferError) -> StatusCode {
    match error {
        TransferError::NotFound
        | TransferError::InvalidId
        | TransferError::InvalidGeneration
        | TransferError::GenerationMissing
        | TransferError::Expired => StatusCode::NOT_FOUND,
        TransferError::PasswordRequired | TransferError::InvalidInput => StatusCode::UNPROCESSABLE_ENTITY,
        TransferError::Active | TransferError::Conflict | TransferError::RevisionConflict => StatusCode::CONFLICT,
        TransferError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        TransferError::InsufficientSpace => StatusCode::INSUFFICIENT_STORAGE,
        TransferError::Corrupt | TransferError::Unsafe | TransferError::Storage(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn transfer_error(error: TransferError) -> laravel::Error {
    let status = transfer_status(&error);
    laravel::Error::new(status, std::io::Error::other(error.code()))
}

fn private_json(view: TransferView, status: StatusCode) -> Response {
    Json(view)
        .into_response()
        .with_status(status)
        .with_header("cache-control", "private, no-store")
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    input: ValidRequest<BeginWorkspaceTransfer>,
) -> laravel::Result<Response> {
    let caller = caller(&user, input.request()).await?;
    match input.kind.trim() {
        "export" => {
            let Some(password) = input.current_password.as_ref() else {
                return Err(invalid_field(
                    "current_password",
                    "Enter your current password to export the workspace.",
                ));
            };
            MaintenanceLock::check_idle(&caller.config).map_err(maintenance_http_error)?;
            crate::http::middleware::confirm_owner_password(&user, password).await?;
            let _maintenance = MaintenanceLock::try_acquire(&caller.config).map_err(maintenance_http_error)?;
            let store = caller.store().map_err(transfer_error)?;
            let view = store
                .begin_export(caller.owner_id, &caller.audience, caller.epoch, caller.revision, true)
                .map_err(transfer_error)?;
            Ok(private_json(view, StatusCode::ACCEPTED))
        }
        "import" => {
            let Some(size) = input.size else {
                return Err(invalid_field("size", "The size field is required."));
            };
            if size == 0 {
                return Err(invalid_field("size", "The archive size must be positive."));
            }
            MaintenanceLock::check_idle(&caller.config).map_err(maintenance_http_error)?;
            match crate::standalone::restore::pending_credential_cleanup(&caller.config) {
                Ok(Some(_)) => {
                    return Err(laravel::Error::new(
                        StatusCode::CONFLICT,
                        std::io::Error::other("old workspace credential cleanup is pending"),
                    ));
                }
                Err(_) => {
                    return Err(laravel::Error::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        std::io::Error::other("restore maintenance state is unavailable"),
                    ));
                }
                Ok(None) => {}
            }
            let _maintenance = MaintenanceLock::try_acquire(&caller.config).map_err(maintenance_http_error)?;
            let store = caller.store().map_err(transfer_error)?;
            let view = store
                .begin_import(caller.owner_id, &caller.audience, caller.epoch, caller.revision, size)
                .map_err(transfer_error)?;
            Ok(private_json(view, StatusCode::ACCEPTED))
        }
        _ => Err(invalid_field("kind", "The kind field must be export or import.")),
    }
}

pub async fn current(Authenticated(user): Authenticated<User>, request: Request) -> laravel::Result<Response> {
    let caller = caller(&user, &request).await?;
    let store = caller.store().map_err(transfer_error)?;
    let Some(active) = store
        .current(caller.owner_id, &caller.audience)
        .map_err(transfer_error)?
    else {
        laravel::abort!(404);
    };
    let view = store
        .view_for(
            &active.id,
            caller.owner_id,
            &caller.audience,
            caller.epoch,
            caller.revision,
        )
        .map_err(transfer_error)?;
    Ok(private_json(view, StatusCode::OK))
}

pub async fn show(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Response> {
    let caller = caller(&user, &request).await?;
    let store = caller.store().map_err(transfer_error)?;
    let view = store
        .view_for(&id, caller.owner_id, &caller.audience, caller.epoch, caller.revision)
        .map_err(transfer_error)?;
    Ok(private_json(view, StatusCode::OK))
}

pub async fn store_chunk(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    input: ValidRequest<UploadWorkspaceChunk>,
) -> laravel::Result<Response> {
    let caller = caller(&user, input.request()).await?;
    if input.chunk.size() > MAX_CHUNK_BYTES {
        return Err(transfer_error(TransferError::TooLarge));
    }
    let store = caller.store().map_err(transfer_error)?;
    let view = store
        .append_for(
            &id,
            input.offset,
            input.chunk.path(),
            caller.owner_id,
            &caller.audience,
            caller.epoch,
            caller.revision,
        )
        .map_err(transfer_error)?;
    let status = if view.state == TransferState::Inspecting {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok(private_json(view, status))
}

pub async fn download(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Response> {
    let caller = caller(&user, &request).await?;
    let store = caller.store().map_err(transfer_error)?;
    let (file, size) = store
        .open_ready_export_for_download(&id, caller.owner_id, &caller.audience, caller.epoch, caller.revision)
        .map_err(transfer_error)?;
    let name = format!("cv-workspace-{}.zip", crate::standalone::backup::today_stamp());
    use laravel::stream::stream;
    let chunks = stream! {
        let mut file = tokio::fs::File::from_std(file);
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match tokio::io::AsyncReadExt::read(&mut file, &mut buffer).await {
                Ok(0) => break,
                Ok(read) => yield Ok::<Vec<u8>, std::io::Error>(buffer[..read].to_vec()),
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    };
    Ok(laravel::http::Download::try_stream(name, chunks)
        .content_type("application/zip")
        .with_header("cache-control", "private, no-store")
        .with_header("content-length", size.to_string())
        .with_header("x-content-type-options", "nosniff")
        .into_response())
}

pub async fn destroy(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Response> {
    let caller = caller(&user, &request).await?;
    let store = caller.store().map_err(transfer_error)?;
    let view = store
        .view_for(&id, caller.owner_id, &caller.audience, caller.epoch, caller.revision)
        .map_err(transfer_error)?;
    match view.state {
        TransferState::Restoring => {
            return Err(laravel::Error::new(
                StatusCode::CONFLICT,
                std::io::Error::other("workspace restore is in progress"),
            ));
        }
        TransferState::Uploading | TransferState::Preparing | TransferState::Inspecting => {
            store
                .request_cancel_for(&id, caller.owner_id, &caller.audience, caller.epoch, caller.revision)
                .map_err(transfer_error)?;
        }
        TransferState::Ready | TransferState::Failed | TransferState::Cancelled | TransferState::Committed => {
            store
                .remove_ready_for(&id, caller.owner_id, &caller.audience, caller.epoch, caller.revision)
                .map_err(transfer_error)?;
        }
    }
    Ok(NoContent
        .into_response()
        .with_header("cache-control", "private, no-store"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_errors_map_to_typed_http_statuses() {
        let cases = [
            (TransferError::TooLarge, StatusCode::PAYLOAD_TOO_LARGE),
            (TransferError::InvalidInput, StatusCode::UNPROCESSABLE_ENTITY),
            (TransferError::PasswordRequired, StatusCode::UNPROCESSABLE_ENTITY),
            (TransferError::Active, StatusCode::CONFLICT),
            (TransferError::Conflict, StatusCode::CONFLICT),
            (TransferError::RevisionConflict, StatusCode::CONFLICT),
            (TransferError::InsufficientSpace, StatusCode::INSUFFICIENT_STORAGE),
            (
                TransferError::Storage(std::io::Error::other("x")),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (TransferError::Corrupt, StatusCode::SERVICE_UNAVAILABLE),
            (TransferError::Unsafe, StatusCode::SERVICE_UNAVAILABLE),
            (TransferError::NotFound, StatusCode::NOT_FOUND),
            (TransferError::InvalidId, StatusCode::NOT_FOUND),
            (TransferError::Expired, StatusCode::NOT_FOUND),
        ];
        for (error, expected) in cases {
            assert_eq!(transfer_status(&error), expected, "{error:?}");
        }
    }
}
