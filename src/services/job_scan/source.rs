use url::Url;

use crate::models::{Cv, JobPayload};
use crate::services::job_scan::ai::{AiClient, AiError, EXTRACT_PROMPT, PageExtraction, ScoreMode, ScoredJob};
use crate::services::job_scan::fetch::{FetchError, FetchedPage, preserves_text, structured_text};
use crate::services::job_scan::fetcher::Fetcher;
use crate::services::knowledge;

#[allow(async_fn_in_trait)]
pub trait JobSource {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError>;
    async fn extract(&self, text: &str, source_url: &str) -> Result<PageExtraction, AiError>;
    async fn score(&self, cv: &Cv, job: &JobPayload, mode: &ScoreMode) -> Result<ScoredJob, AiError>;
    fn model_id(&self) -> &str;
}

pub struct WebJobSource {
    ai: AiClient,
    fetcher: Fetcher,
}

impl WebJobSource {
    pub fn new(ai: AiClient, fetcher: Fetcher) -> Self {
        Self { ai, fetcher }
    }

    pub async fn close(&self) {
        self.fetcher.close().await;
    }
}

impl JobSource for WebJobSource {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        let mut page = self.fetcher.fetch(url).await?;
        if knowledge::enabled().map_err(|error| FetchError::Request(error.to_string()))? {
            preserve_structure(&mut page);
        }
        Ok(page)
    }

    async fn extract(&self, text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        if !knowledge::enabled().map_err(|error| AiError::Request(error.to_string()))? {
            return self.ai.extract_page(text, source_url).await;
        }
        let prompt = format!(
            "{EXTRACT_PROMPT}\nPreserve the visible wording, headings, paragraphs and list boundaries in description."
        );
        self.ai.extract_with_prompt(text, source_url, &prompt).await
    }

    async fn score(&self, cv: &Cv, job: &JobPayload, mode: &ScoreMode) -> Result<ScoredJob, AiError> {
        match mode {
            ScoreMode::Discover(known)
                if knowledge::enabled().map_err(|error| AiError::Request(error.to_string()))? =>
            {
                self.ai.score_with_knowledge(cv, job, known).await
            }
            _ => Ok(ScoredJob {
                evaluation: self.ai.score_job(cv, job).await?,
                observations: None,
                complete: false,
            }),
        }
    }

    fn model_id(&self) -> &str {
        self.ai.model()
    }
}

fn preserve_structure(page: &mut FetchedPage) {
    if page.raw == page.text {
        return;
    }

    let rendered = structured_text(&page.raw);
    let omit_bullets = |ch: &char| *ch != '•';
    if preserves_text(
        page.text.chars().filter(omit_bullets),
        rendered.chars().filter(omit_bullets),
    ) {
        page.text = rendered;
    }
}

#[test]
fn knowledge_capture_keeps_stabilized_browser_text() {
    let text = "Required\nRust  and  C++\nPreferred\nGo";
    for raw in [text, "<main><h2>Required</h2><p>Rust and C++</p></main>"] {
        let mut page = FetchedPage {
            final_url: Url::parse("https://example.com/frame").unwrap(),
            text: text.into(),
            raw: raw.into(),
            content_type: "text/html".into(),
            used_browser: false,
        };
        preserve_structure(&mut page);
        assert_eq!(page.text, text);
    }
}

#[test]
fn knowledge_capture_keeps_stabilized_line_boundaries() {
    let text = "Required\nRust\nPreferred\nGo";
    let mut page = FetchedPage {
        final_url: Url::parse("https://example.com/frame").unwrap(),
        text: text.into(),
        raw: "<main>Required Rust Preferred Go</main>".into(),
        content_type: "text/html".into(),
        used_browser: false,
    };
    preserve_structure(&mut page);
    assert_eq!(page.text, text);
}
