use laravel::db::{self, values};
use laravel::model::update;
use laravel::time::Timestamp;

use crate::models::{Cv, ScanRun, ScanRunStatus};
use crate::services::job_scan::source::JobSource;
use crate::services::job_scan::{Outcome, ScanOptions, prepare_inputs, scan_url};
use crate::services::realtime::broadcast_scan_run;
use crate::support::scan_runs::{ScanCounts, ScanRunCard, ScanRunFrame};

pub async fn execute_scan_run<S: JobSource>(mut run: ScanRun, source: &S, cv: &Cv) -> laravel::Result<ScanRun> {
    let mut counts = ScanCounts::default();
    run = persist(run, &counts, ScanRunStatus::Running, None).await?;
    broadcast_scan_run(
        run.user_id,
        ScanRunFrame::Started {
            run: ScanRunCard::from(&run),
        },
    )
    .await;

    let prepared = prepare_inputs(&run.input.0);
    for _ in &prepared.failures {
        counts.record_failure();
    }
    for _ in &prepared.duplicates {
        counts.record_duplicate();
    }

    if counts.failed + counts.duplicates > 0 {
        run = persist(run, &counts, ScanRunStatus::Running, None).await?;
        broadcast_progress(&run).await;
    }

    let options = ScanOptions {
        force: run.force,
        max_jobs: run.max_jobs.min(100) as usize,
    };
    let mut auth_wall: Option<String> = None;

    for url in prepared.urls {
        match Box::pin(scan_url(source, cv, &url, &options)).await {
            Ok(report) => {
                for outcome in &report.outcomes {
                    counts.record(outcome);
                    if let Outcome::Skipped { reason, .. } = outcome
                        && crate::services::human_help::is_manual_sign_in_message(reason)
                        && auth_wall.is_none()
                    {
                        auth_wall = Some(reason.clone());
                    }
                }
            }
            Err(error) => {
                let message = error.to_string();
                run = persist(run, &counts, ScanRunStatus::Failed, Some(message)).await?;
                broadcast_failed(&run).await;
                return Err(error);
            }
        }

        run = persist(run, &counts, ScanRunStatus::Running, auth_wall.clone()).await?;
        broadcast_progress(&run).await;
    }

    run = persist(run, &counts, ScanRunStatus::Completed, auth_wall).await?;
    broadcast_scan_run(
        run.user_id,
        ScanRunFrame::Completed {
            run: ScanRunCard::from(&run),
        },
    )
    .await;

    Ok(run)
}

pub async fn fail(run: ScanRun, error: &str) -> laravel::Result<ScanRun> {
    db::table("scan_runs")
        .filter(db::col("id").eq(run.id))
        .filter(db::any([
            db::col("status").eq(ScanRunStatus::Queued),
            db::col("status").eq(ScanRunStatus::Running),
        ]))
        .update(values! { status: ScanRunStatus::Failed, error: error, finished_at: now(), updated_at: now() })
        .await?;
    ScanRun::find_or_fail(run.id).await
}

async fn broadcast_progress(run: &ScanRun) {
    broadcast_scan_run(
        run.user_id,
        ScanRunFrame::Progress {
            run: ScanRunCard::from(run),
        },
    )
    .await;
}

async fn broadcast_failed(run: &ScanRun) {
    broadcast_scan_run(
        run.user_id,
        ScanRunFrame::Failed {
            run: ScanRunCard::from(run),
        },
    )
    .await;
}

async fn persist(
    mut run: ScanRun,
    counts: &ScanCounts,
    status: ScanRunStatus,
    error: Option<String>,
) -> laravel::Result<ScanRun> {
    let started_at = if status == ScanRunStatus::Running && run.started_at.is_none() {
        Some(now())
    } else {
        run.started_at
    };
    let finished_at = if matches!(status, ScanRunStatus::Completed | ScanRunStatus::Failed) {
        Some(now())
    } else {
        run.finished_at
    };
    let id = run.id;

    update!(run {
        status,
        evaluated: counts.evaluated,
        skipped: counts.skipped,
        failed: counts.failed,
        duplicates: counts.duplicates,
        error,
        started_at,
        finished_at,
    })
    .await?;

    ScanRun::find_or_fail(id).await
}

fn now() -> Timestamp {
    laravel::now().timestamp()
}
