use laravel::db;
use laravel::model::create;
use laravel::time::{Dates, ToSpan};

use crate::jobs::RunScan;
use crate::models::ScanRunStatus::{Queued, Running};
use crate::models::{Cv, Pipeline, ScanRun};
use crate::services::job_scan::runs::fail;
use crate::services::realtime::broadcast_scan_run;
use crate::support::scan_runs::{ScanRunCard, ScanRunFrame};

#[derive(Debug, thiserror::Error)]
pub enum ScanStartError {
    #[error("a scan is already running")]
    AlreadyRunning,
    #[error("could not queue the scan: {0}")]
    Queue(String),
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for ScanStartError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

pub async fn active_run(user_id: u64) -> laravel::Result<Option<ScanRun>> {
    recover_stale(user_id).await?;

    ScanRun::query()
        .filter(ScanRun::user_id.eq(user_id))
        .filter(db::any([ScanRun::status.eq(Queued), ScanRun::status.eq(Running)]))
        .first()
        .await
}

pub async fn recover_stale(user_id: u64) -> laravel::Result<()> {
    let now = laravel::now();
    let queued_cutoff = now.minus(5.minutes()).timestamp();
    let running_cutoff = now.minus(2.hours()).timestamp();
    let stale = ScanRun::query()
        .filter(ScanRun::user_id.eq(user_id))
        .filter(db::any([
            ScanRun::status.eq(Queued) & ScanRun::created_at.lt(queued_cutoff),
            ScanRun::status.eq(Running) & ScanRun::created_at.lt(running_cutoff),
        ]))
        .get()
        .await?;

    for run in stale {
        let failed = fail(run, "Scan run was stale and has been marked failed.").await?;
        if failed.status != crate::models::ScanRunStatus::Failed {
            continue;
        }
        broadcast_scan_run(
            failed.user_id,
            ScanRunFrame::Failed {
                run: ScanRunCard::from(&failed),
            },
        )
        .await;
    }

    Ok(())
}

pub async fn start(
    user_id: u64,
    cv: &Cv,
    urls: Vec<String>,
    force: bool,
    max_jobs: usize,
) -> Result<ScanRun, ScanStartError> {
    let run = db::transaction(async |_| {
        let _user_id: Option<u64> = db::table("users")
            .filter(db::col("id").eq(user_id))
            .lock_for_update()
            .value("id")
            .await?;

        if active_run(user_id).await?.is_some() {
            return Ok(None);
        }

        let run = create!(ScanRun {
            user_id,
            cv_id: cv.id,
            input: db::Json(urls),
            force,
            max_jobs: max_jobs as i64,
        })
        .await?;

        Ok(Some(run))
    })
    .await?;

    let Some(run) = run else {
        return Err(ScanStartError::AlreadyRunning);
    };

    match (RunScan {
        scan_run_id: run.id,
        ai_revision: crate::services::job_scan::ai::current_ai_pin(),
    })
    .dispatch()
    .await
    {
        Ok(_) => Ok(run),
        Err(error) => {
            let _ = fail(run, &error.to_string()).await;

            Err(ScanStartError::Queue(error.to_string()))
        }
    }
}

pub async fn rescan(user_id: u64, cv: &Cv, pipeline: &Pipeline) -> Result<ScanRun, ScanStartError> {
    start(user_id, cv, vec![pipeline.url.clone()], true, 20).await
}
