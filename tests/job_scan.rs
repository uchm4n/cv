use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use app::actions::knowledge as knowledge_actions;
use app::config::services::{Ai, AiProvider};
use app::models::{
    Confidence, Cv, CvType, Decision, DimensionEvaluation, Evaluation, Evidence, Importance, JobPayload,
    KnowledgeExtraction, KnowledgeTopic, KnowledgeTopicAlias, Match, Observation, PageType, Pipeline, PipelineStatus,
    Scan, ScanRun, ScanRunStatus, TopicStatus, User,
};
use app::services::job_scan::ai::{
    AiClient, AiEffort, AiError, ExtractedJob, PageExtraction, ScoreMode, ScoredJob, score_prompt, truncate_chars,
};
use app::services::job_scan::browser::{BrowserWindow, auth_wall_reason, launch_args, public_http_url, text_is_stable};
use app::services::job_scan::fetch::{
    FetchError, FetchedPage, fetch_page, fetch_raw_page, html_to_text, structured_text,
};
use app::services::job_scan::fetcher::{AutoFetcher, FetchMode, Fetcher, HttpFetcher, PageFetcher, should_fallback};
use app::services::job_scan::prepare_inputs;
use app::services::job_scan::source::{JobSource, WebJobSource};
use app::services::job_scan::url::{is_public_host, normalize_url};
use app::services::job_scan::{Outcome, ScanOptions, scan_url};
use app::services::knowledge::{Catalog, EXTRACTION_CONTRACT, key};
use laravel::db;
use laravel::db::Json;
use laravel::http::client;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use serde_json::json;
use url::Url;

mod support;

use support::ai_http::{CapturedRequest, serve_ok};

fn evaluation() -> Evaluation {
    Evaluation {
        score: 4.2,
        decision: Decision::Apply,
        archetype: "full_stack".into(),
        confidence: Confidence::High,
        summary: "Strong fit".into(),
        dimensions: vec![DimensionEvaluation {
            name: "cv_match".into(),
            score: Some(4.0),
            reason: "Rust and queue work match".into(),
            evidence: Evidence::Supported,
        }],
        strengths: vec!["Rust".into()],
        gaps: vec![],
        red_flags: vec![],
        requirements: vec![],
        next_action: "Apply".into(),
    }
}

async fn cv() -> Cv {
    Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await
        .unwrap()
}

async fn insert_pipeline(url: &str) -> laravel::Result<Pipeline> {
    create!(Pipeline {
        url: url,
        original_url: url,
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<laravel::time::Timestamp>,
    })
    .await
}

async fn insert_scan(pipeline: &Pipeline, cv: &Cv, evaluation: Evaluation) -> laravel::Result<Scan> {
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: evaluation.score,
        decision: evaluation.decision,
        archetype: evaluation.archetype.clone(),
        confidence: evaluation.confidence,
        summary: evaluation.summary.clone(),
        evaluation: Json(evaluation),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await
}

#[laravel::test]
async fn pipeline_and_scan_load_as_one_to_one(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let pipeline = insert_pipeline("https://example.com/jobs/1").await?;
    let scan = insert_scan(&pipeline, &cv, evaluation()).await?;

    let loaded = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;
    assert_eq!(loaded.scan.as_ref().map(|scan| scan.id), Some(scan.id));

    Ok(())
}

#[laravel::test]
async fn pipeline_url_is_unique(_app: Application) -> laravel::Result<()> {
    insert_pipeline("https://example.com/jobs/1").await?;
    assert!(insert_pipeline("https://example.com/jobs/1").await.is_err());

    Ok(())
}

#[laravel::test]
async fn a_pipeline_has_at_most_one_scan(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let pipeline = insert_pipeline("https://example.com/jobs/2").await?;

    insert_scan(&pipeline, &cv, evaluation()).await?;
    assert!(insert_scan(&pipeline, &cv, evaluation()).await.is_err());

    Ok(())
}

#[laravel::test]
async fn deleting_a_pipeline_cascades_its_scan(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let pipeline = insert_pipeline("https://example.com/jobs/3").await?;
    let scan = insert_scan(&pipeline, &cv, evaluation()).await?;

    pipeline.delete().await?;
    assert!(Scan::find(scan.id).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn normalize_url_strips_tracking_and_sorts_query(_app: Application) {
    let url = normalize_url("HTTPS://Example.COM/Jobs/123/?utm_source=x&gh_jid=42&b=2&a=1#top").unwrap();

    assert_eq!(url, "https://example.com/Jobs/123?a=1&b=2&gh_jid=42");
}

#[laravel::test]
async fn normalize_url_keeps_identity_params_distinct(_app: Application) {
    let first = normalize_url("https://example.com/jobs?gh_jid=1").unwrap();
    let second = normalize_url("https://example.com/jobs?gh_jid=2").unwrap();

    assert_ne!(first, second);
}

#[laravel::test]
async fn normalize_url_rejects_non_http_schemes(_app: Application) {
    assert!(normalize_url("ftp://example.com/job").is_err());
    assert!(normalize_url("mailto:jobs@example.com").is_err());
    assert!(normalize_url("not a url").is_err());
}

#[laravel::test]
async fn private_hosts_are_not_public(_app: Application) {
    for raw in [
        "http://localhost:3000/job",
        "http://foo.localhost/job",
        "http://127.0.0.1/job",
        "http://10.0.0.5/job",
        "http://192.168.1.5/job",
        "http://169.254.1.1/job",
        "http://[::1]/job",
        "http://[::ffff:127.0.0.1]/job",
        "http://[::ffff:169.254.169.254]/job",
        "http://[fd00::1]/job",
        "http://[fe80::1]/job",
    ] {
        assert!(!is_public_host(&Url::parse(raw).unwrap()), "{raw}");
    }

    assert!(is_public_host(&Url::parse("https://example.com/job").unwrap()));
}

#[laravel::test]
async fn prepare_inputs_deduplicates_and_reports_failures(_app: Application) {
    let prepared = prepare_inputs(&[
        "https://Example.com/jobs/1?utm_source=a".into(),
        "https://example.com/jobs/1".into(),
        "ftp://example.com/jobs/2".into(),
    ]);

    assert_eq!(prepared.urls, vec!["https://example.com/jobs/1"]);
    assert_eq!(prepared.duplicates, vec!["https://example.com/jobs/1"]);
    assert_eq!(prepared.failures.len(), 1);
    assert_eq!(prepared.failures[0].0, "ftp://example.com/jobs/2");
}

#[laravel::test]
async fn html_to_text_keeps_visible_content(_app: Application) {
    let html = r#"
        <html>
          <head><style>.x{}</style><script>alert(1)</script></head>
          <body>
            <nav>Menu</nav>
            <main><h1>Senior Rust Engineer</h1><p>Build APIs.</p></main>
            <footer>Footer</footer>
          </body>
        </html>
    "#;

    let text = html_to_text(html);
    assert!(text.contains("Senior Rust Engineer"));
    assert!(text.contains("Build APIs."));
    assert!(!text.contains("Menu"));
    assert!(!text.contains("alert"));
    assert!(!text.contains("Footer"));
}

#[laravel::test]
async fn html_to_text_reads_div_only_content(_app: Application) {
    let text = html_to_text("<body><div>Senior Rust Engineer</div><p>Build APIs.</p></body>");

    assert!(text.contains("Senior Rust Engineer"));
    assert!(text.contains("Build APIs."));
}

#[laravel::test]
async fn html_to_text_excludes_navigation_without_blocks(_app: Application) {
    let html = format!("<body><div><nav>{}</nav>Loading…</div></body>", "Menu ".repeat(200));
    let text = html_to_text(&html);

    assert!(!text.contains("Menu"));
    assert!(text.contains("Loading"));
}

#[test]
fn knowledge_capture_preserves_scope() {
    let text = structured_text(
        "<nav>Java</nav><main><h2>Required</h2><li>C<b>++</b></li><h2>Preferred</h2><p>Node.<i>js</i><br>Go</p></main>",
    );
    assert_eq!(text, "Required\n• C++\nPreferred\nNode.js\nGo");
}

#[test]
fn knowledge_capture_attaches_bullets_to_visible_item_text() {
    let html = "<ul><li>\n  <p>C<b>++</b></p></li>\
                <li><script>hidden</script><div><p>Node.<i>js</i></p><p>Go</p></div></li>\
                <li>  </li></ul><p>Preferred</p>";
    assert_eq!(structured_text(html), "• C++\n• Node.js\nGo\nPreferred");
}

#[test]
fn knowledge_capture_collapses_indentation_outside_preformatted_text() {
    let html = "<p>Knowledge of\n   <b>Rust</b>\n  and Python<br>Go</p>\
                <pre><code>C++\nNode.js</code></pre><p>Nice\n  to have</p>";
    assert_eq!(
        structured_text(html),
        "Knowledge of Rust and Python\nGo\nC++\nNode.js\nNice to have"
    );
}

#[test]
fn knowledge_capture_keeps_preformatted_spacing() {
    let html = "<p>Required</p><pre>  let x = 1;\n\tlet y = 2;</pre><p>Nice\n  to have</p>";
    assert_eq!(
        structured_text(html),
        "Required\n  let x = 1;\n\tlet y = 2;\nNice to have"
    );
}

#[test]
fn knowledge_capture_uses_visible_article_content() {
    let html = "<body>Outside<article><header>Menu</header><nav>Java</nav><style>css</style><script>js</script>\
                <p>  Rust   <strong>and</strong>  Python</p><aside>Ad</aside><p>Go</p><footer>Help</footer></article></body>";
    assert_eq!(structured_text(html), "Rust and Python\nGo");
    let deep = format!("{}<p>C<b>++</b></p>{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
    assert_eq!(structured_text(&deep), "C++");
}

#[laravel::test]
async fn fetch_page_rejects_non_html(_app: Application) {
    let http = client::fake().with(
        "example.com/jobs/1",
        client::response().header("content-type", "application/json").body("{}"),
    );

    let result = fetch_page(&Url::parse("https://example.com/jobs/1").unwrap()).await;

    assert!(matches!(result, Err(FetchError::UnsupportedContentType(_))));
    http.assert_sent_count(1);
}

#[laravel::test]
async fn fetch_page_skips_javascript_shells(_app: Application) {
    let http = client::fake().with(
        "example.com/jobs/1",
        client::response()
            .header("content-type", "text/html")
            .body("<main>Loading…</main>"),
    );

    let result = fetch_page(&Url::parse("https://example.com/jobs/1").unwrap()).await;

    assert!(matches!(result, Err(FetchError::NeedsBrowser(_))));
    http.assert_sent_count(1);
}

#[laravel::test]
async fn fetch_page_returns_visible_text(_app: Application) {
    let body = format!("<main><p>{}</p></main>", "Rust and queues. ".repeat(30));
    let http = client::fake().with(
        "example.com/jobs/2",
        client::response()
            .header("content-type", "text/html; charset=utf-8")
            .body(body),
    );

    let page = fetch_page(&Url::parse("https://example.com/jobs/2").unwrap())
        .await
        .unwrap();

    assert!(page.text.contains("Rust and queues."));
    http.assert_sent_count(1);
}

#[laravel::test]
async fn raw_fetch_accepts_json_and_reports_content_type(_app: Application) {
    let http = client::fake().with(
        "example.com/jobs.json",
        client::response()
            .header("content-type", "application/json")
            .body(r#"{"jobs":[]}"#),
    );

    let fetched = fetch_raw_page(&Url::parse("https://example.com/jobs.json").unwrap())
        .await
        .unwrap();

    assert_eq!(fetched.body, r#"{"jobs":[]}"#);
    assert!(fetched.content_type.contains("json"), "{}", fetched.content_type);
    http.assert_sent_count(1);
}

#[laravel::test]
async fn http_fetch_keeps_raw_html(_app: Application) {
    let body = format!("<main><p>{}</p></main>", "Rust and queues. ".repeat(30));
    let http = client::fake().with(
        "example.com/jobs/2",
        client::response()
            .header("content-type", "text/html; charset=utf-8")
            .body(body.clone()),
    );

    let page = fetch_page(&Url::parse("https://example.com/jobs/2").unwrap())
        .await
        .unwrap();

    assert_eq!(page.raw, body);
    assert!(page.content_type.contains("text/html"), "{}", page.content_type);
    http.assert_sent_count(1);
}

#[laravel::test]
async fn fetch_page_rejects_private_urls_before_request(_app: Application) {
    let http = client::fake();
    let result = fetch_page(&Url::parse("http://127.0.0.1/jobs/1").unwrap()).await;

    assert!(matches!(result, Err(FetchError::NonPublicUrl)));
    http.assert_nothing_sent();
}

#[laravel::test]
async fn ai_provider_parses_known_values(_app: Application) {
    assert_eq!("openrouter".parse::<AiProvider>().unwrap(), AiProvider::OpenRouter);
    assert_eq!(" OPEN-CODE ".parse::<AiProvider>().unwrap(), AiProvider::OpenCode);
    assert_eq!("opencode-go".parse::<AiProvider>().unwrap(), AiProvider::OpenCodeGo);
    assert_eq!("OpenCode_Go".parse::<AiProvider>().unwrap(), AiProvider::OpenCodeGo);
    assert_eq!("OpenAI".parse::<AiProvider>().unwrap(), AiProvider::OpenAi);
    assert_eq!("open_ai".parse::<AiProvider>().unwrap(), AiProvider::OpenAi);

    let error = "bogus".parse::<AiProvider>().unwrap_err();
    assert!(error.contains("unknown AI provider `bogus`"));
    assert!(error.contains("openrouter"));
}

#[laravel::test]
async fn ai_provider_selects_a_default_base_url(_app: Application) {
    assert_eq!(
        AiProvider::OpenRouter.default_base_url(),
        "https://openrouter.ai/api/v1"
    );
    assert_eq!(
        AiProvider::OpenCode.default_base_url(),
        "https://opencode.ai/inference/openai/v1"
    );
    assert_eq!(
        AiProvider::OpenCodeGo.default_base_url(),
        "https://opencode.ai/inference/go/openai/v1"
    );
    assert_eq!(AiProvider::OpenAi.default_base_url(), "https://api.openai.com/v1");
}

#[laravel::test]
async fn ai_base_url_prefers_an_explicit_override(_app: Application) {
    let config = Ai {
        provider: AiProvider::OpenCode,
        api_key: Some("test-key".into()),
        model: "kimi-k3".into(),
        base_url: None,
        reasoning_effort: None,
        session_id: None,
    };
    assert_eq!(config.base_url(), "https://opencode.ai/inference/openai/v1");

    let config = Ai {
        base_url: Some("http://localhost:1234/v1".into()),
        ..config
    };
    assert_eq!(config.base_url(), "http://localhost:1234/v1");
}

#[laravel::test]
async fn ai_base_url_detects_a_base_url_for_another_provider(_app: Application) {
    let mut config = Ai {
        provider: AiProvider::OpenCode,
        api_key: None,
        model: "kimi-k3".into(),
        base_url: Some("https://openrouter.ai/api/v1/".into()),
        reasoning_effort: None,
        session_id: None,
    };
    assert_eq!(config.base_url_provider_mismatch(), Some(AiProvider::OpenRouter));

    config.base_url = Some("https://opencode.ai/inference/openai/v1".into());
    assert_eq!(config.base_url_provider_mismatch(), None);

    config.base_url = Some("http://localhost:1234/v1".into());
    assert_eq!(config.base_url_provider_mismatch(), None);

    config.base_url = None;
    assert_eq!(config.base_url_provider_mismatch(), None);
}

fn opencode_app() -> Application {
    app::testing::configure()
        .with_env("AI_PROVIDER", "opencode")
        .with_env("AI_API_KEY", "oc_sk_test")
        .with_env("AI_MODEL", "kimi-k3")
        .with_env("AI_SESSION_ID", "ses_test")
        .create()
}

#[laravel::test(app = opencode_app)]
async fn ai_config_reads_provider_key_and_model(_app: Application) {
    let config = laravel::config();
    let ai = config.section::<Ai>();

    assert_eq!(ai.provider, AiProvider::OpenCode);
    assert_eq!(ai.api_key.as_deref(), Some("oc_sk_test"));
    assert_eq!(ai.model, "kimi-k3");
    assert_eq!(ai.session_id.as_deref(), Some("ses_test"));
}

#[laravel::test]
async fn ai_client_requires_a_key(_app: Application) {
    let config = Ai {
        provider: AiProvider::OpenRouter,
        api_key: None,
        model: "test/model".into(),
        base_url: None,
        reasoning_effort: None,
        session_id: None,
    };

    assert!(matches!(AiClient::new(&config), Err(AiError::MissingKey)));
}

#[laravel::test]
async fn ai_client_parses_max_reasoning_effort(_app: Application) {
    let config = Ai {
        provider: AiProvider::OpenRouter,
        api_key: Some("test-key".into()),
        model: "test/model".into(),
        base_url: None,
        reasoning_effort: Some("max".into()),
        session_id: None,
    };
    let client = AiClient::new(&config).unwrap();

    assert_eq!(client.reasoning_effort(), Some(AiEffort::Max));
}

#[laravel::test]
async fn ai_client_rejects_unknown_reasoning_effort(_app: Application) {
    let config = Ai {
        provider: AiProvider::OpenRouter,
        api_key: Some("test-key".into()),
        model: "test/model".into(),
        base_url: None,
        reasoning_effort: Some("turbo".into()),
        session_id: None,
    };

    assert!(matches!(
        AiClient::new(&config),
        Err(AiError::InvalidReasoningEffort(_))
    ));
}

#[laravel::test]
async fn reasoning_effort_maps_to_request_body(_app: Application) {
    assert_eq!(
        AiEffort::Max.request_body(),
        json!({ "reasoning": { "effort": "max" } })
    );
    assert_eq!(
        AiEffort::XHigh.request_body(),
        json!({ "reasoning": { "effort": "xhigh" } })
    );
    assert_eq!(AiEffort::parse("MAX").unwrap(), AiEffort::Max);
}

fn listing_client() -> (AiClient, std::sync::mpsc::Receiver<CapturedRequest>) {
    let content = r#"{"page_type":"listing","reason":null,"jobs":[]}"#;
    let body = json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 0,
        "model": "kimi-k3",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
    .to_string();
    let (base_url, request) = serve_ok(body);

    let config = Ai {
        provider: AiProvider::OpenCodeGo,
        api_key: Some("oc_sk_test".into()),
        model: "kimi-k3".into(),
        base_url: Some(format!("{base_url}/v1")),
        reasoning_effort: Some("max".into()),
        session_id: None,
    };

    (AiClient::new(&config).unwrap(), request)
}

#[tokio::test]
async fn ai_client_posts_openai_compatible_requests_to_the_configured_endpoint() {
    let (client, request) = listing_client();
    let extraction = client
        .extract_page("page text", "https://example.com/jobs")
        .await
        .unwrap();

    assert_eq!(extraction.page_type, PageType::Listing);

    let request = request.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(
        request.headers["authorization"].to_ascii_lowercase(),
        "bearer oc_sk_test"
    );
    assert_eq!(request.body["model"], "kimi-k3");
    assert_eq!(request.body["reasoning"]["effort"], "max");
    assert_eq!(request.headers["x-opencode-session"], "ses_cv_rust");
    assert!(!request.body.to_string().contains("Preserve the visible wording"));
}

#[laravel::test]
async fn knowledge_capture_web_extraction(_app: Application) {
    let (ai, request) = listing_client();
    let source = WebJobSource::new(ai, Fetcher::Http(HttpFetcher));
    let url = Url::parse("https://example.com/jobs").unwrap();
    let body = format!(
        "<main><h2>Required</h2><li>C<b>++</b></li><p>{}</p></main>",
        "Rust ".repeat(50)
    );
    let http = client::fake().with("example.com/jobs", client::response().body(body.clone()));
    let page = source.fetch(&url).await.unwrap();
    http.assert_sent_count(1);
    assert_eq!(page.raw, body);
    assert!(request.try_recv().is_err());

    source.extract(&page.text, page.final_url.as_str()).await.unwrap();
    let request = request.recv_timeout(Duration::from_secs(5)).unwrap();
    let messages = request.body["messages"].as_array().unwrap();
    let system = messages.iter().find(|m| m["role"] == "system").unwrap()["content"]
        .as_str()
        .unwrap();
    let instruction = "Preserve the visible wording, headings, paragraphs and list boundaries in description.";
    if app::testing::postgres_url().is_some() {
        assert!(page.text.starts_with("Required C ++ Rust"));
        assert!(!system.contains(instruction));
    } else {
        assert!(system.ends_with(instruction));
        assert!(page.text.starts_with("Required\n• C++\nRust"));
    }
    let user = messages.iter().find(|m| m["role"] == "user").unwrap();
    assert!(user["content"].as_str().unwrap().ends_with(&page.text));
}

#[laravel::test]
async fn ai_client_reports_an_invalid_base_url(_app: Application) {
    let config = Ai {
        provider: AiProvider::OpenAi,
        api_key: Some("test-key".into()),
        model: "test/model".into(),
        base_url: Some("not a url".into()),
        reasoning_effort: None,
        session_id: None,
    };

    let error = AiClient::new(&config).unwrap_err();

    assert!(matches!(error, AiError::Request(_)));
}

#[laravel::test]
async fn listing_extraction_fixture_deserializes(_app: Application) {
    let extraction: PageExtraction = serde_json::from_value(json!({
        "page_type": "listing",
        "reason": null,
        "jobs": [{
            "url": "/jobs/1",
            "title": "Senior Rust Engineer",
            "company": "Acme",
            "location": "Remote",
            "description": null,
            "employment_type": null,
            "salary": null,
            "posted_at": null,
            "apply_url": null
        }]
    }))
    .unwrap();

    assert!(matches!(extraction.page_type, PageType::Listing));
    assert_eq!(extraction.jobs.len(), 1);
    assert_eq!(extraction.jobs[0].url.as_deref(), Some("/jobs/1"));
}

#[laravel::test]
async fn truncate_chars_is_utf8_safe(_app: Application) {
    assert_eq!(truncate_chars("héllo", 3), "hél");
    assert_eq!(truncate_chars("short", 10), "short");
}

fn job_payload() -> JobPayload {
    JobPayload {
        title: Some("Senior Rust Engineer".into()),
        company: Some("Acme".into()),
        location: Some("Remote".into()),
        description: Some("d".repeat(40_000)),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: "SECRET RAW".into(),
        extra: Default::default(),
    }
}

#[laravel::test]
async fn evaluation_fixture_round_trips(_app: Application) {
    let evaluation: Evaluation = serde_json::from_value(json!({
        "score": 4.2,
        "decision": "apply",
        "archetype": "full_stack",
        "confidence": "high",
        "summary": "Strong match.",
        "dimensions": [
            { "name": "cv_match", "score": 4.0, "reason": "Matches.", "evidence": "supported" },
            { "name": "compensation", "score": null, "reason": "Not stated.", "evidence": "unknown" }
        ],
        "strengths": ["Rust"],
        "gaps": ["No Kubernetes"],
        "red_flags": [],
        "requirements": [{
            "requirement": "Rust",
            "importance": "critical",
            "match": "strong",
            "evidence": "CV: Rust services"
        }],
        "next_action": "Apply."
    }))
    .unwrap();

    assert_eq!(evaluation.decision, Decision::Apply);
    assert_eq!(evaluation.confidence, Confidence::High);
    assert_eq!(evaluation.requirements[0].importance, Importance::Critical);
    assert_eq!(evaluation.requirements[0].matched, Match::Strong);
    assert_eq!(serde_json::to_value(&evaluation).unwrap()["decision"], "apply");
}

#[laravel::test]
async fn score_prompt_contains_cv_and_truncated_job(_app: Application) {
    let cv = cv().await;
    let prompt = score_prompt(&cv, &job_payload());

    assert!(prompt.contains("CANDIDATE CV (JSON):"));
    assert!(prompt.contains("JOB (JSON):"));
    assert!(prompt.contains("Senior Rust Engineer"));
    assert!(!prompt.contains("SECRET RAW"));
    assert!(!prompt.contains(&"d".repeat(30_001)));
    assert!(prompt.contains(&"d".repeat(30_000)));
}

struct FakeSource {
    pages: Mutex<HashMap<String, PageExtraction>>,
    fetched: Mutex<Vec<String>>,
    needs_browser: HashSet<String>,
    redirects: HashMap<String, String>,
    extract_errors: HashSet<String>,
    rendered_too_little: HashMap<String, String>,
    page_text: HashMap<String, String>,
    browser_pages: HashSet<String>,
    fetch_status: HashMap<String, u16>,
    modes: Mutex<Vec<String>>,
    scored: Mutex<Option<ScoredJob>>,
    score_error: Mutex<Option<String>>,
    on_score: Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>,
}

impl FakeSource {
    fn new<I, S>(pages: I) -> Self
    where
        I: IntoIterator<Item = (S, PageExtraction)>,
        S: Into<String>,
    {
        Self {
            pages: Mutex::new(pages.into_iter().map(|(url, page)| (url.into(), page)).collect()),
            fetched: Mutex::new(Vec::new()),
            needs_browser: HashSet::new(),
            redirects: HashMap::new(),
            extract_errors: HashSet::new(),
            rendered_too_little: HashMap::new(),
            page_text: HashMap::new(),
            browser_pages: HashSet::new(),
            fetch_status: HashMap::new(),
            modes: Mutex::new(Vec::new()),
            scored: Mutex::new(None),
            score_error: Mutex::new(None),
            on_score: Mutex::new(None),
        }
    }

    fn fetched(&self) -> Vec<String> {
        self.fetched.lock().unwrap().clone()
    }

    fn modes(&self) -> Vec<String> {
        self.modes.lock().unwrap().clone()
    }

    fn set_page(&self, url: &str, page: PageExtraction) {
        self.pages.lock().unwrap().insert(url.into(), page);
    }

    fn score_result(mut self, scored: ScoredJob) -> Self {
        *self.scored.get_mut().unwrap() = Some(scored);
        self
    }

    fn fail_score(mut self, message: &str) -> Self {
        *self.score_error.get_mut().unwrap() = Some(message.into());
        self
    }

    fn on_score(mut self, hook: Pin<Box<dyn Future<Output = ()> + Send>>) -> Self {
        *self.on_score.get_mut().unwrap() = Some(hook);
        self
    }

    fn needs_browser(mut self, url: &str) -> Self {
        self.needs_browser.insert(url.into());
        self
    }

    fn redirect(mut self, from: &str, to: &str) -> Self {
        self.redirects.insert(from.into(), to.into());
        self
    }

    fn fail_extract(mut self, url: &str) -> Self {
        self.extract_errors.insert(url.into());
        self
    }

    fn rendered_too_little(mut self, url: &str, text: &str) -> Self {
        self.rendered_too_little.insert(url.into(), text.into());
        self
    }

    fn page_text(mut self, url: &str, text: &str) -> Self {
        self.page_text.insert(url.into(), text.into());
        self
    }

    fn browser_page_text(mut self, url: &str, text: &str) -> Self {
        self.page_text.insert(url.into(), text.into());
        self.browser_pages.insert(url.into());
        self
    }

    fn http_status(mut self, url: &str, status: u16) -> Self {
        self.fetch_status.insert(url.into(), status);
        self
    }
}

impl JobSource for FakeSource {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        self.fetched.lock().unwrap().push(url.to_string());

        if let Some(status) = self.fetch_status.get(url.as_str()) {
            return Err(FetchError::Status(*status));
        }

        if let Some(text) = self.rendered_too_little.get(url.as_str()) {
            return Err(FetchError::RenderedTooLittle(text.clone()));
        }

        if self.needs_browser.contains(url.as_str()) {
            return Err(FetchError::NeedsBrowser(12));
        }

        let final_url = self
            .redirects
            .get(url.as_str())
            .and_then(|redirect| Url::parse(redirect).ok())
            .unwrap_or_else(|| url.clone());

        let text = self
            .page_text
            .get(url.as_str())
            .cloned()
            .unwrap_or_else(|| url.to_string());

        Ok(FetchedPage {
            final_url,
            text: text.clone(),
            raw: text,
            content_type: "text/html".into(),
            used_browser: self.browser_pages.contains(url.as_str()),
        })
    }

    async fn extract(&self, _text: &str, source_url: &str) -> Result<PageExtraction, AiError> {
        if self.extract_errors.contains(source_url) {
            return Err(AiError::Request("extract failed".into()));
        }

        self.pages
            .lock()
            .unwrap()
            .get(source_url)
            .cloned()
            .ok_or_else(|| AiError::InvalidResponse("missing fixture".into()))
    }

    async fn score(&self, _cv: &Cv, _job: &JobPayload, mode: &ScoreMode) -> Result<ScoredJob, AiError> {
        self.modes.lock().unwrap().push(mode_name(mode));
        let hook = self.on_score.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }
        if let Some(message) = self.score_error.lock().unwrap().clone() {
            return Err(AiError::Request(message));
        }
        Ok(self.scored.lock().unwrap().clone().unwrap_or(ScoredJob {
            evaluation: evaluation(),
            observations: None,
            complete: false,
        }))
    }

    fn model_id(&self) -> &str {
        "test/model"
    }
}

fn job_page() -> PageExtraction {
    PageExtraction {
        page_type: PageType::Job,
        reason: None,
        jobs: vec![ExtractedJob {
            url: None,
            title: Some("Senior Rust Engineer".into()),
            company: Some("Acme".into()),
            location: Some("Remote".into()),
            description: Some("Build Rust services.".into()),
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            metadata: Default::default(),
            description_html: None,
        }],
    }
}

fn not_job_page() -> PageExtraction {
    PageExtraction {
        page_type: PageType::NotJob,
        reason: Some("Company about page".into()),
        jobs: vec![],
    }
}

#[laravel::test]
async fn a_job_page_creates_a_pipeline_and_scan(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![("https://example.com/jobs/1", job_page())]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Evaluated { .. }));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Evaluated);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn a_not_job_page_is_skipped(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![("https://example.com/about", not_job_page())]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/about",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Skipped { .. }));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/about"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn an_existing_url_is_not_fetched_again(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    insert_pipeline("https://example.com/jobs/1").await?;
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new());

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Duplicate { .. }));
    assert!(source.fetched().is_empty());

    Ok(())
}

#[laravel::test]
async fn a_private_url_is_not_fetched(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new());

    let report = scan_url(
        &source,
        &cv,
        "http://127.0.0.1/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Failed { .. }));
    assert!(source.fetched().is_empty());

    Ok(())
}

#[laravel::test]
async fn force_updates_the_same_pipeline_and_scan(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![("https://example.com/jobs/1", job_page())]);
    let options = ScanOptions {
        force: false,
        max_jobs: 20,
    };

    let first = scan_url(&source, &cv, "https://example.com/jobs/1", &options).await?;
    let first_ids = match &first.outcomes[0] {
        Outcome::Evaluated {
            pipeline_id, scan_id, ..
        } => (*pipeline_id, *scan_id),
        _ => panic!("expected an evaluation"),
    };

    let forced = ScanOptions { force: true, ..options };
    let second = scan_url(&source, &cv, "https://example.com/jobs/1", &forced).await?;
    let second_ids = match &second.outcomes[0] {
        Outcome::Evaluated {
            pipeline_id, scan_id, ..
        } => (*pipeline_id, *scan_id),
        _ => panic!("expected an evaluation"),
    };

    assert_eq!(first_ids, second_ids);

    Ok(())
}

#[laravel::test]
async fn force_job_to_not_job_removes_the_stale_scan(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![("https://example.com/jobs/1", job_page())]);
    scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    let changed = FakeSource::new(vec![("https://example.com/jobs/1", not_job_page())]);
    let report = scan_url(
        &changed,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: true,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Skipped { .. }));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn force_rescore_updates_the_cv_id(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let ai_cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let source = FakeSource::new(vec![("https://example.com/jobs/1", job_page())]);

    scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    scan_url(
        &source,
        &ai_cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: true,
            max_jobs: 20,
        },
    )
    .await?;

    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    let scan = Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.unwrap();
    assert_eq!(scan.cv_id, ai_cv.id);

    Ok(())
}

fn listing_page(links: &[&str]) -> PageExtraction {
    PageExtraction {
        page_type: PageType::Listing,
        reason: None,
        jobs: links
            .iter()
            .map(|link| ExtractedJob {
                url: Some((*link).into()),
                title: Some("Role".into()),
                company: None,
                location: None,
                description: None,
                employment_type: None,
                salary: None,
                posted_at: None,
                apply_url: None,
                metadata: Default::default(),
                description_html: None,
            })
            .collect(),
    }
}

#[laravel::test]
async fn a_listing_creates_one_pipeline_per_job(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        ("https://example.com/careers", listing_page(&["/jobs/1", "/jobs/2"])),
        ("https://example.com/jobs/1", job_page()),
        ("https://example.com/jobs/2", not_job_page()),
    ]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert_eq!(report.outcomes.len(), 2);
    assert!(
        report
            .outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Evaluated { .. }))
    );
    assert!(
        report
            .outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Skipped { .. }))
    );

    let first = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(first.source_url.as_deref(), Some("https://example.com/careers"));

    Ok(())
}

#[laravel::test]
async fn listing_links_are_deduplicated(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        (
            "https://example.com/careers",
            listing_page(&["/jobs/1?utm_source=a", "/jobs/1?utm_source=b"]),
        ),
        ("https://example.com/jobs/1", job_page()),
    ]);

    scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert_eq!(
        source.fetched(),
        vec![
            "https://example.com/careers".to_string(),
            "https://example.com/jobs/1".to_string(),
        ]
    );

    Ok(())
}

#[laravel::test]
async fn listing_links_are_capped(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let links: Vec<String> = (1..=25).map(|index| format!("/jobs/{index}")).collect();
    let link_refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let mut pages: Vec<(String, PageExtraction)> =
        vec![("https://example.com/careers".into(), listing_page(&link_refs))];
    for link in &links {
        pages.push((format!("https://example.com{link}"), job_page()));
    }
    let source = FakeSource::new(pages);

    scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert_eq!(source.fetched().len(), 21);

    Ok(())
}

#[laravel::test]
async fn a_nested_listing_is_not_followed(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        ("https://example.com/careers", listing_page(&["/jobs"])),
        ("https://example.com/jobs", listing_page(&["/jobs/1"])),
    ]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(report.outcomes.iter().any(|outcome| matches!(
        outcome,
        Outcome::Skipped { reason, .. } if reason.contains("nested listing")
    )));
    assert_eq!(source.fetched().len(), 2);

    Ok(())
}

#[laravel::test]
async fn an_empty_listing_persists_nothing(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![("https://example.com/careers", listing_page(&[]))]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(
        &report.outcomes[0],
        Outcome::Skipped { reason, .. } if reason.contains("no job links")
    ));
    assert!(
        Pipeline::first_where(Pipeline::url.eq("https://example.com/careers"))
            .await?
            .is_none()
    );

    Ok(())
}

fn scan_app() -> Application {
    app::testing::configure()
        .with_env("AI_API_KEY", "test-key")
        .with_env("SCAN_FETCHER", "http")
        .create()
}

fn no_key_app() -> Application {
    app::testing::configure()
        .with_env("AI_API_KEY", "")
        .with_env("SCAN_FETCHER", "http")
        .create()
}

fn bad_fetcher_app() -> Application {
    app::testing::configure()
        .with_env("AI_API_KEY", "test-key")
        .with_env("SCAN_FETCHER", "playwright")
        .create()
}

#[laravel::test(app = bad_fetcher_app)]
async fn scan_rejects_unknown_fetchers(app: Application) {
    let http = client::fake();

    app.command("scan https://example.com/jobs/1")
        .await
        .assert_failed()
        .assert_error_output_contains("SCAN_FETCHER");

    http.assert_nothing_sent();
}

#[laravel::test(app = no_key_app)]
async fn scan_without_a_key_fails_before_fetching(app: Application) {
    let http = client::fake();

    app.command("scan https://example.com/jobs/1")
        .await
        .assert_failed()
        .assert_error_output_contains("AI_API_KEY is not set");

    http.assert_nothing_sent();
}

#[laravel::test(app = scan_app)]
async fn scan_rejects_invalid_urls(app: Application) {
    let http = client::fake();

    app.command("scan ftp://example.com/jobs/1")
        .await
        .assert_failed()
        .assert_error_output_contains("only http and https");

    http.assert_nothing_sent();
}

#[laravel::test(app = scan_app)]
async fn scan_skips_an_existing_url_without_fetching(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    insert_pipeline("https://example.com/jobs/1").await?;

    app.command("scan https://example.com/jobs/1?utm_source=x")
        .await
        .assert_successful()
        .assert_error_output_contains("already in pipeline");

    http.assert_nothing_sent();

    Ok(())
}

#[laravel::test(app = scan_app)]
async fn scan_cli_resolves_cv_by_id_or_unambiguous_alias(app: Application) -> laravel::Result<()> {
    let http = client::fake();
    insert_pipeline("https://example.com/jobs/1").await?;
    let base_id = cv().await.id;

    let by_id = format!("scan https://example.com/jobs/1 --cv {base_id}");
    app.command(&by_id)
        .await
        .assert_successful()
        .assert_error_output_contains("already in pipeline");
    app.command("scan https://example.com/jobs/1 --cv full_stack_developer")
        .await
        .assert_successful()
        .assert_error_output_contains("already in pipeline");
    app.command("scan https://example.com/jobs/1 --cv 999999")
        .await
        .assert_failed()
        .assert_error_output_contains("existing base profile");

    http.assert_nothing_sent();
    Ok(())
}

#[laravel::test]
async fn a_javascript_shell_is_skipped(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new()).needs_browser("https://example.com/jobs/1");

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(
        &report.outcomes[0],
        Outcome::Skipped { reason, .. } if reason.contains("needs a browser")
    ));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    Ok(())
}

#[laravel::test(app = scan_app)]
async fn scan_skips_javascript_shells(app: Application) -> laravel::Result<()> {
    let http = client::fake().with(
        "example.com/jobs/1",
        client::response()
            .header("content-type", "text/html")
            .body("<main>Loading…</main>"),
    );

    app.command("scan https://example.com/jobs/1")
        .await
        .assert_successful()
        .assert_error_output_contains("needs a browser");

    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    http.assert_sent_count(1);

    Ok(())
}

#[laravel::test]
async fn listing_links_resolve_against_the_final_url(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        ("https://www.example.com/careers", listing_page(&["/jobs/1"])),
        ("https://www.example.com/jobs/1", job_page()),
    ])
    .redirect("https://example.com/careers", "https://www.example.com/careers");

    scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert_eq!(
        source.fetched(),
        vec![
            "https://example.com/careers".to_string(),
            "https://www.example.com/jobs/1".to_string(),
        ]
    );
    let child = Pipeline::first_where(Pipeline::url.eq("https://www.example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(child.source_url.as_deref(), Some("https://example.com/careers"));

    Ok(())
}

#[laravel::test]
async fn private_listing_links_are_not_fetched(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![(
        "https://example.com/careers",
        listing_page(&["http://127.0.0.1/jobs/1"]),
    )]);

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(report.outcomes.iter().any(|outcome| matches!(
        outcome,
        Outcome::Skipped { reason, .. } if reason.contains("public")
    )));
    assert_eq!(source.fetched(), vec!["https://example.com/careers"]);

    Ok(())
}

#[laravel::test]
async fn forced_job_becoming_a_listing_replaces_the_row(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let job = FakeSource::new(vec![("https://example.com/careers", job_page())]);
    scan_url(
        &job,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    let old = Pipeline::first_where(Pipeline::url.eq("https://example.com/careers"))
        .await?
        .unwrap();

    let listing = FakeSource::new(vec![
        ("https://example.com/careers", listing_page(&["/jobs/1"])),
        ("https://example.com/jobs/1", job_page()),
    ]);
    let report = scan_url(
        &listing,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: true,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Evaluated { .. }));
    assert!(Pipeline::find(old.id).await?.is_none());
    assert!(
        Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
            .await?
            .is_some()
    );

    Ok(())
}

#[laravel::test]
async fn forced_listing_refreshes_known_children(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        ("https://example.com/careers", listing_page(&["/jobs/1"])),
        ("https://example.com/jobs/1", job_page()),
    ]);

    let first = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    let first_ids = first
        .outcomes
        .iter()
        .find_map(|outcome| match outcome {
            Outcome::Evaluated {
                pipeline_id, scan_id, ..
            } => Some((*pipeline_id, *scan_id)),
            _ => None,
        })
        .unwrap();

    let second = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: true,
            max_jobs: 20,
        },
    )
    .await?;
    let second_ids = second
        .outcomes
        .iter()
        .find_map(|outcome| match outcome {
            Outcome::Evaluated {
                pipeline_id, scan_id, ..
            } => Some((*pipeline_id, *scan_id)),
            _ => None,
        })
        .unwrap();

    assert_eq!(first_ids, second_ids);
    assert_eq!(source.fetched().len(), 4);

    Ok(())
}

#[laravel::test]
async fn an_extraction_failure_does_not_abort_a_listing(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(vec![
        ("https://example.com/careers", listing_page(&["/jobs/1", "/jobs/2"])),
        ("https://example.com/jobs/2", job_page()),
    ])
    .fail_extract("https://example.com/jobs/1");

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/careers",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(report.outcomes.iter().any(|outcome| matches!(
        outcome,
        Outcome::Failed { url, .. } if url.contains("/jobs/1")
    )));
    assert!(
        report
            .outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Evaluated { .. }))
    );

    let failed = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(failed.status, PipelineStatus::Failed);
    let evaluated = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/2"))
        .await?
        .unwrap();
    assert_eq!(evaluated.status, PipelineStatus::Evaluated);

    Ok(())
}

#[laravel::test]
async fn job_extraction_fixture_deserializes(_app: Application) {
    let extraction: PageExtraction = serde_json::from_value(json!({
        "page_type": "job",
        "reason": null,
        "jobs": [{
            "url": null,
            "title": "Senior Rust Engineer",
            "company": "Acme",
            "location": "Remote",
            "description": "Build Rust services.",
            "employment_type": "full_time",
            "salary": null,
            "posted_at": "2026-12-01",
            "apply_url": "https://example.com/apply"
        }]
    }))
    .unwrap();

    assert!(matches!(extraction.page_type, PageType::Job));
    assert_eq!(extraction.jobs.len(), 1);
    assert_eq!(extraction.jobs[0].description.as_deref(), Some("Build Rust services."));
}

#[laravel::test]
async fn not_job_extraction_fixture_deserializes(_app: Application) {
    let extraction: PageExtraction = serde_json::from_value(json!({
        "page_type": "not_job",
        "reason": "Company about page",
        "jobs": []
    }))
    .unwrap();

    assert!(matches!(extraction.page_type, PageType::NotJob));
    assert_eq!(extraction.reason.as_deref(), Some("Company about page"));
    assert!(extraction.jobs.is_empty());
}

fn browser_config_app() -> Application {
    app::testing::configure()
        .with_env("SCAN_FETCHER", "browser")
        .with_env("BROWSER_WINDOW", "headless")
        .with_env("BROWSER_TIMEOUT_SECONDS", "45")
        .create()
}

#[laravel::test(app = browser_config_app)]
async fn scan_config_reads_browser_settings(_app: Application) {
    let config = laravel::config();
    let scan = config.section::<app::config::services::Scan>();

    assert_eq!(scan.fetcher, "browser");
    assert_eq!(scan.window, "headless");
    assert_eq!(scan.timeout_seconds, 45);
}

struct FakeFetcher {
    result: Mutex<Result<FetchedPage, FetchError>>,
    calls: AtomicUsize,
    closes: AtomicUsize,
}

impl FakeFetcher {
    fn new(result: Result<FetchedPage, FetchError>) -> Self {
        Self {
            result: Mutex::new(result),
            calls: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::SeqCst)
    }
}

impl PageFetcher for FakeFetcher {
    async fn fetch(&self, _url: &Url) -> Result<FetchedPage, FetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &*self.result.lock().unwrap() {
            Ok(page) => Ok(FetchedPage {
                final_url: page.final_url.clone(),
                text: page.text.clone(),
                raw: page.raw.clone(),
                content_type: page.content_type.clone(),
                used_browser: page.used_browser,
            }),
            Err(error) => Err(match error {
                FetchError::NeedsBrowser(count) => FetchError::NeedsBrowser(*count),
                FetchError::Status(status) => FetchError::Status(*status),
                FetchError::Request(message) => FetchError::Request(message.clone()),
                FetchError::TooLarge => FetchError::TooLarge,
                FetchError::UnsupportedContentType(value) => FetchError::UnsupportedContentType(value.clone()),
                FetchError::NonPublicUrl => FetchError::NonPublicUrl,
                FetchError::RenderedTooLittle(text) => FetchError::RenderedTooLittle(text.clone()),
            }),
        }
    }

    async fn close(&self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

#[laravel::test]
async fn fetch_mode_parses_known_values(_app: Application) {
    assert_eq!(FetchMode::parse("auto").unwrap(), FetchMode::Auto);
    assert_eq!(FetchMode::parse("HTTP").unwrap(), FetchMode::Http);
    assert_eq!(FetchMode::parse("browser").unwrap(), FetchMode::Browser);
    assert!(FetchMode::parse("playwright").is_err());
}

#[laravel::test]
async fn fallback_rule_covers_shell_timeout_and_403(_app: Application) {
    assert!(should_fallback(&FetchError::NeedsBrowser(10)));
    assert!(should_fallback(&FetchError::Request("timeout".into())));
    assert!(should_fallback(&FetchError::Status(403)));
    assert!(!should_fallback(&FetchError::Status(404)));
    assert!(!should_fallback(&FetchError::Status(410)));
    assert!(!should_fallback(&FetchError::TooLarge));
    assert!(!should_fallback(&FetchError::NonPublicUrl));
}

#[laravel::test]
async fn auto_uses_http_when_it_succeeds(_app: Application) {
    let url = Url::parse("https://example.com/jobs/1").unwrap();
    let http = FakeFetcher::new(Ok(FetchedPage {
        final_url: url.clone(),
        text: "job text".into(),
        raw: "job text".into(),
        content_type: "text/html".into(),
        used_browser: false,
    }));
    let browser = FakeFetcher::new(Ok(FetchedPage {
        final_url: url.clone(),
        text: "browser text".into(),
        raw: "browser text".into(),
        content_type: "text/html".into(),
        used_browser: true,
    }));
    let auto = AutoFetcher {
        http: &http,
        browser: &browser,
    };

    let page = auto.fetch(&url).await.unwrap();

    assert_eq!(page.text, "job text");
    assert_eq!(browser.calls(), 0);
}

#[laravel::test]
async fn auto_falls_back_on_needs_browser(_app: Application) {
    let url = Url::parse("https://example.com/jobs/1").unwrap();
    let http = FakeFetcher::new(Err(FetchError::NeedsBrowser(10)));
    let browser = FakeFetcher::new(Ok(FetchedPage {
        final_url: url.clone(),
        text: "browser text".into(),
        raw: "browser text".into(),
        content_type: "text/html".into(),
        used_browser: true,
    }));
    let auto = AutoFetcher {
        http: &http,
        browser: &browser,
    };

    let page = auto.fetch(&url).await.unwrap();

    assert_eq!(page.text, "browser text");
    assert_eq!(http.calls(), 1);
    assert_eq!(browser.calls(), 1);
}

#[laravel::test]
async fn auto_does_not_fall_back_on_404(_app: Application) {
    let url = Url::parse("https://example.com/jobs/1").unwrap();
    let http = FakeFetcher::new(Err(FetchError::Status(404)));
    let browser = FakeFetcher::new(Ok(FetchedPage {
        final_url: url.clone(),
        text: "browser text".into(),
        raw: "browser text".into(),
        content_type: "text/html".into(),
        used_browser: true,
    }));
    let auto = AutoFetcher {
        http: &http,
        browser: &browser,
    };

    assert!(matches!(auto.fetch(&url).await, Err(FetchError::Status(404))));
    assert_eq!(browser.calls(), 0);
}

#[laravel::test]
async fn auto_close_closes_both_fetchers(_app: Application) {
    let url = Url::parse("https://example.com/jobs/1").unwrap();
    let http = FakeFetcher::new(Ok(FetchedPage {
        final_url: url.clone(),
        text: "job text".into(),
        raw: "job text".into(),
        content_type: "text/html".into(),
        used_browser: false,
    }));
    let browser = FakeFetcher::new(Ok(FetchedPage {
        final_url: url,
        text: "browser text".into(),
        raw: "browser text".into(),
        content_type: "text/html".into(),
        used_browser: true,
    }));
    let auto = AutoFetcher {
        http: &http,
        browser: &browser,
    };

    auto.close().await;

    assert_eq!(http.closes(), 1);
    assert_eq!(browser.closes(), 1);
}

#[laravel::test]
async fn browser_window_parses_known_values(_app: Application) {
    assert_eq!(BrowserWindow::parse("minimized").unwrap(), BrowserWindow::Minimized);
    assert_eq!(BrowserWindow::parse("HEADLESS").unwrap(), BrowserWindow::Headless);
    assert_eq!(BrowserWindow::parse("visible").unwrap(), BrowserWindow::Visible);
    assert!(BrowserWindow::parse("hidden").is_err());
}

#[laravel::test]
async fn text_is_stable_waits_for_unchanged_long_text(_app: Application) {
    let settle = Duration::from_millis(500);
    let text = "a long job description that is long enough to use. ".repeat(5);

    assert!(!text_is_stable("", "short", Duration::from_secs(1), settle));
    assert!(text_is_stable(&text, &text, Duration::from_secs(2), settle));
    assert!(!text_is_stable(
        &text,
        &format!("{text} now"),
        Duration::from_secs(2),
        settle
    ));
}

/// An unused local port, so ignored Chrome tests never attach to someone else's browser.
fn free_debug_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[laravel::test]
#[ignore = "requires Chrome"]
async fn browser_renders_a_public_page(_app: Application) -> laravel::Result<()> {
    let profile_dir = std::env::temp_dir().join(format!("cv-rust-browser-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile_dir);

    let settings = app::services::job_scan::browser::BrowserSettings {
        window: app::services::job_scan::browser::BrowserWindow::Headless,
        profile_dir: profile_dir.clone(),
        executable: None,
        ws_url: None,
        debug_port: free_debug_port(),
        timeout: Duration::from_secs(30),
        settle: Duration::from_millis(1200),
        no_sandbox: false,
        user_agent: None,
    };
    let fetcher = app::services::job_scan::browser::BrowserFetcher::new(settings);
    let url = Url::parse("https://example.com").unwrap();

    let page = fetcher.fetch(&url).await.unwrap();
    assert!(page.text.chars().count() >= 200);
    assert_eq!(page.final_url.host_str(), Some("example.com"));
    app::services::job_scan::fetcher::PageFetcher::close(&fetcher).await;
    app::services::browser::BrowserHandle::shutdown().await.unwrap();

    let _ = std::fs::remove_dir_all(profile_dir);

    Ok(())
}

#[laravel::test]
async fn short_login_pages_are_auth_walls(_app: Application) {
    let reason = auth_wall_reason("Sign in to continue to Upwork").unwrap();
    assert!(reason.contains("authentication required"));
    assert!(reason.contains("manually"));
    assert!(reason.contains("retry"));
    assert!(!reason.contains("scan:login"));
    assert!(!reason.contains("laravel"));
}

fn server_scan_app() -> Application {
    app::testing::configure()
        .with_env("APP_URL", "https://cv.example.com")
        .with_env("STANDALONE_SERVER", "true")
        .with_env("STANDALONE_SERVER_ORIGIN", "https://cv.example.com")
        .with_env("STANDALONE_REMOTE_BROWSER_URL", "https://browser.example.com")
        .create()
}

#[laravel::test(app = server_scan_app)]
async fn auth_wall_does_not_instruct_server_owner_to_run_local_command(_app: Application) -> laravel::Result<()> {
    let _broadcasts = laravel::broadcast::fake();
    let user = User::factory().create().await?;
    let cv = cv().await;
    let run = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        input: Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new())
        .rendered_too_little("https://example.com/jobs/1", "Sign in to continue to example");

    let run = app::services::job_scan::runs::execute_scan_run(run, &source, &cv).await?;

    assert_eq!(run.status, ScanRunStatus::Completed);
    assert_eq!(run.skipped, 1);
    let expected = app::services::human_help::manual_sign_in_message();
    assert_eq!(run.error.as_deref(), Some(expected.as_str()));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .expect("skipped pipeline evidence");
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    let error = pipeline.error.expect("auth wall message");
    let lower = error.to_ascii_lowercase();
    assert_eq!(error, expected);
    assert!(lower.contains("authentication required"), "{error}");
    assert!(lower.contains("manually"), "{error}");
    assert!(lower.contains("retry"), "{error}");
    for forbidden in [
        "scan:login",
        "laravel",
        "browser.example.com",
        "tab is still open",
        "tab remains open",
    ] {
        assert!(!lower.contains(forbidden), "unexpected {forbidden}: {error}");
    }
    Ok(())
}

#[laravel::test]
async fn login_marker_pages_are_skipped_before_ai_extraction(_app: Application) -> laravel::Result<()> {
    // Browser-fetched login walls are the only pages classified before AI extraction.
    // HTTP-only pages with login words continue through normal extraction below.
    let cv = cv().await;
    let url = "https://example.com/jobs/login-wall";
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new()).browser_page_text(
        url,
        "Sign in to continue. This account needs a login before the listing can be viewed.",
    );

    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    let expected = app::services::human_help::manual_sign_in_message();
    assert!(matches!(
        &report.outcomes[0],
        Outcome::Skipped { reason, .. } if reason == &expected
    ));
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.expect("pipeline");
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert_eq!(pipeline.error.as_deref(), Some(expected.as_str()));
    Ok(())
}

#[laravel::test]
async fn http_only_short_login_pages_are_extracted_normally(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let url = "https://example.com/jobs/http-login-words";
    let source = FakeSource::new(vec![(url, job_page())]).page_text(
        url,
        "Sign in to see more. This HTTP page mentions login and password in its job text.",
    );

    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(&report.outcomes[0], Outcome::Evaluated { .. }));
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.expect("pipeline");
    assert_eq!(pipeline.status, PipelineStatus::Evaluated);
    assert!(pipeline.error.is_none());
    Ok(())
}

#[laravel::test]
async fn http_only_not_job_login_words_keep_extraction_reason(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let url = "https://example.com/jobs/http-not-job-login";
    let source = FakeSource::new(vec![(url, not_job_page())]).page_text(
        url,
        "Sign in to continue. This account page asks for a login before viewing.",
    );

    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(
        &report.outcomes[0],
        Outcome::Skipped { reason, .. } if reason == "Company about page"
    ));
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.expect("pipeline");
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert_eq!(pipeline.error.as_deref(), Some("Company about page"));
    Ok(())
}

#[laravel::test]
async fn http_fetch_status_errors_are_not_rewritten_as_sign_in_walls(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let url = "https://example.com/jobs/http-forbidden";
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new()).http_status(url, 403);

    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(
        &report.outcomes[0],
        Outcome::Failed { error, .. } if error == "page returned HTTP 403"
    ));
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.expect("pipeline");
    assert_eq!(pipeline.status, PipelineStatus::Failed);
    assert_eq!(pipeline.error.as_deref(), Some("page returned HTTP 403"));
    Ok(())
}

#[laravel::test]
async fn long_job_descriptions_are_not_auth_walls(_app: Application) {
    let description = format!(
        "Senior Rust Engineer. Build services. Sign in to apply. {}",
        "Long job description. ".repeat(100)
    );
    assert!(auth_wall_reason(&description).is_none());
}

#[laravel::test]
async fn too_little_rendered_text_is_skipped_without_extraction(_app: Application) -> laravel::Result<()> {
    let cv = cv().await;
    let source = FakeSource::new(Vec::<(&str, PageExtraction)>::new())
        .rendered_too_little("https://example.com/jobs/1", "Sign in to continue");

    let report = scan_url(
        &source,
        &cv,
        "https://example.com/jobs/1",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    assert!(matches!(
        &report.outcomes[0],
        Outcome::Skipped { reason, .. } if reason.contains("authentication required") && reason.contains("manually")
    ));
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Skipped);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    Ok(())
}

fn remote_login_app() -> Application {
    app::testing::configure()
        .with_env("BROWSER_WS_URL", "ws://127.0.0.1:7002/devtools/browser/test")
        .create()
}

#[laravel::test(app = remote_login_app)]
async fn scan_login_rejects_a_remote_browser(app: Application) {
    app.command("scan:login https://example.com")
        .await
        .assert_failed()
        .assert_error_output_contains("remote browser owns its profile");
}

#[laravel::test]
#[ignore = "requires Chrome and a display"]
async fn browser_minimized_window_fetches(_app: Application) -> laravel::Result<()> {
    let profile_dir = std::env::temp_dir().join(format!("cv-rust-browser-min-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile_dir);

    let settings = app::services::job_scan::browser::BrowserSettings {
        window: app::services::job_scan::browser::BrowserWindow::Minimized,
        profile_dir: profile_dir.clone(),
        executable: None,
        ws_url: None,
        debug_port: free_debug_port(),
        timeout: Duration::from_secs(30),
        settle: Duration::from_millis(1200),
        no_sandbox: false,
        user_agent: None,
    };
    let fetcher = app::services::job_scan::browser::BrowserFetcher::new(settings);
    let url = Url::parse("https://example.com").unwrap();

    let page = fetcher.fetch(&url).await.unwrap();
    assert!(page.text.chars().count() >= 200);
    app::services::job_scan::fetcher::PageFetcher::close(&fetcher).await;
    app::services::browser::BrowserHandle::shutdown().await.unwrap();

    let _ = std::fs::remove_dir_all(profile_dir);

    Ok(())
}

#[laravel::test]
async fn public_http_url_rejects_private_and_non_http(_app: Application) {
    assert!(public_http_url(&Url::parse("https://example.com/jobs/1").unwrap()));
    assert!(!public_http_url(&Url::parse("http://127.0.0.1/jobs/1").unwrap()));
    assert!(!public_http_url(&Url::parse("chrome-error://chromewebdata/").unwrap()));
    assert!(!public_http_url(&Url::parse("ftp://example.com/jobs/1").unwrap()));
}

#[laravel::test]
async fn auto_returns_the_browser_error_after_fallback(_app: Application) {
    let url = Url::parse("https://example.com/jobs/1").unwrap();
    let http = FakeFetcher::new(Err(FetchError::NeedsBrowser(10)));
    let browser = FakeFetcher::new(Err(FetchError::Status(503)));
    let auto = AutoFetcher {
        http: &http,
        browser: &browser,
    };

    assert!(matches!(auto.fetch(&url).await, Err(FetchError::Status(503))));
    assert_eq!(http.calls(), 1);
    assert_eq!(browser.calls(), 1);
}

fn scan_config(fetcher: &str, window: &str, profile_dir: &str) -> app::config::services::Scan {
    app::config::services::Scan {
        fetcher: fetcher.into(),
        window: window.into(),
        profile_dir: profile_dir.into(),
        executable: None,
        ws_url: None,
        debug_port: 7002,
        timeout_seconds: 30,
        settle_ms: 1200,
        no_sandbox: false,
        user_agent: None,
    }
}

#[laravel::test]
async fn fetcher_from_config_selects_http_without_browser_validation(_app: Application) {
    let config = scan_config("http", "not-a-window", "storage/unused-profile");

    assert!(matches!(
        Fetcher::from_config(&config, std::path::Path::new("/tmp")),
        Ok(Fetcher::Http(_))
    ));
}

#[laravel::test]
async fn fetcher_from_config_rejects_a_bad_window_for_browser(_app: Application) {
    let config = scan_config("browser", "hidden", "storage/unused-profile");

    assert!(matches!(
        Fetcher::from_config(&config, std::path::Path::new("/tmp")),
        Err(error) if error.contains("BROWSER_WINDOW")
    ));
}

#[laravel::test]
async fn fetcher_from_config_rejects_an_unknown_mode(_app: Application) {
    let config = scan_config("playwright", "headless", "storage/unused-profile");

    assert!(matches!(
        Fetcher::from_config(&config, std::path::Path::new("/tmp")),
        Err(error) if error.contains("SCAN_FETCHER")
    ));
}

#[laravel::test]
async fn fetcher_from_config_builds_a_browser(_app: Application) {
    let profile_dir = std::env::temp_dir().join(format!("cv-rust-fetcher-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile_dir);
    let config = scan_config("browser", "headless", profile_dir.to_str().unwrap());

    assert!(matches!(
        Fetcher::from_config(&config, std::path::Path::new("/tmp")),
        Ok(Fetcher::Browser(_))
    ));

    let _ = std::fs::remove_dir_all(profile_dir);
}

#[laravel::test]
async fn detached_args_include_debug_port_profile_and_headless(_app: Application) {
    let settings = app::services::browser::BrowserSettings {
        window: app::services::browser::BrowserWindow::Headless,
        profile_dir: std::path::PathBuf::from("/tmp/apply-profile"),
        executable: None,
        ws_url: None,
        debug_port: 9333,
        timeout: std::time::Duration::from_secs(30),
        settle: std::time::Duration::from_millis(1200),
        no_sandbox: false,
        user_agent: None,
    };

    let args = app::services::browser::detached_args(&settings);
    assert!(args.iter().any(|arg| arg == "--remote-debugging-port=9333"));
    assert!(args.iter().any(|arg| arg == "--user-data-dir=/tmp/apply-profile"));
    assert!(args.iter().any(|arg| arg == "--headless"));
    assert!(args.iter().any(|arg| arg == "--remote-debugging-address=127.0.0.1"));
    assert!(!args.iter().any(|arg| arg.contains("remote-allow-origins")));
    assert!(!args.iter().any(|arg| arg.contains("enable-automation")));
}

#[laravel::test]
async fn browser_launch_args_do_not_enable_automation(_app: Application) {
    let args = launch_args();

    assert!(
        !args.iter().any(|arg| arg.contains("enable-automation")),
        "chrome must not advertise navigator.webdriver"
    );
    assert!(
        !args.iter().any(|arg| arg.contains("use-mock-keychain")),
        "let Chrome use the real keychain"
    );
    assert!(
        !args.iter().any(|arg| arg.contains("password-store")),
        "let Chrome use the normal password store"
    );
    assert!(args.contains(&"--disable-dev-shm-usage"));
    assert!(args.contains(&"--no-first-run"));
}

fn mode_name(mode: &ScoreMode) -> String {
    match mode {
        ScoreMode::Standard => "standard".into(),
        ScoreMode::Discover(_) => "discover".into(),
    }
}

fn sqlite() -> Application {
    app::testing::configure()
        .with_env("DATABASE_URL", "sqlite::memory:")
        .create()
}

fn job_page_with(title: &str, description: &str) -> PageExtraction {
    let mut page = job_page();
    page.jobs[0].title = Some(title.into());
    page.jobs[0].description = Some(description.into());
    page
}

fn scored(decision: Decision, score: f64, observations: Option<Vec<Observation>>, complete: bool) -> ScoredJob {
    let mut evaluation = evaluation();
    evaluation.decision = decision;
    evaluation.score = score;
    ScoredJob {
        evaluation,
        observations,
        complete,
    }
}

async fn current_terms(url: &str) -> laravel::Result<Vec<String>> {
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.expect("pipeline");
    let mut names: Vec<String> = pipeline
        .topics()
        .get()
        .await?
        .into_iter()
        .map(|topic| topic.name)
        .collect();
    names.sort();
    Ok(names)
}

async fn knowledge_scan_direct_basic() -> laravel::Result<()> {
    let cv = cv().await;
    let url = "https://example.com/jobs/knowledge-direct";
    let source = FakeSource::new(vec![(url, job_page_with("Platform Engineer", "Rust required."))])
        .score_result(scored(Decision::Skip, 1.3, Some(vec![]), true));
    let options = ScanOptions {
        force: true,
        max_jobs: 20,
    };

    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            ..options
        },
    )
    .await?;
    assert!(matches!(
        &report.outcomes[0],
        Outcome::Evaluated {
            decision: Decision::Skip,
            ..
        }
    ));
    assert_eq!(current_terms(url).await?, ["Rust"]);
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.unwrap();
    let first = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id))
        .await?
        .expect("first extraction");
    assert_eq!(first.contract, EXTRACTION_CONTRACT);
    assert!(first.complete);
    assert_eq!(first.observations, Some(json!([])));

    let catalog = Catalog::load().await?;
    let rust_id = catalog.lookup("Rust").unwrap().id;
    let decision = "excluded";
    let pipeline_id = pipeline.id;
    db::query!(
        "UPDATE knowledge_topic_pipeline SET decision = {decision} WHERE pipeline_id = {pipeline_id} AND topic_id = {rust_id}"
    )
    .update()
    .await?;

    scan_url(&source, &cv, url, &options).await?;
    assert_eq!(current_terms(url).await?, ["Rust"]);

    source.set_page(url, job_page_with("Platform Engineer", "Rust preferred."));
    scan_url(&source, &cv, url, &options).await?;
    assert_eq!(source.modes(), ["discover", "standard", "discover"]);
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    let linked = reloaded.topics().joined().find(rust_id).await?.expect("rust link");
    assert_eq!(linked.join.intent, "preferred");
    assert_eq!(linked.join.decision, None);
    let changed = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id))
        .await?
        .expect("changed extraction");
    assert!(changed.complete);

    let failing =
        FakeSource::new(vec![(url, job_page_with("Platform Engineer", "Rust preferred."))]).fail_score("provider down");
    scan_url(&failing, &cv, url, &options).await?;
    let failed = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(failed.status, PipelineStatus::Fetched);
    assert!(failed.evaluated_at.is_none());
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());
    assert!(
        KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id))
            .await?
            .is_none()
    );
    assert_eq!(current_terms(url).await?, Vec::<String>::new());

    let restored = FakeSource::new(vec![(url, job_page_with("Platform Engineer", "Rust preferred."))])
        .score_result(scored(Decision::Apply, 4.2, Some(vec![]), true));
    scan_url(&restored, &cv, url, &options).await?;
    assert_eq!(current_terms(url).await?, ["Rust"]);
    let not_job = FakeSource::new(vec![(url, not_job_page())]);
    scan_url(&not_job, &cv, url, &options).await?;
    let skipped = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(skipped.status, PipelineStatus::Skipped);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());
    assert!(
        KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id))
            .await?
            .is_none()
    );
    assert_eq!(current_terms(url).await?, Vec::<String>::new());
    Ok(())
}

fn newer_python_job() -> JobPayload {
    JobPayload {
        title: Some("Platform Engineer".into()),
        company: Some("Acme".into()),
        location: Some("Remote".into()),
        description: Some("Python required.".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    }
}

async fn write_newer_python_result(url: &str) {
    let catalog = Catalog::load().await.unwrap();
    let job = newer_python_job();
    let mut row = Pipeline::first_where(Pipeline::url.eq(url)).await.unwrap().unwrap();
    let status = PipelineStatus::Evaluated;
    let evaluated_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
    let evaluation_started_at: Option<laravel::time::Timestamp> = None;
    let fetched_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
    let payload = Some(serde_json::to_value(&job).unwrap());
    let error: Option<String> = None;
    update!(row {
        status,
        evaluated_at,
        evaluation_started_at,
        fetched_at,
        payload,
        error
    })
    .await
    .unwrap();
    let pipeline = Pipeline::find_or_fail(row.id).await.unwrap();
    let cv = Cv::query().first_or_fail().await.unwrap();
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 4.2,
        decision: Decision::Apply,
        archetype: "full_stack",
        confidence: Confidence::High,
        summary: "Strong fit",
        evaluation: Json(evaluation()),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await
    .unwrap();
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true)
        .await
        .unwrap();
}

async fn knowledge_scan_direct_stale_completion() -> laravel::Result<()> {
    let cv = cv().await;
    let race_url = "https://example.com/jobs/knowledge-direct-race";
    let hook = Box::pin(async move {
        write_newer_python_result(race_url).await;
    });
    let outer = FakeSource::new(vec![(race_url, job_page_with("Platform Engineer", "Rust required."))])
        .score_result(scored(Decision::Apply, 4.2, Some(vec![]), true))
        .on_score(hook);
    scan_url(
        &outer,
        &cv,
        race_url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    assert_eq!(current_terms(race_url).await?, ["Python"]);
    let race_pipeline = Pipeline::first_where(Pipeline::url.eq(race_url)).await?.unwrap();
    assert!(
        Scan::first_where(Scan::pipeline_id.eq(race_pipeline.id))
            .await?
            .is_some()
    );
    Ok(())
}

async fn knowledge_scan_direct_stale_failure() -> laravel::Result<()> {
    let cv = cv().await;
    let race_fail_url = "https://example.com/jobs/knowledge-direct-race-fail";
    let hook = Box::pin(async move {
        write_newer_python_result(race_fail_url).await;
    });
    let outer = FakeSource::new(vec![(
        race_fail_url,
        job_page_with("Platform Engineer", "Rust required."),
    )])
    .fail_score("late failure")
    .on_score(hook);
    scan_url(
        &outer,
        &cv,
        race_fail_url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    assert_eq!(current_terms(race_fail_url).await?, ["Python"]);
    let race_fail_pipeline = Pipeline::first_where(Pipeline::url.eq(race_fail_url)).await?.unwrap();
    assert_eq!(race_fail_pipeline.status, PipelineStatus::Evaluated);
    assert!(
        Scan::first_where(Scan::pipeline_id.eq(race_fail_pipeline.id))
            .await?
            .is_some()
    );
    Ok(())
}

async fn create_ai_subject() -> laravel::Result<KnowledgeTopic> {
    let category_id: i64 = db::query!("SELECT id FROM knowledge_categories WHERE name = 'Other'")
        .scalar()
        .await?
        .expect("Other category");
    let topic = create!(KnowledgeTopic {
        name: "Artificial Intelligence",
        category_id,
        status: TopicStatus::Accepted,
        case_sensitive: true,
    })
    .await?;
    for spelling in ["Artificial Intelligence", "AI"] {
        create!(KnowledgeTopicAlias {
            key: key(spelling),
            topic_id: topic.id,
            spelling,
        })
        .await?;
    }
    Ok(topic)
}

async fn topic_votes(topic_id: i64) -> laravel::Result<usize> {
    let rows: Vec<(Option<String>, String)> = db::table("knowledge_topic_pipeline")
        .select(["decision", "intent"])
        .filter(db::col("topic_id").eq(topic_id))
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .filter(|(decision, intent)| {
            let effective = decision.as_deref().unwrap_or(intent.as_str());
            matches!(effective, "required" | "alternative" | "preferred" | "responsibility")
        })
        .count())
}

async fn knowledge_scan_direct_alias() -> laravel::Result<()> {
    let ai = create_ai_subject().await?;
    let cv = cv().await;
    let url = "https://example.com/jobs/knowledge-direct-ai";
    let source = FakeSource::new(vec![(
        url,
        job_page_with("Platform Engineer", "AI required. ai is not required."),
    )])
    .score_result(scored(Decision::Apply, 4.2, Some(vec![]), true));
    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    assert!(matches!(&report.outcomes[0], Outcome::Evaluated { .. }));
    assert_eq!(source.modes(), ["discover"]);
    assert_eq!(source.fetched(), vec![url.to_string()]);
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.unwrap();
    let pipeline_id = pipeline.id;
    let saved_topic_id: i64 = db::query!(
        "SELECT topic_id FROM knowledge_topic_pipeline WHERE pipeline_id = {pipeline_id} ORDER BY topic_id LIMIT 1"
    )
    .scalar()
    .await?
    .expect("saved topic");
    let votes = topic_votes(ai.id).await?;
    assert_eq!(saved_topic_id, ai.id);
    assert_eq!(votes, 1);
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_direct_and_rescore(_app: Application) -> laravel::Result<()> {
    Box::pin(knowledge_scan_direct_basic()).await?;
    Box::pin(knowledge_scan_direct_stale_completion()).await?;
    Box::pin(knowledge_scan_direct_stale_failure()).await?;
    Box::pin(knowledge_scan_direct_alias()).await?;
    Ok(())
}

#[laravel::test]
async fn knowledge_scan_postgres_standard_only(_app: Application) -> laravel::Result<()> {
    if app::testing::postgres_url().is_none() {
        return Ok(());
    }
    let cv = cv().await;
    let url = "https://example.com/jobs/knowledge-postgres";
    let source = FakeSource::new(vec![(url, job_page_with("Platform Engineer", "Rust required."))]);
    let report = scan_url(
        &source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;
    assert_eq!(source.modes(), ["standard"]);
    assert!(matches!(&report.outcomes[0], Outcome::Evaluated { .. }));
    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Evaluated);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());
    Ok(())
}
