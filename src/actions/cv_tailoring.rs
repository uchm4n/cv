use laravel::db;
use laravel::model::{FoundOrCreated, create, update};

use crate::config::services::Ai as AiConfig;
use crate::models::{Cv, Pipeline, PipelineStatus};
use crate::services::cv_tailoring::{self, TailoredContent};
use crate::services::job_scan::ai::{AiClient, AiError};

#[derive(Debug, thiserror::Error)]
pub enum TailorError {
    #[error("This pipeline has no scan evaluation yet.")]
    MissingEvaluation,
    #[error("The scan and tailored CV use different base profiles. Regeneration stopped.")]
    ProfileMismatch,
    #[error(transparent)]
    Ai(#[from] AiError),
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for TailorError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

pub async fn tailor(pipeline: &Pipeline) -> Result<Cv, TailorError> {
    generate(pipeline, None).await
}

/// Regenerates the pipeline's tailored CV, replacing an existing row.
pub async fn tailor_with_base(base: &Cv, pipeline: &Pipeline) -> Result<Cv, TailorError> {
    generate(pipeline, Some(base)).await
}

async fn pinned_base(pipeline_id: i64) -> Result<Cv, TailorError> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline_id).await?;

    if pipeline.status != PipelineStatus::Evaluated || pipeline.scan.is_none() {
        return Err(TailorError::MissingEvaluation);
    }

    crate::support::cvs::evaluated_base(&pipeline)
        .await?
        .ok_or(TailorError::ProfileMismatch)
}

async fn scan_pinned(pipeline_id: i64) -> laravel::Result<Option<u64>> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline_id).await?;

    Ok(pipeline.scan.as_ref().map(|scan| scan.cv_id))
}

async fn generate(pipeline: &Pipeline, requested: Option<&Cv>) -> Result<Cv, TailorError> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;

    if pipeline.status != PipelineStatus::Evaluated {
        return Err(TailorError::MissingEvaluation);
    }

    let Some(scan) = pipeline.scan.as_ref() else {
        return Err(TailorError::MissingEvaluation);
    };

    let base = pinned_base(pipeline.id).await?;
    if requested.is_some_and(|cv| cv.id != base.id) {
        return Err(TailorError::ProfileMismatch);
    }

    let ai = AiClient::new(laravel::config().section::<AiConfig>())?;
    let draft = cv_tailoring::generate(&ai, &base, &pipeline, scan).await?;

    // The scan may have been re-evaluated against another profile during the AI call.
    if pinned_base(pipeline.id).await?.id != base.id {
        return Err(TailorError::ProfileMismatch);
    }

    Ok(save(&base, &pipeline, cv_tailoring::apply_draft(&base, &draft)).await?)
}

/// Persists generated content without ever updating an existing pipeline row. Returns the stored
/// row and whether this call inserted it.
pub async fn create_if_missing(
    base: &Cv,
    pipeline: &Pipeline,
    content: TailoredContent,
) -> laravel::Result<(Cv, bool)> {
    if let Some(pinned) = scan_pinned(pipeline.id).await?
        && base.base_id() != Some(pinned)
    {
        return Err(laravel::Error::new(409, TailorError::ProfileMismatch));
    }

    let TailoredContent {
        role,
        summary,
        work_history,
        skills,
    } = content;

    let stored = Cv::first_or_create(
        Cv::pipeline_id.eq(pipeline.id),
        create!(Cv {
            cv_type: base.cv_type,
            profile_name: base.profile_name.clone(),
            base_cv_id: base.base_id(),
            full_name: base.full_name.clone(),
            role,
            location: base.location.clone(),
            linkedin_url: base.linkedin_url.clone(),
            github_url: base.github_url.clone(),
            summary,
            work_history: db::Json(work_history),
            skills: db::Json(skills),
            projects: base.projects.clone(),
            education: base.education.clone(),
            certificates: base.certificates.clone(),
            status: Cv::DISABLED,
            pipeline_id: Some(pipeline.id),
        }),
    )
    .found_or_created()
    .await?;

    let created = matches!(stored, FoundOrCreated::Created(_));
    let stored = stored.into_model();

    if stored.base_cv_id != base.base_id() {
        return Err(laravel::Error::new(409, TailorError::ProfileMismatch));
    }

    Ok((stored, created))
}

pub async fn save(base: &Cv, pipeline: &Pipeline, content: TailoredContent) -> laravel::Result<Cv> {
    let pinned = scan_pinned(pipeline.id).await?;

    // With a scan, only the pinned base may persist (replacing any stale row); without one,
    // lineage must match the stored row.
    if let Some(pinned) = pinned
        && base.base_id() != Some(pinned)
    {
        return Err(laravel::Error::new(409, TailorError::ProfileMismatch));
    }

    if let Some(cv) = Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await? {
        if pinned.is_none() && cv.base_cv_id != base.base_id() {
            return Err(laravel::Error::new(409, TailorError::ProfileMismatch));
        }
        let TailoredContent {
            role,
            summary,
            work_history,
            skills,
        } = content;
        let mut cv = cv;
        let id = cv.id;

        update!(cv {
            cv_type: base.cv_type,
            profile_name: base.profile_name.clone(),
            base_cv_id: base.base_id(),
            full_name: base.full_name.clone(),
            role,
            location: base.location.clone(),
            linkedin_url: base.linkedin_url.clone(),
            github_url: base.github_url.clone(),
            summary,
            work_history: db::Json(work_history),
            skills: db::Json(skills),
            projects: base.projects.clone(),
            education: base.education.clone(),
            certificates: base.certificates.clone(),
        })
        .await?;

        return Cv::find_or_fail(id).await;
    }

    let (cv, _) = create_if_missing(base, pipeline, content).await?;

    Ok(cv)
}
