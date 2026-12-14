use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::models::{Confidence, Decision, JobPayload, Pipeline, PipelineStatus, Scan};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PipelineCard {
    pub pipeline_id: i64,
    pub url: String,
    pub original_url: String,
    pub source_url: Option<String>,
    pub host: String,
    pub status: PipelineStatus,
    pub company: Option<String>,
    pub title: Option<String>,
    pub location: Option<String>,
    pub salary: Option<String>,
    pub apply_url: Option<String>,
    pub score: Option<f64>,
    pub decision: Option<Decision>,
    pub confidence: Option<Confidence>,
    pub summary: Option<String>,
    pub created_at: Timestamp,
    pub applied_at: Option<Timestamp>,
    pub fetched_at: Option<Timestamp>,
    pub evaluated_at: Option<Timestamp>,
    pub display_at: Timestamp,
}

impl PipelineCard {
    pub fn from_pipeline(pipeline: &Pipeline, scan: Option<&Scan>) -> Self {
        let job = pipeline
            .payload
            .as_ref()
            .and_then(|payload| serde_json::from_value::<JobPayload>(payload.clone()).ok());
        let evaluated_at = pipeline.evaluated_at.or_else(|| scan.map(|scan| scan.evaluated_at));
        let display_at = evaluated_at.or(pipeline.fetched_at).unwrap_or(pipeline.created_at);

        Self {
            pipeline_id: pipeline.id,
            url: pipeline.url.clone(),
            original_url: pipeline.original_url.clone(),
            source_url: pipeline.source_url.clone(),
            host: host_of(&pipeline.url),
            status: pipeline.status,
            company: job.as_ref().and_then(|job| job.company.clone()),
            title: job.as_ref().and_then(|job| job.title.clone()),
            location: job.as_ref().and_then(|job| job.location.clone()),
            salary: job.as_ref().and_then(|job| job.salary.clone()),
            apply_url: job.as_ref().and_then(|job| job.apply_url.clone()),
            score: scan.map(|scan| scan.score),
            decision: scan.map(|scan| scan.decision),
            confidence: scan.map(|scan| scan.confidence),
            summary: scan.map(|scan| scan.summary.clone()),
            created_at: pipeline.created_at,
            applied_at: pipeline.applied_at,
            fetched_at: pipeline.fetched_at,
            evaluated_at,
            display_at,
        }
    }
}

pub fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host.trim_start_matches("www.").to_string()))
        .unwrap_or_else(|| "unknown".into())
}

/// The job payload as the AI prompts see it: no page text, capped description.
pub fn prompt_json(pipeline: &Pipeline) -> String {
    let mut job = pipeline.payload.clone().unwrap_or_else(|| serde_json::json!({}));

    if let Some(object) = job.as_object_mut() {
        object.remove("raw_text");

        if let Some(description) = object
            .get("description")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
        {
            object.insert(
                "description".into(),
                serde_json::Value::String(description.chars().take(30_000).collect()),
            );
        }
    }

    serde_json::to_string_pretty(&job).unwrap_or_else(|_| "{}".into())
}
