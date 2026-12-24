use laravel::db::{self, values};
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Serialize;

use crate::config::services::Scan as ScanConfig;
use crate::models::{ApplyRun, ApplyRunStatus, ApplyRunStep, Pipeline};
use crate::services::application::tabs::TabResolution;
use crate::services::browser::BrowserSettings;
use crate::services::realtime::broadcast_apply_run;

const STALE_MESSAGE: &str = "The apply run stopped responding. Start Apply again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyTabState {
    Live,
    Missing,
    Ambiguous,
    Unavailable,
}

impl ApplyTabState {
    fn from_resolution(resolution: TabResolution) -> Self {
        match resolution {
            TabResolution::Saved | TabResolution::Continuation(_) => Self::Live,
            TabResolution::Missing => Self::Missing,
            TabResolution::Ambiguous => Self::Ambiguous,
        }
    }
}

/// Verifies the run's application tab without launching Chrome, clicking,
/// navigating or creating files. Any failure to prove a live tab is reported
/// as unavailable/missing rather than treated as live.
pub async fn live_tab_state(run: &ApplyRun) -> ApplyTabState {
    live_tab_state_with(run, false).await
}

/// Bounded, non-mutating tab state for GET detail rendering.
pub async fn live_tab_state_readonly(run: &ApplyRun) -> ApplyTabState {
    live_tab_state_with(run, true).await
}

async fn live_tab_state_with(run: &ApplyRun, readonly: bool) -> ApplyTabState {
    if run.status != ApplyRunStatus::NeedsHuman {
        return ApplyTabState::Unavailable;
    }
    let Ok(Some(pipeline)) = Pipeline::find(run.pipeline_id).await else {
        return ApplyTabState::Unavailable;
    };

    #[cfg(debug_assertions)]
    if let Some(tabs) = crate::testing::apply_tabs_override(run.id) {
        return ApplyTabState::from_resolution(crate::services::application::tabs::resolve(
            run.target_id.as_deref(),
            run.current_url.as_deref(),
            &pipeline.url,
            &tabs,
        ));
    }

    let config = laravel::config();
    let Ok(settings) = BrowserSettings::existing_from_config(config.section::<ScanConfig>(), &config.app.base_path)
    else {
        return ApplyTabState::Unavailable;
    };
    let resolution = if readonly {
        crate::services::application::verify_live_tab_readonly(
            &settings,
            run.target_id.as_deref(),
            run.current_url.as_deref(),
            &pipeline.url,
        )
        .await
    } else {
        crate::services::application::verify_live_tab(
            &settings,
            run.target_id.as_deref(),
            run.current_url.as_deref(),
            &pipeline.url,
        )
        .await
    };
    match resolution {
        Ok(resolution) => ApplyTabState::from_resolution(resolution),
        Err(_) => ApplyTabState::Unavailable,
    }
}

#[cfg(feature = "standalone")]
pub fn admission_file() -> laravel::Result<std::fs::File> {
    admission_at(&crate::config::services::apply_dir()).map_err(|error| laravel::Error::new(500, error))
}

#[cfg(feature = "standalone")]
pub(crate) fn admission_at(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("admission.lock"))
}

#[cfg(feature = "standalone")]
pub async fn recover_interrupted(owner_id: u64) -> laravel::Result<()> {
    // Wait for an in-flight admission to finish linking its durable workflow.
    let gate = admission_file()?;
    gate.lock().map_err(|error| laravel::Error::new(500, error))?;
    let interrupted = ApplyRun::query()
        .filter(ApplyRun::user_id.eq(owner_id))
        .filter(db::any([
            ApplyRun::status.eq(ApplyRunStatus::Queued),
            ApplyRun::status.eq(ApplyRunStatus::Running),
        ]))
        .get()
        .await?;
    for run in interrupted {
        if let Some(id) = run.workflow_run_id {
            laravel::workflow::cancel(id).await?;
        }
        set_status(
            run.id,
            ApplyRunStatus::Cancelled,
            Some("The worker stopped during Apply. Start Apply again."),
            None,
        )
        .await?;
    }
    crate::actions::scan_runs::recover_stale(owner_id).await?;
    crate::actions::assistant::recover_stale(owner_id).await
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ApplyRunCard {
    pub apply_run_id: i64,
    pub pipeline_id: i64,
    pub status: ApplyRunStatus,
    pub message: Option<String>,
    pub error: Option<String>,
    pub current_url: Option<String>,
    pub steps: Vec<ApplyRunStep>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

impl From<&ApplyRun> for ApplyRunCard {
    fn from(run: &ApplyRun) -> Self {
        Self {
            apply_run_id: run.id,
            pipeline_id: run.pipeline_id,
            status: run.status,
            message: run.message.clone(),
            error: run.error.clone(),
            current_url: run.current_url.clone(),
            steps: run.steps.0.clone(),
            created_at: run.created_at,
            finished_at: run.finished_at,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApplyRunFrame {
    Started { run: ApplyRunCard },
    Progress { run: ApplyRunCard },
    Finished { run: ApplyRunCard },
}

pub async fn set_status(
    run_id: i64,
    status: ApplyRunStatus,
    message: Option<&str>,
    error: Option<&str>,
) -> laravel::Result<()> {
    let Some(run) = ApplyRun::find(run_id).await? else {
        return Ok(());
    };

    let id = run.id;
    let now = laravel::now();
    let terminal = !status.is_active();
    let same_status = run.status == status;
    let finished_at = if terminal && !same_status {
        Some(now.timestamp())
    } else {
        run.finished_at
    };
    let message = message.map(str::to_string);
    let error = error.map(str::to_string);

    if run.status == ApplyRunStatus::Cancelled || (!run.status.is_active() && !same_status) {
        return Ok(());
    }

    // Cancellation wins even if the worker advanced between the read and write.
    let allowed = if status == ApplyRunStatus::Cancelled {
        db::any([
            db::col("status").eq(ApplyRunStatus::Queued),
            db::col("status").eq(ApplyRunStatus::Running),
            db::col("status").eq(ApplyRunStatus::NeedsHuman),
        ])
    } else {
        db::col("status").eq(run.status)
    };
    let affected = db::transaction(async |_| {
        let affected = db::table("apply_runs")
            .filter(db::col("id").eq(id))
            .filter(allowed)
            .update(values! {
                status: status,
                message: message,
                error: error,
                finished_at: finished_at,
                updated_at: now,
            })
            .await?;

        if affected > 0 && status == ApplyRunStatus::Ready && !same_status {
            mark_applied(run.pipeline_id).await?;
        }

        Ok(affected)
    })
    .await?;

    if affected == 0 {
        tracing::debug!(run_id = id, ?status, "apply run status change dropped");

        return Ok(());
    }

    let run = ApplyRun::find_or_fail(id).await?;
    let frame = if terminal {
        ApplyRunFrame::Finished {
            run: ApplyRunCard::from(&run),
        }
    } else {
        ApplyRunFrame::Progress {
            run: ApplyRunCard::from(&run),
        }
    };
    broadcast_apply_run(run.user_id, frame).await;

    Ok(())
}

fn accepting_work(run_id: i64) -> db::Builder {
    db::table("apply_runs")
        .filter(db::col("id").eq(run_id))
        .filter(db::any([
            db::col("status").eq(ApplyRunStatus::Queued),
            db::col("status").eq(ApplyRunStatus::Running),
        ]))
}

pub async fn record_step(run_id: i64, step: impl Into<String>, url: Option<String>) -> laravel::Result<()> {
    let Some(run) = ApplyRun::find(run_id).await? else {
        return Ok(());
    };

    let id = run.id;
    let mut steps = run.steps.0.clone();
    steps.push(ApplyRunStep {
        step: step.into(),
        at: laravel::now().timestamp().as_second(),
        url: url.clone(),
    });

    // Only a Some(url) may write current_url: writing the snapshot back on None
    // would clobber a concurrent touch_tab between the read above and this write.
    let affected = match &url {
        Some(url) => {
            accepting_work(id)
                .update(values! {
                    steps: db::Json(steps),
                    current_url: url.clone(),
                    updated_at: laravel::now(),
                })
                .await?
        }
        None => {
            accepting_work(id)
                .update(values! {
                    steps: db::Json(steps),
                    updated_at: laravel::now(),
                })
                .await?
        }
    };
    if affected == 0 {
        return Ok(());
    }

    let run = ApplyRun::find_or_fail(id).await?;
    broadcast_apply_run(
        run.user_id,
        ApplyRunFrame::Progress {
            run: ApplyRunCard::from(&run),
        },
    )
    .await;

    Ok(())
}

pub async fn touch_tab(run_id: i64, target_id: &str, url: Option<&str>) -> laravel::Result<()> {
    accepting_work(run_id)
        .update(values! {
            target_id: target_id,
            current_url: url,
            updated_at: laravel::now(),
        })
        .await?;

    Ok(())
}

pub async fn mark_applied(pipeline_id: i64) -> laravel::Result<()> {
    db::table("pipelines")
        .filter(db::col("id").eq(pipeline_id))
        .filter(db::col("applied_at").is_null())
        .update(values! {
            applied_at: laravel::now().timestamp(),
        })
        .await?;

    Ok(())
}

pub async fn set_application_started(run_id: i64, started: bool) -> laravel::Result<()> {
    let Some(run) = ApplyRun::find(run_id).await? else {
        return Ok(());
    };

    db::transaction(async |_| {
        let affected = accepting_work(run_id)
            .update(values! {
                application_started: started, updated_at: laravel::now(),
            })
            .await?;
        if started && affected > 0 {
            mark_applied(run.pipeline_id).await?;
        }
        Ok(())
    })
    .await
}

pub async fn set_phase(run_id: i64, phase: i64) -> laravel::Result<()> {
    accepting_work(run_id)
        .update(values! { phase: phase, updated_at: laravel::now() })
        .await?;

    Ok(())
}

pub async fn cancelled(run_id: i64) -> laravel::Result<bool> {
    Ok(!accepting_work(run_id).exists().await?)
}

pub async fn active_for_user(user_id: u64) -> laravel::Result<Option<ApplyRun>> {
    ApplyRun::query()
        .filter(ApplyRun::user_id.eq(user_id))
        .filter(db::any([
            ApplyRun::status.eq(ApplyRunStatus::Queued),
            ApplyRun::status.eq(ApplyRunStatus::Running),
            ApplyRun::status.eq(ApplyRunStatus::NeedsHuman),
        ]))
        .order_by(ApplyRun::id.desc())
        .first()
        .await
}

pub async fn latest_for_pipeline(pipeline_id: i64) -> laravel::Result<Option<ApplyRun>> {
    ApplyRun::query()
        .filter(ApplyRun::pipeline_id.eq(pipeline_id))
        .order_by(ApplyRun::id.desc())
        .first()
        .await
}

pub async fn recover_stale(user_id: u64) -> laravel::Result<()> {
    let now = laravel::now();
    let queued_cutoff = now.minus(5.minutes()).timestamp();
    let stalled_cutoff = now.minus(2.hours()).timestamp();

    let stale = ApplyRun::query()
        .filter(ApplyRun::user_id.eq(user_id))
        .filter(db::any([
            ApplyRun::status.eq(ApplyRunStatus::Queued) & ApplyRun::created_at.lt(queued_cutoff),
            ApplyRun::status.eq(ApplyRunStatus::Running) & ApplyRun::updated_at.lt(stalled_cutoff),
            ApplyRun::status.eq(ApplyRunStatus::NeedsHuman) & ApplyRun::updated_at.lt(stalled_cutoff),
        ]))
        .get()
        .await?;

    for run in stale {
        set_status(run.id, ApplyRunStatus::Failed, None, Some(STALE_MESSAGE)).await?;

        if let Some(run_id) = run.workflow_run_id {
            let _ = laravel::workflow::cancel(run_id).await;
        }
    }

    Ok(())
}
