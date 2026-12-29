use std::path::{Path, PathBuf};

use crate::actions::cover_letter::CoverLetterError;
use crate::models::{CoverLetter, Cv, Pipeline};
use crate::services::application::Documents;
use crate::services::application::files::{self, ApplyFiles};
use crate::services::application::prompt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Cv,
    CoverLetter,
}

#[derive(Clone, Debug)]
pub struct PreparedDocument {
    pub kind: DocKind,
    pub document_id: u64,
    pub reused: bool,
    pub text: String,
    pub upload: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error("The generated documents belong to a different CV profile. Regenerate them for the evaluated profile.")]
    ProfileMismatch,
    #[error(transparent)]
    CoverLetter(#[from] CoverLetterError),
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for DocumentError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

/// The ids an application may use. PDF paths are deliberately excluded: a resumed phase rebuilds
/// them from the stored documents instead of trusting a path from an earlier phase.
pub async fn for_pipeline(pipeline: &Pipeline) -> laravel::Result<Documents> {
    let cv = Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await?;
    let letter = CoverLetter::query()
        .filter(CoverLetter::pipeline_id.eq(pipeline.id))
        .first()
        .await?;

    if let Some(scan) = pipeline.scan.as_ref()
        && (cv.as_ref().is_some_and(|cv| cv.base_cv_id != Some(scan.cv_id))
            || letter.as_ref().is_some_and(|letter| letter.cv_id != scan.cv_id))
    {
        return Err(laravel::Error::new(409, DocumentError::ProfileMismatch));
    }

    Ok(Documents {
        base_cv_id: pipeline.scan.as_ref().map(|scan| scan.cv_id),
        tailored_cv_id: cv.map(|cv| cv.id),
        cover_letter_id: letter.map(|letter| letter.id),
        cv_pdf: None,
        cover_letter_pdf: None,
    })
}

pub async fn reload(pipeline_id: i64, base_cv_id: Option<u64>) -> laravel::Result<Documents> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline_id).await?;

    // A pin from preparation must still be the evaluated base; a missing pin (an old session)
    // adopts the scan's base. Documents from another profile block the reload.
    if let (Some(pin), Some(scan)) = (base_cv_id, pipeline.scan.as_ref())
        && pin != scan.cv_id
    {
        return Err(laravel::Error::new(409, DocumentError::ProfileMismatch));
    }

    let mut documents = for_pipeline(&pipeline).await?;
    documents.base_cv_id = base_cv_id.or(documents.base_cv_id);

    Ok(documents)
}

/// Uses the pipeline's tailored CV when one exists; otherwise the pinned base profile.
pub async fn ensure_cv(pipeline: &Pipeline, base_cv_id: u64) -> Result<PreparedDocument, DocumentError> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;

    if let Some(scan) = pipeline.scan.as_ref()
        && scan.cv_id != base_cv_id
    {
        return Err(DocumentError::ProfileMismatch);
    }

    let cv = match Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await? {
        Some(cv) => {
            if cv.base_cv_id != Some(base_cv_id) {
                return Err(DocumentError::ProfileMismatch);
            }
            cv
        }
        None => {
            let base = Cv::find_or_fail(base_cv_id).await?;
            if base.pipeline_id.is_some() {
                return Err(DocumentError::ProfileMismatch);
            }
            base
        }
    };

    cv_document(&pipeline, cv, true).await
}

/// The cover letter counterpart of [`ensure_cv`].
pub async fn ensure_cover_letter(pipeline: &Pipeline, base_cv_id: u64) -> Result<PreparedDocument, DocumentError> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;

    if let Some(scan) = pipeline.scan.as_ref()
        && scan.cv_id != base_cv_id
    {
        return Err(DocumentError::ProfileMismatch);
    }

    if let Some(letter) = CoverLetter::query()
        .filter(CoverLetter::pipeline_id.eq(pipeline.id))
        .first()
        .await?
    {
        if letter.cv_id != base_cv_id {
            return Err(DocumentError::ProfileMismatch);
        }

        return letter_document(&pipeline, letter, true).await;
    }

    let base = Cv::find_or_fail(base_cv_id).await?;
    if base.pipeline_id.is_some() {
        return Err(DocumentError::ProfileMismatch);
    }
    let (letter, created) = crate::actions::cover_letter::generate_if_missing(&pipeline, &base).await?;

    letter_document(&pipeline, letter, !created).await
}

pub fn upload_path<'a>(documents: &'a Documents, files: &'a ApplyFiles, kind: DocKind) -> Option<&'a Path> {
    match kind {
        DocKind::Cv => documents.cv_pdf.as_deref().or(Some(files.cv.as_path())),
        DocKind::CoverLetter => documents.cover_letter_pdf.as_deref().or(files.cover_letter.as_deref()),
    }
}

async fn cv_document(pipeline: &Pipeline, cv: Cv, reused: bool) -> Result<PreparedDocument, DocumentError> {
    let dir = files::apply_dir(pipeline.id);
    files::prepare_dir(&dir).await?;

    let path = dir.join(format!("{} - CV.pdf", files::sanitize(&cv.full_name)));
    files::write_cv(&path, &cv).await?;

    Ok(PreparedDocument {
        kind: DocKind::Cv,
        document_id: cv.id,
        reused,
        text: prompt::cv_text(&cv),
        upload: Some(path),
    })
}

async fn letter_document(
    pipeline: &Pipeline,
    letter: CoverLetter,
    reused: bool,
) -> Result<PreparedDocument, DocumentError> {
    let dir = files::apply_dir(pipeline.id);
    files::prepare_dir(&dir).await?;

    let path = dir.join(format!("{} - Cover Letter.pdf", files::sanitize(&letter.full_name)));
    files::write_cover_letter(&path, &letter).await?;

    Ok(PreparedDocument {
        kind: DocKind::CoverLetter,
        document_id: letter.id,
        reused,
        text: prompt::cover_letter_text(&letter),
        upload: Some(path),
    })
}
