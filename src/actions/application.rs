use ::url::Url;
use laravel::db;
use laravel::model::{create, update};
use laravel::workflow::{Started, fatal};

use crate::config::services::Scan as ScanConfig;
use crate::models::{ApplyRun, ApplyRunStatus, CoverLetter, Cv, LocalWorkspace, Pipeline, PipelineStatus, User};
use crate::services::application::browser::ensure_visible;
use crate::services::application::documents;
use crate::services::application::files;
use crate::services::application::prompt::{system_prompt, user_prompt};
use crate::services::application::{ApplyError, ApplySession};
use crate::services::browser::{BrowserSettings, public_http_url};
use crate::services::realtime::broadcast_apply_run;
use crate::support::apply_runs::{self, ApplyRunCard, ApplyRunFrame};
use crate::support::cvs;
use crate::workflows::{ApplyToPipeline, apply_resume_token};

pub async fn start(user: &User, pipeline: &Pipeline) -> Result<ApplyRun, ApplyError> {
    #[cfg(feature = "standalone")]
    let _admission = if laravel::config()
        .section::<crate::config::services::RuntimePaths>()
        .apply_dir
        .is_some()
    {
        let gate = apply_runs::admission_file()?;
        gate.try_lock()
            .map_err(|_| ApplyError::Failed("Apply is busy or recovering. Try again shortly.".into()))?;
        if !crate::standalone::control::web_admitted() {
            return Err(ApplyError::Failed(
                "Apply is busy or recovering. Try again shortly.".into(),
            ));
        }
        Some(gate)
    } else {
        None
    };
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;

    if pipeline.status != PipelineStatus::Evaluated {
        return Err(ApplyError::MissingEvaluation);
    }

    if pipeline.applied_at.is_some() {
        return Err(ApplyError::AlreadyApplied);
    }

    select_cv(&pipeline).await?.ok_or(ApplyError::NoCv)?;

    if pipeline.scan.as_ref().is_none() {
        return Err(ApplyError::MissingEvaluation);
    }

    let url = Url::parse(&pipeline.url).map_err(|_| ApplyError::NonPublicUrl)?;
    if !public_http_url(&url) {
        return Err(ApplyError::NonPublicUrl);
    }

    let config = laravel::config();
    let settings = BrowserSettings::from_config(config.section::<ScanConfig>(), &config.app.base_path)
        .map_err(ApplyError::Browser)?;
    ensure_visible(&settings)?;

    apply_runs::recover_stale(user.id).await?;

    let created: Result<ApplyRun, i64> = db::transaction(async |_| {
        let _user_id: Option<u64> = db::table("users")
            .filter(db::col("id").eq(user.id))
            .lock_for_update()
            .value("id")
            .await?;

        if let Some(active) = apply_runs::active_for_user(user.id).await? {
            return Ok(Err(active.id));
        }

        let run = create!(ApplyRun {
            user_id: user.id,
            pipeline_id: pipeline.id,
            message: Some("Queued".to_string()),
            phase: 1,
            current_url: Some(pipeline.url.clone()),
            steps: db::Json(vec![]),
            target_id: None::<String>,
            application_started: false,
        })
        .await?;

        Ok(Ok(run))
    })
    .await?;

    let run = match created {
        Ok(run) => run,
        Err(active_id) => {
            return Err(ApplyError::AlreadyRunning {
                run_id: Some(active_id),
            });
        }
    };

    let started = match (ApplyToPipeline {
        apply_run_id: run.id,
        ai_revision: crate::services::job_scan::ai::current_ai_pin(),
    })
    .start()
    .unique(format!("apply.user.{}", user.id))
    .claim(apply_resume_token(run.id))
    .purge_when_finished()
    .await
    {
        Ok(started) => started,
        Err(error) => {
            let _ = apply_runs::set_status(run.id, ApplyRunStatus::Failed, None, Some(&error.to_string())).await;

            return Err(ApplyError::Framework(error));
        }
    };

    if let Started::Existing(id) = started {
        let _ = apply_runs::set_status(
            run.id,
            ApplyRunStatus::Cancelled,
            None,
            Some("Another application is already running."),
        )
        .await;

        let existing = ApplyRun::query()
            .filter(ApplyRun::workflow_run_id.eq(id))
            .first()
            .await?;

        return Err(ApplyError::AlreadyRunning {
            run_id: existing.map(|run| run.id),
        });
    }

    let id = started.id();
    let mut row = ApplyRun::find_or_fail(run.id).await?;
    update!(row {
        workflow_run_id: Some(id),
    })
    .await?;

    let row = ApplyRun::find_or_fail(run.id).await?;
    broadcast_apply_run(
        user.id,
        ApplyRunFrame::Started {
            run: ApplyRunCard::from(&row),
        },
    )
    .await;

    Ok(row)
}

/// Builds the application session for a queued run, or returns `None` when the row is gone or no
/// longer active.
pub async fn prepare(run: &ApplyRun) -> laravel::Result<Option<ApplySession>> {
    if !matches!(run.status, ApplyRunStatus::Queued | ApplyRunStatus::Running) {
        return Ok(None);
    }

    let pipeline = Pipeline::query()
        .with(Pipeline::scan)
        .find_or_fail(run.pipeline_id)
        .await?;

    if pipeline.status != PipelineStatus::Evaluated {
        return Err(fatal(ApplyError::MissingEvaluation));
    }

    if pipeline.scan.is_none() {
        return Err(fatal(ApplyError::MissingEvaluation));
    }

    // Pin the CV the job was evaluated with, not whichever profile is active now.
    let cv = cvs::evaluated_base(&pipeline)
        .await?
        .ok_or_else(|| fatal(ApplyError::NoCv))?;

    let user = User::find_or_fail(run.user_id).await?;

    if let Some(tailored) = Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await?
        && tailored.base_cv_id != Some(cv.id)
    {
        return Err(fatal(ApplyError::ProfileMismatch));
    }

    let letter = CoverLetter::query()
        .filter(CoverLetter::pipeline_id.eq(pipeline.id))
        .first()
        .await?;

    if let Some(letter) = letter.as_ref()
        && letter.cv_id != cv.id
    {
        return Err(fatal(ApplyError::ProfileMismatch));
    }

    // Standalone applicant contact comes from the workspace contact
    // fields, never the login identity (whose address is an internal
    // placeholder there). Missing contact stays unavailable (empty,
    // filtered from the prompt) instead of substituting the login
    // email/phone. Hosted runs have no workspace row and keep the
    // User contact fallback. The evaluated CV still supplies the name.
    let (contact_email, contact_phone) = match LocalWorkspace::current().await? {
        Some(workspace) => (
            workspace.contact_email.unwrap_or_default(),
            workspace.contact_phone.unwrap_or_default(),
        ),
        None => (user.email.clone(), user.phone.clone()),
    };

    let system = format!(
        "{}\n\n{}",
        system_prompt(),
        user_prompt(&contact_email, &contact_phone, &pipeline, &cv, letter.as_ref())
    );

    let url = Url::parse(&pipeline.url).map_err(|_| fatal(ApplyError::NonPublicUrl))?;
    if !public_http_url(&url) {
        return Err(fatal(ApplyError::NonPublicUrl));
    }

    apply_runs::set_status(run.id, ApplyRunStatus::Running, Some("Preparing the application"), None).await?;

    if apply_runs::cancelled(run.id).await? {
        return Ok(None);
    }
    let files = files::prepare(pipeline.id, &cv, letter.as_ref()).await?;
    if apply_runs::cancelled(run.id).await? {
        return Ok(None);
    }
    let documents = documents::for_pipeline(&pipeline).await?;

    apply_runs::record_step(run.id, "Prepared application files", None).await?;

    Ok(Some(ApplySession {
        posting_url: pipeline.url.clone(),
        url: run.current_url.clone().unwrap_or_else(|| pipeline.url.clone()),
        target_id: run.target_id.clone(),
        application_started: false,
        system,
        files,
        documents,
        last_blocker: None,
    }))
}

/// The pipeline's tailored CV when one exists, otherwise the base profile the pipeline was
/// evaluated against. Documents from another profile are a mismatch, never a fallback.
pub async fn select_cv(pipeline: &Pipeline) -> Result<Option<Cv>, ApplyError> {
    let fresh = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;
    let pinned = fresh.scan.as_ref().map(|scan| scan.cv_id);

    if let Some(pinned) = pinned
        && let Some(letter) = CoverLetter::query()
            .filter(CoverLetter::pipeline_id.eq(pipeline.id))
            .first()
            .await?
        && letter.cv_id != pinned
    {
        return Err(ApplyError::ProfileMismatch);
    }

    if let Some(cv) = Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).first().await? {
        if let Some(pinned) = pinned
            && cv.base_cv_id != Some(pinned)
        {
            return Err(ApplyError::ProfileMismatch);
        }

        return Ok(Some(cv));
    }

    Ok(cvs::evaluated_base(pipeline).await?)
}
