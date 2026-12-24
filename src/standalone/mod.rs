pub mod assets;
pub mod backup;
pub mod child;
pub mod control;
pub mod credentials;
pub mod database;
pub mod handoff;
pub mod knowledge;
pub mod paths;
pub mod ports;
pub mod restore;
pub mod server;
pub mod server_update;
pub mod settings;
pub mod startup;
pub mod storage;
pub mod supervisor;
pub mod transfer;
pub mod tray;
pub mod update_download;
pub mod update_install;
pub mod updates;

pub use crate::services::browser::{BrowserIdentity, owned_browser};

pub use backup::BackupSummary;
pub use child::ChildConfig;
pub use control::{Action, BrowserCheck, BrowserState, Control, RuntimeStatus, ServiceStatus};
pub use credentials::{CredentialState, CredentialStore, FileBackend, KeyStorage};
pub use handoff::Destination;
pub use paths::{Paths, Roots};
pub use ports::Ports;
pub use restore::{PendingPreview, RestorePreview};
pub use server::{Backend, Launch, ServerConfig, parse, usage};
pub use server_update::{BootDecision, RecoveryPreview, ServerInstallOutcome, ServerUpdateJournal, ServerUpdateStep};
pub use settings::{
    AiPreferences, BrowserMode, BrowserWindowPref, InstallationMarker, InstallationSecrets, InstallationState,
    PathOverrides, Settings, SettingsChange,
};
pub use storage::StorageKind;
pub use supervisor::{Supervisor, run};
pub use transfer::{
    MAX_CHUNK_BYTES, MAX_TRANSFER_BYTES, TRANSFER_TTL, TransferError, TransferKind, TransferState, TransferStore,
    TransferView,
};
pub use updates::{Target, UpdateNotice};

/// Standalone bootstrap failures. Display text is deliberately generic: it
/// never carries filesystem paths, settings contents, or secret material;
/// the underlying cause stays available only as a private error source.
#[derive(Debug, thiserror::Error)]
pub enum StandaloneError {
    #[error("standalone operation failed")]
    Io(#[source] std::io::Error),
    #[error("standalone settings are invalid")]
    InvalidSettings(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("unsupported standalone settings version")]
    UnsupportedVersion,
    #[error("standalone settings revision conflict")]
    RevisionConflict,
    #[error("installation secrets are missing")]
    MissingSecrets,
    #[error("standalone child configuration is invalid")]
    InvalidChildConfig,
    #[error("standalone database is missing")]
    DatabaseMissing,
    #[error("standalone database schema is newer than this application")]
    NewerSchema,
    #[error("standalone database upgrade was interrupted")]
    UpgradeInterrupted,
    #[error("standalone database snapshot failed")]
    SnapshotFailed,
    #[error("standalone database operation failed")]
    MigrationFailed,
    #[error("standalone database is invalid")]
    InvalidDatabase,
    #[error("invalid standalone port preferences: managed ports must be distinct and within 49152-65535")]
    InvalidPorts,
    #[error(
        "no free managed port in 49152-65535: close the conflicting application, or choose different preferred ports"
    )]
    PortsExhausted,
    #[error("a standalone supervisor is already running for this account")]
    AlreadyRunning,
    #[error("standalone startup failed")]
    BootFailed,
    #[error("standalone control message is invalid")]
    InvalidControl,
    #[error("standalone launch ticket is invalid")]
    InvalidHandoff,
    #[error("standalone workspace export failed")]
    ExportFailed,
    #[error("workspace archive is invalid")]
    InvalidArchive,
    #[error("workspace archive exceeds size limits")]
    ArchiveTooLarge,
    #[error("workspace restore failed")]
    RestoreFailed,
    #[error("standalone launch arguments are invalid")]
    InvalidLaunch,
    #[error("standalone server configuration is invalid")]
    InvalidServerConfig,
    #[error("standalone server mode must run as an unprivileged user")]
    PrivilegedServer,
    #[error(
        "server update recovery refused: admission may have occurred; preserve and reconcile the workspace through a compatible running release"
    )]
    RecoveryRefused,
}

impl From<std::io::Error> for StandaloneError {
    fn from(source: std::io::Error) -> Self {
        Self::Io(source)
    }
}

impl From<StandaloneError> for std::io::Error {
    fn from(error: StandaloneError) -> Self {
        match error {
            StandaloneError::Io(source) => source,
            StandaloneError::UnsupportedVersion => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "unsupported settings version")
            }
            StandaloneError::RevisionConflict => {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "settings revision conflict")
            }
            StandaloneError::MissingSecrets => {
                std::io::Error::new(std::io::ErrorKind::NotFound, "installation secrets are missing")
            }
            StandaloneError::InvalidSettings(_) => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid settings")
            }
            StandaloneError::InvalidChildConfig => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid child configuration")
            }
            StandaloneError::DatabaseMissing => {
                std::io::Error::new(std::io::ErrorKind::NotFound, "standalone database is missing")
            }
            StandaloneError::NewerSchema => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "database schema is newer")
            }
            StandaloneError::UpgradeInterrupted => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "database upgrade interrupted")
            }
            StandaloneError::SnapshotFailed => std::io::Error::other("database snapshot failed"),
            StandaloneError::MigrationFailed => std::io::Error::other("database migration failed"),
            StandaloneError::InvalidDatabase => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid database")
            }
            StandaloneError::InvalidPorts => {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid port preferences")
            }
            StandaloneError::PortsExhausted => {
                std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free managed port in 49152-65535")
            }
            StandaloneError::AlreadyRunning => std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "standalone supervisor already running",
            ),
            StandaloneError::BootFailed => std::io::Error::other("standalone startup failed"),
            StandaloneError::InvalidControl => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid control message")
            }
            StandaloneError::InvalidHandoff => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid launch ticket")
            }
            StandaloneError::ExportFailed => std::io::Error::other("workspace export failed"),
            StandaloneError::InvalidArchive => {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "workspace archive is invalid")
            }
            StandaloneError::ArchiveTooLarge => std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "workspace archive exceeds size limits",
            ),
            StandaloneError::RestoreFailed => std::io::Error::other("workspace restore failed"),
            StandaloneError::InvalidLaunch => {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid standalone launch arguments")
            }
            StandaloneError::InvalidServerConfig => std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid standalone server configuration",
            ),
            StandaloneError::PrivilegedServer => std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "standalone server mode requires an unprivileged user",
            ),
            StandaloneError::RecoveryRefused => std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server update recovery requires human reconciliation",
            ),
        }
    }
}
