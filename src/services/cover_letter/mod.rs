use crate::config::services::AiProvider;
use crate::models::{CoverLetterContent, Cv, Pipeline, Scan};
use crate::services::ai::{AI_TIMEOUT, AiClient, AiError};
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
    let deadline = tokio::time::Instant::now() + AI_TIMEOUT;
    let mut system = system_prompt();
    let mut result = ai
        .generate(&system, user_prompt(cv, pipeline, scan))
        .await
        .map(sanitize);
    let invalid = match &result {
        Ok(content) => is_empty(content),
        Err(error) => matches!(error, AiError::InvalidResponse(_)),
    };
    if ai.provider() == AiProvider::DeepSeek && invalid {
        system.push_str(
            "\nWrite a nonempty letter. Include all five fields, with highlights and body as arrays of strings.",
        );
        result = tokio::time::timeout_at(deadline, ai.generate_once(&system, user_prompt(cv, pipeline, scan)))
            .await
            .map_err(|_| AiError::Request("timed out".into()))?
            .map(sanitize);
    }

    result.map_err(|error| match error {
        AiError::InvalidResponse(reason) => AiError::InvalidResponse(format!("cover letter ({reason})")),
        other => other,
    })
}

pub(crate) fn is_empty(content: &CoverLetterContent) -> bool {
    content.opening.is_empty() && content.body.is_empty() && content.closing.is_empty()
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
