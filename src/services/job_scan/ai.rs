use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::{Cv, Evaluation, JobPayload, PageType};
pub use crate::services::ai::{
    AiClient, AiEffort, AiError, ProbeDetail, ProbeReason, ProbeReport, ProbeStatus, ai_pin_mismatch, current_ai_pin,
};

pub(super) const EXTRACT_PROMPT: &str = include_str!("prompts/extract.md");
const SCORE_PROMPT: &str = include_str!("prompts/score.md");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PageExtraction {
    pub page_type: PageType,
    pub reason: Option<String>,
    pub jobs: Vec<ExtractedJob>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "ExtractedJob")]
pub struct ExtractedJob<M = String> {
    pub url: Option<String>,
    pub title: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub employment_type: Option<String>,
    pub salary: Option<String>,
    pub posted_at: Option<String>,
    pub apply_url: Option<String>,
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, M>,
    #[serde(default)]
    pub description_html: Option<String>,
}

impl AiClient {
    pub async fn extract_page(&self, text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        self.extract_with_prompt(text, source_url, EXTRACT_PROMPT).await
    }

    pub(super) async fn extract_with_prompt(
        &self,
        text: &str,
        source_url: &str,
        prompt: &str,
    ) -> Result<PageExtraction, AiError> {
        let page = format!(
            "POSTING URL: {source_url}\n\nPAGE TEXT:\n{}",
            truncate_chars(text, 60_000)
        );

        let mut extraction: PageExtraction = self.generate(prompt, page).await?;
        validate_extraction(&mut extraction)?;

        Ok(extraction)
    }

    pub async fn score_job(&self, cv: &Cv, job: &JobPayload) -> Result<Evaluation, AiError> {
        let evaluation: Evaluation = self.generate(SCORE_PROMPT, score_prompt(cv, job)).await?;

        if !evaluation.score.is_finite() || !(1.0..=5.0).contains(&evaluation.score) {
            return Err(AiError::InvalidResponse("AI evaluation score is out of range".into()));
        }

        if evaluation.dimensions.iter().any(|dimension| {
            dimension
                .score
                .is_some_and(|s| !s.is_finite() || !(1.0..=5.0).contains(&s))
        }) {
            return Err(AiError::InvalidResponse("AI evaluation score is out of range".into()));
        }

        const MAX_LIST: usize = 100;
        if evaluation.dimensions.len() > MAX_LIST
            || evaluation.strengths.len() > MAX_LIST
            || evaluation.gaps.len() > MAX_LIST
            || evaluation.red_flags.len() > MAX_LIST
            || evaluation.requirements.len() > MAX_LIST
        {
            return Err(AiError::InvalidResponse(
                "AI evaluation exceeded the maximum list size".into(),
            ));
        }

        Ok(evaluation)
    }
}

fn validate_extraction(extraction: &mut PageExtraction) -> Result<(), AiError> {
    if extraction.jobs.len() > 1_000 {
        return Err(AiError::InvalidResponse(
            "AI extraction exceeded the maximum number of jobs".into(),
        ));
    }

    for job in &mut extraction.jobs {
        if job.metadata.len() > 100 {
            return Err(AiError::InvalidResponse(
                "AI extraction exceeded the maximum metadata size".into(),
            ));
        }

        for url in [&mut job.url, &mut job.apply_url] {
            if let Some(value) = url {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    *url = None;
                } else if !allowed_url(trimmed) {
                    return Err(AiError::InvalidResponse(
                        "AI extraction returned a disallowed URL".into(),
                    ));
                } else {
                    *value = trimmed.to_string();
                }
            }
        }
    }

    Ok(())
}

fn allowed_url(value: &str) -> bool {
    if value.chars().any(|ch| ch.is_control() || ch.is_whitespace()) || value.starts_with("//") {
        return false;
    }

    let first = value.char_indices().find(|(_, ch)| matches!(ch, ':' | '/' | '?' | '#'));

    match first {
        Some((index, ':')) => {
            matches!(value[..index].to_ascii_lowercase().as_str(), "http" | "https")
                && url::Url::parse(value).is_ok_and(|url| url.host_str().is_some_and(|host| !host.is_empty()))
        }
        _ => true,
    }
}

pub fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub fn score_prompt(cv: &Cv, job: &JobPayload) -> String {
    let cv_json = serde_json::to_string_pretty(cv).unwrap_or_else(|_| "{}".into());
    let mut job = serde_json::to_value(job).unwrap_or_else(|_| serde_json::Value::Object(Default::default()));

    if let Some(object) = job.as_object_mut() {
        object.remove("raw_text");
        object.remove("description_html");

        if let Some(description) = object
            .get("description")
            .and_then(|value| value.as_str())
            .map(str::to_string)
        {
            object.insert(
                "description".into(),
                serde_json::Value::String(truncate_chars(&description, 30_000)),
            );
        }
    }

    let job_json = serde_json::to_string_pretty(&job).unwrap_or_else(|_| "{}".into());

    format!("CANDIDATE CV (JSON):\n{cv_json}\n\nJOB (JSON):\n{job_json}")
}
