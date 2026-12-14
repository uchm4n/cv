use laravel::http::UploadedFile;

#[laravel::input]
#[validate(authenticated)]
pub struct ImportCvProfile {
    #[validate(required, extensions("json"), max_kilobytes(2048))]
    pub file: UploadedFile,
}

/// Consent to send staged PDF text to the disclosed AI destination.
/// Content of the consent is enforced here (`accepted`); the exact
/// destination and revision are checked against the staged snapshot in
/// the handler before anything is claimed or sent.
#[laravel::input]
#[validate(authenticated)]
pub struct ConfirmCvImport {
    #[validate(accepted)]
    #[serde(default)]
    pub consent: bool,
    pub ai_revision: Option<u64>,
}

#[laravel::input]
#[validate(authenticated)]
pub struct ImportCvPdf {
    #[validate(required, mimes("pdf"), max_kilobytes(10240))]
    pub file: UploadedFile,
}
