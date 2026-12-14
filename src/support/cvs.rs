use laravel::db::{self, values};
use laravel::model::create;

use crate::http::handlers::requests::update_cv::CvFields;
use crate::models::{ApplyRun, ApplyRunStatus, CoverLetter, Cv, CvType, Pipeline, Scan, ScanRun};

pub async fn active() -> laravel::Result<Option<Cv>> {
    Cv::query()
        .filter(Cv::status.eq(Cv::ACTIVE))
        .order_by(Cv::id.asc())
        .first()
        .await
}

/// Scans evaluate jobs against a base profile, never a job-specific tailored CV.
pub async fn scan_profile() -> laravel::Result<Option<Cv>> {
    let Some(active) = active().await? else {
        return Ok(None);
    };

    if active.pipeline_id.is_none() {
        return Ok(Some(active));
    }

    match active.base_cv_id {
        Some(id) => Cv::find(id).await,
        None => Ok(None),
    }
}

/// The base profile a pipeline was evaluated against, explicitly loaded from its scan.
/// `None` when the pipeline has no scan or the scan's CV is missing or itself tailored.
pub async fn evaluated_base(pipeline: &Pipeline) -> laravel::Result<Option<Cv>> {
    let pipeline = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;
    let Some(scan) = pipeline.scan.as_ref() else {
        return Ok(None);
    };

    Ok(match Cv::find(scan.cv_id).await? {
        Some(cv) if cv.pipeline_id.is_none() => Some(cv),
        _ => None,
    })
}

pub async fn base(id: u64) -> laravel::Result<Option<Cv>> {
    if id > i64::MAX as u64 {
        return Ok(None);
    }

    let Some(cv) = Cv::find(id).await? else {
        return Ok(None);
    };

    Ok(cv.pipeline_id.is_none().then_some(cv))
}

pub async fn legacy_profile(kind: CvType) -> laravel::Result<Option<Cv>> {
    if kind == CvType::Custom {
        return Ok(None);
    }
    let mut matches = Cv::query()
        .filter(Cv::cv_type.eq(kind))
        .filter(Cv::pipeline_id.is_null())
        .limit(2)
        .get()
        .await?;
    Ok(if matches.len() == 1 { matches.pop() } else { None })
}

pub async fn activate(cv: &Cv) -> laravel::Result<()> {
    let id = cv.id;

    db::transaction(async |_| {
        db::table("cvs").update(values! { status: Cv::DISABLED }).await?;
        db::table("cvs")
            .filter(db::col("id").eq(id))
            .update(values! { status: Cv::ACTIVE })
            .await?;

        Ok(())
    })
    .await
}

/// Inserts a new base profile disabled, then activates it only when no active row exists.
/// A competing first activation loses on the partial unique index; the savepoint rollback
/// of the activation attempt leaves this row disabled instead of failing the create.
pub async fn create_base(fields: CvFields) -> laravel::Result<Cv> {
    db::transaction(async |_| {
        let mut cv = create!(Cv {
            cv_type: CvType::Custom,
            base_cv_id: None::<u64>,
            status: Cv::DISABLED,
            pipeline_id: None::<i64>,
            ..fields
        })
        .await?;

        if !Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).exists().await? {
            let id = cv.id;
            match db::transaction(async |_| {
                db::table("cvs")
                    .filter(db::col("id").eq(id))
                    .update(values! { status: Cv::ACTIVE })
                    .await?;
                Ok(())
            })
            .await
            {
                Ok(()) => cv.status = Cv::ACTIVE,
                Err(error) if is_active_conflict(&error) => {}
                Err(error) => return Err(error),
            }
        }

        Ok(cv)
    })
    .await
}

fn is_active_conflict(error: &laravel::Error) -> bool {
    let message = error.to_string().to_lowercase();
    message.contains("cvs_one_active")
        || message.contains("unique constraint")
        || message.contains("unique violation")
        || message.contains("duplicate key")
}

/// Why this CV must not be deleted, or `None` when nothing references it.
pub async fn deletion_blocker(cv: &Cv) -> laravel::Result<Option<&'static str>> {
    if cv.is_active() {
        return Ok(Some("The active CV can't be deleted. Activate another CV first."));
    }
    if Cv::query().filter(Cv::base_cv_id.eq(cv.id)).exists().await? {
        return Ok(Some("Delete this profile's tailored CVs first."));
    }
    if Scan::query().filter(Scan::cv_id.eq(cv.id)).exists().await? {
        return Ok(Some("This CV can't be deleted because scans reference it."));
    }
    if ScanRun::query().filter(ScanRun::cv_id.eq(cv.id)).exists().await? {
        return Ok(Some("This CV can't be deleted because scan runs reference it."));
    }
    if CoverLetter::query()
        .filter(CoverLetter::cv_id.eq(cv.id))
        .exists()
        .await?
    {
        return Ok(Some("This CV can't be deleted because cover letters reference it."));
    }
    if let Some(pipeline_id) = cv.pipeline_id {
        let active_run = ApplyRun::query()
            .filter(ApplyRun::pipeline_id.eq(pipeline_id))
            .filter(
                ApplyRun::status.eq(ApplyRunStatus::Queued)
                    | ApplyRun::status.eq(ApplyRunStatus::Running)
                    | ApplyRun::status.eq(ApplyRunStatus::NeedsHuman),
            )
            .exists()
            .await?;
        if active_run {
            return Ok(Some(
                "This CV can't be deleted because an application is in progress for it.",
            ));
        }
    }
    Ok(None)
}
