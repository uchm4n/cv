use laravel::hash::Password;
use laravel::http::UploadedFile;

/// Begin one bounded workspace transfer. `kind` is `export` or `import`;
/// exports require a typed current-password reconfirmation, while imports
/// require the exact positive archive size. No path field exists.
#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct BeginWorkspaceTransfer {
    #[validate(required, max_length(16))]
    pub kind: String,
    pub size: Option<u64>,
    pub current_password: Option<Password>,
}

/// One sequential upload chunk. The exact multipart field set is
/// `offset` plus one `chunk` file; unknown fields or extra files fail
/// validation, and the framework writes the body to a private temp file.
#[laravel::input]
#[validate(authenticated)]
#[serde(deny_unknown_fields)]
pub struct UploadWorkspaceChunk {
    #[validate(required)]
    pub offset: u64,
    #[validate(required, file)]
    pub chunk: UploadedFile,
}
