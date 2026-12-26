use laravel::db;
use laravel::model::{create, update};
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Serialize;
use url::Url;

use crate::config::services::AiEvaluation;
use crate::jobs::{EvaluatePipeline, FetchScanSource};
use crate::models::{Pipeline, PipelineStatus, ScanSource, ScanSourceSettings, User};
use crate::services::job_scan::url::{is_public_host, normalize_url};
use crate::support::scan_sources::{SourceGroupSettings, SourceGroupSettingsInput};

pub async fn dispatch_enabled_sources(scheduled: bool) -> laravel::Result<usize> {
    #[cfg(feature = "standalone")]
    if scheduled && !crate::standalone::Settings::scheduled_scans_enabled()? {
        return Ok(0);
    }
    let sources = ScanSource::query()
        .filter(ScanSource::enabled.eq(true))
        .order_by(ScanSource::id.asc())
        .get()
        .await?;

    let mut dispatched = 0;
    let mut first_error = None;

    for source in &sources {
        match dispatch_source_fetch(source.id, false, scheduled).await {
            Ok(true) => dispatched += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(source_id = source.id, %error, "could not dispatch fetch for scan source");
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }

    match first_error {
        Some(error) => Err(error),
        None => Ok(dispatched),
    }
}

async fn claim_source_fetch(source_id: i64, scheduled: bool) -> laravel::Result<Option<String>> {
    let claimed: Option<String> = db::transaction(async move |_| {
        let _locked: Option<i64> = db::table("scan_sources")
            .filter(db::col("id").eq(source_id))
            .lock_for_update()
            .value("id")
            .await?;

        let Some(mut source) = ScanSource::find(source_id).await? else {
            return Ok(None);
        };

        let now = laravel::now();
        let now_ts = now.timestamp();

        if scheduled {
            let stale_cutoff = now.minus(15.minutes()).timestamp();
            let idle = source.fetching_since.is_none_or(|since| since <= stale_cutoff);
            let due = source.next_fetch_at.is_none_or(|next| next <= now_ts);
            if !source.enabled || !idle || !due {
                return Ok(None);
            }
        }

        let interval = source.scan_interval_seconds.max(1);
        let token = laravel::str::random(32);
        let fetching_since = Some(now_ts);
        let next_fetch_at = Some(now.plus(interval.seconds()).timestamp());
        let fetch_claim_token = Some(token.clone());
        update!(source {
            fetching_since,
            next_fetch_at,
            fetch_claim_token
        })
        .await?;

        Ok(Some(token))
    })
    .await?;

    Ok(claimed)
}

async fn release_owned_claim(source_id: i64, token: String, clear_next: bool) -> laravel::Result<()> {
    db::transaction(async move |_| {
        let _locked: Option<i64> = db::table("scan_sources")
            .filter(db::col("id").eq(source_id))
            .lock_for_update()
            .value("id")
            .await?;

        let Some(mut source) = ScanSource::find(source_id).await? else {
            return Ok(());
        };
        if source.fetch_claim_token.as_deref() != Some(token.as_str()) {
            return Ok(());
        }

        let fetching_since: Option<Timestamp> = None;
        let fetch_claim_token: Option<String> = None;
        if clear_next {
            let next_fetch_at: Option<Timestamp> = None;
            update!(source {
                fetching_since,
                fetch_claim_token,
                next_fetch_at
            })
            .await?;
        } else {
            update!(source {
                fetching_since,
                fetch_claim_token
            })
            .await?;
        }

        Ok(())
    })
    .await
}

pub async fn clear_fetch_claim(source_id: i64, token: Option<&str>) -> laravel::Result<()> {
    let Some(token) = token.map(str::to_owned) else {
        return Ok(());
    };

    release_owned_claim(source_id, token, false).await
}

/// Claim a source's next slot and dispatch its fetch job. Returns whether a
/// job was pushed; scheduled calls skip sources that are not due or already
/// in flight, while manual calls always dispatch.
pub async fn dispatch_source_fetch(source_id: i64, force_favicon: bool, scheduled: bool) -> laravel::Result<bool> {
    let Some(token) = claim_source_fetch(source_id, scheduled).await? else {
        return Ok(false);
    };

    match (FetchScanSource {
        scan_source_id: source_id,
        force_favicon,
        scheduled,
        ai_revision: crate::services::job_scan::ai::current_ai_pin(),
        claim_token: Some(token.clone()),
    })
    .dispatch()
    .await
    {
        Ok(_) => Ok(true),
        Err(error) => {
            if let Err(cleanup_error) = release_owned_claim(source_id, token, true).await {
                tracing::warn!(
                    source_id,
                    %cleanup_error,
                    "could not roll back failed scan source dispatch claim"
                );
            }
            Err(error)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct DispatchCounts {
    pub dispatched: usize,
    pub already_evaluating: usize,
    pub already_evaluated: usize,
    pub failed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalDispatch {
    Dispatched,
    AlreadyEvaluating,
    AlreadyEvaluated,
    DispatchFailed,
}

pub async fn dispatch_evaluation(pipeline: &Pipeline) -> laravel::Result<EvalDispatch> {
    let pipeline_id = pipeline.id;

    enum Claim {
        Job(EvaluatePipeline),
        Refused(EvalDispatch),
    }

    let claim: Claim = db::transaction(async move |_| {
        let _locked: Option<i64> = db::table("pipelines")
            .filter(db::col("id").eq(pipeline_id))
            .lock_for_update()
            .value("id")
            .await?;

        let mut locked = Pipeline::find_or_fail(pipeline_id).await?;

        if locked.evaluated_at.is_some() {
            return Ok(Claim::Refused(EvalDispatch::AlreadyEvaluated));
        }

        let now = laravel::now();
        let timeout = laravel::config().section::<AiEvaluation>().timeout();
        let stale_cutoff = laravel::now()
            .timestamp()
            .as_second()
            .saturating_sub(timeout.as_secs() as i64);
        if locked
            .evaluation_started_at
            .is_some_and(|started| started.as_second() > stale_cutoff)
        {
            return Ok(Claim::Refused(EvalDispatch::AlreadyEvaluating));
        }

        let started_at = now.timestamp();
        let evaluation_started_at = Some(started_at);
        let error: Option<String> = None;
        let attempt_payload = locked.payload.clone();
        update!(locked {
            evaluation_started_at,
            error
        })
        .await?;

        Ok(Claim::Job(EvaluatePipeline {
            pipeline_id,
            ai_revision: crate::services::job_scan::ai::current_ai_pin(),
            attempt_started_at: Some(started_at),
            attempt_payload,
        }))
    })
    .await?;

    let job = match claim {
        Claim::Refused(outcome) => return Ok(outcome),
        Claim::Job(job) => job,
    };
    let attempt_started_at = job.attempt_started_at;
    let attempt_payload = job.attempt_payload.clone();

    match job.dispatch().await {
        Ok(_) => Ok(EvalDispatch::Dispatched),
        Err(error) => {
            if let Ok(Some(mut row)) = Pipeline::find(pipeline_id).await
                && row.status == PipelineStatus::Fetched
                && row.evaluated_at.is_none()
                && row.evaluation_started_at == attempt_started_at
                && row.payload == attempt_payload
            {
                let evaluation_started_at: Option<Timestamp> = None;
                let error = Some(error.to_string());
                let _ = update!(row {
                    evaluation_started_at,
                    error
                })
                .await;
            }

            Ok(EvalDispatch::DispatchFailed)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateSourceError {
    #[error("{0}")]
    InvalidUrl(String),
    #[error("you already track this URL")]
    Duplicate,
    #[error("{0}")]
    Framework(laravel::Error),
}

impl From<laravel::Error> for CreateSourceError {
    fn from(error: laravel::Error) -> Self {
        Self::Framework(error)
    }
}

fn normalized_public_url(raw_url: &str) -> Result<String, CreateSourceError> {
    let url = normalize_url(raw_url).map_err(|error| CreateSourceError::InvalidUrl(error.to_string()))?;

    let parsed = Url::parse(&url).map_err(|error| CreateSourceError::InvalidUrl(error.to_string()))?;
    if !is_public_host(&parsed) {
        return Err(CreateSourceError::InvalidUrl("Enter a URL on a public host.".into()));
    }

    Ok(url)
}

pub async fn create_source(user: &User, raw_url: &str) -> Result<ScanSource, CreateSourceError> {
    let url = normalized_public_url(raw_url)?;

    let duplicate = ScanSource::query()
        .filter(ScanSource::user_id.eq(user.id))
        .filter(ScanSource::url.eq(url.clone()))
        .exists()
        .await?;
    if duplicate {
        return Err(CreateSourceError::Duplicate);
    }

    let source = create!(ScanSource { user_id: user.id, url }).await?;

    if let Err(error) = dispatch_source_fetch(source.id, true, false).await {
        tracing::warn!(source_id = source.id, %error, "could not dispatch first fetch for scan source");
    }

    Ok(source)
}

/// Point a source at a new URL. A query-only change on the same page (host
/// and path unchanged) keeps the learned mapping and staged rows — selectors
/// depend on page structure, not query — and only clears the body hash so
/// the next fetch replays the new query. A different page re-learns the
/// source like a fresh add: staged `Fetched` rows belong to the old page
/// and are deleted; evaluated/skipped history stays attached.
pub async fn update_source_url(user: &User, source: &mut ScanSource, raw_url: &str) -> Result<(), CreateSourceError> {
    let url = normalized_public_url(raw_url)?;
    let changed = url != source.url;
    let same_page = Url::parse(&url)
        .ok()
        .zip(Url::parse(&source.url).ok())
        .is_some_and(|(new, old)| new.host_str() == old.host_str() && new.path() == old.path());

    let same_url_sources = ScanSource::query()
        .filter(ScanSource::user_id.eq(user.id))
        .filter(ScanSource::url.eq(url.clone()))
        .get()
        .await?;
    if same_url_sources.iter().any(|existing| existing.id != source.id) {
        return Err(CreateSourceError::Duplicate);
    }

    let source_id = source.id;
    db::transaction(async |_| {
        if changed && !same_page {
            Pipeline::query()
                .filter(Pipeline::source_id.eq(source_id))
                .filter(Pipeline::status.eq(PipelineStatus::Fetched))
                .delete()
                .await?;
        }

        if same_page {
            let body_hash: Option<String> = None;
            let last_error: Option<String> = None;
            update!(source {
                url,
                body_hash,
                last_error
            })
            .await?;
        } else {
            let kind: Option<crate::models::SourceKind> = None;
            let needs_browser = false;
            let mapping: Option<laravel::db::Json<crate::models::SourceMapping>> = None;
            let body_hash: Option<String> = None;
            let last_error: Option<String> = None;
            if changed {
                let favicon_path: Option<String> = None;
                let favicon_type: Option<String> = None;
                let favicon_attempted_at: Option<laravel::time::Timestamp> = None;
                update!(source {
                    url,
                    kind,
                    needs_browser,
                    mapping,
                    body_hash,
                    favicon_path,
                    favicon_type,
                    favicon_attempted_at,
                    last_error
                })
                .await?;
            } else {
                update!(source {
                    kind,
                    needs_browser,
                    mapping,
                    body_hash,
                    last_error
                })
                .await?;
            }
        }

        Ok(())
    })
    .await?;

    if let Err(error) = dispatch_source_fetch(source.id, true, false).await {
        tracing::warn!(source_id = source.id, %error, "could not dispatch re-learn fetch for scan source");
    }

    Ok(())
}

/// Store a mapping picked by the user in the visual picker as a locked
/// (v3) mapping, clear the body hash so the next fetch replays and inserts,
/// and dispatch that fetch immediately.
pub async fn save_picked_mapping(
    source: &mut ScanSource,
    mut mapping: crate::models::SourceMapping,
    used_browser: bool,
) -> laravel::Result<()> {
    crate::services::job_scan::mapping::normalize_mapping(&mut mapping);
    mapping.version = crate::models::PICKED_MAPPING_VERSION;

    let kind = Some(mapping.kind);
    let mapping = Some(laravel::db::Json(mapping));
    let body_hash: Option<String> = None;
    let last_error: Option<String> = None;
    let needs_browser = source.needs_browser || used_browser;
    update!(source {
        kind,
        mapping,
        body_hash,
        last_error,
        needs_browser
    })
    .await?;

    if let Err(error) = dispatch_source_fetch(source.id, false, false).await {
        tracing::warn!(source_id = source.id, %error, "could not dispatch fetch after saving picked mapping");
    }

    Ok(())
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::new();

    for tag in tags {
        let tag = tag.trim();

        if tag.is_empty() || !seen.insert(tag.to_lowercase()) {
            continue;
        }

        normalized.push(tag.to_string());
    }

    normalized
}

pub async fn save_source_settings(
    source: &mut ScanSource,
    settings: &SourceGroupSettingsInput,
) -> laravel::Result<SourceGroupSettings> {
    let existing = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id)).await?;
    let pinned_at = match settings.pinned_at {
        laravel::validation::Sometimes::Present(pinned) => pinned,
        laravel::validation::Sometimes::Missing => existing.as_ref().and_then(|row| row.pinned_at),
    };
    let scan_interval_seconds = settings.scan_interval_seconds.unwrap_or(source.scan_interval_seconds);
    let normalized = SourceGroupSettings {
        start_folded: settings.start_folded,
        tags: normalize_tags(&settings.tags),
        pinned_at,
        scan_interval_seconds,
    };

    if scan_interval_seconds != source.scan_interval_seconds {
        let next_fetch_at: Option<Timestamp> = None;
        update!(source {
            scan_interval_seconds,
            next_fetch_at
        })
        .await?;
    }

    match existing {
        Some(mut row) => {
            let start_folded = normalized.start_folded;
            let tags = laravel::db::Json(normalized.tags.clone());
            let pinned_at = normalized.pinned_at;
            update!(row {
                start_folded,
                tags,
                pinned_at
            })
            .await?;
        }
        None => {
            create!(ScanSourceSettings {
                scan_source_id: source.id,
                start_folded: normalized.start_folded,
                tags: laravel::db::Json(normalized.tags.clone()),
                pinned_at: normalized.pinned_at,
            })
            .await?;
        }
    }

    Ok(normalized)
}

pub async fn reset_source_settings(source: &mut ScanSource) -> laravel::Result<SourceGroupSettings> {
    if let Some(row) = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id)).await? {
        row.delete().await?;
    }

    let scan_interval_seconds = crate::support::scan_sources::DEFAULT_SCAN_INTERVAL_SECONDS;
    if source.scan_interval_seconds != scan_interval_seconds {
        let next_fetch_at: Option<Timestamp> = None;
        update!(source {
            scan_interval_seconds,
            next_fetch_at
        })
        .await?;
    }

    Ok(SourceGroupSettings::default())
}

pub async fn dispatch_evaluations(pipelines: Vec<Pipeline>) -> laravel::Result<DispatchCounts> {
    let mut counts = DispatchCounts::default();

    for pipeline in &pipelines {
        match dispatch_evaluation(pipeline).await? {
            EvalDispatch::Dispatched => counts.dispatched += 1,
            EvalDispatch::AlreadyEvaluating => counts.already_evaluating += 1,
            EvalDispatch::AlreadyEvaluated => counts.already_evaluated += 1,
            EvalDispatch::DispatchFailed => counts.failed += 1,
        }
    }

    Ok(counts)
}
