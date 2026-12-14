use crate::models::{CoverLetterContent, Cv, Pipeline, Scan};
use crate::services::job_scan::ai::{AiClient, AiError};
use crate::support::rich_text::sanitize_rich_text;

pub const SYSTEM_PROMPT: &str = include_str!("prompts/cover_letter.md");

pub fn system_prompt() -> String {
    SYSTEM_PROMPT.trim().to_string()
}

pub fn user_prompt(cv: &Cv, pipeline: &Pipeline, scan: &Scan) -> String {
    let cv_json = serde_json::to_string_pretty(cv).unwrap_or_else(|_| "{}".into());
    let job_json = crate::support::pipelines::prompt_json(pipeline);
    let evaluation_json = serde_json::to_string_pretty(&scan.evaluation.0).unwrap_or_else(|_| "{}".into());

    format!("CANDIDATE CV (JSON):\n{cv_json}\n\nJOB (JSON):\n{job_json}\n\nEVALUATION (JSON):\n{evaluation_json}")
}

pub async fn generate(ai: &AiClient, cv: &Cv, pipeline: &Pipeline, scan: &Scan) -> Result<CoverLetterContent, AiError> {
    ai.generate(system_prompt().as_str(), user_prompt(cv, pipeline, scan))
        .await
}

pub fn sanitize(content: CoverLetterContent) -> CoverLetterContent {
    fn clean(value: &str) -> String {
        sanitize_rich_text(value).trim().to_string()
    }

    CoverLetterContent {
        greeting: clean(&content.greeting),
        opening: clean(&content.opening),
        highlights: content
            .highlights
            .iter()
            .map(|item| clean(item))
            .filter(|item| !item.is_empty())
            .take(6)
            .collect(),
        body: content
            .body
            .iter()
            .map(|item| clean(item))
            .filter(|item| !item.is_empty())
            .take(3)
            .collect(),
        closing: clean(&content.closing),
    }
}
