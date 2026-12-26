use std::time::Duration;

use laravel::config;
use laravel::db;
use laravel::model::update;
use laravel::queue::{IntoMiddleware, Queueable, job};
use laravel::time::Timestamp;
use url::Url;

use crate::actions::knowledge as knowledge_actions;
use crate::config::services::{Ai as AiConfig, AiEvaluation, Scan as ScanConfig};
use crate::models::{JobPayload, PageType, Pipeline, PipelineStatus};
use crate::services::job_scan::ai::{AiClient, ai_pin_mismatch, truncate_chars};
use crate::services::job_scan::browser::auth_wall_reason;
use crate::services::job_scan::fetcher::Fetcher;
use crate::services::job_scan::save_scan;
use crate::services::job_scan::source::{JobSource, WebJobSource};
use crate::services::knowledge::{self, Catalog, extraction};
use crate::support::cvs::scan_profile;

const MIN_DESCRIPTION_CHARS: usize = 500;

#[derive(Queueable)]
pub struct EvaluatePipeline {
    pub pipeline_id: i64,
    #[serde(default)]
    pub ai_revision: Option<u64>,
    #[serde(default)]
    pub attempt_started_at: Option<Timestamp>,
    #[serde(default)]
    pub attempt_payload: Option<serde_json::Value>,
}

#[job(queue = "scans", timeout = 20.minutes())]
impl EvaluatePipeline {
    fn middleware(&self) -> impl IntoMiddleware {
        crate::jobs::standalone_admission
    }

    async fn handle(self) -> laravel::Result<()> {
        let Some(pipeline) = Pipeline::find(self.pipeline_id).await? else {
            return Ok(());
        };
        if pipeline.evaluated_at.is_some() || pipeline.status != PipelineStatus::Fetched {
            return Ok(());
        }
        let job_attempt = EvaluationAttempt {
            pipeline_id: self.pipeline_id,
            started_at: self.attempt_started_at,
            payload: self.attempt_payload,
        };

        if let Some(message) = ai_pin_mismatch(self.ai_revision) {
            let _ = record_attempt_failure(&job_attempt, &message).await;
            return Ok(());
        }

        let app_config = config();
        let ai = match AiClient::new(app_config.section::<AiConfig>())
            .map(|ai| ai.with_request_policy(app_config.section::<AiEvaluation>().timeout(), 0))
        {
            Ok(ai) => ai,
            Err(error) => {
                let _ = record_attempt_failure(&job_attempt, &error.to_string()).await;
                return Ok(());
            }
        };
        let fetcher = match Fetcher::from_config(app_config.section::<ScanConfig>(), &app_config.app.base_path) {
            Ok(fetcher) => fetcher,
            Err(error) => {
                let _ = record_attempt_failure(&job_attempt, &error).await;
                return Ok(());
            }
        };
        let source = WebJobSource::new(ai, fetcher);

        let result = execute_evaluate_pipeline(&pipeline, &source).await;
        source.close().await;
        if let Err(error) = result {
            let _ = record_attempt_failure(&job_attempt, &error.to_string()).await;
            return Err(error);
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let attempt = EvaluationAttempt {
            pipeline_id: self.pipeline_id,
            started_at: self.attempt_started_at,
            payload: self.attempt_payload,
        };
        let _ = record_attempt_failure(&attempt, &error.to_string()).await;

        Ok(())
    }
}

pub async fn execute_evaluate_pipeline<S: JobSource>(pipeline: &Pipeline, source: &S) -> laravel::Result<()> {
    let Some(mut row) = Pipeline::find(pipeline.id).await? else {
        return Ok(());
    };

    if row.evaluated_at.is_some() || row.status != PipelineStatus::Fetched {
        return Ok(());
    }

    let timeout = laravel::config().section::<AiEvaluation>().timeout();
    let started_at = match row.evaluation_started_at {
        Some(started) => started,
        None => {
            let started = laravel::now().timestamp();
            let evaluation_started_at = Some(started);
            update!(row { evaluation_started_at }).await?;
            let Some(reloaded) = Pipeline::find(pipeline.id).await? else {
                return Ok(());
            };
            row = reloaded;
            started
        }
    };
    let attempt = EvaluationAttempt {
        pipeline_id: row.id,
        started_at: Some(started_at),
        payload: row.payload.clone(),
    };

    let deadline_secs = started_at.as_second() + timeout.as_secs() as i64;
    let now_secs = laravel::now().timestamp().as_second();
    if now_secs >= deadline_secs {
        return record_attempt_failure(&attempt, &evaluation_timeout_message(timeout)).await;
    }

    let retained = attempt.clone();
    match tokio::time::timeout(
        Duration::from_secs((deadline_secs - now_secs) as u64),
        Box::pin(execute_attempt(attempt, row, source)),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            let _ = record_attempt_failure(&retained, &error.to_string()).await;
            Err(error)
        }
        Err(_elapsed) => record_attempt_failure(&retained, &evaluation_timeout_message(timeout)).await,
    }
}

fn evaluation_timeout_message(timeout: Duration) -> String {
    let seconds = timeout.as_secs();
    if seconds.is_multiple_of(60) {
        format!("Evaluation timed out after {} minutes.", seconds / 60)
    } else {
        format!("Evaluation timed out after {seconds} seconds.")
    }
}

async fn execute_attempt<S: JobSource>(attempt: EvaluationAttempt, row: Pipeline, source: &S) -> laravel::Result<()> {
    let Some(cv) = scan_profile().await? else {
        return record_attempt_failure(
            &attempt,
            "No base CV profile configured; create or activate a base CV to evaluate.",
        )
        .await;
    };

    let staged = staged_payload(&row);
    let description_len = staged.description.as_ref().map_or(0, |d| d.chars().count());

    let (scored_payload, persisted_payload) = if description_len >= MIN_DESCRIPTION_CHARS {
        let persisted = row
            .payload
            .clone()
            .unwrap_or_else(|| serde_json::to_value(&staged).unwrap_or_default());
        (staged, persisted)
    } else {
        let url = match Url::parse(&row.url) {
            Ok(url) => url,
            Err(error) => return record_attempt_failure(&attempt, &format!("invalid URL: {error}")).await,
        };
        let page = match source.fetch(&url).await {
            Ok(page) => page,
            Err(error) => {
                return record_attempt_failure(&attempt, &crate::services::human_help::fetch_error_message(&error))
                    .await;
            }
        };
        if page.used_browser
            && let Some(reason) = auth_wall_reason(&page.text)
        {
            return mark_skipped(&attempt, &reason).await;
        }
        let extraction = match source.extract(&page.text, page.final_url.as_str()).await {
            Ok(extraction) => extraction,
            Err(error) => return record_attempt_failure(&attempt, &error.to_string()).await,
        };

        match extraction.page_type {
            PageType::NotJob => {
                let auth_reason = if page.used_browser {
                    auth_wall_reason(&page.text)
                } else {
                    None
                };
                let reason =
                    auth_reason.unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
                return mark_skipped(&attempt, &reason).await;
            }
            PageType::Listing => return mark_skipped(&attempt, "nested listing not followed").await,
            PageType::Job => {}
        }

        let Some(job) = extraction.jobs.into_iter().next() else {
            return record_attempt_failure(&attempt, "job page returned no job data").await;
        };

        let mut extra = staged.extra.clone();
        for (key, value) in job.metadata {
            if crate::services::job_scan::mapping::is_reserved_metadata_key(&key) {
                continue;
            }
            if !extra.get(&key).is_some_and(serde_json::Value::is_array) {
                extra.insert(key, serde_json::Value::String(value));
            }
        }
        let (extracted_description, extracted_html) = crate::services::job_scan::mapping::split_description_html(
            job.description.clone(),
            job.description_html.clone(),
        );
        if let Some(html) = extracted_html {
            extra.insert("description_html".into(), serde_json::Value::String(html));
        }

        let merged = JobPayload {
            title: job.title.or_else(|| staged.title.clone()),
            company: job.company.or_else(|| staged.company.clone()),
            location: job.location.or_else(|| staged.location.clone()),
            description: extracted_description.or_else(|| staged.description.clone()),
            employment_type: job.employment_type.or_else(|| staged.employment_type.clone()),
            salary: job.salary.or_else(|| staged.salary.clone()),
            posted_at: job.posted_at.or_else(|| staged.posted_at.clone()),
            apply_url: job.apply_url.or_else(|| staged.apply_url.clone()),
            page_type: PageType::Job,
            raw_text: truncate_chars(&page.text, 60_000),
            extra,
        };
        let persisted = serde_json::to_value(&merged)?;
        (merged, persisted)
    };

    let prepared = extraction::prepare(&scored_payload).await?;
    let scored = match extraction::evaluate(source, &cv, &scored_payload, &prepared).await {
        Ok(scored) => scored,
        Err(error) => return record_attempt_failure(&attempt, &error.to_string()).await,
    };
    db::transaction(async move |_| {
        let Some(current) = Pipeline::find(attempt.pipeline_id).await? else {
            return Ok(());
        };
        if !attempt.matches(&current) {
            return Ok(());
        }
        let catalog = if knowledge::enabled()? {
            Some(Box::pin(Catalog::load()).await?)
        } else {
            None
        };
        let scan = save_scan(&current, &cv, source.model_id(), &scored.evaluation).await?;
        mark_evaluated(&current, persisted_payload).await?;
        let refreshed = Pipeline::query()
            .with(Pipeline::scan)
            .find_or_fail(attempt.pipeline_id)
            .await?;
        if let Some(catalog) = catalog.as_ref() {
            knowledge_actions::index_current(
                catalog,
                &refreshed,
                &scan,
                &scored_payload,
                scored.observations.as_deref(),
                scored.complete,
            )
            .await?;
        }
        Ok(())
    })
    .await
}

#[derive(Clone)]
struct EvaluationAttempt {
    pipeline_id: i64,
    started_at: Option<Timestamp>,
    payload: Option<serde_json::Value>,
}

impl EvaluationAttempt {
    fn matches(&self, row: &Pipeline) -> bool {
        row.id == self.pipeline_id
            && row.status == PipelineStatus::Fetched
            && row.evaluated_at.is_none()
            && row.evaluation_started_at == self.started_at
            && row.payload == self.payload
    }
}

fn staged_payload(pipeline: &Pipeline) -> JobPayload {
    pipeline
        .payload
        .as_ref()
        .and_then(|value| serde_json::from_value::<JobPayload>(value.clone()).ok())
        .unwrap_or_else(|| JobPayload {
            title: None,
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra: Default::default(),
        })
}

async fn mark_evaluated(pipeline: &Pipeline, payload: serde_json::Value) -> laravel::Result<()> {
    let mut row = pipeline.clone();
    let status = PipelineStatus::Evaluated;
    let evaluated_at = Some(now_ts());
    let evaluation_started_at: Option<Timestamp> = None;
    let error: Option<String> = None;
    let payload = Some(payload);

    update!(row {
        status,
        evaluated_at,
        evaluation_started_at,
        error,
        payload
    })
    .await?;

    Ok(())
}

async fn mark_skipped(attempt: &EvaluationAttempt, reason: &str) -> laravel::Result<()> {
    let attempt = attempt.clone();
    let reason = reason.to_string();

    db::transaction(async move |_| {
        let Some(mut row) = Pipeline::find(attempt.pipeline_id).await? else {
            return Ok(());
        };
        if !attempt.matches(&row) {
            return Ok(());
        }
        let status = PipelineStatus::Skipped;
        let error = Some(reason);
        let evaluation_started_at: Option<Timestamp> = None;
        update!(row {
            status,
            error,
            evaluation_started_at
        })
        .await?;
        Ok(())
    })
    .await
}

async fn record_attempt_failure(attempt: &EvaluationAttempt, message: &str) -> laravel::Result<()> {
    let attempt = attempt.clone();
    let message = message.to_string();

    db::transaction(async move |_| {
        let Some(mut row) = Pipeline::find(attempt.pipeline_id).await? else {
            return Ok(());
        };
        if !attempt.matches(&row) {
            return Ok(());
        }
        let error = Some(message);
        let evaluation_started_at: Option<Timestamp> = None;
        update!(row {
            error,
            evaluation_started_at
        })
        .await?;
        Ok(())
    })
    .await
}

fn now_ts() -> Timestamp {
    laravel::now().timestamp()
}
