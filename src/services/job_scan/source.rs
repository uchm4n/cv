use url::Url;

use crate::models::{Cv, Evaluation, JobPayload};
use crate::services::job_scan::ai::{AiClient, AiError, PageExtraction};
use crate::services::job_scan::fetch::{FetchError, FetchedPage};
use crate::services::job_scan::fetcher::Fetcher;

#[allow(async_fn_in_trait)]
pub trait JobSource {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError>;
    async fn extract(&self, text: &str, source_url: &str) -> Result<PageExtraction, AiError>;
    async fn score(&self, cv: &Cv, job: &JobPayload) -> Result<Evaluation, AiError>;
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
        self.fetcher.fetch(url).await
    }

    async fn extract(&self, text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        self.ai.extract_page(text, source_url).await
    }

    async fn score(&self, cv: &Cv, job: &JobPayload) -> Result<Evaluation, AiError> {
        self.ai.score_job(cv, job).await
    }

    fn model_id(&self) -> &str {
        self.ai.model()
    }
}
