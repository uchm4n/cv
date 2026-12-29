use std::collections::HashSet;

use laravel::inertia::{self, Page};
use laravel::prelude::*;
use laravel::time::{Timestamp, ToSpan};
use serde::Serialize;

use crate::http::handlers::admin::requests::dashboard::DashboardQuery;
#[cfg(feature = "standalone")]
use crate::models::LocalWorkspace;
use crate::models::{Cv, Pipeline, PipelineStatus, Scan, ScanRun, User};
use crate::services::scan_map::{ScanMap, load, utc_day_range};
use crate::support::cvs;
use crate::support::pipelines::host_of;
use crate::support::scan_runs::ScanRunCard;

#[derive(Serialize)]
pub struct CvOption {
    pub id: u64,
    pub label: String,
}

#[derive(Serialize)]
pub struct DashboardStats {
    pub cv_profiles: usize,
    pub work_entries: usize,
    pub projects: usize,
    pub tracked_sites: u64,
    pub applied_jobs: u64,
    pub applied_in_range: Vec<Timestamp>,
    pub average_score: f64,
    pub scans_this_week: u64,
}

#[laravel::auth::page(home)]
pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DashboardQuery>,
) -> laravel::Result<Page> {
    let cvs = Cv::query()
        .filter(Cv::pipeline_id.is_null())
        .order_by(Cv::id.asc())
        .get()
        .await?;
    let active_cv = cvs::active().await?;
    let cv_options = cvs
        .iter()
        .map(|cv| CvOption {
            id: cv.id,
            label: cv.profile_name.clone(),
        })
        .collect::<Vec<_>>();
    let date_provided = query.date.is_some();
    let date = query.date.unwrap_or_else(laravel::time::today);
    let (from, to) = match (query.from, query.to) {
        (Some(from), Some(to)) if from < to => (from, to),
        _ => utc_day_range(date)?,
    };
    let scan_map = ScanMap {
        view: query.view,
        date: date.to_string(),
        date_provided,
        from,
        to,
        entries: load(from, to).await?,
    };
    let tracked_sites = Pipeline::query()
        .filter(!(Pipeline::source_id.is_not_null() & Pipeline::status.eq(PipelineStatus::Fetched)))
        .pluck(Pipeline::url)
        .await?
        .iter()
        .map(|url| host_of(url))
        .collect::<HashSet<_>>()
        .len() as u64;
    crate::actions::scan_runs::recover_stale(user.id).await?;
    crate::actions::assistant::recover_stale(user.id).await?;
    let scan_runs = ScanRun::query()
        .filter(ScanRun::user_id.eq(user.id))
        .order_by(ScanRun::id.desc())
        .limit(10)
        .get()
        .await?
        .iter()
        .map(ScanRunCard::from)
        .collect::<Vec<_>>();
    let assistant_history = crate::actions::assistant::history(user.id, from, to, None).await?;
    let assistant_messages = assistant_history.messages;
    let assistant_has_more = assistant_history.has_more;
    let active_cv_label = active_cv
        .as_ref()
        .map(|cv| {
            if cv.is_tailored() {
                format!("Tailored · {}", cv.role)
            } else {
                cv.profile_name.clone()
            }
        })
        .unwrap_or_else(|| "No active CV".into());
    let active_cv_id = active_cv.as_ref().map(|cv| cv.id);
    // Display-only checkpoint for empty-state calls to action. Direct
    // /admin access is never redirected: only the supervisor ticket's
    // Dashboard destination routes a fresh owner into the wizard.
    #[cfg(feature = "standalone")]
    let onboarding_step = match LocalWorkspace::current().await? {
        Some(workspace) if workspace.user_id == user.id => Some(workspace.onboarding_step),
        _ => None,
    };
    #[cfg(not(feature = "standalone"))]
    let onboarding_step: Option<crate::models::OnboardingStep> = None;
    let active_base_cv_id = active_cv
        .as_ref()
        .and_then(Cv::base_id)
        .filter(|id| cvs.iter().any(|cv| cv.id == *id));
    let stats = DashboardStats {
        cv_profiles: cvs.len(),
        work_entries: active_cv.as_ref().map_or(0, |cv| cv.work_history.0.len()),
        projects: active_cv.as_ref().map_or(0, |cv| cv.projects.0.len()),
        tracked_sites,
        applied_jobs: Pipeline::query()
            .filter(Pipeline::applied_at.is_not_null())
            .count()
            .await?,
        applied_in_range: Pipeline::query()
            .filter(Pipeline::applied_at.ge(from) & Pipeline::applied_at.lt(to))
            .pluck(Pipeline::applied_at)
            .await?
            .into_iter()
            .flatten()
            .collect(),
        average_score: Scan::query().avg(Scan::score).await?.unwrap_or(0.0),
        scans_this_week: Scan::query()
            .filter(Scan::evaluated_at.ge(laravel::now().minus(7.days()).timestamp()))
            .count()
            .await?,
    };

    Ok(inertia::render(
        "admin/Dashboard",
        inertia::props! {
            stats,
            scan_map,
            scan_runs,
            assistant_messages,
            assistant_has_more,
            cv_options,
            active_base_cv_id,
            active_cv_label,
            active_cv_id,
            onboarding_step,
            ai_configured => crate::http::handlers::admin::ai_configured(),
        },
    ))
}
