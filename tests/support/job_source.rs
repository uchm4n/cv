use app::models::{Confidence, Evaluation, JobPayload, PageType};
use app::models::{Cv, Decision};
use app::services::job_scan::ai::{AiError, ExtractedJob, PageExtraction, ScoreMode, ScoredJob};
use app::services::job_scan::fetch::{FetchError, FetchedPage};
use app::services::job_scan::source::JobSource;
use std::collections::HashMap;
use std::sync::Mutex;

pub struct FakeSource {
    pages: HashMap<String, PageExtraction>,
    modes: Mutex<Vec<String>>,
}

impl FakeSource {
    #[cfg_attr(feature = "standalone", allow(dead_code))]
    pub fn modes(&self) -> Vec<String> {
        self.modes.lock().unwrap().clone()
    }
}

impl JobSource for FakeSource {
    async fn fetch(&self, url: &url::Url) -> Result<FetchedPage, FetchError> {
        Ok(FetchedPage {
            final_url: url.clone(),
            text: url.to_string(),
            raw: url.to_string(),
            content_type: "text/html".into(),
            used_browser: false,
        })
    }

    async fn extract(&self, _text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        self.pages
            .get(source_url)
            .cloned()
            .ok_or_else(|| AiError::InvalidResponse("missing".into()))
    }

    async fn score(&self, _cv: &Cv, _job: &JobPayload, mode: &ScoreMode) -> Result<ScoredJob, AiError> {
        self.modes.lock().unwrap().push(mode_name(mode));
        Ok(ScoredJob {
            evaluation: Evaluation {
                score: 4.2,
                decision: Decision::Apply,
                archetype: "full_stack".into(),
                confidence: Confidence::High,
                summary: "Strong fit".into(),
                dimensions: vec![],
                strengths: vec![],
                gaps: vec![],
                red_flags: vec![],
                requirements: vec![],
                next_action: "Apply".into(),
            },
            observations: None,
            complete: false,
        })
    }

    fn model_id(&self) -> &str {
        "test/model"
    }
}

fn mode_name(mode: &ScoreMode) -> String {
    match mode {
        ScoreMode::Standard => "standard".into(),
        ScoreMode::Discover(_) => "discover".into(),
    }
}

pub fn one_job() -> FakeSource {
    FakeSource {
        modes: Mutex::new(Vec::new()),
        pages: HashMap::from([(
            "https://example.com/jobs/1".into(),
            PageExtraction {
                page_type: PageType::Job,
                reason: None,
                jobs: vec![ExtractedJob {
                    url: None,
                    title: Some("Rust Engineer".into()),
                    company: Some("Acme".into()),
                    location: None,
                    description: None,
                    employment_type: None,
                    salary: None,
                    posted_at: None,
                    apply_url: None,
                    metadata: Default::default(),
                    description_html: None,
                }],
            },
        )]),
    }
}
