use laravel::config;
use laravel::model::update;
use laravel::queue::{IntoMiddleware, Queueable, job};
use laravel::time::Timestamp;
use url::Url;

use crate::config::services::{Ai as AiConfig, Scan as ScanConfig};
use crate::models::{JobPayload, PageType, Pipeline, PipelineStatus};
use crate::services::job_scan::ai::{AiClient, ScoreMode, ai_pin_mismatch, truncate_chars};
use crate::services::job_scan::browser::auth_wall_reason;
use crate::services::job_scan::fetcher::Fetcher;
use crate::services::job_scan::save_scan;
use crate::services::job_scan::source::{JobSource, WebJobSource};
use crate::support::cvs::scan_profile;

const MIN_DESCRIPTION_CHARS: usize = 500;

#[derive(Queueable)]
pub struct EvaluatePipeline {
    pub pipeline_id: i64,
    #[serde(default)]
    pub ai_revision: Option<u64>,
}

#[job(queue = "scans", timeout = 10.minutes())]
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

        if let Some(message) = ai_pin_mismatch(self.ai_revision) {
            let _ = record_evaluation_failure(self.pipeline_id, &message).await;
            return Ok(());
        }

        let app_config = config();
        let ai = match AiClient::new(app_config.section::<AiConfig>()) {
            Ok(ai) => ai,
            Err(error) => {
                let _ = record_evaluation_failure(self.pipeline_id, &error.to_string()).await;
                return Ok(());
            }
        };
        let fetcher = match Fetcher::from_config(app_config.section::<ScanConfig>(), &app_config.app.base_path) {
            Ok(fetcher) => fetcher,
            Err(error) => {
                let _ = record_evaluation_failure(self.pipeline_id, &error).await;
                return Ok(());
            }
        };
        let source = WebJobSource::new(ai, fetcher);

        let result = execute_evaluate_pipeline(&pipeline, &source).await;
        source.close().await;

        result
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let _ = record_evaluation_failure(self.pipeline_id, &error.to_string()).await;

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

    let evaluation_started_at = Some(now_ts());
    update!(row { evaluation_started_at }).await?;

    let Some(cv) = scan_profile().await? else {
        return record_evaluation_failure(
            row.id,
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
            Err(error) => return record_evaluation_failure(row.id, &format!("invalid URL: {error}")).await,
        };
        let page = match source.fetch(&url).await {
            Ok(page) => page,
            Err(error) => return record_evaluation_failure(row.id, &error.to_string()).await,
        };
        let extraction = match source.extract(&page.text, page.final_url.as_str()).await {
            Ok(extraction) => extraction,
            Err(error) => return record_evaluation_failure(row.id, &error.to_string()).await,
        };

        match extraction.page_type {
            PageType::NotJob => {
                let reason = auth_wall_reason(&page.text)
                    .unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
                return mark_skipped(&row, &reason).await;
            }
            PageType::Listing => return mark_skipped(&row, "nested listing not followed").await,
            PageType::Job => {}
        }

        let Some(job) = extraction.jobs.into_iter().next() else {
            return record_evaluation_failure(row.id, "job page returned no job data").await;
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

    let evaluation = match source.score(&cv, &scored_payload, &ScoreMode::Standard).await {
        Ok(scored) => scored.evaluation,
        Err(error) => return record_evaluation_failure(row.id, &error.to_string()).await,
    };

    save_scan(&row, &cv, source.model_id(), &evaluation).await?;
    mark_evaluated(&row, persisted_payload).await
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

async fn mark_skipped(pipeline: &Pipeline, reason: &str) -> laravel::Result<()> {
    let mut row = pipeline.clone();
    let status = PipelineStatus::Skipped;
    let error = Some(reason.to_string());
    let evaluation_started_at: Option<Timestamp> = None;

    update!(row {
        status,
        error,
        evaluation_started_at
    })
    .await?;

    Ok(())
}

async fn record_evaluation_failure(pipeline_id: i64, message: &str) -> laravel::Result<()> {
    let Some(mut row) = Pipeline::find(pipeline_id).await? else {
        return Ok(());
    };

    if row.status != PipelineStatus::Fetched || row.evaluated_at.is_some() {
        return Ok(());
    }

    let error = Some(message.to_string());
    let evaluation_started_at: Option<Timestamp> = None;

    update!(row {
        error,
        evaluation_started_at
    })
    .await?;

    Ok(())
}

fn now_ts() -> Timestamp {
    laravel::now().timestamp()
}
