use laravel::db;
use laravel::model::{FoundOrCreated, create, update};

use crate::config::services::Ai as AiConfig;
use crate::models::{CoverLetter, CoverLetterContent, Cv, Pipeline, PipelineStatus, Scan};
use crate::services::cover_letter as service;
use crate::services::job_scan::ai::{AiClient, AiError};
use crate::support::cvs;

#[derive(Debug, thiserror::Error)]
pub enum CoverLetterError {
    #[error("This pipeline has no scan evaluation yet.")]
    MissingEvaluation,
    #[error("No base CV profile. Add one in the CV editor.")]
    NoBaseCv,
    #[error("The scan and cover letter use different base profiles. Regeneration stopped.")]
    ProfileMismatch,
    #[error("The cover letter came back empty. Try again.")]
    Empty,
    #[error(transparent)]
    Ai(#[from] AiError),
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for CoverLetterError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

pub async fn generate(pipeline: &Pipeline) -> Result<CoverLetter, CoverLetterError> {
    let pipeline = load_pipeline(pipeline).await?;
    let base = cvs::evaluated_base(&pipeline)
        .await?
        .ok_or(CoverLetterError::NoBaseCv)?;

    generate_with_base(&pipeline, &base).await
}

pub async fn generate_with_base(pipeline: &Pipeline, base: &Cv) -> Result<CoverLetter, CoverLetterError> {
    let pipeline = load_pipeline(pipeline).await?;
    let base = pinned_base(&pipeline, base).await?;
    let content = generate_content(&pipeline, &base).await?;

    Ok(save(&base, &pipeline, content).await?)
}

/// Generates the cover letter only when the pipeline has none. Returns the stored row and whether
/// this call created it; a row created elsewhere while the model ran is kept untouched.
pub async fn generate_if_missing(pipeline: &Pipeline, base: &Cv) -> Result<(CoverLetter, bool), CoverLetterError> {
    let content = generate_content(pipeline, base).await?;

    Ok(create_if_missing(base, pipeline, content).await?)
}

async fn load_pipeline(pipeline: &Pipeline) -> Result<Pipeline, CoverLetterError> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;

    if pipeline.status != PipelineStatus::Evaluated || pipeline.scan.is_none() {
        return Err(CoverLetterError::MissingEvaluation);
    }

    Ok(pipeline)
}

async fn scan_pinned(pipeline_id: i64) -> laravel::Result<Option<u64>> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline_id).await?;

    Ok(pipeline.scan.as_ref().map(|scan| scan.cv_id))
}

async fn pinned_base(pipeline: &Pipeline, requested: &Cv) -> Result<Cv, CoverLetterError> {
    let base = cvs::evaluated_base(pipeline).await?.ok_or(CoverLetterError::NoBaseCv)?;

    if base.id != requested.id {
        return Err(CoverLetterError::ProfileMismatch);
    }

    Ok(base)
}

async fn generate_content(pipeline: &Pipeline, base: &Cv) -> Result<CoverLetterContent, CoverLetterError> {
    let pipeline = load_pipeline(pipeline).await?;
    let base = pinned_base(&pipeline, base).await?;
    let scan = pipeline.scan.as_ref().expect("load_pipeline required a scan");

    let ai = AiClient::new(laravel::config().section::<AiConfig>())?;
    let draft = service::generate(&ai, &base, &pipeline, scan).await?;
    let content = service::sanitize(draft);

    if content.opening.is_empty() && content.body.is_empty() && content.closing.is_empty() {
        return Err(CoverLetterError::Empty);
    }

    // The scan may have been re-evaluated against another profile during the AI call.
    let fresh = load_pipeline(&pipeline).await?;
    pinned_base(&fresh, &base).await?;

    Ok(content)
}

pub async fn base_cv(scan: &Scan) -> Result<Cv, CoverLetterError> {
    Cv::find(scan.cv_id).await?.ok_or(CoverLetterError::NoBaseCv)
}

/// Persists generated content without ever updating an existing pipeline row. Returns the stored
/// row and whether this call inserted it.
pub async fn create_if_missing(
    base: &Cv,
    pipeline: &Pipeline,
    content: CoverLetterContent,
) -> laravel::Result<(CoverLetter, bool)> {
    let cv_id = base
        .base_id()
        .ok_or_else(|| laravel::Error::new(409, CoverLetterError::ProfileMismatch))?;

    if let Some(pinned) = scan_pinned(pipeline.id).await?
        && cv_id != pinned
    {
        return Err(laravel::Error::new(409, CoverLetterError::ProfileMismatch));
    }

    let stored = CoverLetter::first_or_create(
        CoverLetter::pipeline_id.eq(pipeline.id),
        create!(CoverLetter {
            pipeline_id: pipeline.id,
            cv_id,
            full_name: base.full_name.clone(),
            role: base.role.clone(),
            location: base.location.clone(),
            linkedin_url: base.linkedin_url.clone(),
            github_url: base.github_url.clone(),
            content: db::Json(content),
        }),
    )
    .found_or_created()
    .await?;

    let created = matches!(stored, FoundOrCreated::Created(_));
    let stored = stored.into_model();

    if stored.cv_id != cv_id {
        return Err(laravel::Error::new(409, CoverLetterError::ProfileMismatch));
    }

    Ok((stored, created))
}

pub async fn save(base: &Cv, pipeline: &Pipeline, content: CoverLetterContent) -> laravel::Result<CoverLetter> {
    let cv_id = base
        .base_id()
        .ok_or_else(|| laravel::Error::new(409, CoverLetterError::ProfileMismatch))?;

    // With a scan, only the pinned base may persist (replacing any stale row); without one,
    // lineage must match the stored row.
    let pinned = scan_pinned(pipeline.id).await?;

    if let Some(pinned) = pinned
        && cv_id != pinned
    {
        return Err(laravel::Error::new(409, CoverLetterError::ProfileMismatch));
    }

    if let Some(letter) = CoverLetter::query()
        .filter(CoverLetter::pipeline_id.eq(pipeline.id))
        .first()
        .await?
    {
        if pinned.is_none() && letter.cv_id != cv_id {
            return Err(laravel::Error::new(409, CoverLetterError::ProfileMismatch));
        }

        let mut letter = letter;
        let id = letter.id;

        update!(letter {
            cv_id,
            full_name: base.full_name.clone(),
            role: base.role.clone(),
            location: base.location.clone(),
            linkedin_url: base.linkedin_url.clone(),
            github_url: base.github_url.clone(),
            content: db::Json(content),
        })
        .await?;

        return CoverLetter::find_or_fail(id).await;
    }

    let (letter, _) = create_if_missing(base, pipeline, content).await?;

    Ok(letter)
}
