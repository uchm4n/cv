#![cfg(not(feature = "standalone"))]

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::actions::knowledge as knowledge_actions;
use app::actions::scan_sources::{
    EvalDispatch, dispatch_enabled_sources, dispatch_evaluation, dispatch_evaluations, update_source_url,
};
use app::config::services::Scan as ScanConfig;
use app::jobs::{EvaluatePipeline, FetchScanSource, execute_evaluate_pipeline};
use app::models::{
    CURRENT_MAPPING_VERSION, Confidence, Cv, CvType, Decision, Evaluation, FieldMapping, JobPayload,
    KnowledgeExtraction, KnowledgeTopic, KnowledgeTopicAlias, MappingField, MetadataDisplay, Observation,
    PICKED_MAPPING_VERSION, PageType, Passage, Pipeline, PipelineStatus, Scan, ScanSource, ScanSourceSettings,
    SourceKind, SourceMapping, TopicStatus, User,
};
use app::services::job_scan::ai::{AiError, ExtractedJob, PageExtraction, ScoreMode, ScoredJob};
use app::services::job_scan::fetch::{FetchError, FetchedPage};
use app::services::job_scan::mapping::{body_hash, detect_kind, replay};
use app::services::job_scan::source::JobSource;
use app::services::job_scan::sources::{LiveSourceFetcher, SourceFetch, SourceFetcher, execute_fetch_source};
use app::services::job_scan::{ScanOptions, scan_url};
use app::services::knowledge::{Catalog, key};
use app::support::scan_sources::cards_for_user;
use laravel::db;
use laravel::db::Json;
use laravel::http::client;
use laravel::model::{create, update};
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::{Dates, Timestamp, ToSpan};
use url::Url;

#[laravel::test]
async fn factory_creates_a_source_with_defaults(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = ScanSource::factory().for_user(&user).create().await?;

    assert_eq!(source.user_id, user.id);
    assert!(source.enabled);
    assert!(!source.needs_browser);
    assert!(source.kind.is_none());
    assert!(source.mapping.is_none());
    assert_eq!(source.scan_interval_seconds, 300);
    assert!(source.next_fetch_at.is_none());
    assert!(source.fetching_since.is_none());

    Ok(())
}

#[laravel::test]
async fn deleting_a_source_cascades_to_pipelines_and_scans(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let source = ScanSource::factory().for_user(&user).create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: Some(laravel::now()),
    })
    .await?;

    let evaluation = Evaluation {
        score: 4.0,
        decision: Decision::Apply,
        archetype: "test".into(),
        confidence: Confidence::High,
        summary: "test".into(),
        dimensions: vec![],
        strengths: vec![],
        gaps: vec![],
        red_flags: vec![],
        requirements: vec![],
        next_action: "test".into(),
    };
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 4.0,
        decision: Decision::Apply,
        archetype: "test",
        confidence: Confidence::High,
        summary: "test",
        evaluation: Json(evaluation),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;

    source.delete().await?;

    assert!(Pipeline::find(pipeline.id).await?.is_none());
    assert!(Scan::find(scan.id).await?.is_none());
    Ok(())
}

fn mapping(kind: SourceKind, list: &str, fields: &[(MappingField, &str, Option<&str>)]) -> SourceMapping {
    SourceMapping {
        kind,
        list: list.into(),
        fields: fields
            .iter()
            .map(|(field, select, attr)| {
                (
                    *field,
                    FieldMapping {
                        select: (*select).into(),
                        attr: attr.map(str::to_string),
                        many: false,
                        index: 0,
                        children: false,
                        display: MetadataDisplay::Comma,
                    },
                )
            })
            .collect(),
        metadata: Default::default(),
        version: CURRENT_MAPPING_VERSION,
    }
}

fn base_url() -> Url {
    Url::parse("https://example.com/listings").unwrap()
}

#[test]
fn replay_json_extracts_items_from_nested_array() {
    let mapping = mapping(
        SourceKind::Json,
        "/data/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::ApplyUrl, "/apply_url", None),
            (MappingField::Company, "/company/name", None),
        ],
    );
    let raw = r#"{"data":{"jobs":[{"title":"Rust Dev","apply_url":"https://x.test/j/1","company":{"name":"Acme"}}]}}"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].title.as_deref(), Some("Rust Dev"));
    assert_eq!(jobs[0].apply_url.as_deref(), Some("https://x.test/j/1"));
    assert_eq!(jobs[0].company.as_deref(), Some("Acme"));
}

#[test]
fn replay_html_extracts_cards_with_href() {
    let mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    let raw = r#"<html><body>
        <div class="job-card"><h2><a href="/jobs/1">Rust Dev</a></h2></div>
        <div class="job-card"><h2><a href="/jobs/2">Go Dev</a></h2></div>
    </body></html>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].title.as_deref(), Some("Rust Dev"));
    assert_eq!(jobs[0].url.as_deref(), Some("https://example.com/jobs/1"));
    assert_eq!(jobs[1].url.as_deref(), Some("https://example.com/jobs/2"));
}

#[test]
fn replay_xml_extracts_rss_items() {
    let mapping = mapping(
        SourceKind::Xml,
        "rss/channel/item",
        &[
            (MappingField::Title, "title", None),
            (MappingField::Url, "link", None),
            (MappingField::PostedAt, "pubDate", None),
        ],
    );
    let raw = r#"<?xml version="1.0"?><rss version="2.0"><channel>
        <item><title><![CDATA[Rust Dev]]></title><link>https://example.com/jobs/1</link><pubDate>Mon, 01 Jan 2024 00:00:00 GMT</pubDate></item>
    </channel></rss>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].title.as_deref(), Some("Rust Dev"));
    assert_eq!(jobs[0].url.as_deref(), Some("https://example.com/jobs/1"));
    assert_eq!(jobs[0].posted_at.as_deref(), Some("Mon, 01 Jan 2024 00:00:00 GMT"));
}

#[test]
fn replay_xml_extracts_atom_entries_with_link_href() {
    let mapping = mapping(
        SourceKind::Xml,
        "feed/entry",
        &[
            (MappingField::Title, "title", None),
            (MappingField::Url, "link", Some("href")),
        ],
    );
    let raw = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom">
        <entry><title>Rust Dev</title><link href="https://example.com/jobs/1"/></entry>
    </feed>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].title.as_deref(), Some("Rust Dev"));
    assert_eq!(jobs[0].url.as_deref(), Some("https://example.com/jobs/1"));
}

#[test]
fn replay_with_non_array_list_returns_empty() {
    let mapping = mapping(SourceKind::Json, "/data", &[(MappingField::Title, "/title", None)]);

    let jobs = replay(&mapping, r#"{"data":{"title":"Rust Dev"}}"#, &base_url());

    assert!(jobs.is_empty());
}

#[test]
fn replay_with_bad_selector_returns_empty() {
    let mapping = mapping(SourceKind::Html, "div[", &[(MappingField::Url, "a", Some("href"))]);

    let jobs = replay(&mapping, "<div><a href=\"/jobs/1\">x</a></div>", &base_url());

    assert!(jobs.is_empty());
}

#[test]
fn detect_kind_classifies_by_content_type_then_sniff() {
    assert_eq!(detect_kind("application/json", "<html>"), SourceKind::Json);
    assert_eq!(detect_kind("text/html", r#"{"jobs":[]}"#), SourceKind::Json);
    assert_eq!(detect_kind("", "<?xml version=\"1.0\"?><rss/>"), SourceKind::Xml);
    assert_eq!(
        detect_kind("text/html", "<html><body>hi</body></html>"),
        SourceKind::Html
    );
}

#[test]
fn body_hash_is_fnv1a_hex() {
    assert_eq!(body_hash(""), "cbf29ce484222325");
    assert_eq!(body_hash("a"), "af63dc4c8601ec8c");
    assert_ne!(body_hash("a"), body_hash("b"));
}

#[test]
fn detect_kind_sniffs_rss_after_long_prolog() {
    let body = format!("<!--{}--><rss version=\"2.0\"></rss>", "x".repeat(2_048));

    assert_eq!(detect_kind("text/html", &body), SourceKind::Xml);
}

#[test]
fn replay_json_resolves_relative_apply_url_against_base() {
    let mapping = mapping(
        SourceKind::Json,
        "/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::ApplyUrl, "/apply", None),
        ],
    );
    let raw = r#"{"jobs":[{"title":"Rust Dev","apply":"/apply/1"}]}"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].apply_url.as_deref(), Some("https://example.com/apply/1"));
}

#[test]
fn replay_json_preserves_metadata_values() {
    let mut mapping = mapping(
        SourceKind::Json,
        "/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::Url, "/url", None),
            (MappingField::Description, "/body", None),
            (MappingField::Salary, "/price", None),
        ],
    );
    mapping.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: "/skills".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    mapping.metadata.insert(
        "client_location".into(),
        FieldMapping {
            select: "/client/location".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let raw = r#"{"jobs":[{"title":"Rust Dev","url":"https://x.test/1","body":"Build APIs.","price":"$90k","skills":["Rust","Tokio"," ",null,{},42,true],"client":{"location":"Berlin"}}]}"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].description.as_deref(), Some("Build APIs."));
    assert_eq!(jobs[0].salary.as_deref(), Some("$90k"));
    assert_eq!(jobs[0].metadata["skills"], ["Rust", "Tokio", "42", "true"]);
    assert_eq!(jobs[0].metadata["client_location"], ["Berlin"]);
}

#[test]
fn replay_html_preserves_metadata_tag_matches() {
    let mut mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    mapping.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: ".tag".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    mapping.metadata.insert(
        "proposals".into(),
        FieldMapping {
            select: ".proposals".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let raw = r#"<html><body><div class="job-card"><h2><a href="/jobs/1">Rust Dev</a></h2><span class="tag">Rust</span><span class="tag">Postgres</span><span class="proposals">12 proposals</span></div></body></html>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].metadata["skills"], ["Rust", "Postgres"]);
    assert_eq!(jobs[0].metadata["proposals"], ["12 proposals"]);
}

#[test]
fn replay_xml_preserves_repeated_metadata_elements_and_attributes() {
    let mut mapping = mapping(
        SourceKind::Xml,
        "rss/channel/item",
        &[
            (MappingField::Title, "title", None),
            (MappingField::Description, "description", None),
        ],
    );
    mapping.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: "skill".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    mapping.metadata.insert(
        "client_location".into(),
        FieldMapping {
            select: "client/location".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let mut codes = mapping.metadata["skills"].clone();
    codes.attr = Some("code".into());
    mapping.metadata.insert("codes".into(), codes.clone());
    codes.many = false;
    mapping.metadata.insert("first_code".into(), codes);
    let raw = r#"<?xml version="1.0"?><rss version="2.0"><channel><item><title>Rust Dev</title><description>Build APIs.</description><skill code="a">Rust</skill><skill code="b">Tokio</skill><skill code="b"/><client><location>Berlin</location><location>Paris</location></client></item></channel></rss>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].description.as_deref(), Some("Build APIs."));
    assert_eq!(jobs[0].metadata["skills"], ["Rust", "Tokio"]);
    assert_eq!(jobs[0].metadata["codes"], ["a", "b", "b"]);
    assert_eq!(jobs[0].metadata["first_code"], ["a"]);
    assert_eq!(jobs[0].metadata["client_location"], ["Berlin"]);
}

#[test]
fn replay_xml_single_metadata_respects_empty_first_match() {
    let mapping: SourceMapping = serde_json::from_value(serde_json::json!({
        "kind": "xml", "list": "jobs/job", "fields": {},
        "metadata": {"first": {"select": "location"}, "all": {"select": "location", "many": true}}
    }))
    .unwrap();
    for empty in ["<location></location>", "<location/>"] {
        let raw = format!("<jobs><job>{empty}<location>Paris</location></job></jobs>");
        let jobs = replay(&mapping, &raw, &base_url());
        assert!(!jobs[0].metadata.contains_key("first"), "{empty}");
        assert_eq!(jobs[0].metadata["all"], ["Paris"]);
    }
}

#[test]
fn mapping_without_new_fields_deserializes_with_defaults() {
    let mapping: SourceMapping =
        serde_json::from_str(r#"{"kind":"json","list":"/jobs","fields":{"title":{"select":"/title"}}}"#).unwrap();

    assert!(mapping.metadata.is_empty());
    assert_eq!(mapping.version, 0);
    assert!(!mapping.fields[&MappingField::Title].many);
}

fn clamp_card(i: u32) -> String {
    format!(
        r#"<article class="job-card"><div class="air3-line-clamp-wrapper"><h2><a href="/jobs/{i}">Dev {i}</a></h2></div><div class="air3-line-clamp-wrapper clamp mb-3">We are looking for a senior developer to build and scale our platform services, own features end to end, and mentor engineers across the team number {i}.</div><span class="company">Acme</span></article>"#
    )
}

#[test]
fn ground_description_recovers_clamp_wrapper_when_field_missing() {
    let mut mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    let raw = format!(
        "<html><body>{}{}{}</body></html>",
        clamp_card(1),
        clamp_card(2),
        clamp_card(3)
    );

    let selector = app::services::job_scan::mapping::ground_description(&mut mapping, &raw);

    assert_eq!(selector.as_deref(), Some("div.air3-line-clamp-wrapper.clamp.mb-3"));
    let jobs = replay(&mapping, &raw, &base_url());
    assert_eq!(jobs.len(), 3);
    assert!(
        jobs.iter().all(|job| job
            .description
            .as_deref()
            .is_some_and(|d| d.contains("senior developer"))),
        "descriptions missing: {jobs:?}"
    );
}

#[test]
fn ground_description_replaces_selector_that_matches_nothing() {
    let mut mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (MappingField::Description, ".job-tile-description", None),
        ],
    );
    let raw = format!(
        "<html><body>{}{}{}</body></html>",
        clamp_card(1),
        clamp_card(2),
        clamp_card(3)
    );

    let selector = app::services::job_scan::mapping::ground_description(&mut mapping, &raw);

    assert!(
        selector
            .as_deref()
            .is_some_and(|s| s.contains("air3-line-clamp-wrapper")),
        "got: {selector:?}"
    );
    let jobs = replay(&mapping, &raw, &base_url());
    assert!(jobs.iter().all(|job| job.description.is_some()));
}

#[test]
fn replay_html_honors_match_index_for_repeated_blocks() {
    let mut mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (MappingField::Description, "div.air3-line-clamp-wrapper", None),
        ],
    );
    let raw = format!(
        "<html><body>{}{}{}</body></html>",
        clamp_card(1),
        clamp_card(2),
        clamp_card(3)
    );

    // Index 1 selects the second clamp block (description), not the title clamp.
    mapping.fields.get_mut(&MappingField::Description).unwrap().index = 1;
    let jobs = replay(&mapping, &raw, &base_url());
    assert!(jobs.iter().all(|job| {
        job.description
            .as_deref()
            .is_some_and(|d| d.contains("senior developer"))
    }));

    // Index 0 selects the title clamp: description equals the title text.
    mapping.fields.get_mut(&MappingField::Description).unwrap().index = 0;
    let jobs = replay(&mapping, &raw, &base_url());
    assert!(
        jobs.iter()
            .all(|job| job.description.as_deref() == job.title.as_deref())
    );
}

#[test]
fn replay_html_description_captures_sanitized_html_and_formatted_text() {
    let mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (
                MappingField::Description,
                "div.air3-line-clamp-wrapper.clamp.mb-3",
                None,
            ),
        ],
    );
    let raw = r#"<html><body><article class="job-card"><h2><a href="/jobs/1">Dev One</a></h2><div class="air3-line-clamp-wrapper clamp mb-3"><p>First <strong>bold</strong> para.</p><ul><li>One</li><li>Two</li></ul><script>evil()</script><a href="javascript:alert(1)" onclick="evil()">bad</a></div></article></body></html>"#;

    let jobs = replay(&mapping, raw, &base_url());

    assert_eq!(jobs.len(), 1);
    let description = jobs[0].description.as_deref().unwrap_or_default();
    assert!(
        description.contains("First bold para."),
        "formatted text missing para: {description:?}"
    );
    assert!(
        description.contains("• One"),
        "formatted text missing bullet: {description:?}"
    );
    assert!(!description.contains('<'), "text should be tag-free: {description:?}");

    let html = jobs[0].description_html.as_deref().unwrap_or_default();
    assert!(html.contains("<strong>bold</strong>"), "html missing strong: {html}");
    assert!(html.contains("<li>One</li>"), "html missing list item: {html}");
    assert!(!html.contains("evil"), "script/handler leaked into html: {html}");
    assert!(
        !html.contains("javascript:"),
        "javascript href leaked into html: {html}"
    );
}

#[test]
fn normalize_promotes_metadata_description_and_salary_into_fields() {
    let mut mapping = mapping(
        SourceKind::Json,
        "/jobs",
        &[(MappingField::Title, "/title", None), (MappingField::Url, "/url", None)],
    );
    mapping.metadata.insert(
        "description".into(),
        FieldMapping {
            select: "/body".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    mapping.metadata.insert(
        "salary".into(),
        FieldMapping {
            select: "/price".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    mapping.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: "/skills".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );

    app::services::job_scan::mapping::normalize_mapping(&mut mapping);

    assert_eq!(mapping.fields[&MappingField::Description].select, "/body");
    assert_eq!(mapping.fields[&MappingField::Salary].select, "/price");
    assert!(!mapping.metadata.contains_key("description"));
    assert!(!mapping.metadata.contains_key("salary"));
    assert!(mapping.metadata.contains_key("skills"));
}

// --- Task 5: gathering orchestration ---

struct FakeSourceFetcher {
    results: StdMutex<VecDeque<Result<SourceFetch, FetchError>>>,
    calls: StdMutex<Vec<bool>>,
}

impl FakeSourceFetcher {
    fn new(results: Vec<Result<SourceFetch, FetchError>>) -> Self {
        Self {
            results: StdMutex::new(results.into()),
            calls: StdMutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<bool> {
        self.calls.lock().unwrap().clone()
    }
}

impl SourceFetcher for FakeSourceFetcher {
    async fn fetch_source(&self, _url: &Url, prefer_browser: bool) -> Result<SourceFetch, FetchError> {
        self.calls.lock().unwrap().push(prefer_browser);
        self.results
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted fetch result exhausted")
    }
}

fn html_mapping() -> SourceMapping {
    mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (MappingField::Company, ".company", None),
            (MappingField::Description, ".desc", None),
        ],
    )
}

fn json_mapping() -> SourceMapping {
    mapping(
        SourceKind::Json,
        "/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::Url, "/url", None),
            (MappingField::Description, "/description", None),
        ],
    )
}

fn source_fetch(body: &str, content_type: &str) -> SourceFetch {
    SourceFetch {
        final_url: base_url(),
        body: body.into(),
        content_type: content_type.into(),
        used_browser: false,
    }
}

fn html_body(range: std::ops::RangeInclusive<u32>) -> String {
    let cards: Vec<String> = range
        .map(|i| {
            format!(
                r#"<div class="job-card"><h2><a href="/jobs/{i}">Rust Dev {i}</a></h2><span class="company">Acme</span><p class="desc">Desc {i}</p></div>"#
            )
        })
        .collect();

    format!("<html><body>{}</body></html>", cards.join(""))
}

async fn insert_source(
    url: &str,
    kind: Option<SourceKind>,
    mapping: Option<SourceMapping>,
    hash: Option<String>,
) -> laravel::Result<ScanSource> {
    let user = User::factory().create().await?;

    create!(ScanSource {
        user_id: user.id,
        url: url,
        enabled: true,
        kind,
        needs_browser: false,
        mapping: mapping.map(Json),
        body_hash: hash,
        favicon_attempted_at: Some(laravel::now().timestamp()),
    })
    .await
}

async fn insert_pipeline_for(
    source: &ScanSource,
    url: &str,
    status: PipelineStatus,
    fetched_at: Option<Timestamp>,
    started_at: Option<Timestamp>,
) -> laravel::Result<Pipeline> {
    create!(Pipeline {
        url: url,
        original_url: url,
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at,
        evaluation_started_at: started_at,
    })
    .await
}

async fn source_pipelines(source_id: i64) -> laravel::Result<Vec<Pipeline>> {
    Pipeline::query().filter(Pipeline::source_id.eq(source_id)).get().await
}

async fn mapped_payload(mapping: SourceMapping, body: &str) -> laravel::Result<serde_json::Value> {
    let source = insert_source(base_url().as_str(), None, Some(mapping), None).await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);
    execute_fetch_source(&source, &fetcher, false).await?;
    Ok(source_pipelines(source.id).await?.pop().unwrap().payload.unwrap())
}

#[laravel::test]
async fn knowledge_capture_mapped_inline(_app: Application) -> laravel::Result<()> {
    let body = r#"<div class="job-card"><h2><a href="/1">Dev</a></h2><p class="desc">Rust <strong>and</strong> Python, C<b>++</b></p></div>"#;
    let mapping = html_mapping();
    let replayed = replay(&mapping, body, &base_url());
    assert_eq!(replayed[0].description.as_deref(), Some("Rust and Python, C ++"));
    let payload = mapped_payload(mapping, body).await?;
    let text = payload["description"].as_str().unwrap();
    if app::testing::postgres_url().is_some() {
        assert_eq!(text, "Rust and Python, C ++");
    } else {
        assert_eq!(text, "Rust and Python, C++");
    }
    assert_eq!(payload["raw_text"], text);
    Ok(())
}

#[laravel::test]
async fn knowledge_capture_mapped_block_list_keeps_replay_unchanged(_app: Application) -> laravel::Result<()> {
    let body = "<div class='job-card'><h2><a href='/1'>Dev</a></h2>\
                <div class='desc'><h3>Required</h3><ul><li>\n  <p>C<b>++</b></p></li></ul></div></div>";
    let mapping = html_mapping();
    let replayed = replay(&mapping, body, &base_url());
    let legacy = "Required\n•\nC ++";
    assert_eq!(replayed[0].description.as_deref(), Some(legacy));

    let payload = mapped_payload(mapping, body).await?;
    let expected = if app::testing::postgres_url().is_some() {
        legacy
    } else {
        "Required\n• C++"
    };
    assert_eq!(payload["description"], expected);
    Ok(())
}

#[laravel::test]
async fn knowledge_capture_keeps_all_mapped_descriptions(_app: Application) -> laravel::Result<()> {
    let mut mapping = html_mapping();
    mapping.fields.get_mut(&MappingField::Description).unwrap().many = true;
    let body = r#"<div class="job-card"><h2><a href="/1">Dev</a></h2>
                  <p class="desc">Required: Rust</p><p class="desc">Preferred: Go</p></div>"#;
    let payload = mapped_payload(mapping, body).await?;
    assert_eq!(payload["description"], "Required: Rust, Preferred: Go");
    assert_eq!(payload["description_html"], "Required: Rust");
    Ok(())
}

#[laravel::test]
async fn knowledge_capture_keeps_boundaries_stripped_by_sanitization(_app: Application) -> laravel::Result<()> {
    let body = r#"<div class="job-card"><h2><a href="/1">Dev</a></h2>
                  <div class="desc"><h2>Required</h2>Rust<h2>Preferred</h2>Go</div></div>"#;
    let payload = mapped_payload(html_mapping(), body).await?;
    assert_eq!(payload["description"], "Required\nRust\nPreferred\nGo");
    Ok(())
}

#[laravel::test]
async fn knowledge_capture_mapped_preformatted_lines(_app: Application) -> laravel::Result<()> {
    let body = "<div class='job-card'><h2><a href='/1'>Dev</a></h2>\
                <div class='desc'><h3>Required</h3><pre>C<b>++</b>\nNode.<i>js</i></pre></div></div>";
    let payload = mapped_payload(html_mapping(), body).await?;
    if app::testing::postgres_url().is_some() {
        assert_eq!(payload["description"], "Required\nC ++ Node. js");
    } else {
        assert_eq!(payload["description"], "Required\nC++\nNode.js");
    }
    Ok(())
}

#[laravel::test]
async fn first_run_replays_stored_mapping_and_inserts_rows(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let body = html_body(1..=3);
    let source = insert_source("https://example.com/listings", None, Some(html_mapping()), None).await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 3);

    // Also closes Task 1's deferred minor: a populated mapping round-trips through the DB.
    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.kind, Some(SourceKind::Html));
    assert_eq!(reloaded.body_hash.as_deref(), Some(body_hash(&body).as_str()));
    assert_eq!(reloaded.mapping.as_ref().map(|m| m.0.clone()), Some(html_mapping()));
    assert!(reloaded.last_error.is_none());
    assert!(reloaded.last_fetched_at.is_some());

    let pipelines = source_pipelines(source.id).await?;
    assert_eq!(pipelines.len(), 3);
    assert!(pipelines.iter().all(|p| p.status == PipelineStatus::Fetched));
    assert!(pipelines.iter().all(|p| p.source_id == Some(source.id)));

    let first = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .unwrap();
    assert_eq!(first.payload.as_ref().unwrap()["title"], "Rust Dev 1");
    assert_eq!(first.payload.as_ref().unwrap()["page_type"], "job");
    assert_eq!(first.payload.as_ref().unwrap()["raw_text"], "Desc 1");

    assert!(Scan::query().get().await?.is_empty());
    queue.assert_nothing_pushed();

    Ok(())
}

#[laravel::test]
async fn unchanged_body_second_run_inserts_nothing(_app: Application) -> laravel::Result<()> {
    let body = html_body(1..=2);
    let source = insert_source("https://example.com/listings", None, Some(html_mapping()), None).await?;
    let fetcher = FakeSourceFetcher::new(vec![
        Ok(source_fetch(&body, "text/html")),
        Ok(source_fetch(&body, "text/html")),
    ]);

    execute_fetch_source(&source, &fetcher, false).await?;

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    let second = execute_fetch_source(&reloaded, &fetcher, false).await?;

    assert_eq!(second.inserted, 0);
    assert_eq!(source_pipelines(source.id).await?.len(), 2);

    Ok(())
}

#[laravel::test]
async fn changed_body_with_mapping_replays_without_learning(_app: Application) -> laravel::Result<()> {
    let old_body = html_body(1..=2);
    let new_body = html_body(3..=4);
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(html_mapping()),
        Some(body_hash(&old_body)),
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&new_body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 2);

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.body_hash.as_deref(), Some(body_hash(&new_body).as_str()));
    assert_eq!(reloaded.mapping.as_ref().map(|m| m.0.clone()), Some(html_mapping()));

    Ok(())
}

#[laravel::test]
async fn structure_break_sets_repick_error_and_keeps_staged_rows_and_mapping(_app: Application) -> laravel::Result<()> {
    let old_mapping = mapping(
        SourceKind::Html,
        ".old-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    let body = r#"<html><body>
        <div class="new-card"><h2><a href="/jobs/new1">New One</a></h2></div>
        <div class="new-card"><h2><a href="/jobs/new2">New Two</a></h2></div>
    </body></html>"#;
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(old_mapping.clone()),
        Some(body_hash("previous body")),
    )
    .await?;
    let staged = insert_pipeline_for(
        &source,
        "https://example.com/jobs/old",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.mapping.as_ref().map(|m| m.0.clone()), Some(old_mapping));
    assert!(
        reloaded.last_error.as_deref().is_some_and(|e| e.contains("re-pick")),
        "unexpected error: {:?}",
        reloaded.last_error
    );
    assert!(Pipeline::find(staged.id).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn intake_drains_15_per_run_until_consumed(_app: Application) -> laravel::Result<()> {
    let jobs: Vec<String> = (1..=40)
        .map(|i| format!(r#"{{"title":"Job {i}","url":"https://example.com/jobs/{i}","description":"Desc {i}"}}"#))
        .collect();
    let body = format!(r#"{{"jobs":[{}]}}"#, jobs.join(","));
    let source = insert_source(
        "https://example.com/jobs.json",
        Some(SourceKind::Json),
        Some(json_mapping()),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![
        Ok(source_fetch(&body, "application/json")),
        Ok(source_fetch(&body, "application/json")),
        Ok(source_fetch(&body, "application/json")),
    ]);

    let first = execute_fetch_source(&source, &fetcher, false).await?;
    assert_eq!(first.inserted, 15);
    assert!(ScanSource::find_or_fail(source.id).await?.body_hash.is_none());

    let second_source = ScanSource::find_or_fail(source.id).await?;
    let second = execute_fetch_source(&second_source, &fetcher, false).await?;
    assert_eq!(second.inserted, 15);
    assert!(ScanSource::find_or_fail(source.id).await?.body_hash.is_none());

    let third_source = ScanSource::find_or_fail(source.id).await?;
    let third = execute_fetch_source(&third_source, &fetcher, false).await?;
    assert_eq!(third.inserted, 10);
    assert_eq!(
        ScanSource::find_or_fail(source.id).await?.body_hash.as_deref(),
        Some(body_hash(&body).as_str())
    );

    assert_eq!(source_pipelines(source.id).await?.len(), 40);

    Ok(())
}

#[laravel::test]
async fn fetches_are_retained_beyond_fifty_without_pruning(_app: Application) -> laravel::Result<()> {
    let body = html_body(99..=99);
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(html_mapping()),
        None,
    )
    .await?;
    let now = laravel::now();

    let stale_claimed = insert_pipeline_for(
        &source,
        "https://example.com/jobs/stale-claimed",
        PipelineStatus::Fetched,
        Some(now.minus(121.minutes()).timestamp()),
        Some(now.minus(16.minutes()).timestamp()),
    )
    .await?;
    let fresh = insert_pipeline_for(
        &source,
        "https://example.com/jobs/fresh",
        PipelineStatus::Fetched,
        Some(now.minus(120.minutes()).timestamp()),
        Some(now.timestamp()),
    )
    .await?;
    let oldest_plain = insert_pipeline_for(
        &source,
        "https://example.com/jobs/oldest-plain",
        PipelineStatus::Fetched,
        Some(now.minus(119.minutes()).timestamp()),
        None,
    )
    .await?;
    for i in 0..48 {
        let url = format!("https://example.com/jobs/seed-{i}");
        insert_pipeline_for(
            &source,
            &url,
            PipelineStatus::Fetched,
            Some(now.minus((118 - i).minutes()).timestamp()),
            None,
        )
        .await?;
    }
    let evaluated = create!(Pipeline {
        url: "https://example.com/jobs/evaluated",
        original_url: "https://example.com/jobs/evaluated",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Evaluated,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: Some(now.minus(180.minutes()).timestamp()),
        evaluated_at: Some(now.timestamp()),
    })
    .await?;

    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    assert!(Pipeline::find(stale_claimed.id).await?.is_some());
    assert!(Pipeline::find(fresh.id).await?.is_some());
    assert!(Pipeline::find(evaluated.id).await?.is_some());
    assert!(Pipeline::find(oldest_plain.id).await?.is_some());

    let fetched = Pipeline::query()
        .filter(Pipeline::source_id.eq(source.id))
        .filter(Pipeline::status.eq(PipelineStatus::Fetched))
        .get()
        .await?;
    assert_eq!(fetched.len(), 52);
    assert!(fetched.iter().any(|p| p.url == "https://example.com/jobs/99"));

    Ok(())
}

#[laravel::test]
async fn fetch_saves_apply_url_href_and_metadata_into_payload(_app: Application) -> laravel::Result<()> {
    let body = r#"<html><body><div class="job-card"><h2><a href="/jobs/1">Rust Dev 1</a></h2><span class="company">Acme</span><p class="desc">Desc 1</p><a class="apply" href="/apply/1">Apply now</a><span class="skills">Rust, SQL</span></div></body></html>"#;
    let mut picked = html_mapping();
    picked.fields.insert(
        MappingField::ApplyUrl,
        FieldMapping {
            select: "a.apply".into(),
            attr: Some("href".into()),
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    picked.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: ".skills".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(picked),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/1"))
        .await?
        .expect("inserted pipeline");
    let payload = pipeline.payload.expect("payload");
    assert_eq!(payload["apply_url"], "https://example.com/apply/1");
    assert_eq!(payload["skills"], serde_json::json!(["Rust, SQL"]));

    Ok(())
}

#[laravel::test]
async fn fetch_failure_records_error_and_preserves_mapping_and_hash(_app: Application) -> laravel::Result<()> {
    let previous_hash = body_hash("previous body");
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(html_mapping()),
        Some(previous_hash.clone()),
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Err(FetchError::RenderedTooLittle(
        "Please sign in to continue".into(),
    ))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.mapping.as_ref().map(|m| m.0.clone()), Some(html_mapping()));
    assert_eq!(reloaded.body_hash.as_deref(), Some(previous_hash.as_str()));
    assert!(reloaded.last_fetched_at.is_some());
    let error = reloaded.last_error.as_deref().unwrap_or("");
    assert!(
        error.contains("authentication required"),
        "got: {:?}",
        reloaded.last_error
    );
    assert!(error.contains("manually"), "got: {:?}", reloaded.last_error);
    assert!(!error.contains("scan:login"), "got: {:?}", reloaded.last_error);

    Ok(())
}

#[laravel::test]
async fn http_fetch_status_errors_are_not_rewritten_as_sign_in_walls(_app: Application) -> laravel::Result<()> {
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(html_mapping()),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Err(FetchError::Status(403))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);
    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.last_error.as_deref(), Some("page returned HTTP 403"));
    Ok(())
}

#[laravel::test]
async fn browser_success_persists_needs_browser(_app: Application) -> laravel::Result<()> {
    let body = html_body(1..=1);
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(html_mapping()),
        None,
    )
    .await?;
    let mut fetched = source_fetch(&body, "text/html");
    fetched.used_browser = true;
    let fetcher = FakeSourceFetcher::new(vec![Ok(fetched)]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    assert_eq!(fetcher.calls(), vec![false]);

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert!(reloaded.needs_browser);

    Ok(())
}

#[laravel::test]
async fn sources_fetch_dispatches_one_job_per_enabled_source(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let enabled = insert_source("https://example.com/enabled", None, None, None).await?;
    let mut disabled = insert_source("https://example.com/disabled", None, None, None).await?;
    update!(disabled { enabled: false }).await?;

    let dispatched = dispatch_enabled_sources(false).await?;

    assert_eq!(dispatched, 1);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == enabled.id && !job.force_favicon);
    queue.assert_not_pushed_where::<FetchScanSource>(|job| job.scan_source_id == disabled.id);
    queue.assert_pushed_times::<FetchScanSource>(1);

    let claimed = ScanSource::find_or_fail(enabled.id).await?;
    assert!(claimed.fetching_since.is_some());
    assert!(claimed.next_fetch_at.is_some());

    Ok(())
}

#[laravel::test]
async fn scheduled_dispatch_skips_inflight_and_not_due_sources_and_recovers_stale_claims(
    app: Application,
) -> laravel::Result<()> {
    let queue = queue::fake();
    let now = laravel::now().timestamp();
    let inflight = insert_source("https://example.com/inflight", None, None, None).await?;
    let not_due = insert_source("https://example.com/not-due", None, None, None).await?;
    let stale = insert_source("https://example.com/stale", None, None, None).await?;

    let mut inflight = inflight;
    let fetching_since = Some(now);
    let next_fetch_at = Some(now.minus(1.minutes()));
    update!(inflight {
        fetching_since,
        next_fetch_at
    })
    .await?;

    let mut not_due = not_due;
    let fetching_since: Option<Timestamp> = None;
    let next_fetch_at = Some(now.plus(5.minutes()));
    update!(not_due {
        fetching_since,
        next_fetch_at
    })
    .await?;

    let mut stale = stale;
    let fetching_since = Some(now.minus(16.minutes()));
    let next_fetch_at = Some(now.minus(1.minutes()));
    let scan_interval_seconds = 30;
    update!(stale {
        fetching_since,
        next_fetch_at,
        scan_interval_seconds
    })
    .await?;

    let dispatched = dispatch_enabled_sources(true).await?;

    assert_eq!(dispatched, 1);
    queue.assert_pushed_times::<FetchScanSource>(1);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == stale.id);

    let inflight_after = ScanSource::find_or_fail(inflight.id).await?;
    assert_eq!(
        inflight_after.fetching_since.map(|since| since.as_second()),
        Some(now.as_second())
    );
    let not_due_after = ScanSource::find_or_fail(not_due.id).await?;
    assert_eq!(
        not_due_after.next_fetch_at.map(|next| next.as_second()),
        Some(now.plus(5.minutes()).as_second())
    );
    let stale_after = ScanSource::find_or_fail(stale.id).await?;
    assert!(
        stale_after
            .fetching_since
            .is_some_and(|since| since.as_second() >= now.as_second())
    );
    let remaining = stale_after.next_fetch_at.expect("next fetch").as_second() - laravel::now().timestamp().as_second();
    assert!((29..=31).contains(&remaining), "remaining: {remaining}");

    let _ = app;
    Ok(())
}

#[laravel::test]
async fn scheduled_dispatch_waits_for_each_sources_interval(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let fast = insert_source("https://example.com/fast", None, None, None).await?;
    let slow = insert_source("https://example.com/slow", None, None, None).await?;

    let mut fast = fast;
    let scan_interval_seconds = 30;
    let fetching_since: Option<Timestamp> = None;
    let next_fetch_at = Some(laravel::now().timestamp());
    update!(fast {
        scan_interval_seconds,
        fetching_since,
        next_fetch_at
    })
    .await?;

    let mut slow = slow;
    let scan_interval_seconds = 300;
    let fetching_since: Option<Timestamp> = None;
    let next_fetch_at = Some(laravel::now().timestamp());
    update!(slow {
        scan_interval_seconds,
        fetching_since,
        next_fetch_at
    })
    .await?;

    assert_eq!(dispatch_enabled_sources(true).await?, 2);
    queue.assert_pushed_times::<FetchScanSource>(2);

    let mut fast = ScanSource::find_or_fail(fast.id).await?;
    let mut slow = ScanSource::find_or_fail(slow.id).await?;
    assert!(fast.fetching_since.is_some());
    assert!(slow.fetching_since.is_some());

    // Simulate the jobs finishing so only the interval gates the next dispatch.
    let fetching_since: Option<Timestamp> = None;
    update!(fast { fetching_since }).await?;
    update!(slow { fetching_since }).await?;

    app.travel(10.seconds());
    assert_eq!(dispatch_enabled_sources(true).await?, 0);
    queue.assert_pushed_times::<FetchScanSource>(2);

    app.travel(21.seconds());
    assert_eq!(dispatch_enabled_sources(true).await?, 1);
    queue.assert_pushed_times::<FetchScanSource>(3);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == fast.id);

    app.travel(5.minutes());
    assert_eq!(dispatch_enabled_sources(true).await?, 1);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == slow.id);

    Ok(())
}

#[laravel::test]
async fn fetch_job_clears_the_claim_on_early_return(app: Application) -> laravel::Result<()> {
    let mut source = insert_source("https://example.com/disabled", None, None, None).await?;
    let enabled = false;
    let fetching_since = Some(laravel::now().timestamp());
    let next_fetch_at = Some(laravel::now().plus(30.seconds()).timestamp());
    let fetch_claim_token = Some("claim-1".to_string());
    update!(source {
        enabled,
        fetching_since,
        next_fetch_at,
        fetch_claim_token
    })
    .await?;

    app.job(FetchScanSource {
        scan_source_id: source.id,
        force_favicon: false,
        scheduled: true,
        ai_revision: None,
        claim_token: Some("claim-1".to_string()),
    })
    .await
    .assert_succeeded();

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert!(reloaded.fetching_since.is_none());
    assert!(reloaded.fetch_claim_token.is_none());
    assert!(reloaded.next_fetch_at.is_some());

    Ok(())
}

#[laravel::test]
async fn superseded_fetch_job_does_not_clear_the_newer_claim(app: Application) -> laravel::Result<()> {
    let mut source = insert_source("https://example.com/superseded", None, None, None).await?;
    let enabled = false;
    let fetching_since = Some(laravel::now().timestamp());
    let next_fetch_at = Some(laravel::now().plus(30.seconds()).timestamp());
    let fetch_claim_token = Some("newer-claim".to_string());
    update!(source {
        enabled,
        fetching_since,
        next_fetch_at,
        fetch_claim_token
    })
    .await?;

    app.job(FetchScanSource {
        scan_source_id: source.id,
        force_favicon: false,
        scheduled: true,
        ai_revision: None,
        claim_token: Some("older-claim".to_string()),
    })
    .await
    .assert_succeeded();

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(
        reloaded.fetching_since.map(|since| since.as_second()),
        fetching_since.map(|since| since.as_second())
    );
    assert_eq!(reloaded.fetch_claim_token.as_deref(), Some("newer-claim"));
    assert!(reloaded.next_fetch_at.is_some());

    Ok(())
}

#[laravel::test]
async fn refresh_now_claims_the_source_and_schedules_the_next_run(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/refresh").await?;
    let queue = queue::fake();

    app.post(format!("/admin/scheduled-scans/{}/refresh", source.id))
        .acting_as(&user)
        .await
        .assert_status(302);

    queue.assert_pushed_where::<FetchScanSource>(|job| {
        job.scan_source_id == source.id && job.force_favicon && !job.scheduled
    });

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert!(reloaded.fetching_since.is_some());
    let remaining = reloaded.next_fetch_at.expect("next fetch").as_second() - laravel::now().timestamp().as_second();
    assert!((299..=300).contains(&remaining), "remaining: {remaining}");

    Ok(())
}

#[laravel::test]
async fn known_json_or_xml_kind_suppresses_browser_escalation_on_403(_app: Application) -> laravel::Result<()> {
    for kind in [SourceKind::Json, SourceKind::Xml] {
        let http = client::fake().with(
            "example.com/feed",
            client::response()
                .status(403)
                .header("content-type", "text/plain")
                .body("forbidden"),
        );
        let app_config = laravel::config();
        let scan_config = ScanConfig {
            fetcher: "auto".into(),
            window: "minimized".into(),
            profile_dir: "storage/browser-profile".into(),
            executable: None,
            ws_url: None,
            debug_port: 7002,
            timeout_seconds: 30,
            settle_ms: 1200,
            no_sandbox: false,
            user_agent: None,
        };
        let fetcher = LiveSourceFetcher::new(&scan_config, &app_config.app.base_path, Some(kind)).unwrap();

        let result = fetcher
            .fetch_source(&Url::parse("https://example.com/feed").unwrap(), false)
            .await;

        assert!(
            matches!(result, Err(FetchError::Status(403))),
            "kind {kind:?}: got {result:?}"
        );
        http.assert_sent_count(1);
    }

    Ok(())
}

#[laravel::test]
async fn browser_mode_goes_http_first_for_known_json_or_xml_kind(_app: Application) -> laravel::Result<()> {
    for (kind, content_type, body) in [
        (SourceKind::Json, "application/json", r#"{"jobs":[]}"#),
        (
            SourceKind::Xml,
            "application/xml",
            r#"<?xml version="1.0"?><rss version="2.0"><channel/></rss>"#,
        ),
    ] {
        let http = client::fake().with(
            "example.com/feed",
            client::response()
                .status(200)
                .header("content-type", content_type)
                .body(body),
        );
        let app_config = laravel::config();
        let scan_config = ScanConfig {
            fetcher: "browser".into(),
            window: "minimized".into(),
            profile_dir: "storage/browser-profile".into(),
            executable: None,
            ws_url: None,
            debug_port: 7002,
            timeout_seconds: 30,
            settle_ms: 1200,
            no_sandbox: false,
            user_agent: None,
        };
        let fetcher = LiveSourceFetcher::new(&scan_config, &app_config.app.base_path, Some(kind)).unwrap();

        let fetched = fetcher
            .fetch_source(&Url::parse("https://example.com/feed").unwrap(), false)
            .await
            .unwrap_or_else(|error| panic!("kind {kind:?}: expected HTTP fetch, got {error:?}"));

        assert!(!fetched.used_browser, "kind {kind:?}: browser must not be used");
        assert_eq!(fetched.body, body, "kind {kind:?}");
        http.assert_sent_count(1);
    }

    Ok(())
}

// --- Task 6: manual evaluation dispatch + job ---

fn fake_evaluation() -> Evaluation {
    Evaluation {
        score: 4.2,
        decision: Decision::Apply,
        archetype: "full_stack".into(),
        confidence: Confidence::High,
        summary: "Strong fit".into(),
        dimensions: vec![],
        strengths: vec!["Rust".into()],
        gaps: vec![],
        red_flags: vec![],
        requirements: vec![],
        next_action: "Apply".into(),
    }
}

fn staged_payload(description: Option<String>) -> JobPayload {
    JobPayload {
        title: Some("Staged Title".into()),
        company: Some("Staged Co".into()),
        location: Some("Staged Loc".into()),
        description,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: Some("https://example.com/apply".into()),
        page_type: PageType::Job,
        raw_text: "staged raw".into(),
        extra: Default::default(),
    }
}

async fn insert_fetched_pipeline(
    url: &str,
    status: PipelineStatus,
    payload: Option<JobPayload>,
    started_at: Option<Timestamp>,
    evaluated_at: Option<Timestamp>,
) -> laravel::Result<Pipeline> {
    let payload_value = payload.map(|p| serde_json::to_value(p).unwrap());

    create!(Pipeline {
        url: url,
        original_url: url,
        source_url: Some("https://example.com/listings"),
        status: status,
        payload: payload_value,
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
        evaluation_started_at: started_at,
        evaluated_at: evaluated_at,
    })
    .await
}

struct FakeEvalSource {
    fetch_calls: AtomicUsize,
    extract_calls: AtomicUsize,
    score_calls: AtomicUsize,
    extraction: StdMutex<PageExtraction>,
    score_error: StdMutex<Option<String>>,
    scored_jobs: StdMutex<Vec<JobPayload>>,
    modes: StdMutex<Vec<String>>,
    scored: StdMutex<Option<ScoredJob>>,
    on_score: StdMutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>,
    page_text: StdMutex<Option<String>>,
    used_browser: bool,
}

impl FakeEvalSource {
    fn new(extraction: PageExtraction) -> Self {
        Self {
            fetch_calls: AtomicUsize::new(0),
            extract_calls: AtomicUsize::new(0),
            score_calls: AtomicUsize::new(0),
            extraction: StdMutex::new(extraction),
            score_error: StdMutex::new(None),
            scored_jobs: StdMutex::new(Vec::new()),
            modes: StdMutex::new(Vec::new()),
            scored: StdMutex::new(None),
            on_score: StdMutex::new(None),
            page_text: StdMutex::new(None),
            used_browser: false,
        }
    }

    fn text_and_browser(mut self, text: &str, used_browser: bool) -> Self {
        *self.page_text.get_mut().unwrap() = Some(text.into());
        self.used_browser = used_browser;
        self
    }

    fn fail_score(&self, message: &str) {
        *self.score_error.lock().unwrap() = Some(message.into());
    }

    fn modes(&self) -> Vec<String> {
        self.modes.lock().unwrap().clone()
    }

    fn score_result(mut self, scored: ScoredJob) -> Self {
        *self.scored.get_mut().unwrap() = Some(scored);
        self
    }

    fn on_score(mut self, hook: Pin<Box<dyn Future<Output = ()> + Send>>) -> Self {
        *self.on_score.get_mut().unwrap() = Some(hook);
        self
    }

    fn fetch_calls(&self) -> usize {
        self.fetch_calls.load(Ordering::SeqCst)
    }

    fn extract_calls(&self) -> usize {
        self.extract_calls.load(Ordering::SeqCst)
    }

    fn score_calls(&self) -> usize {
        self.score_calls.load(Ordering::SeqCst)
    }

    fn scored_jobs(&self) -> Vec<JobPayload> {
        self.scored_jobs.lock().unwrap().clone()
    }
}

impl JobSource for FakeEvalSource {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        self.fetch_calls.fetch_add(1, Ordering::SeqCst);

        let text = self
            .page_text
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "posting page text".into());

        Ok(FetchedPage {
            final_url: url.clone(),
            text: text.clone(),
            raw: text,
            content_type: "text/html".into(),
            used_browser: self.used_browser,
        })
    }

    async fn extract(&self, _text: &str, _source_url: &str) -> Result<PageExtraction, AiError> {
        self.extract_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.extraction.lock().unwrap().clone())
    }

    async fn score(&self, _cv: &Cv, job: &JobPayload, mode: &ScoreMode) -> Result<ScoredJob, AiError> {
        self.score_calls.fetch_add(1, Ordering::SeqCst);
        self.scored_jobs.lock().unwrap().push(job.clone());
        self.modes.lock().unwrap().push(mode_name(mode));
        let hook = self.on_score.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }

        match self.score_error.lock().unwrap().as_deref() {
            Some(message) => Err(AiError::Request(message.into())),
            None => Ok(self.scored.lock().unwrap().clone().unwrap_or(ScoredJob {
                evaluation: fake_evaluation(),
                observations: None,
                complete: false,
            })),
        }
    }

    fn model_id(&self) -> &str {
        "test/model"
    }
}

fn eval_job_extraction() -> PageExtraction {
    PageExtraction {
        page_type: PageType::Job,
        reason: None,
        jobs: vec![ExtractedJob {
            url: None,
            title: Some("Extracted Title".into()),
            company: None,
            location: None,
            description: Some("extracted description".into()),
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            metadata: Default::default(),
            description_html: None,
        }],
    }
}

#[laravel::test]
async fn evaluation_scores_from_payload_description_without_fetching(_app: Application) -> laravel::Result<()> {
    let payload = staged_payload(Some("d".repeat(600)));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/rich",
        PipelineStatus::Fetched,
        Some(payload),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());

    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert_eq!(source.fetch_calls(), 0);
    assert_eq!(source.extract_calls(), 0);
    assert_eq!(source.score_calls(), 1);

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Evaluated);
    assert!(reloaded.evaluated_at.is_some());
    assert!(reloaded.evaluation_started_at.is_none());
    assert!(reloaded.error.is_none());
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn picker_values_survive_evaluation(_app: Application) -> laravel::Result<()> {
    let mut staged = staged_payload(None);
    staged.extra.insert(
        "destinations".into(),
        serde_json::json!(["Washington, DC", "Boston", "Boston"]),
    );
    staged.extra.insert("team".into(), serde_json::json!("old"));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/picked",
        PipelineStatus::Fetched,
        Some(staged),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let before = pipeline.payload.as_ref().unwrap();
    let mut extraction = eval_job_extraction();
    extraction.jobs[0].metadata = [("destinations".into(), "Chicago".into()), ("team".into(), "new".into())].into();
    let source = FakeEvalSource::new(extraction);

    execute_evaluate_pipeline(&pipeline, &source).await?;

    let after = Pipeline::find_or_fail(pipeline.id).await?.payload.unwrap();
    assert_eq!(after["destinations"], before["destinations"]);
    assert_eq!(after["team"], "new");
    Ok(())
}

#[laravel::test]
async fn evaluation_fetches_extracts_and_scores_thin_payload(_app: Application) -> laravel::Result<()> {
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/thin",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("short snippet".into()))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());

    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert_eq!(source.fetch_calls(), 1);
    assert_eq!(source.extract_calls(), 1);
    assert_eq!(source.score_calls(), 1);

    let scored = source.scored_jobs();
    assert_eq!(scored.len(), 1);
    assert_eq!(scored[0].title.as_deref(), Some("Extracted Title"));
    assert_eq!(scored[0].company.as_deref(), Some("Staged Co"));
    assert_eq!(scored[0].description.as_deref(), Some("extracted description"));

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Evaluated);
    assert!(reloaded.evaluated_at.is_some());
    assert!(reloaded.evaluation_started_at.is_none());
    assert_eq!(reloaded.payload.as_ref().unwrap()["title"], "Extracted Title");
    assert_eq!(reloaded.payload.as_ref().unwrap()["company"], "Staged Co");
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn evaluation_pre_extraction_auth_walls_are_browser_only(_app: Application) -> laravel::Result<()> {
    let staged = staged_payload(Some("short snippet".into()));
    let browser_pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/browser-login-wall",
        PipelineStatus::Fetched,
        Some(staged.clone()),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let browser_source = FakeEvalSource::new(eval_job_extraction())
        .text_and_browser("Sign in to continue. This account needs a login.", true);

    execute_evaluate_pipeline(&browser_pipeline, &browser_source).await?;

    assert_eq!(browser_source.fetch_calls(), 1);
    assert_eq!(browser_source.extract_calls(), 0);
    assert_eq!(browser_source.score_calls(), 0);
    let skipped = Pipeline::find_or_fail(browser_pipeline.id).await?;
    assert_eq!(skipped.status, PipelineStatus::Skipped);
    let expected = app::services::human_help::manual_sign_in_message();
    assert_eq!(skipped.error.as_deref(), Some(expected.as_str()));

    let http_pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/http-login-words",
        PipelineStatus::Fetched,
        Some(staged),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let http_source = FakeEvalSource::new(eval_job_extraction())
        .text_and_browser("Sign in to continue. This account needs a login.", false);

    execute_evaluate_pipeline(&http_pipeline, &http_source).await?;

    assert_eq!(http_source.fetch_calls(), 1);
    assert_eq!(http_source.extract_calls(), 1);
    assert_eq!(http_source.score_calls(), 1);
    let evaluated = Pipeline::find_or_fail(http_pipeline.id).await?;
    assert_eq!(evaluated.status, PipelineStatus::Evaluated);
    assert!(evaluated.error.is_none());
    Ok(())
}

#[laravel::test]
async fn evaluation_http_only_not_job_login_words_keep_extraction_reason(_app: Application) -> laravel::Result<()> {
    let staged = staged_payload(Some("short snippet".into()));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/http-not-job-login-words",
        PipelineStatus::Fetched,
        Some(staged.clone()),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(PageExtraction {
        page_type: PageType::NotJob,
        reason: Some("Company about page".into()),
        jobs: vec![],
    })
    .text_and_browser("Sign in to continue. This account needs a login.", false);

    execute_evaluate_pipeline(&pipeline, &source).await?;

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Skipped);
    assert_eq!(reloaded.error.as_deref(), Some("Company about page"));
    assert_eq!(source.extract_calls(), 1);
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());
    Ok(())
}

#[laravel::test]
async fn not_job_extraction_marks_skipped_and_preserves_payload(_app: Application) -> laravel::Result<()> {
    let staged = staged_payload(Some("short snippet".into()));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/not-a-job",
        PipelineStatus::Fetched,
        Some(staged.clone()),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(PageExtraction {
        page_type: PageType::NotJob,
        reason: Some("Company about page".into()),
        jobs: vec![],
    });

    execute_evaluate_pipeline(&pipeline, &source).await?;

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Skipped);
    assert!(reloaded.evaluation_started_at.is_none());
    assert!(reloaded.evaluated_at.is_none());
    assert!(
        reloaded.error.as_deref().unwrap_or("").contains("Company about page"),
        "got: {:?}",
        reloaded.error
    );
    assert_eq!(reloaded.payload, Some(serde_json::to_value(&staged).unwrap()));
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    let listing_pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/listing",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("short snippet".into()))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let listing_source = FakeEvalSource::new(PageExtraction {
        page_type: PageType::Listing,
        reason: None,
        jobs: vec![],
    });

    execute_evaluate_pipeline(&listing_pipeline, &listing_source).await?;

    let listing_reloaded = Pipeline::find_or_fail(listing_pipeline.id).await?;
    assert_eq!(listing_reloaded.status, PipelineStatus::Skipped);
    assert!(listing_reloaded.evaluation_started_at.is_none());
    assert!(
        listing_reloaded
            .error
            .as_deref()
            .unwrap_or("")
            .contains("nested listing"),
        "got: {:?}",
        listing_reloaded.error
    );
    assert_eq!(listing_reloaded.payload.as_ref().unwrap()["title"], "Staged Title");

    Ok(())
}

#[laravel::test]
async fn score_failure_keeps_row_fetched_and_retryable(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let staged = staged_payload(Some("d".repeat(600)));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/retryable",
        PipelineStatus::Fetched,
        Some(staged.clone()),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());
    source.fail_score("provider down");

    execute_evaluate_pipeline(&pipeline, &source).await?;

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.evaluation_started_at.is_none());
    assert!(
        reloaded.error.as_deref().unwrap_or("").contains("provider down"),
        "got: {:?}",
        reloaded.error
    );
    assert_eq!(reloaded.payload, Some(serde_json::to_value(&staged).unwrap()));
    assert!(reloaded.evaluated_at.is_none());
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    let dispatched = dispatch_evaluation(&reloaded).await?;
    assert_eq!(dispatched, EvalDispatch::Dispatched);
    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == pipeline.id);
    assert!(
        Pipeline::find_or_fail(pipeline.id)
            .await?
            .evaluation_started_at
            .is_some()
    );

    Ok(())
}

#[laravel::test]
async fn dispatch_guard_blocks_fresh_claim_and_allows_stale(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let now = laravel::now();

    let fresh = insert_fetched_pipeline(
        "https://example.com/jobs/fresh-claim",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        Some(now.timestamp()),
        None,
    )
    .await?;

    let blocked = dispatch_evaluation(&fresh).await?;
    assert_eq!(blocked, EvalDispatch::AlreadyEvaluating);
    queue.assert_nothing_pushed();

    let recent_started = now.minus(4.minutes()).timestamp();
    let recent = insert_fetched_pipeline(
        "https://example.com/jobs/recent-claim",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        Some(recent_started),
        None,
    )
    .await?;

    let blocked_recent = dispatch_evaluation(&recent).await?;
    assert_eq!(blocked_recent, EvalDispatch::AlreadyEvaluating);
    queue.assert_nothing_pushed();

    let stale_started = now.minus(6.minutes()).timestamp();
    let stale = insert_fetched_pipeline(
        "https://example.com/jobs/stale-claim",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        Some(stale_started),
        None,
    )
    .await?;

    let allowed = dispatch_evaluation(&stale).await?;
    assert_eq!(allowed, EvalDispatch::Dispatched);
    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == stale.id);

    let reloaded = Pipeline::find_or_fail(stale.id).await?;
    assert!(reloaded.evaluation_started_at.is_some_and(|s| s > stale_started));

    let evaluated = insert_fetched_pipeline(
        "https://example.com/jobs/already-evaluated",
        PipelineStatus::Evaluated,
        Some(staged_payload(None)),
        None,
        Some(now.timestamp()),
    )
    .await?;

    let refused = dispatch_evaluation(&evaluated).await?;
    assert_eq!(refused, EvalDispatch::AlreadyEvaluated);
    queue.assert_pushed_times::<EvaluatePipeline>(1);

    Ok(())
}

#[laravel::test]
async fn evaluation_claim_past_deadline_fails_without_calling_source(_app: Application) -> laravel::Result<()> {
    let started = laravel::now().minus(6.minutes()).timestamp();
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/expired-claim",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("d".repeat(600)))),
        Some(started),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());

    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert_eq!(source.fetch_calls(), 0);
    assert_eq!(source.extract_calls(), 0);
    assert_eq!(source.score_calls(), 0);
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.evaluation_started_at.is_none());
    assert!(reloaded.evaluated_at.is_none());
    assert_eq!(reloaded.error.as_deref(), Some("Evaluation timed out after 5 minutes."));
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());
    Ok(())
}

#[laravel::test]
async fn evaluation_matches_claim_after_subsecond_round_trip(app: Application) -> laravel::Result<()> {
    let subsecond: Timestamp = "2026-12-20T10:00:00.123456789Z".parse().unwrap();
    app.travel_to(subsecond);

    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/subsecond-claim",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("d".repeat(600)))),
        None,
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());

    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert_eq!(source.score_calls(), 1);
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Evaluated);
    assert!(reloaded.evaluated_at.is_some());
    Ok(())
}

#[laravel::test]
async fn evaluation_deadline_cancels_running_attempt(_app: Application) -> laravel::Result<()> {
    let started = laravel::now().minus(298.seconds()).timestamp();
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/deadline-cancel",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("d".repeat(600)))),
        Some(started),
        None,
    )
    .await?;
    let source =
        FakeEvalSource::new(eval_job_extraction()).on_score(Box::pin(async { std::future::pending::<()>().await }));
    let before = std::time::Instant::now();

    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert!(before.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(source.score_calls(), 1);
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert!(reloaded.evaluation_started_at.is_none());
    assert_eq!(reloaded.error.as_deref(), Some("Evaluation timed out after 5 minutes."));
    Ok(())
}

#[laravel::test]
async fn missing_cv_profile_is_retryable_error_state(_app: Application) -> laravel::Result<()> {
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/no-cv",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("d".repeat(600)))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;

    for cv in Cv::query().get().await? {
        cv.delete().await?;
    }

    let source = FakeEvalSource::new(eval_job_extraction());
    execute_evaluate_pipeline(&pipeline, &source).await?;

    assert_eq!(source.fetch_calls(), 0);
    assert_eq!(source.score_calls(), 0);

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.evaluation_started_at.is_none());
    assert!(
        reloaded.error.as_deref().unwrap_or("").contains("base CV"),
        "got: {:?}",
        reloaded.error
    );
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn manual_scan_sets_evaluated_at(_app: Application) -> laravel::Result<()> {
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let source = FakeEvalSource::new(eval_job_extraction());

    scan_url(
        &source,
        &cv,
        "https://example.com/jobs/manual",
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    let pipeline = Pipeline::first_where(Pipeline::url.eq("https://example.com/jobs/manual"))
        .await?
        .unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Evaluated);
    assert!(pipeline.evaluated_at.is_some());

    Ok(())
}

#[laravel::test]
async fn forced_manual_rescore_failure_clears_evaluated_at(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let url = "https://example.com/jobs/manual-retry";

    let ok_source = FakeEvalSource::new(eval_job_extraction());
    scan_url(
        &ok_source,
        &cv,
        url,
        &ScanOptions {
            force: false,
            max_jobs: 20,
        },
    )
    .await?;

    let pipeline = Pipeline::first_where(Pipeline::url.eq(url)).await?.unwrap();
    assert_eq!(pipeline.status, PipelineStatus::Evaluated);
    assert!(pipeline.evaluated_at.is_some());
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());

    let failing = FakeEvalSource::new(eval_job_extraction());
    failing.fail_score("provider down");
    scan_url(
        &failing,
        &cv,
        url,
        &ScanOptions {
            force: true,
            max_jobs: 20,
        },
    )
    .await?;

    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.evaluated_at.is_none(), "stale evaluated_at must be cleared");
    assert!(
        reloaded.error.as_deref().unwrap_or("").contains("provider down"),
        "got: {:?}",
        reloaded.error
    );
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_none());

    let dispatched = dispatch_evaluation(&reloaded).await?;
    assert_eq!(dispatched, EvalDispatch::Dispatched);
    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == pipeline.id);

    Ok(())
}

#[laravel::test]
async fn batch_evaluate_dispatches_and_counts(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();

    let first = insert_fetched_pipeline(
        "https://example.com/jobs/batch-1",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        None,
        None,
    )
    .await?;
    let second = insert_fetched_pipeline(
        "https://example.com/jobs/batch-2",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        None,
        None,
    )
    .await?;
    let evaluating = insert_fetched_pipeline(
        "https://example.com/jobs/batch-3",
        PipelineStatus::Fetched,
        Some(staged_payload(None)),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;

    let counts = dispatch_evaluations(vec![first.clone(), second.clone(), evaluating]).await?;

    assert_eq!(counts.dispatched, 2);
    assert_eq!(counts.already_evaluating, 1);
    assert_eq!(counts.already_evaluated, 0);
    assert_eq!(counts.failed, 0);
    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == first.id);
    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == second.id);
    queue.assert_pushed_times::<EvaluatePipeline>(2);

    Ok(())
}

// --- Task 7: HTTP layer + dashboard visibility ---

async fn insert_http_source(user: &User, url: &str) -> laravel::Result<ScanSource> {
    create!(ScanSource {
        user_id: user.id,
        url: url,
    })
    .await
}

async fn insert_http_pipeline(
    source: Option<&ScanSource>,
    url: &str,
    status: PipelineStatus,
    fetched_at: Option<Timestamp>,
    started_at: Option<Timestamp>,
    evaluated_at: Option<Timestamp>,
    company: Option<&str>,
) -> laravel::Result<Pipeline> {
    let mut payload = staged_payload(None);
    payload.company = company.map(str::to_string);

    create!(Pipeline {
        url: url,
        original_url: url,
        source_url: source.map(|s| s.url.clone()),
        source_id: source.map(|s| s.id),
        status,
        payload: Some(serde_json::to_value(payload)?),
        error: None::<String>,
        fetched_at,
        evaluation_started_at: started_at,
        evaluated_at,
    })
    .await
}

#[laravel::test]
async fn adding_a_source_normalizes_and_dispatches_first_fetch(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();

    app.post("/admin/scheduled-scans")
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form([("url", "HTTP://Example.COM/Feed/?utm_source=x#frag")])
        .await
        .assert_redirect();

    let source = ScanSource::query().first_or_fail().await?;
    assert_eq!(source.user_id, user.id);
    assert_eq!(source.url, "https://example.com/Feed");
    assert!(source.enabled);
    assert_eq!(source.scan_interval_seconds, 300);
    assert!(source.fetching_since.is_some());
    assert!(source.fetch_claim_token.is_some());
    let remaining = source.next_fetch_at.expect("next fetch").as_second() - laravel::now().timestamp().as_second();
    assert!((299..=300).contains(&remaining), "remaining: {remaining}");
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id && job.force_favicon);

    Ok(())
}

#[laravel::test]
async fn adding_invalid_or_nonpublic_url_is_rejected(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();

    app.post("/admin/scheduled-scans")
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form([("url", "not a url")])
        .await
        .assert_redirect_back_with_errors(&["url"]);

    app.post("/admin/scheduled-scans")
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form([("url", "http://127.0.0.1/feed")])
        .await
        .assert_redirect_back_with_errors(&["url"]);

    assert_eq!(ScanSource::query().count().await?, 0);
    queue.assert_nothing_pushed();

    Ok(())
}

#[laravel::test]
async fn adding_duplicate_url_for_same_user_is_rejected(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    insert_http_source(&user, "https://example.com/feed").await?;
    let queue = queue::fake();

    app.post("/admin/scheduled-scans")
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form([("url", "https://example.com/feed?utm_source=x")])
        .await
        .assert_redirect_back_with_errors(&["url"]);

    assert_eq!(ScanSource::query().count().await?, 1);
    queue.assert_nothing_pushed();

    Ok(())
}

#[laravel::test]
async fn same_url_for_another_user_is_allowed(app: Application) -> laravel::Result<()> {
    let first = User::factory().create().await?;
    let second = User::factory().create().await?;
    insert_http_source(&first, "https://example.com/feed").await?;
    let queue = queue::fake();

    app.post("/admin/scheduled-scans")
        .acting_as(&second)
        .from("/admin/scheduled-scans")
        .form([("url", "https://example.com/feed")])
        .await
        .assert_redirect();

    assert_eq!(
        ScanSource::query()
            .filter(ScanSource::url.eq("https://example.com/feed"))
            .count()
            .await?,
        2
    );
    queue.assert_pushed::<FetchScanSource>();

    Ok(())
}

#[laravel::test]
async fn index_lists_only_own_sources_with_counts(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;
    let now = laravel::now();

    let first = insert_http_source(&user, "https://example.com/a").await?;
    insert_http_pipeline(
        Some(&first),
        "https://example.com/jobs/a1",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&first),
        "https://example.com/jobs/a2",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&first),
        "https://example.com/jobs/a-old",
        PipelineStatus::Fetched,
        Some(now.minus(3.hours()).timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&first),
        "https://example.com/jobs/a3",
        PipelineStatus::Evaluated,
        Some(now.timestamp()),
        None,
        Some(now.timestamp()),
        Some("Acme"),
    )
    .await?;
    let second = insert_http_source(&user, "https://example.com/b").await?;
    let foreign = insert_http_source(&other, "https://example.com/c").await?;
    for i in 0..5 {
        insert_http_pipeline(
            Some(&foreign),
            &format!("https://example.com/jobs/c{i}"),
            PipelineStatus::Fetched,
            Some(now.timestamp()),
            None,
            None,
            Some("Acme"),
        )
        .await?;
    }

    let response = app.get("/admin/scheduled-scans").acting_as(&user).await;
    let page = response.assert_ok().assert_inertia();

    assert_eq!(page.page().component.as_str(), "admin/ScheduledScans");
    page.has_count("sources", 2)
        .equals("sources.0.id", first.id)
        .equals("sources.0.fetched_count", 3)
        .equals("sources.0.fresh_count", 2)
        .equals("sources.1.id", second.id)
        .equals("sources.1.fetched_count", 0)
        .equals("sources.1.fresh_count", 0);

    Ok(())
}

#[laravel::test]
async fn matched_tags_are_computed_server_side_beyond_the_excerpt(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    create!(ScanSourceSettings {
        scan_source_id: source.id,
        start_folded: true,
        tags: Json(vec!["rust".to_string(), "remote".to_string()]),
    })
    .await?;

    let description = format!("{} then Rust at the end", "x ".repeat(200));
    let make_payload = || JobPayload {
        title: Some("Dev Role".into()),
        company: Some("Acme".into()),
        location: None,
        description: Some(description.clone()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };
    let now = laravel::now();
    let scheduled = create!(Pipeline {
        url: "https://example.com/jobs/deep",
        original_url: "https://example.com/jobs/deep",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Fetched,
        payload: Some(serde_json::to_value(make_payload())?),
        error: None::<String>,
        fetched_at: Some(now.timestamp()),
        evaluation_started_at: None::<Timestamp>,
        evaluated_at: None::<Timestamp>,
    })
    .await?;
    let manual = create!(Pipeline {
        url: "https://example.com/jobs/manual",
        original_url: "https://example.com/jobs/manual",
        source_url: None::<String>,
        source_id: None::<i64>,
        status: PipelineStatus::Fetched,
        payload: Some(serde_json::to_value(make_payload())?),
        error: None::<String>,
        fetched_at: Some(now.timestamp()),
        evaluation_started_at: None::<Timestamp>,
        evaluated_at: None::<Timestamp>,
    })
    .await?;

    let items = app
        .get(format!("/admin/scheduled-scans/{}/items?tab=new", source.id))
        .acting_as(&user)
        .await;
    items.assert_ok();
    assert_eq!(items.json()["data"][0]["matched_tags"], serde_json::json!(["rust"]));

    let detail = app
        .get(format!("/admin/pipelines/{}", scheduled.id))
        .acting_as(&user)
        .await;
    detail.assert_ok();
    assert_eq!(detail.json()["matched_tags"], serde_json::json!(["rust"]));

    let detail = app
        .get(format!("/admin/pipelines/{}", manual.id))
        .acting_as(&user)
        .await;
    detail.assert_ok();
    assert_eq!(detail.json()["matched_tags"], serde_json::json!([]));

    Ok(())
}

#[laravel::test]
async fn pipeline_detail_carries_metadata_and_display_fields(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let mut picked = mapping(
        SourceKind::Json,
        "/jobs",
        &[(MappingField::Title, "/title", None), (MappingField::Url, "/url", None)],
    );
    picked.metadata.insert(
        "cities".into(),
        FieldMapping {
            select: "/cities".into(),
            attr: None,
            many: false,
            index: 0,
            children: true,
            display: MetadataDisplay::Badges,
        },
    );
    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/listings.json",
        mapping: Some(Json(picked)),
    })
    .await?;

    let mut extra = serde_json::Map::new();
    extra.insert("cities".into(), serde_json::json!(["Washington, DC", "Boston"]));
    extra.insert("description_html".into(), serde_json::json!("<p>internal</p>"));
    let mapped = create!(Pipeline {
        url: "https://example.com/jobs/mapped",
        original_url: "https://example.com/jobs/mapped",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Fetched,
        payload: Some(serde_json::to_value(JobPayload {
            title: Some("Rust Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra,
        })?),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;

    let detail = app
        .get(format!("/admin/pipelines/{}", mapped.id))
        .acting_as(&user)
        .await;
    detail.assert_ok();
    let body = detail.json();
    assert_eq!(
        body["metadata"]["cities"],
        serde_json::json!(["Washington, DC", "Boston"])
    );
    assert!(body["metadata"].get("description_html").is_none());
    assert_eq!(body["metadata_fields"]["cities"]["display"], "badges");
    assert_eq!(body["evaluation_timeout_seconds"], serde_json::json!(300));

    let mut legacy_extra = serde_json::Map::new();
    legacy_extra.insert("skills".into(), serde_json::json!(["Rust", "React"]));
    legacy_extra.insert("description_html".into(), serde_json::json!("<p>internal</p>"));
    let manual = create!(Pipeline {
        url: "https://example.com/jobs/manual",
        original_url: "https://example.com/jobs/manual",
        source_url: None::<String>,
        source_id: None::<i64>,
        status: PipelineStatus::Fetched,
        payload: Some(serde_json::to_value(JobPayload {
            title: Some("Manual Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra: legacy_extra,
        })?),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;

    let detail = app
        .get(format!("/admin/pipelines/{}", manual.id))
        .acting_as(&user)
        .await;
    detail.assert_ok();
    let body = detail.json();
    assert_eq!(body["metadata"]["skills"], serde_json::json!(["Rust", "React"]));
    assert!(body["metadata"].get("description_html").is_none());
    assert!(body["metadata_fields"].is_null());

    Ok(())
}

#[laravel::test]
async fn items_tabs_separate_fetched_and_evaluated_desc_with_search(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let now = laravel::now();

    for i in 0..30 {
        let company = if i >= 25 { "SpecialCo" } else { "OtherCo" };
        insert_http_pipeline(
            Some(&source),
            &format!("https://example.com/jobs/{i}"),
            PipelineStatus::Fetched,
            Some(now.minus(i.minutes()).timestamp()),
            None,
            None,
            Some(company),
        )
        .await?;
    }
    for i in 0..2 {
        insert_http_pipeline(
            Some(&source),
            &format!("https://example.com/jobs/evaluated-{i}"),
            PipelineStatus::Evaluated,
            Some(now.timestamp()),
            None,
            Some(now.timestamp()),
            Some("SpecialCo"),
        )
        .await?;
    }

    let page1 = app
        .get(format!("/admin/scheduled-scans/{}/items?page=1", source.id))
        .acting_as(&user)
        .await;
    page1.assert_ok();
    let body = page1.json();
    assert_eq!(body["total"], 30);
    assert_eq!(body["page"], 1);
    assert_eq!(body["per_page"], 25);
    assert_eq!(body["last_page"], 2);
    assert_eq!(body["data"].as_array().unwrap().len(), 25);
    assert_eq!(body["data"][0]["url"], "https://example.com/jobs/0");
    assert_eq!(body["data"][0]["company"], "OtherCo");
    assert_eq!(body["data"][0]["status"], "fetched");
    assert!(body["data"][0]["evaluated_at"].is_null());
    let urls: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["url"].as_str().unwrap())
        .collect();
    assert!(!urls.iter().any(|url| url.contains("evaluated")));

    let page2 = app
        .get(format!("/admin/scheduled-scans/{}/items?page=2", source.id))
        .acting_as(&user)
        .await;
    page2.assert_ok();
    let body = page2.json();
    assert_eq!(body["total"], 30);
    assert_eq!(body["data"].as_array().unwrap().len(), 5);
    let page2_data = body["data"].as_array().unwrap();
    assert_eq!(page2_data.last().unwrap()["url"], "https://example.com/jobs/29");
    assert_eq!(page2_data.last().unwrap()["status"], "fetched");

    let evaluated_tab = app
        .get(format!(
            "/admin/scheduled-scans/{}/items?tab=evaluated&q=SpecialCo",
            source.id
        ))
        .acting_as(&user)
        .await;
    evaluated_tab.assert_ok();
    let body = evaluated_tab.json();
    assert_eq!(body["total"], 2);
    assert_eq!(body["last_page"], 1);
    assert_eq!(body["data"][0]["url"], "https://example.com/jobs/evaluated-1");
    assert_eq!(body["data"][0]["status"], "evaluated");
    assert!(body["data"][0]["evaluated_at"].is_string());
    assert_eq!(body["data"][1]["url"], "https://example.com/jobs/evaluated-0");

    let search = app
        .get(format!("/admin/scheduled-scans/{}/items?q=SpecialCo", source.id))
        .acting_as(&user)
        .await;
    search.assert_ok();
    let body = search.json();
    assert_eq!(body["total"], 5);
    assert_eq!(body["last_page"], 1);
    assert!(
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["company"] == "SpecialCo")
    );

    Ok(())
}

#[laravel::test]
async fn source_name_renames_trims_clears_and_validates(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let max_name = "n".repeat(80);

    app.get("/admin/scheduled-scans")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("sources.0.name", serde_json::Value::Null);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/name", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "name": "  Rust jobs  " }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["name"], "Rust jobs");

    app.patch(format!("/admin/scheduled-scans/{}/name", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "name": "n".repeat(81) }))
        .await
        .assert_status(422);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/name", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "name": max_name.clone() }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["name"], max_name);

    app.get("/admin/scheduled-scans")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("sources.0.name", max_name);

    for empty in [serde_json::json!("   "), serde_json::json!(null)] {
        let response = app
            .patch(format!("/admin/scheduled-scans/{}/name", source.id))
            .acting_as(&user)
            .json(serde_json::json!({ "name": empty }))
            .await;
        response.assert_ok();
        assert!(response.json()["name"].is_null());
    }

    Ok(())
}

#[laravel::test]
async fn source_name_survives_settings_reset_and_url_edit(app: Application) -> laravel::Result<()> {
    let _queue = queue::fake();
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;

    app.patch(format!("/admin/scheduled-scans/{}/name", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "name": "Rust jobs" }))
        .await
        .assert_ok();

    app.delete(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .await
        .assert_ok();

    let mut current = ScanSource::find_or_fail(source.id).await?;
    update_source_url(&user, &mut current, "https://example.com/other-feed").await?;

    app.get("/admin/scheduled-scans")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("sources.0.name", "Rust jobs");

    Ok(())
}

#[laravel::test]
async fn source_settings_patch_upserts_and_delete_resets(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.settings.start_folded", true);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": false, "pinned_at": null } }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["start_folded"], false);
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row created");
    assert!(!row.start_folded);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "pinned_at": null } }))
        .await;
    response.assert_ok();
    let rows = ScanSourceSettings::query()
        .filter(ScanSourceSettings::scan_source_id.eq(source.id))
        .get()
        .await?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].start_folded);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": [" Rust ", "rust", "SQL"], "pinned_at": null } }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["start_folded"], true);
    assert_eq!(response.json()["tags"], serde_json::json!(["Rust", "SQL"]));
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row");
    assert_eq!(row.tags.0, vec!["Rust".to_string(), "SQL".to_string()]);

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.settings.start_folded", true)
        .equals("sources.0.settings.tags", serde_json::json!(["Rust", "SQL"]));

    let pinned_at = "2026-12-11T10:00:00.000Z";
    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": ["Rust", "SQL"], "pinned_at": pinned_at } }))
        .await;
    response.assert_ok();
    assert!(
        response.json()["pinned_at"]
            .as_str()
            .is_some_and(|value| value.starts_with("2026-12-11T10:00:00"))
    );
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row");
    assert!(row.pinned_at.is_some());
    let pinned_before = row.pinned_at;

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": ["Rust"], "pinned_at": pinned_at } }))
        .await;
    response.assert_ok();
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row");
    assert_eq!(row.tags.0, vec!["Rust".to_string()]);
    assert_eq!(row.pinned_at, pinned_before);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": ["Rust"] } }))
        .await;
    response.assert_ok();
    assert!(
        response.json()["pinned_at"]
            .as_str()
            .is_some_and(|value| value.starts_with("2026-12-11T10:00:00"))
    );
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row");
    assert_eq!(row.pinned_at, pinned_before);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": ["Rust"], "pinned_at": null } }))
        .await;
    response.assert_ok();
    assert!(response.json()["pinned_at"].is_null());
    let row = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .expect("settings row");
    assert!(row.pinned_at.is_none());

    let response = app
        .delete(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .await;
    response.assert_ok();
    assert_eq!(response.json()["start_folded"], true);
    assert_eq!(response.json()["tags"], serde_json::json!([]));
    assert!(response.json()["pinned_at"].is_null());
    assert!(
        ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
            .await?
            .is_none()
    );

    let other = User::factory().create().await?;
    app.patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&other)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": false, "pinned_at": null } }))
        .await
        .assert_status(404);
    app.delete(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&other)
        .from("/admin/scheduled-scans")
        .await
        .assert_status(404);

    Ok(())
}

#[laravel::test]
async fn source_settings_scan_interval_persists_validates_and_resets(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/interval").await?;

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.settings.scan_interval_seconds", 300);

    let mut scheduled = ScanSource::find_or_fail(source.id).await?;
    let fetching_since = Some(laravel::now().timestamp());
    let next_fetch_at = Some(laravel::now().plus(5.minutes()).timestamp());
    update!(scheduled {
        fetching_since,
        next_fetch_at
    })
    .await?;

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({
            "settings": { "start_folded": true, "pinned_at": null, "scan_interval_seconds": 30 }
        }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["scan_interval_seconds"], 30);
    let updated = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(updated.scan_interval_seconds, 30);
    assert!(updated.next_fetch_at.is_none());
    assert_eq!(
        updated.fetching_since.map(|since| since.as_second()),
        fetching_since.map(|since| since.as_second())
    );

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({
            "settings": { "start_folded": true, "pinned_at": null, "scan_interval_seconds": 45 }
        }))
        .await;
    response.assert_status(422);

    let response = app
        .patch(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({
            "settings": { "start_folded": true, "pinned_at": null }
        }))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["scan_interval_seconds"], 30);

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.settings.scan_interval_seconds", 30);

    let mut scheduled = ScanSource::find_or_fail(source.id).await?;
    let fetching_since = Some(laravel::now().timestamp());
    let next_fetch_at = Some(laravel::now().plus(5.minutes()).timestamp());
    let fetch_claim_token = Some("reset-claim".to_string());
    update!(scheduled {
        fetching_since,
        next_fetch_at,
        fetch_claim_token: fetch_claim_token.clone()
    })
    .await?;

    let response = app
        .delete(format!("/admin/scheduled-scans/{}/settings", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .await;
    response.assert_ok();
    assert_eq!(response.json()["scan_interval_seconds"], 300);
    let reset = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reset.scan_interval_seconds, 300);
    assert!(reset.next_fetch_at.is_none());
    assert_eq!(
        reset.fetching_since.map(|since| since.as_second()),
        fetching_since.map(|since| since.as_second())
    );
    assert_eq!(reset.fetch_claim_token, fetch_claim_token);

    Ok(())
}

#[laravel::test]
async fn pinned_sources_sort_first_newest_first(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let first = insert_http_source(&user, "https://a.example.com/feed").await?;
    let second = insert_http_source(&user, "https://b.example.com/feed").await?;

    for (source, pinned_at) in [
        (&first, "2026-12-11T10:00:00.000Z"),
        (&second, "2026-12-11T11:00:00.000Z"),
    ] {
        app.patch(format!("/admin/scheduled-scans/{}/settings", source.id))
            .acting_as(&user)
            .from("/admin/scheduled-scans")
            .json(serde_json::json!({ "settings": { "start_folded": true, "tags": [], "pinned_at": pinned_at } }))
            .await
            .assert_ok();
    }

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.id", second.id)
        .equals("sources.1.id", first.id);

    app.patch(format!("/admin/scheduled-scans/{}/settings", second.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "settings": { "start_folded": true, "tags": [], "pinned_at": null } }))
        .await
        .assert_ok();

    let page = app.get("/admin/scheduled-scans").acting_as(&user).await;
    page.assert_ok()
        .assert_inertia()
        .equals("sources.0.id", first.id)
        .equals("sources.1.id", second.id);

    Ok(())
}

#[laravel::test]
async fn cross_user_source_routes_404(app: Application) -> laravel::Result<()> {
    let owner = User::factory().create().await?;
    let other = User::factory().create().await?;
    let source = insert_http_source(&owner, "https://example.com/feed").await?;

    app.get(format!("/admin/scheduled-scans/{}/items", source.id))
        .acting_as(&other)
        .await
        .assert_status(404);

    app.get(format!("/admin/scheduled-scans/{}/favicon", source.id))
        .acting_as(&other)
        .await
        .assert_status(404);

    app.patch(format!("/admin/scheduled-scans/{}/name", source.id))
        .acting_as(&other)
        .json(serde_json::json!({ "name": "Stolen" }))
        .await
        .assert_status(404);

    app.get("/admin/scheduled-scans")
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("sources.0.name", serde_json::Value::Null);

    Ok(())
}

#[laravel::test]
async fn delete_source_cascades_and_redirects(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let pipeline = insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/1",
        PipelineStatus::Evaluated,
        Some(laravel::now().timestamp()),
        None,
        Some(laravel::now().timestamp()),
        Some("Acme"),
    )
    .await?;
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 4.0,
        decision: Decision::Apply,
        archetype: "test",
        confidence: Confidence::High,
        summary: "test",
        evaluation: Json(fake_evaluation()),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;

    app.delete(format!("/admin/scheduled-scans/{}", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .await
        .assert_redirect();

    assert!(ScanSource::find(source.id).await?.is_none());
    assert!(Pipeline::find(pipeline.id).await?.is_none());
    assert!(Scan::find(scan.id).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn toggle_refresh_dispatch_expected_jobs(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/feed",
        kind: Some(SourceKind::Html),
        mapping: Some(Json(html_mapping())),
        body_hash: Some("abc123".to_string()),
    })
    .await?;
    let queue = queue::fake();

    app.patch(format!("/admin/scheduled-scans/{}", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .json(serde_json::json!({ "enabled": false }))
        .await
        .assert_status(303)
        .assert_redirect_to("/admin/scheduled-scans");
    assert!(!ScanSource::find_or_fail(source.id).await?.enabled);
    queue.assert_nothing_pushed();

    app.post(format!("/admin/scheduled-scans/{}/refresh", source.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .await
        .assert_redirect();
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id && job.force_favicon);

    queue.assert_pushed_times::<FetchScanSource>(1);

    Ok(())
}

#[laravel::test]
async fn batch_evaluate_counts_foreign_and_manual_pipelines_as_failed(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;
    let own_source = insert_http_source(&user, "https://example.com/own").await?;
    let foreign_source = insert_http_source(&other, "https://example.com/foreign").await?;
    let now = laravel::now();

    let dispatchable = insert_http_pipeline(
        Some(&own_source),
        "https://example.com/jobs/own",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    let foreign = insert_http_pipeline(
        Some(&foreign_source),
        "https://example.com/jobs/foreign",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    let manual = insert_http_pipeline(
        None,
        "https://example.com/jobs/manual",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    let evaluated = insert_http_pipeline(
        Some(&own_source),
        "https://example.com/jobs/evaluated",
        PipelineStatus::Evaluated,
        Some(now.timestamp()),
        None,
        Some(now.timestamp()),
        Some("Acme"),
    )
    .await?;
    let queue = queue::fake();

    let response = app
        .post("/admin/scheduled-scans/evaluate")
        .acting_as(&user)
        .json(serde_json::json!({
            "pipeline_ids": [dispatchable.id, foreign.id, manual.id, evaluated.id, dispatchable.id + 1_000_000],
        }))
        .await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body["dispatched"], 1);
    assert_eq!(body["already_evaluating"], 0);
    assert_eq!(body["already_evaluated"], 0);
    assert_eq!(body["failed"], 4);

    queue.assert_pushed_where::<EvaluatePipeline>(|job| job.pipeline_id == dispatchable.id);
    queue.assert_pushed_times::<EvaluatePipeline>(1);
    assert!(
        Pipeline::find_or_fail(dispatchable.id)
            .await?
            .evaluation_started_at
            .is_some()
    );
    assert!(
        Pipeline::find_or_fail(foreign.id)
            .await?
            .evaluation_started_at
            .is_none()
    );
    assert!(Pipeline::find_or_fail(manual.id).await?.evaluation_started_at.is_none());

    Ok(())
}

#[laravel::test]
async fn evaluate_all_dispatches_only_dispatchable_rows(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let now = laravel::now();

    for i in 0..2 {
        insert_http_pipeline(
            Some(&source),
            &format!("https://example.com/jobs/plain-{i}"),
            PipelineStatus::Fetched,
            Some(now.timestamp()),
            None,
            None,
            Some("Acme"),
        )
        .await?;
    }
    insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/evaluating",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        Some(now.timestamp()),
        None,
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/stale",
        PipelineStatus::Fetched,
        Some(now.timestamp()),
        Some(now.minus(16.minutes()).timestamp()),
        None,
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/evaluated",
        PipelineStatus::Evaluated,
        Some(now.timestamp()),
        None,
        Some(now.timestamp()),
        Some("Acme"),
    )
    .await?;
    insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/skipped",
        PipelineStatus::Skipped,
        Some(now.timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;
    let queue = queue::fake();

    let response = app
        .post(format!("/admin/scheduled-scans/{}/evaluate-all", source.id))
        .acting_as(&user)
        .await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body["dispatched"], 3);
    assert_eq!(body["already_evaluating"], 1);
    assert_eq!(body["already_evaluated"], 0);
    assert_eq!(body["failed"], 0);
    queue.assert_pushed_times::<EvaluatePipeline>(3);

    Ok(())
}

#[laravel::test]
async fn favicon_serves_generated_svg_with_day_cache_when_missing(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;

    let response = app
        .get(format!("/admin/scheduled-scans/{}/favicon", source.id))
        .acting_as(&user)
        .await;
    response.assert_ok();
    response.assert_header_contains("content-type", "image/svg+xml");
    response.assert_header_contains("cache-control", "max-age=86400");
    response.assert_header_missing("content-disposition");
    assert!(response.text().contains("<svg"), "got: {}", response.text());
    assert!(response.text().contains(">E<"), "got: {}", response.text());

    Ok(())
}

#[laravel::test]
async fn favicon_serves_stored_bytes_immutable_when_present(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let relative = format!("storage/app/favicons/task7-test-{unique}.png");
    let full_path = laravel::config().app.base_path.join(&relative);
    std::fs::create_dir_all(full_path.parent().unwrap())?;
    std::fs::write(&full_path, b"fake-png-bytes")?;

    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/feed",
        favicon_path: Some(relative.clone()),
        favicon_type: Some("image/png".to_string()),
    })
    .await?;

    let response = app
        .get(format!("/admin/scheduled-scans/{}/favicon", source.id))
        .acting_as(&user)
        .await;
    let _ = std::fs::remove_file(&full_path);

    response.assert_ok();
    response.assert_header("content-type", "image/png");
    response.assert_header_contains("cache-control", "max-age=31536000");
    response.assert_header_contains("cache-control", "immutable");
    response.assert_header_missing("content-disposition");
    assert_eq!(response.text(), "fake-png-bytes");

    Ok(())
}

#[laravel::test]
async fn scan_map_excludes_staged_rows_but_includes_evaluated(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let day_from: Timestamp = "2026-12-06T00:00:00Z".parse().unwrap();
    let day_to: Timestamp = "2026-12-07T00:00:00Z".parse().unwrap();
    let fetched_at: Timestamp = "2026-12-05T10:00:00Z".parse().unwrap();
    let evaluated_at: Timestamp = "2026-12-06T09:00:00Z".parse().unwrap();

    let staged = create!(Pipeline {
        url: "https://example.com/jobs/staged",
        original_url: "https://example.com/jobs/staged",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: Some(day_from),
        updated_at: day_from,
    })
    .await?;
    let evaluated = create!(Pipeline {
        url: "https://example.com/jobs/evaluated",
        original_url: "https://example.com/jobs/evaluated",
        source_url: Some(source.url.clone()),
        source_id: Some(source.id),
        status: PipelineStatus::Evaluated,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: Some(fetched_at),
        evaluated_at: Some(evaluated_at),
        updated_at: evaluated_at,
    })
    .await?;

    let entries = app::services::scan_map::load(day_from, day_to).await?;

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pipeline_id, evaluated.id);
    assert_ne!(entries[0].pipeline_id, staged.id);
    assert_eq!(entries[0].evaluated_at, Some(evaluated_at));
    assert_eq!(entries[0].display_at, evaluated_at);

    Ok(())
}

// --- Metadata capture, mapping versioning, and card enrichment ---

#[laravel::test]
async fn gather_stores_metadata_and_description_in_payload(_app: Application) -> laravel::Result<()> {
    let mut learned = mapping(
        SourceKind::Json,
        "/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::Url, "/url", None),
            (MappingField::Description, "/body", None),
            (MappingField::Salary, "/price", None),
        ],
    );
    learned.metadata.insert(
        "skills".into(),
        FieldMapping {
            select: "/skills".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    learned.metadata.insert(
        "client_location".into(),
        FieldMapping {
            select: "/client/location".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let body = r#"{"jobs":[{"title":"Rust Dev","url":"https://example.com/jobs/1","body":"Build APIs.","price":"$90k","skills":["Rust","Tokio"],"client":{"location":"Berlin"}}]}"#;
    let source = insert_source(
        "https://example.com/feed.json",
        Some(SourceKind::Json),
        Some(learned),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "application/json"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    let pipelines = source_pipelines(source.id).await?;
    assert_eq!(pipelines.len(), 1);
    let payload: JobPayload = serde_json::from_value(pipelines[0].payload.clone().unwrap())?;
    assert_eq!(payload.description.as_deref(), Some("Build APIs."));
    assert_eq!(payload.salary.as_deref(), Some("$90k"));
    assert_eq!(payload.extra["skills"], serde_json::json!(["Rust", "Tokio"]));
    assert_eq!(payload.extra["client_location"], serde_json::json!(["Berlin"]));

    Ok(())
}

#[laravel::test]
async fn items_page_exposes_description_salary_and_capped_metadata(_app: Application) -> laravel::Result<()> {
    let source = insert_source("https://example.com/listings", Some(SourceKind::Html), None, None).await?;
    let mut extra = serde_json::Map::new();
    for i in 0..13 {
        extra.insert(format!("key{i}"), serde_json::Value::String("x".repeat(250)));
    }
    extra.insert("count".into(), serde_json::json!(42));
    let payload = JobPayload {
        title: Some("Rust Dev".into()),
        company: Some("Acme".into()),
        location: None,
        description: Some("d".repeat(500)),
        employment_type: None,
        salary: Some("$90k".into()),
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra,
    };
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/meta",
        PipelineStatus::Fetched,
        Some(payload),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(source.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&source, 1, "", "new").await?;

    assert_eq!(page.evaluation_timeout_seconds, 300);
    assert_eq!(page.data.len(), 1);
    let card = &page.data[0];
    assert_eq!(card.description.as_ref().map(|d| d.chars().count()), Some(300));
    assert_eq!(card.salary.as_deref(), Some("$90k"));
    assert_eq!(card.metadata.len(), 12);
    assert!(
        card.metadata
            .values()
            .all(|v| v.iter().map(|text| text.chars().count()).sum::<usize>() == 200)
    );
    assert!(card.metadata_truncated);
    assert!(!card.metadata.contains_key("count"));

    Ok(())
}

#[laravel::test]
async fn items_page_exposes_evaluated_score(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let source = insert_http_source(&user, "https://example.com/feed").await?;
    let evaluated = insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/evaluated",
        PipelineStatus::Evaluated,
        Some(laravel::now().timestamp()),
        None,
        Some(laravel::now().timestamp()),
        Some("Acme"),
    )
    .await?;
    create!(Scan {
        pipeline_id: evaluated.id,
        cv_id: cv.id,
        score: 4.2,
        decision: Decision::Apply,
        archetype: "test",
        confidence: Confidence::High,
        summary: "test",
        evaluation: Json(fake_evaluation()),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;
    let fetched = insert_http_pipeline(
        Some(&source),
        "https://example.com/jobs/fetched",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
        None,
        Some("Acme"),
    )
    .await?;

    let evaluated_page = app::support::scan_sources::items_page(&source, 1, "", "evaluated").await?;
    assert_eq!(evaluated_page.data.len(), 1);
    assert_eq!(evaluated_page.data[0].id, evaluated.id);
    assert_eq!(evaluated_page.data[0].score, Some(4.2));

    let new_page = app::support::scan_sources::items_page(&source, 1, "", "new").await?;
    assert_eq!(new_page.data.len(), 1);
    assert_eq!(new_page.data[0].id, fetched.id);
    assert_eq!(new_page.data[0].score, None);

    Ok(())
}

#[laravel::test]
async fn items_page_filters_metadata_by_configured_keys_before_limits(_app: Application) -> laravel::Result<()> {
    let mut picked = mapping(
        SourceKind::Json,
        "/jobs",
        &[(MappingField::Title, "/title", None), (MappingField::Url, "/url", None)],
    );
    picked.metadata.insert(
        "z_city".into(),
        FieldMapping {
            select: "/city".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    picked.metadata.insert(
        "description_html".into(),
        FieldMapping {
            select: "/description_html".into(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );
    let source = insert_source(
        "https://example.com/configured.json",
        Some(SourceKind::Json),
        Some(picked),
        None,
    )
    .await?;
    let mut extra = serde_json::Map::new();
    for i in 0..13 {
        extra.insert(format!("a_key{i:02}"), serde_json::Value::String("unrelated".into()));
    }
    extra.insert("z_city".into(), serde_json::Value::String("Washington, DC".into()));
    extra.insert(
        "description_html".into(),
        serde_json::Value::String("<p>internal</p>".into()),
    );
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/configured",
        PipelineStatus::Fetched,
        Some(JobPayload {
            title: Some("Rust Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra,
        }),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(source.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&source, 1, "", "new").await?;

    let card = &page.data[0];
    assert_eq!(card.metadata["z_city"], ["Washington, DC"]);
    assert_eq!(card.metadata.len(), 1);
    assert!(!card.metadata_truncated);
    assert!(!card.metadata.contains_key("description_html"));
    assert!(!card.metadata.contains_key("a_key00"));

    Ok(())
}

#[laravel::test]
async fn items_page_distinguishes_unmapped_fallback_from_empty_mapping(_app: Application) -> laravel::Result<()> {
    let unmapped = insert_source("https://example.com/unmapped.json", Some(SourceKind::Json), None, None).await?;
    let mut extra = serde_json::Map::new();
    extra.insert("skills".into(), serde_json::Value::String("Rust".into()));
    extra.insert("tags".into(), serde_json::json!(["Tokio", "Axum"]));
    extra.insert(
        "description_html".into(),
        serde_json::Value::String("<p>internal</p>".into()),
    );
    let payload = JobPayload {
        title: Some("Rust Dev".into()),
        company: None,
        location: None,
        description: None,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: extra.clone(),
    };
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/unmapped",
        PipelineStatus::Fetched,
        Some(payload),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(unmapped.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&unmapped, 1, "", "new").await?;
    let card = &page.data[0];
    assert_eq!(card.metadata["skills"], ["Rust"]);
    assert_eq!(card.metadata["tags"], ["Tokio", "Axum"]);
    assert!(!card.metadata.contains_key("description_html"));
    assert!(!card.metadata_truncated);

    let mapped = insert_source(
        "https://example.com/empty.json",
        Some(SourceKind::Json),
        Some(mapping(SourceKind::Json, "/jobs", &[])),
        None,
    )
    .await?;
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/empty",
        PipelineStatus::Fetched,
        Some(JobPayload {
            title: Some("Rust Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra,
        }),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(mapped.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&mapped, 1, "", "new").await?;
    let card = &page.data[0];
    assert!(card.metadata.is_empty());
    assert!(!card.metadata_truncated);

    Ok(())
}

#[laravel::test]
async fn items_page_caps_configured_metadata_and_clips_unicode(_app: Application) -> laravel::Result<()> {
    let mut picked = mapping(
        SourceKind::Json,
        "/jobs",
        &[(MappingField::Title, "/title", None), (MappingField::Url, "/url", None)],
    );
    for i in 0..13 {
        picked.metadata.insert(
            format!("k{i:02}"),
            FieldMapping {
                select: format!("/k{i:02}"),
                attr: None,
                many: false,
                index: 0,
                children: false,
                display: MetadataDisplay::Comma,
            },
        );
    }
    let source = insert_source(
        "https://example.com/capped.json",
        Some(SourceKind::Json),
        Some(picked),
        None,
    )
    .await?;
    let mut extra = serde_json::Map::new();
    extra.insert("k00".into(), serde_json::Value::String("東京".repeat(150)));
    extra.insert("k01".into(), serde_json::json!(["é".repeat(150), "é".repeat(100)]));
    for i in 2..13 {
        extra.insert(format!("k{i:02}"), serde_json::Value::String("value".into()));
    }
    extra.insert(
        "description_html".into(),
        serde_json::Value::String("<p>internal</p>".into()),
    );
    extra.insert("unrelated".into(), serde_json::Value::String("ignored".into()));
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/capped",
        PipelineStatus::Fetched,
        Some(JobPayload {
            title: Some("Rust Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra,
        }),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(source.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&source, 1, "", "new").await?;

    let card = &page.data[0];
    assert_eq!(card.metadata.len(), 12);
    assert!(card.metadata_truncated);
    assert!(!card.metadata.contains_key("description_html"));
    assert!(!card.metadata.contains_key("unrelated"));
    assert_eq!(card.metadata["k00"][0].chars().count(), 200);
    assert_eq!(card.metadata["k00"][0], "東京".repeat(100));
    assert_eq!(card.metadata["k01"], vec!["é".repeat(150), "é".repeat(50)]);
    assert_eq!(
        card.metadata["k01"]
            .iter()
            .map(|value| value.chars().count())
            .sum::<usize>(),
        200
    );
    assert!(!card.metadata.contains_key("k12"));

    Ok(())
}

#[laravel::test]
async fn items_page_marks_clipped_values_truncated_without_omitting_keys(_app: Application) -> laravel::Result<()> {
    let mut picked = mapping(
        SourceKind::Json,
        "/jobs",
        &[(MappingField::Title, "/title", None), (MappingField::Url, "/url", None)],
    );
    picked.metadata.insert(
        "cities".into(),
        FieldMapping {
            select: "/cities".into(),
            attr: None,
            many: true,
            index: 0,
            children: false,
            display: MetadataDisplay::Badges,
        },
    );
    let source = insert_source(
        "https://example.com/clipped.json",
        Some(SourceKind::Json),
        Some(picked),
        None,
    )
    .await?;
    let mut extra = serde_json::Map::new();
    extra.insert("cities".into(), serde_json::json!(["Washington, DC", "x".repeat(300)]));
    let mut pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/clipped",
        PipelineStatus::Fetched,
        Some(JobPayload {
            title: Some("Rust Dev".into()),
            company: None,
            location: None,
            description: None,
            employment_type: None,
            salary: None,
            posted_at: None,
            apply_url: None,
            page_type: PageType::Job,
            raw_text: String::new(),
            extra,
        }),
        None,
        None,
    )
    .await?;
    update!(pipeline {
        source_id: Some(source.id)
    })
    .await?;

    let page = app::support::scan_sources::items_page(&source, 1, "", "new").await?;

    let card = &page.data[0];
    assert_eq!(card.metadata.len(), 1);
    assert!(card.metadata_truncated);
    assert_eq!(card.metadata["cities"][0], "Washington, DC");
    assert_eq!(
        card.metadata["cities"][1].chars().count(),
        200 - "Washington, DC".chars().count()
    );
    assert_eq!(card.metadata["cities"].len(), 2);

    Ok(())
}

// --- Edit source URL ---

#[laravel::test]
async fn editing_source_url_resets_learning_deletes_staged_and_dispatches(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let mut source = insert_source(
        "https://example.com/old",
        Some(SourceKind::Html),
        Some(html_mapping()),
        Some(body_hash("old body")),
    )
    .await?;
    let now = laravel::now().timestamp();
    insert_pipeline_for(
        &source,
        "https://example.com/jobs/staged",
        PipelineStatus::Fetched,
        Some(now),
        None,
    )
    .await?;
    insert_pipeline_for(
        &source,
        "https://example.com/jobs/done",
        PipelineStatus::Evaluated,
        Some(now),
        None,
    )
    .await?;
    let user = User::find_or_fail(source.user_id).await?;

    update_source_url(&user, &mut source, "https://example.com/new-feed").await?;

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.url, "https://example.com/new-feed");
    assert!(reloaded.mapping.is_none());
    assert!(reloaded.body_hash.is_none());
    assert!(reloaded.kind.is_none());
    assert!(!reloaded.needs_browser);

    let remaining = source_pipelines(source.id).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].status, PipelineStatus::Evaluated);

    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id && job.force_favicon);

    Ok(())
}

#[laravel::test]
async fn editing_source_to_same_url_keeps_staged_rows_and_mapping(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let mut source = insert_source(
        "https://example.com/feed",
        Some(SourceKind::Json),
        Some(json_mapping()),
        Some(body_hash("body")),
    )
    .await?;
    insert_pipeline_for(
        &source,
        "https://example.com/jobs/staged",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let user = User::find_or_fail(source.user_id).await?;

    update_source_url(&user, &mut source, "https://example.com/feed?utm_source=x").await?;

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.url, "https://example.com/feed");
    assert!(reloaded.mapping.is_some());
    assert_eq!(reloaded.kind, Some(SourceKind::Json));
    assert!(reloaded.body_hash.is_none());
    assert_eq!(source_pipelines(source.id).await?.len(), 1);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id);

    Ok(())
}

#[laravel::test]
async fn editing_source_url_query_only_keeps_mapping_and_staged_rows(_app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let mut source = insert_source(
        "https://example.com/feed?per_page=10",
        Some(SourceKind::Html),
        Some(html_mapping()),
        Some(body_hash("body")),
    )
    .await?;
    update!(source { needs_browser: true }).await?;
    insert_pipeline_for(
        &source,
        "https://example.com/jobs/staged",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let user = User::find_or_fail(source.user_id).await?;

    update_source_url(&user, &mut source, "https://example.com/feed?per_page=50").await?;

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert_eq!(reloaded.url, "https://example.com/feed?per_page=50");
    assert!(reloaded.mapping.is_some());
    assert_eq!(reloaded.kind, Some(SourceKind::Html));
    assert!(reloaded.needs_browser);
    assert!(reloaded.body_hash.is_none());
    assert_eq!(source_pipelines(source.id).await?.len(), 1);
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id);

    Ok(())
}

#[laravel::test]
async fn patching_source_url_validates_and_rejects_duplicates(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let source = insert_source("https://example.com/feed", None, None, None).await?;
    let other = insert_source("https://example.com/other", None, None, None).await?;
    let user = User::find_or_fail(source.user_id).await?;
    // Point `other` at the same user so the duplicate check applies.
    let mut other = other;
    update!(other { user_id: user.id }).await?;

    app.patch(format!("/admin/scheduled-scans/{}", other.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form(vec![("url", "https://example.com/feed")])
        .await
        .assert_redirect_back_with_errors(&["url"]);

    app.patch(format!("/admin/scheduled-scans/{}", other.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form(vec![("url", "http://127.0.0.1/feed")])
        .await
        .assert_redirect_back_with_errors(&["url"]);

    app.patch(format!("/admin/scheduled-scans/{}", other.id))
        .acting_as(&user)
        .from("/admin/scheduled-scans")
        .form(vec![("url", "https://example.com/edited")])
        .await
        .assert_redirect();

    let reloaded = ScanSource::find_or_fail(other.id).await?;
    assert_eq!(reloaded.url, "https://example.com/edited");
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == other.id && job.force_favicon);

    Ok(())
}

#[laravel::test]
async fn saving_picked_mapping_promotes_metadata_fields_and_dispatches(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/feed.json",
        body_hash: Some("oldhash".to_string()),
    })
    .await?;

    let mapping = serde_json::json!({
        "kind": "json",
        "list": "/jobs",
        "fields": {
            "title": { "select": "/title" },
            "url": { "select": "/url" }
        },
        "metadata": {
            "description": { "select": "/body" },
            "salary": { "select": "/price" },
            "skills": { "select": "/skills", "many": true }
        },
        "version": 3
    });
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": mapping }))
        .await
        .assert_ok();

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    let stored = reloaded.mapping.as_ref().expect("mapping stored").0.clone();
    assert_eq!(stored.version, PICKED_MAPPING_VERSION);
    assert_eq!(stored.fields[&MappingField::Description].select, "/body");
    assert_eq!(stored.fields[&MappingField::Salary].select, "/price");
    assert!(stored.metadata.contains_key("skills"));
    assert!(!stored.metadata.contains_key("description"));
    assert!(reloaded.body_hash.is_none());
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id && !job.force_favicon);

    let without_url = serde_json::json!({
        "kind": "json",
        "list": "/jobs",
        "fields": { "title": { "select": "/title" } },
        "metadata": {},
        "version": 3
    });
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": without_url }))
        .await
        .assert_status(422);

    Ok(())
}

#[laravel::test]
async fn stored_mapping_with_dead_description_selector_is_regrounded_on_replay(
    _app: Application,
) -> laravel::Result<()> {
    let mut stored = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (MappingField::Description, ".job-tile-description", None),
        ],
    );
    stored.version = CURRENT_MAPPING_VERSION;
    let body = format!(
        "<html><body>{}{}{}</body></html>",
        clamp_card(1),
        clamp_card(2),
        clamp_card(3)
    );
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(stored),
        Some(body_hash("previous body")),
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 3);

    let payload: JobPayload = serde_json::from_value(source_pipelines(source.id).await?[0].payload.clone().unwrap())?;
    assert!(
        payload
            .description
            .as_deref()
            .is_some_and(|d| d.contains("senior developer")),
        "description missing after regrounding: {payload:?}"
    );

    let reloaded = ScanSource::find_or_fail(source.id).await?;
    let stored = reloaded.mapping.as_ref().expect("mapping stored").0.clone();
    assert_eq!(
        stored.fields[&MappingField::Description].select,
        "div.air3-line-clamp-wrapper.clamp.mb-3"
    );

    Ok(())
}

// --- Picker sessions and AI-free gathering ---

#[test]
fn picker_snapshot_strips_scripts_rewrites_urls_and_injects_picker() {
    let raw = r#"<html><head><title>Jobs</title><script>evil()</script></head><body><a href="/jobs/1" onclick="evil()">One</a><img src="img/logo.png"><form action="/search"></form></body></html>"#;
    let base = Url::parse("https://example.com/listings").unwrap();

    let snapshot = app::services::job_scan::mapping::picker_html_snapshot(raw, &base);

    assert!(
        !snapshot.contains("evil()"),
        "page script or handler leaked: {snapshot}"
    );
    assert!(!snapshot.contains("<script>evil"), "page script leaked: {snapshot}");
    assert!(
        snapshot.contains("https://example.com/jobs/1"),
        "href not absolutized: {snapshot}"
    );
    assert!(
        snapshot.contains("https://example.com/img/logo.png"),
        "src not absolutized: {snapshot}"
    );
    assert!(
        snapshot.contains("scheduled-picker:pick"),
        "picker script missing: {snapshot}"
    );
}

#[test]
fn picker_snapshot_handles_deeply_nested_html() {
    let depth = 5_000;
    let html = format!(
        "<html><body>{}<span>deep job</span>{}</body></html>",
        "<div>".repeat(depth),
        "</div>".repeat(depth)
    );
    let base = Url::parse("https://example.com/listings").unwrap();

    let snapshot = app::services::job_scan::mapping::picker_html_snapshot(&html, &base);

    assert!(snapshot.contains("deep job"));
    assert!(snapshot.contains("scheduled-picker:pick"));
}

#[laravel::test]
async fn source_without_mapping_is_idle_and_asks_for_picked_fields(_app: Application) -> laravel::Result<()> {
    let body = html_body(1..=2);
    let source = insert_source("https://example.com/listings", None, None, None).await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);
    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert!(
        reloaded
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("Pick fields")),
        "unexpected error: {:?}",
        reloaded.last_error
    );
    assert!(source_pipelines(source.id).await?.is_empty());

    Ok(())
}

#[laravel::test]
async fn picker_session_serves_html_snapshot_and_json_data(_app: Application) -> laravel::Result<()> {
    // Support-level test: `client::fake` is scoped to this application, while
    // the HTTP test client dispatches in a separate scope (repo precedent in
    // job_scan tests is direct calls for faked transports).
    let html_body = format!(
        "<html><body><main>{}</main></body></html>",
        "<article class=\"job-card\"><h2><a href=\"/jobs/1\">Rust Dev</a></h2></article>".repeat(3)
            + &"Rust and queues. ".repeat(30)
    );
    let _http = client::fake()
        .with(
            "example.com/listings",
            client::response()
                .header("content-type", "text/html; charset=utf-8")
                .body(html_body),
        )
        .with(
            "example.com/feed.json",
            client::response()
                .header("content-type", "application/json")
                .body(r#"{"jobs":[{"title":"Rust Dev","url":"https://example.com/jobs/1"}]}"#),
        );

    let scan_config = ScanConfig {
        fetcher: "http".into(),
        window: "minimized".into(),
        profile_dir: "storage/browser-profile".into(),
        executable: None,
        ws_url: None,
        debug_port: 7002,
        timeout_seconds: 30,
        settle_ms: 1200,
        no_sandbox: false,
        user_agent: None,
    };
    let fetcher = LiveSourceFetcher::new(&scan_config, &laravel::config().app.base_path, None).unwrap();

    let session = app::support::picker::create_session_with("https://example.com/listings", &fetcher)
        .await
        .unwrap();
    assert_eq!(session.kind, SourceKind::Html);

    let page = app::support::picker::load_session_page(&session.id).unwrap();
    assert!(
        page.contains("scheduled-picker:pick"),
        "picker script missing from page"
    );
    assert!(
        page.contains("https://example.com/jobs/1"),
        "link not absolutized: {page}"
    );

    let mapping = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    let preview = app::support::picker::preview_mapping(&session.id, &mapping).unwrap();
    assert_eq!(preview.count, 3);
    assert_eq!(preview.items[0].title.as_deref(), Some("Rust Dev"));

    let json_session = app::support::picker::create_session_with("https://example.com/feed.json", &fetcher)
        .await
        .unwrap();
    assert_eq!(json_session.kind, SourceKind::Json);

    let data = app::support::picker::load_session_data(&json_session.id).unwrap();
    assert_eq!(data.kind, SourceKind::Json);
    assert!(data.body.contains("\"jobs\""));

    Ok(())
}

#[laravel::test]
async fn browser_mode_unknown_kind_probes_http_for_json_instead_of_chrome(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with(
        "example.com/feed.json",
        client::response()
            .header("content-type", "application/json")
            .body(r#"{"jobs":[{"title":"Rust Dev"}]}"#),
    );
    let scan_config = ScanConfig {
        fetcher: "browser".into(),
        window: "minimized".into(),
        profile_dir: "storage/browser-profile".into(),
        executable: None,
        ws_url: None,
        debug_port: 7002,
        timeout_seconds: 30,
        settle_ms: 1200,
        no_sandbox: false,
        user_agent: None,
    };
    let fetcher = LiveSourceFetcher::new(&scan_config, &laravel::config().app.base_path, None).unwrap();

    let fetched = fetcher
        .fetch_source(&Url::parse("https://example.com/feed.json").unwrap(), false)
        .await?;

    assert!(!fetched.used_browser);
    assert!(fetched.body.contains("Rust Dev"));
    http.assert_sent_count(1);

    Ok(())
}

#[laravel::test]
async fn json_embedded_html_description_is_split_into_text_and_sanitized_html(
    _app: Application,
) -> laravel::Result<()> {
    let body = r#"{"jobs":[{"title":"Rust Dev","url":"https://example.com/jobs/1","body":"<p>Hello <strong>world</strong></p><script>evil()</script>"}]}"#;
    let source = insert_source(
        "https://example.com/feed.json",
        Some(SourceKind::Json),
        Some(json_mapping()),
        None,
    )
    .await?;
    // json_mapping reads /description; point a copy at /body instead.
    let mut seeded = mapping(
        SourceKind::Json,
        "/jobs",
        &[
            (MappingField::Title, "/title", None),
            (MappingField::Url, "/url", None),
            (MappingField::Description, "/body", None),
        ],
    );
    seeded.version = CURRENT_MAPPING_VERSION;
    let mut source = source;
    update!(source {
        mapping: Some(Json(seeded))
    })
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "application/json"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    let payload: JobPayload = serde_json::from_value(source_pipelines(source.id).await?[0].payload.clone().unwrap())?;
    assert_eq!(payload.description.as_deref(), Some("Hello world"));
    let html = payload.extra["description_html"].as_str().unwrap_or_default();
    assert!(
        html.contains("<strong>world</strong>"),
        "sanitized html missing: {html}"
    );
    assert!(!html.contains("evil"), "script leaked into stored html: {html}");

    Ok(())
}

async fn refresh_source() -> laravel::Result<ScanSource> {
    let mapping = serde_json::from_value(serde_json::json!({
        "kind": "html", "list": "article", "version": 3,
        "fields": {"url":{"select":"a","attr":"href"}, "description":{"select":"p"}},
        "metadata": {"cities":{"select":"i","many":true}, "expired":{"select":"b"}}
    }))?;
    insert_source(base_url().as_str(), Some(SourceKind::Html), Some(mapping), None).await
}

#[laravel::test]
async fn legacy_mapping_reserved_metadata_keys_do_not_corrupt_new_payload(_app: Application) -> laravel::Result<()> {
    let legacy: SourceMapping = serde_json::from_value(serde_json::json!({
        "kind": "html",
        "list": "article",
        "version": 2,
        "fields": {
            "title": {"select": "h2 a"},
            "url": {"select": "h2 a", "attr": "href"},
            "description": {"select": "p"}
        },
        "metadata": {
            "cities": {"select": "i", "many": true},
            "raw_text": {"select": "b"},
            "page_type": {"select": "em"},
            "description_html": {"select": "u"},
            "title": {"select": "h3"}
        }
    }))?;
    let body = "<article><h2><a href='/1'>Dev</a></h2><p>Real <strong>desc</strong></p>\
        <h3>Hijack</h3><i>Paris</i><b>injected raw</b><em>not_job</em><u>injected html</u></article>";
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(legacy),
        None,
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 1);
    let row = source_pipelines(source.id).await?.pop().unwrap();
    let payload: JobPayload = serde_json::from_value(row.payload.clone().unwrap())?;
    assert_eq!(payload.title.as_deref(), Some("Dev"));
    assert_eq!(payload.description.as_deref(), Some("Real desc"));
    assert_eq!(payload.page_type, PageType::Job);
    assert_eq!(payload.raw_text, "Real desc");
    assert_eq!(payload.extra["cities"], serde_json::json!(["Paris"]));
    let html = payload.extra["description_html"].as_str().unwrap_or_default();
    assert!(
        html.contains("<strong>desc</strong>"),
        "description_html was not captured: {html}"
    );
    assert!(
        !html.contains("injected"),
        "legacy mapping overwrote description_html: {html}"
    );
    assert!(!payload.extra.contains_key("title"));
    Ok(())
}

#[laravel::test]
async fn refresh_ignores_legacy_reserved_metadata_keys(_app: Application) -> laravel::Result<()> {
    let legacy: SourceMapping = serde_json::from_value(serde_json::json!({
        "kind": "html",
        "list": "article",
        "version": 2,
        "fields": {
            "title": {"select": "h2 a"},
            "url": {"select": "h2 a", "attr": "href"},
            "description": {"select": "p"}
        },
        "metadata": {
            "cities": {"select": "i", "many": true},
            "raw_text": {"select": ".missing"},
            "page_type": {"select": "em"},
            "description_html": {"select": "u"},
            "title": {"select": "h3"}
        }
    }))?;
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(legacy),
        Some(body_hash("old body")),
    )
    .await?;
    let mut existing = insert_pipeline_for(
        &source,
        "https://example.com/1",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let mut extra = serde_json::Map::new();
    extra.insert("description_html".into(), "<p>Original</p>".into());
    extra.insert("cities".into(), serde_json::json!(["Paris"]));
    extra.insert("unrelated".into(), serde_json::json!({"keep": true}));
    let staged = JobPayload {
        title: Some("Dev".into()),
        company: None,
        location: None,
        description: Some("Old desc".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: "original raw".into(),
        extra,
    };
    update!(existing {
        payload: Some(serde_json::to_value(&staged)?)
    })
    .await?;
    let body = "<article><h2><a href='/1'>Dev</a></h2><i>Boston</i><p>New desc</p>\
        <h3>Hijack</h3><b>injected raw</b><em>not_job</em><u>injected html</u></article>";
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);
    let after = Pipeline::find_or_fail(existing.id).await?.payload.unwrap();
    let payload: JobPayload = serde_json::from_value(after)?;
    assert_eq!(payload.title.as_deref(), Some("Dev"));
    assert_eq!(payload.page_type, PageType::Job);
    assert_eq!(payload.raw_text, "original raw");
    assert_eq!(payload.extra["description_html"], "<p>Original</p>");
    assert_eq!(payload.extra["cities"], serde_json::json!(["Boston"]));
    assert_eq!(payload.extra["unrelated"], serde_json::json!({"keep": true}));
    Ok(())
}

#[laravel::test]
async fn evaluation_ignores_reserved_metadata_from_extraction(_app: Application) -> laravel::Result<()> {
    let mut staged = staged_payload(Some("short".into()));
    staged.extra.insert("skills".into(), serde_json::json!(["Rust"]));
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/eval-reserved",
        PipelineStatus::Fetched,
        Some(staged),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let mut extraction = eval_job_extraction();
    extraction.jobs[0].metadata = [
        ("skills".into(), "AI".into()),
        ("raw_text".into(), "corrupted raw".into()),
        ("page_type".into(), "not_job".into()),
        ("description_html".into(), "<p>injected</p>".into()),
        ("title".into(), "Hijacked".into()),
    ]
    .into();
    let source = FakeEvalSource::new(extraction);

    execute_evaluate_pipeline(&pipeline, &source).await?;

    let after = Pipeline::find_or_fail(pipeline.id).await?.payload.unwrap();
    let payload: JobPayload = serde_json::from_value(after)?;
    assert_eq!(payload.title.as_deref(), Some("Extracted Title"));
    assert_eq!(payload.page_type, PageType::Job);
    assert_eq!(payload.raw_text, "posting page text");
    assert_eq!(payload.extra["skills"], serde_json::json!(["Rust"]));
    assert!(!payload.extra.contains_key("description_html"));
    assert!(!payload.extra.contains_key("title"));
    Ok(())
}

#[laravel::test]
async fn picker_refresh_replaces_only_current_keys(_app: Application) -> laravel::Result<()> {
    let source = refresh_source().await?;
    let first = "<article><a href='/1'>Dev</a><i>Paris</i><b>old</b></article>";
    let second = "<article><a href='/1'>Dev</a><i>Boston</i><p>New description</p></article>";
    let fetcher = FakeSourceFetcher::new(vec![
        Ok(source_fetch(first, "text/html")),
        Err(FetchError::Status(503)),
        Ok(source_fetch("<html></html>", "text/html")),
        Ok(source_fetch("<article><a href='/2'>Other</a></article>", "text/html")),
        Ok(source_fetch(second, "text/html")),
    ]);
    assert_eq!(execute_fetch_source(&source, &fetcher, false).await?.inserted, 1);
    let mut row = source_pipelines(source.id).await?.pop().unwrap();
    let mut before = row.payload.clone().unwrap();
    assert_eq!(before["cities"], serde_json::json!(["Paris"]));
    assert_eq!(before["expired"], serde_json::json!(["old"]));
    before["unrelated"] = serde_json::json!({"keep": true});
    update!(row {
        payload: Some(before.clone())
    })
    .await?;
    for expected in [0, 0, 1] {
        let source = ScanSource::find_or_fail(source.id).await?;
        assert_eq!(execute_fetch_source(&source, &fetcher, false).await?.inserted, expected);
        assert_eq!(Pipeline::find_or_fail(row.id).await?.payload.as_ref(), Some(&before));
    }
    let source = ScanSource::find_or_fail(source.id).await?;
    let outcome = execute_fetch_source(&source, &fetcher, false).await?;
    assert_eq!(outcome.inserted, 0);
    let refreshed = Pipeline::find_or_fail(row.id).await?;
    let after = refreshed.payload.unwrap();
    assert_eq!(after["cities"], serde_json::json!(["Boston"]));
    assert!(after.get("expired").is_none());
    assert_eq!(after["unrelated"], before["unrelated"]);
    assert_eq!(after["description"], "New description");
    assert!(after["description_html"].as_str().unwrap().contains("New description"));
    assert_eq!(refreshed.fetched_at, row.fetched_at);
    assert_eq!(refreshed.updated_at, row.updated_at);
    Ok(())
}

#[laravel::test]
async fn picker_refresh_preserves_history(_app: Application) -> laravel::Result<()> {
    let source = refresh_source().await?;
    let foreign = ScanSource::factory().create().await?;
    let mut before = serde_json::to_value(staged_payload(None))?;
    before["cities"] = serde_json::json!(["Paris"]);
    let mut body = String::new();
    let mut rows = Vec::new();
    for (id, owner, status, started) in [
        (1, &foreign, PipelineStatus::Fetched, None),
        (2, &source, PipelineStatus::Evaluated, None),
        (3, &source, PipelineStatus::Fetched, Some(laravel::now().timestamp())),
    ] {
        let url = format!("https://example.com/{id}");
        let mut row = insert_pipeline_for(owner, &url, status, None, started).await?;
        update!(row {
            payload: Some(before.clone()),
            error: Some("keep".to_string())
        })
        .await?;
        rows.push(row);
        body.push_str(&format!(
            "<article><a href='{url}'>Dev</a><i>Boston</i><p>New description</p></article>"
        ));
    }
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);
    let outcome = execute_fetch_source(&source, &fetcher, false).await?;
    assert_eq!(outcome.inserted, 0);
    for row in rows {
        let refreshed = Pipeline::find_or_fail(row.id).await?;
        let after = refreshed.payload.unwrap();
        assert_eq!(after["cities"], before["cities"]);
        assert!(after["description_html"].as_str().unwrap().contains("New description"));
        assert_eq!(refreshed.status, row.status);
        assert_eq!(refreshed.error, row.error);
        assert_eq!(refreshed.evaluation_started_at, row.evaluation_started_at);
        assert_eq!(refreshed.fetched_at, row.fetched_at);
    }
    Ok(())
}

#[laravel::test]
async fn replay_backfills_description_html_on_existing_rows(_app: Application) -> laravel::Result<()> {
    let mut stored = mapping(
        SourceKind::Html,
        ".job-card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
            (
                MappingField::Description,
                "div.air3-line-clamp-wrapper.clamp.mb-3",
                None,
            ),
        ],
    );
    stored.version = CURRENT_MAPPING_VERSION;
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(stored),
        Some(body_hash("previous body")),
    )
    .await?;

    let mut existing = insert_pipeline_for(
        &source,
        "https://example.com/jobs/1",
        PipelineStatus::Fetched,
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let legacy_payload = JobPayload {
        title: Some("Dev 1".into()),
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
    };
    update!(existing {
        payload: Some(serde_json::to_value(&legacy_payload).unwrap())
    })
    .await?;

    let body = format!("<html><body>{}</body></html>", clamp_card(1));
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0, "existing row must not be duplicated");
    let reloaded = Pipeline::find_or_fail(existing.id).await?;
    let payload: JobPayload = serde_json::from_value(reloaded.payload.clone().unwrap())?;
    assert!(
        payload
            .description
            .as_deref()
            .is_some_and(|d| d.contains("senior developer")),
        "description not backfilled: {payload:?}"
    );
    assert!(
        payload.extra["description_html"]
            .as_str()
            .is_some_and(|h| h.contains("senior developer")),
        "description_html not backfilled: {payload:?}"
    );

    Ok(())
}

#[laravel::test]
async fn score_prompt_excludes_description_html(_app: Application) -> laravel::Result<()> {
    let cv = Cv::query().first_or_fail().await?;
    let mut extra = serde_json::Map::new();
    extra.insert(
        "description_html".into(),
        serde_json::Value::String("<p>HTMLMARKERXYZ</p>".into()),
    );
    let job = JobPayload {
        title: Some("Dev".into()),
        company: None,
        location: None,
        description: Some("Real description text".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: "raw".into(),
        extra,
    };

    let prompt = app::services::job_scan::ai::score_prompt(&cv, &job);

    assert!(
        !prompt.contains("HTMLMARKERXYZ"),
        "description_html leaked into score prompt"
    );
    assert!(prompt.contains("Real description text"));

    Ok(())
}

// --- Picker climbing honesty, candidate previews, save verification ---

fn write_picker_session(id: &str, kind: &str, final_url: &str, body: &str, used_browser: bool) {
    let dir = app::config::services::picker_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let meta = serde_json::json!({
        "kind": kind,
        "final_url": final_url,
        "created_at": laravel::now().timestamp().as_second(),
        "used_browser": used_browser,
    });
    std::fs::write(dir.join(format!("{id}.json")), meta.to_string()).unwrap();
    std::fs::write(dir.join(format!("{id}.body")), body).unwrap();
}

fn cleanup_picker_session(id: &str) {
    let dir = app::config::services::picker_dir();
    let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
    let _ = std::fs::remove_file(dir.join(format!("{id}.body")));
}

#[laravel::test]
async fn picker_values_preserve_boundaries(_app: Application) -> laravel::Result<()> {
    let body = r#"<article><a href="/jobs/1" data-team="  Core   API ">Rust Dev</a>
        <div><i>Wrong</i></div><div>loose text
        <span>Washington, <b>DC</b></span><script>bad()</script><i> </i><i>Boston</i><i>Boston</i>
        <i><style>bad</style><template>bad</template><noscript>bad</noscript></i></div>
        <p>loose text only</p></article>"#;
    let mapping: SourceMapping = serde_json::from_value(serde_json::json!({
        "kind": "html", "list": "article", "version": 3,
        "fields": {"title":{"select":"a"}, "url":{"select":"a","attr":"href"}},
        "metadata": {
            "destinations":{"select":"div","index":1,"children":true},
            "empty":{"select":"p","children":true},
            "team":{"select":"a","attr":"data-team"}
        }
    }))?;
    let jobs = replay(&mapping, body, &base_url());
    assert_eq!(jobs[0].title.as_deref(), Some("Rust Dev"));
    assert_eq!(jobs[0].metadata["destinations"], ["Washington, DC", "Boston", "Boston"]);
    assert_eq!(jobs[0].metadata["team"], ["Core API"]);
    assert!(!jobs[0].metadata.contains_key("empty"));

    let id = format!("test{}", laravel::str::random(20));
    write_picker_session(&id, "html", base_url().as_str(), body, false);
    let preview = app::support::picker::preview_mapping(&id, &mapping).unwrap();
    cleanup_picker_session(&id);
    assert_eq!(preview.items[0].metadata, jobs[0].metadata);

    let source = insert_source(base_url().as_str(), Some(SourceKind::Html), Some(mapping), None).await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(body, "text/html"))]);
    assert_eq!(execute_fetch_source(&source, &fetcher, false).await?.inserted, 1);
    let payload = source_pipelines(source.id).await?.pop().unwrap().payload.unwrap();
    assert_eq!(
        payload["destinations"],
        serde_json::json!(["Washington, DC", "Boston", "Boston"])
    );
    assert_eq!(payload["team"], serde_json::json!(["Core API"]));
    assert!(payload.get("empty").is_none());
    Ok(())
}

#[laravel::test]
async fn picker_preview_counts_only_items_that_capture_a_url(_app: Application) -> laravel::Result<()> {
    let id = format!("test{}", laravel::str::random(20));
    let body = r#"<html><body>
        <article class="card"><h2><a href="/jobs/1">One</a></h2></article>
        <article class="card"><h2>Two without a link</h2></article>
    </body></html>"#;
    write_picker_session(&id, "html", "https://example.com/listings", body, false);

    let mapping = mapping(
        SourceKind::Html,
        ".card",
        &[
            (MappingField::Title, "h2 a", None),
            (MappingField::Url, "h2 a", Some("href")),
        ],
    );
    let preview = app::support::picker::preview_mapping(&id, &mapping).expect("preview");

    assert_eq!(preview.count, 1, "items without URLs must not count as candidates");
    assert_eq!(preview.items.len(), 1);
    assert_eq!(preview.items[0].title.as_deref(), Some("One"));

    cleanup_picker_session(&id);
    Ok(())
}

#[laravel::test]
async fn picker_session_prefers_browser_and_records_used_browser(_app: Application) -> laravel::Result<()> {
    let body = format!(
        "<html><body><main>{}</main></body></html>",
        "<article class=\"job-card\"><h2><a href=\"/jobs/1\">Rust Dev</a></h2></article>".repeat(3)
            + &"Rust and queues. ".repeat(30)
    );
    let mut fetched = source_fetch(&body, "text/html");
    fetched.used_browser = true;
    let fake = FakeSourceFetcher::new(vec![Ok(fetched)]);

    let session = app::support::picker::create_session_with("https://example.com/listings", &fake)
        .await
        .unwrap();

    assert_eq!(fake.calls(), vec![true], "picker must request the browser-first fetch");
    assert!(session.used_browser);
    assert!(app::support::picker::session_used_browser(&session.id));
    cleanup_picker_session(&session.id);
    Ok(())
}

// The browser connection is shared by all tests in this process.
static PICKER_BROWSER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[laravel::test]
async fn picker_known_html_does_not_probe_the_anonymous_page() -> laravel::Result<()> {
    let _serial = PICKER_BROWSER.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let app = app::testing::configure()
        .with_env("SCAN_FETCHER", "auto")
        .with_env("BROWSER_PROFILE_DIR", dir.path().join("profile").display().to_string())
        .with_env("BROWSER_PATH", dir.path().join("missing-chrome").display().to_string())
        .with_env("BROWSER_WS_URL", "")
        .create();
    app.scope(async || {
        let user = User::factory().create().await?;
        let http = client::fake().with("example.com/jobs", client::response().body("Sign in"));
        let response = app
            .post("/admin/scheduled-scans/picker-sessions")
            .acting_as(&user)
            .json(serde_json::json!({"url": "https://example.com/jobs", "kind": "html"}))
            .await;
        response.assert_status(400).assert_see("Chrome");
        http.assert_nothing_sent();
        Ok(())
    })
    .await
}

#[laravel::test]
#[ignore = "holds a Chrome connection across the default 30-second HTTP deadline"]
async fn picker_returns_an_actionable_browser_timeout_in_production() -> laravel::Result<()> {
    let _serial = PICKER_BROWSER.lock().await;
    // The TCP connection succeeds, but Chrome never completes the WebSocket handshake.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let app = app::testing::configure()
        .with_env("APP_DEBUG", "false")
        .with_env("SCAN_FETCHER", "auto")
        .with_env(
            "BROWSER_WS_URL",
            format!("ws://{}/devtools/browser/slow", listener.local_addr().unwrap()),
        )
        .with_env("BROWSER_TIMEOUT_SECONDS", "31")
        .create();
    app.scope(async || {
        let user = User::factory().create().await?;
        let _http = client::fake().with("example.com/jobs", client::response().body("Sign in"));
        let response = app
            .post("/admin/scheduled-scans/picker-sessions")
            .acting_as(&user)
            .json(serde_json::json!({"url": "https://example.com/jobs"}))
            .await;
        assert_eq!(response.status(), 400, "{}", response.text());
        let message = response.json()["message"].as_str().unwrap().to_lowercase();
        assert!(
            message.contains("timed out") && message.contains("browser"),
            "{message}"
        );
        Ok(())
    })
    .await
}

#[laravel::test]
#[ignore = "requires Chrome, a display and openssl; uses a disposable profile and local HTTPS site"]
async fn picker_renders_logged_in_html_and_replays_it_minimized() -> laravel::Result<()> {
    use chromiumoxide::cdp::browser_protocol::browser::{GetWindowForTargetParams, WindowState};
    use chromiumoxide::cdp::browser_protocol::target::GetTargetsParams;
    use chromiumoxide::{Browser, BrowserConfig};
    use futures::StreamExt;
    use std::process::{Command, Stdio};

    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let _serial = PICKER_BROWSER.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let address = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!("https://picker.test:{}/jobs.html", address.port());
    std::fs::write(
        dir.path().join("jobs.html"),
        r#"<!doctype html><body><script>
        const signedIn = document.cookie.includes('signedIn=1');
        document.cookie = 'signedIn=1; path=/; secure';
        document.body.innerHTML = '<article><a href="/job">' +
            (signedIn ? 'Member role' : 'First visit') + '</a></article>' + 'Job description '.repeat(20);
    </script>"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("empty.html"), "<body></body>").unwrap();
    assert!(
        Command::new("openssl")
            .current_dir(dir.path())
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                "/CN=picker.test",
                "-keyout",
                "key.pem",
                "-out",
                "cert.pem",
                "-days",
                "1"
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    let _server = Server(
        Command::new("openssl")
            .current_dir(dir.path())
            .args([
                "s_server",
                "-quiet",
                "-WWW",
                "-accept",
                &address.to_string(),
                "-key",
                "key.pem",
                "-cert",
                "cert.pem",
            ])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let debug_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let chrome = BrowserConfig::builder()
        .with_head()
        .user_data_dir(&profile)
        .port(debug_port)
        .arg(("host-resolver-rules", "MAP picker.test 127.0.0.1"))
        .arg("no-proxy-server")
        .arg("ignore-certificate-errors")
        .env("AI_API_KEY", "")
        .build()
        .unwrap();
    let (mut browser, mut handler) = Browser::launch(chrome).await.unwrap();
    tokio::spawn(async move { while handler.next().await.is_some() {} });
    let tabs = async || {
        browser
            .execute(GetTargetsParams::default())
            .await
            .unwrap()
            .result
            .target_infos
            .into_iter()
            .filter(|t| t.r#type == "page")
            .map(|t| t.target_id)
            .collect::<Vec<_>>()
    };
    let original = tabs().await;
    assert_eq!(original.len(), 1);
    let window = async || {
        browser
            .execute(
                GetWindowForTargetParams::builder()
                    .target_id(original[0].clone())
                    .build(),
            )
            .await
            .unwrap()
            .result
            .bounds
            .window_state
            .unwrap()
    };
    let app = app::testing::configure()
        .with_env("SCAN_FETCHER", "auto")
        .with_env("BROWSER_PROFILE_DIR", profile.display().to_string())
        .with_env("BROWSER_WS_URL", "")
        .with_env(
            "BROWSER_PATH",
            dir.path().join("no-second-launch").display().to_string(),
        )
        .with_env("BROWSER_DEBUG_PORT", debug_port.to_string())
        .with_env("BROWSER_WINDOW", "minimized")
        .with_env("BROWSER_TIMEOUT_SECONDS", "4")
        .with_env("BROWSER_SETTLE_MS", "350")
        .create();
    let result = app
        .scope(async || {
            let queue = queue::fake();
            let http = client::fake().with("*", client::response().body("Sign in"));
            let user = User::factory().create().await?;
            let source = create!(ScanSource {
                user_id: user.id,
                url: url.clone(),
                favicon_attempted_at: Some(laravel::now().timestamp()),
            })
            .await?;
            let capture = async |url: &str| {
                app.post("/admin/scheduled-scans/picker-sessions")
                    .acting_as(&user)
                    .json(serde_json::json!({"url": url, "kind": "html"}))
                    .await
            };
            for title in ["First visit", "Member role"] {
                let response = capture(&url).await;
                response.assert_ok().assert_json_path("used_browser", true);
                let id = response.json()["id"].as_str().unwrap().to_owned();
                app.get(format!("/admin/scheduled-scans/picker-sessions/{id}/page"))
                    .acting_as(&user)
                    .await
                    .assert_ok()
                    .assert_see(title)
                    .assert_see("scheduled-picker:pick");
                assert_eq!(window().await, WindowState::Normal);
                assert_eq!(tabs().await, original, "only the picker tab should close");
                if title == "Member role" {
                    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
                        .acting_as(&user)
                        .json(serde_json::json!({
                            "session_id": id,
                            "mapping": {"kind":"html", "list":"article", "fields": {
                                "title":{"select":"a"}, "url":{"select":"a","attr":"href"}
                            }}
                        }))
                        .await
                        .assert_ok();
                }
                cleanup_picker_session(&id);
            }
            queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id);
            app.job(FetchScanSource {
                scan_source_id: source.id,
                force_favicon: false,
                scheduled: true,
                ai_revision: None,
                claim_token: None,
            })
            .await
            .assert_succeeded();
            let job = Pipeline::first_where(Pipeline::source_id.eq(source.id))
                .await?
                .expect("gathered job");
            assert_eq!(job.payload.unwrap()["title"], "Member role");
            assert_eq!(window().await, WindowState::Minimized);
            assert_eq!(tabs().await, original);
            capture(&url.replace("jobs.html", "empty.html"))
                .await
                .assert_status(400);
            assert_eq!(tabs().await, original, "failed capture must close its tab too");
            // A headless worker may inherit the headed Chrome that the picker started.
            let config = laravel::config();
            let mut scan = config.section::<ScanConfig>().clone();
            scan.window = "headless".into();
            let worker = LiveSourceFetcher::new(&scan, &config.app.base_path, Some(SourceKind::Html)).unwrap();
            worker.fetch_source(&Url::parse(&url).unwrap(), true).await.unwrap();
            worker.close().await;
            assert_eq!(window().await, WindowState::Minimized);
            http.assert_nothing_sent();
            Ok(())
        })
        .await;
    let _ = browser.close().await;
    browser.wait().await.unwrap();
    result
}

#[laravel::test]
async fn picker_json_feed_stays_on_http_in_auto_mode(_app: Application) -> laravel::Result<()> {
    let http = client::fake().with(
        "example.com/feed.json",
        client::response()
            .header("content-type", "application/json")
            .body(r#"{"jobs":[{"title":"Rust Dev","url":"https://example.com/jobs/1"}]}"#),
    );
    let scan_config = ScanConfig {
        fetcher: "auto".into(),
        window: "minimized".into(),
        profile_dir: "storage/browser-profile".into(),
        executable: None,
        ws_url: None,
        debug_port: 49739,
        timeout_seconds: 30,
        settle_ms: 1200,
        no_sandbox: false,
        user_agent: None,
    };
    let fetcher = LiveSourceFetcher::new(&scan_config, &laravel::config().app.base_path, None).unwrap();

    let session = app::support::picker::create_session_with("https://example.com/feed.json", &fetcher)
        .await
        .unwrap();

    assert_eq!(session.kind, SourceKind::Json);
    assert!(!session.used_browser);
    assert!(!app::support::picker::session_used_browser(&session.id));
    http.assert_sent_count(1);
    cleanup_picker_session(&session.id);
    Ok(())
}

#[laravel::test]
async fn saving_mapping_from_browser_session_marks_source_needs_browser(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/listings",
        body_hash: Some("oldhash".to_string()),
    })
    .await?;
    assert!(!source.needs_browser);

    let id = format!("test{}", laravel::str::random(20));
    write_picker_session(
        &id,
        "html",
        "https://example.com/listings",
        r#"<html><body>
            <article class="card"><h2><a href="/jobs/1">One</a></h2></article>
            <article class="card"><h2><a href="/jobs/2">Two</a></h2></article>
        </body></html>"#,
        true,
    );
    let good = serde_json::json!({
        "mapping": {
            "kind": "html",
            "list": ".card",
            "fields": {
                "title": { "select": "h2 a" },
                "url": { "select": "h2 a", "attr": "href" }
            },
            "metadata": {},
            "version": 3
        },
        "session_id": id,
    });

    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(good)
        .await
        .assert_ok();

    let saved = ScanSource::find_or_fail(source.id).await?;
    assert!(
        saved.needs_browser,
        "browser-sourced mapping keeps using the logged-in browser"
    );
    assert_eq!(
        saved.kind,
        Some(SourceKind::Html),
        "replay must skip the anonymous HTTP probe"
    );
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id);
    cleanup_picker_session(&id);
    Ok(())
}

#[laravel::test]
async fn saving_mapping_verifies_against_the_picker_session(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let source = create!(ScanSource {
        user_id: user.id,
        url: "https://example.com/listings",
        body_hash: Some("oldhash".to_string()),
    })
    .await?;
    let id = format!("test{}", laravel::str::random(20));
    write_picker_session(
        &id,
        "html",
        "https://example.com/listings",
        r#"<html><body>
            <article class="card"><h2><a href="/jobs/1">One</a></h2></article>
            <article class="card"><h2><a href="/jobs/2">Two</a></h2></article>
        </body></html>"#,
        false,
    );

    let broken = serde_json::json!({
        "mapping": {
            "kind": "html",
            "list": "span",
            "fields": {
                "title": { "select": "span" },
                "url": { "select": "a.missing", "attr": "href" }
            },
            "metadata": {},
            "version": 3
        },
        "session_id": id,
    });
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(broken)
        .await
        .assert_status(422);
    assert!(ScanSource::find_or_fail(source.id).await?.mapping.is_none());

    let good = serde_json::json!({
        "mapping": {
            "kind": "html",
            "list": ".card",
            "fields": {
                "title": { "select": "h2 a" },
                "url": { "select": "h2 a", "attr": "href" }
            },
            "metadata": {},
            "version": 3
        },
        "session_id": id,
    });
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(good)
        .await
        .assert_ok();
    queue.assert_pushed_where::<FetchScanSource>(|job| job.scan_source_id == source.id);

    cleanup_picker_session(&id);
    Ok(())
}

#[laravel::test]
async fn url_field_capturing_nothing_reports_a_url_specific_error(_app: Application) -> laravel::Result<()> {
    let body = html_body(1..=3);
    let source = insert_source(
        "https://example.com/listings",
        Some(SourceKind::Html),
        Some(mapping(
            SourceKind::Html,
            ".job-card",
            &[
                (MappingField::Title, "h2 a", None),
                (MappingField::Url, "a.missing", Some("href")),
            ],
        )),
        Some(body_hash("previous body")),
    )
    .await?;
    let fetcher = FakeSourceFetcher::new(vec![Ok(source_fetch(&body, "text/html"))]);

    let outcome = execute_fetch_source(&source, &fetcher, false).await?;

    assert_eq!(outcome.inserted, 0);
    let reloaded = ScanSource::find_or_fail(source.id).await?;
    assert!(
        reloaded
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("URL field captures nothing")),
        "unexpected error: {:?}",
        reloaded.last_error
    );

    Ok(())
}

// --- Picker per-key options ---

const CHILD_CARDS_HTML: &str = r#"<html><body><article class="card"><h2><a href="/jobs/1">One</a></h2><span class="cities"><span>Washington, DC</span><b>Boston</b></span></article></body></html>"#;
const CHILD_CARDS_JSON: &str =
    r#"{"jobs":[{"title":"One","url":"https://example.com/jobs/1","cities":["Washington, DC","Boston"]}]}"#;

fn picker_session(kind: &str) -> String {
    let id = format!("test{}", laravel::str::random(20));
    let (final_url, body) = if kind == "html" {
        ("https://example.com/listings", CHILD_CARDS_HTML)
    } else {
        ("https://example.com/feed.json", CHILD_CARDS_JSON)
    };
    write_picker_session(&id, kind, final_url, body, false);
    id
}

/// A complete mapping whose one custom key is picked in child mode and shown as badges.
fn child_badge_mapping(kind: &str) -> serde_json::Value {
    let html = kind == "html";
    serde_json::json!({
        "kind": kind,
        "list": if html { ".card" } else { "/jobs" },
        "fields": if html {
            serde_json::json!({"title": {"select": "h2 a"}, "url": {"select": "h2 a", "attr": "href"}})
        } else {
            serde_json::json!({"title": {"select": "/title"}, "url": {"select": "/url"}})
        },
        "metadata": {
            "cities": {"select": if html { ".cities" } else { "/cities" }, "children": true, "display": "badges"}
        },
        "version": 3
    })
}

#[test]
fn picker_options_stay_out_of_the_generated_field_schema() {
    let schema = serde_json::to_value(schemars::schema_for!(FieldMapping)).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    assert!(properties.contains_key("select"));
    assert!(!properties.contains_key("children"));
    assert!(!properties.contains_key("display"));
}

#[laravel::test]
async fn picker_options_round_trip(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/listings").await?;
    insert_http_source(&other, "https://example.com/other").await?;

    // A mapping saved before per-key options existed keeps its picks.
    let legacy: SourceMapping = serde_json::from_value(serde_json::json!({
        "kind": "html",
        "list": ".card",
        "fields": {"title": {"select": "h2 a"}, "url": {"select": "h2 a", "attr": "href"}},
        "metadata": {"skills": {"select": ".tag", "many": true, "index": 1}},
        "version": 3
    }))?;
    let field = &legacy.metadata["skills"];
    assert_eq!((field.many, field.index, field.children), (true, 1, false));
    assert_eq!(field.display, MetadataDisplay::Comma);

    let session_id = picker_session("html");
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": child_badge_mapping("html"), "session_id": session_id }))
        .await
        .assert_ok();

    let stored = ScanSource::find_or_fail(source.id)
        .await?
        .mapping
        .expect("mapping stored")
        .0;
    assert!(stored.metadata["cities"].children);
    assert_eq!(stored.metadata["cities"].display, MetadataDisplay::Badges);
    assert_eq!(stored.version, PICKED_MAPPING_VERSION);

    let card = cards_for_user(user.id).await?.remove(0);
    assert_eq!(card.mapping.as_ref(), Some(&stored));
    assert!(card.has_mapping);

    let other_cards = cards_for_user(other.id).await?;
    assert_eq!(other_cards.len(), 1);
    assert!(other_cards[0].mapping.is_none());
    let mut changed = child_badge_mapping("html");
    changed["metadata"]["cities"]["display"] = serde_json::json!("space");
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&other)
        .json(serde_json::json!({ "mapping": changed, "session_id": session_id }))
        .await
        .assert_status(404);
    assert_eq!(
        ScanSource::find_or_fail(source.id).await?.mapping.map(|m| m.0),
        Some(stored)
    );
    queue.assert_pushed_times::<FetchScanSource>(1);

    cleanup_picker_session(&session_id);
    Ok(())
}

#[laravel::test]
async fn picker_options_reject_conflicts(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/listings").await?;
    let html_session = picker_session("html");
    let json_session = picker_session("json");

    fn case(kind: &'static str, edit: impl FnOnce(&mut serde_json::Value)) -> (&'static str, serde_json::Value) {
        let mut mapping = child_badge_mapping(kind);
        edit(&mut mapping);
        (kind, mapping)
    }
    fn rename_cities(mapping: &mut serde_json::Value, key: &str) {
        let mut cities = mapping["metadata"].as_object_mut().unwrap().remove("cities").unwrap();
        cities["children"] = serde_json::json!(false);
        cities["display"] = serde_json::json!("comma");
        mapping["metadata"][key] = cities;
    }
    let mut cases = vec![
        case("html", |m| {
            m["metadata"]["cities"]["display"] = serde_json::json!("sparkles")
        }),
        case("html", |m| m["metadata"]["cities"]["many"] = serde_json::json!(true)),
        case("html", |m| {
            m["metadata"]["cities"]["attr"] = serde_json::json!("data-cities")
        }),
        case("html", |m| m["fields"]["title"]["children"] = serde_json::json!(true)),
        case("html", |m| m["fields"]["title"]["display"] = serde_json::json!("pipe")),
        // Child mode is HTML only.
        case("json", |_| {}),
    ];
    for key in [
        "Bad-Key",
        "1city",
        "city name",
        "title",
        "page_type",
        "raw_text",
        "description_html",
    ] {
        cases.push(case("html", |m| rename_cities(m, key)));
    }
    // `description` is only promoted while the standard field itself is unpicked.
    cases.push(case("html", |m| {
        m["fields"]["description"] = serde_json::json!({"select": ".body"});
        rename_cities(m, "description");
    }));

    for (kind, mapping) in &cases {
        let session_id = if *kind == "html" { &html_session } else { &json_session };
        let preview = app
            .post(format!("/admin/scheduled-scans/picker-sessions/{session_id}/preview"))
            .acting_as(&user)
            .json(serde_json::json!({ "mapping": mapping }))
            .await;
        assert_eq!(preview.status(), 422, "preview accepted {mapping}");
        let save = app
            .post(format!("/admin/scheduled-scans/{}/mapping", source.id))
            .acting_as(&user)
            .json(serde_json::json!({ "mapping": mapping, "session_id": session_id }))
            .await;
        assert_eq!(save.status(), 422, "save accepted {mapping}");
    }
    assert!(ScanSource::find_or_fail(source.id).await?.mapping.is_none());
    queue.assert_nothing_pushed();

    cleanup_picker_session(&html_session);
    cleanup_picker_session(&json_session);
    Ok(())
}

#[laravel::test]
async fn picker_options_reject_expired_or_mismatched_sessions_on_save(app: Application) -> laravel::Result<()> {
    let queue = queue::fake();
    let user = User::factory().create().await?;
    let source = insert_http_source(&user, "https://example.com/listings").await?;
    let html_session = picker_session("html");
    let json_session = picker_session("json");

    // A fresh session for another kind of page cannot vouch for this mapping.
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": child_badge_mapping("html"), "session_id": json_session }))
        .await
        .assert_status(422)
        .assert_see("Restart the picker");

    app.travel(25.hours());

    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": child_badge_mapping("html"), "session_id": html_session }))
        .await
        .assert_status(422)
        .assert_see("expired");
    assert!(ScanSource::find_or_fail(source.id).await?.mapping.is_none());

    // Callers that never opened the picker still save without a session.
    app.post(format!("/admin/scheduled-scans/{}/mapping", source.id))
        .acting_as(&user)
        .json(serde_json::json!({ "mapping": child_badge_mapping("html") }))
        .await
        .assert_ok();
    queue.assert_pushed_times::<FetchScanSource>(1);

    cleanup_picker_session(&html_session);
    cleanup_picker_session(&json_session);
    Ok(())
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

fn eval_job_extraction_with(description: &str) -> PageExtraction {
    let mut extraction = eval_job_extraction();
    extraction.jobs[0].description = Some(description.into());
    extraction
}

fn staged_description(sentence: &str) -> String {
    let mut text = format!("{sentence} ");
    while text.chars().count() < 500 {
        text.push('x');
    }
    text
}

async fn stored_excerpt(pipeline: &Pipeline, topic_name: &str) -> laravel::Result<Option<String>> {
    let catalog = Catalog::load().await?;
    let Some(topic) = catalog.lookup(topic_name) else {
        return Ok(None);
    };
    let Some(link) = pipeline.topics().joined().find(topic.id).await? else {
        return Ok(None);
    };
    let passage = link
        .join
        .passages
        .first()
        .cloned()
        .and_then(|value| serde_json::from_value::<Passage>(value).ok());
    Ok(passage.map(|passage| passage.excerpt))
}

async fn link_count(pipeline_id: i64) -> laravel::Result<usize> {
    Ok(db::table("knowledge_topic_pipeline")
        .filter(db::col("pipeline_id").eq(pipeline_id))
        .count()
        .await? as usize)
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

async fn pipeline_votes(pipeline_id: i64, topic_id: i64) -> laravel::Result<usize> {
    let rows: Vec<(Option<String>, String)> = db::table("knowledge_topic_pipeline")
        .select(["decision", "intent"])
        .filter(db::col("pipeline_id").eq(pipeline_id))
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

async fn knowledge_scan_staged_payloads() -> laravel::Result<()> {
    let ai = create_ai_subject().await?;
    let rich_description = staged_description("AI required. ai is not required. Rust required.");
    assert_eq!(rich_description.chars().count(), 500);
    let rich = insert_fetched_pipeline(
        "https://example.com/jobs/staged-rich",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(rich_description.clone()))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let rich_source = FakeEvalSource::new(eval_job_extraction());
    execute_evaluate_pipeline(&rich, &rich_source).await?;
    assert_eq!(rich_source.score_calls(), 1);
    assert_eq!(rich_source.fetch_calls(), 0);
    assert_eq!(rich_source.modes(), ["discover"]);
    let rich_reloaded = Pipeline::find_or_fail(rich.id).await?;
    assert_eq!(
        stored_excerpt(&rich_reloaded, "Rust").await?.as_deref(),
        Some("Rust required.")
    );
    assert_eq!(rich_reloaded.payload.as_ref().unwrap()["description"], rich_description);
    let rich_id = rich.id;
    let ai_id = ai.id;
    let saved_topic_id: i64 = db::query!(
        "SELECT topic_id FROM knowledge_topic_pipeline WHERE pipeline_id = {rich_id} AND topic_id = {ai_id}"
    )
    .scalar()
    .await?
    .expect("saved AI topic");
    let votes = topic_votes(ai.id).await?;
    assert_eq!(saved_topic_id, ai.id);
    assert_eq!(votes, 1);
    assert_eq!(rich_source.extract_calls(), 0);

    let thin = insert_fetched_pipeline(
        "https://example.com/jobs/staged-thin",
        PipelineStatus::Fetched,
        Some(staged_payload(Some("short snippet".into()))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let thin_source = FakeEvalSource::new(eval_job_extraction_with("Rust required."));
    execute_evaluate_pipeline(&thin, &thin_source).await?;
    assert_eq!(thin_source.fetch_calls(), 1);
    assert_eq!(thin_source.extract_calls(), 1);
    assert_eq!(thin_source.score_calls(), 1);
    assert_eq!(thin_source.modes(), ["discover"]);
    assert_eq!(
        thin_source.scored_jobs()[0].description.as_deref(),
        Some("Rust required.")
    );
    let thin_reloaded = Pipeline::find_or_fail(thin.id).await?;
    assert_eq!(
        stored_excerpt(&thin_reloaded, "Rust").await?.as_deref(),
        Some("Rust required.")
    );
    assert_eq!(thin_reloaded.payload.as_ref().unwrap()["description"], "Rust required.");

    let fetched_only = insert_fetched_pipeline(
        "https://example.com/jobs/staged-fetched-only",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(staged_description("Python required.")))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    assert_eq!(link_count(fetched_only.id).await?, 0);
    assert!(
        KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(fetched_only.id))
            .await?
            .is_none()
    );
    Ok(())
}

async fn knowledge_scan_staged_failure_repair() -> laravel::Result<()> {
    let stale = insert_fetched_pipeline(
        "https://example.com/jobs/staged-trigger",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(staged_description("Rust required.")))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let initial = FakeEvalSource::new(eval_job_extraction());
    execute_evaluate_pipeline(&stale, &initial).await?;
    let stale_reloaded = Pipeline::find_or_fail(stale.id).await?;
    assert_eq!(
        stored_excerpt(&stale_reloaded, "Rust").await?.as_deref(),
        Some("Rust required.")
    );

    let mut row = Pipeline::find_or_fail(stale.id).await?;
    let status = PipelineStatus::Fetched;
    let evaluated_at: Option<Timestamp> = None;
    let evaluation_started_at: Option<Timestamp> = None;
    let payload = Some(serde_json::to_value(staged_payload(Some(staged_description(
        "Python required.",
    ))))?);
    let fetched_at = Some(laravel::now().timestamp());
    update!(row {
        status,
        evaluated_at,
        evaluation_started_at,
        payload,
        fetched_at
    })
    .await?;

    db::query!(
        "CREATE TRIGGER fail_knowledge_link BEFORE INSERT ON knowledge_topic_pipeline BEGIN SELECT RAISE(ABORT, 'link insert failed'); END"
    )
    .statement()
    .await?;
    let broken = FakeEvalSource::new(eval_job_extraction_with("ignored"));
    execute_evaluate_pipeline(&row, &broken).await?;
    db::query!("DROP TRIGGER fail_knowledge_link").statement().await?;

    let repaired = Pipeline::find_or_fail(stale.id).await?;
    assert_eq!(repaired.status, PipelineStatus::Evaluated);
    assert!(repaired.evaluated_at.is_some());
    assert!(repaired.evaluation_started_at.is_none());
    assert_eq!(
        repaired.payload.as_ref().unwrap()["description"],
        staged_description("Python required.")
    );
    assert_eq!(
        repaired.payload.as_ref().unwrap()["description"].as_str().map(str::len),
        Some(500)
    );
    assert!(Scan::first_where(Scan::pipeline_id.eq(stale.id)).await?.is_some());
    assert_eq!(link_count(stale.id).await?, 0);
    assert!(
        KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(stale.id))
            .await?
            .is_none()
    );
    assert!(stored_excerpt(&repaired, "Rust").await?.is_none());

    assert_eq!(knowledge_actions::index_batch().await?, 1);
    let indexed = Pipeline::find_or_fail(stale.id).await?;
    assert_eq!(
        stored_excerpt(&indexed, "Python").await?.as_deref(),
        Some("Python required.")
    );
    let extraction = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(stale.id))
        .await?
        .expect("locally repaired extraction");
    assert!(!extraction.complete);
    assert!(extraction.observations.is_none());
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_staged_final_payload(_app: Application) -> laravel::Result<()> {
    Box::pin(knowledge_scan_staged_payloads()).await?;
    Box::pin(knowledge_scan_staged_failure_repair()).await?;
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_staged_cache_hit(_app: Application) -> laravel::Result<()> {
    let ai = create_ai_subject().await?;
    let description = staged_description("AI required. ai is not required. Rust required. K8s is a plus.");
    let first = insert_fetched_pipeline(
        "https://example.com/jobs/staged-cache-1",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(description.clone()))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let observation = Observation {
        term: "K8s".into(),
        category: "Infrastructure".into(),
        intent: app::models::Intent::Preferred,
        evidence: "K8s is a plus.".into(),
    };
    let ai_observation = Observation {
        term: "AI".into(),
        category: "Other".into(),
        intent: app::models::Intent::Required,
        evidence: "AI required.".into(),
    };
    let observations = vec![observation.clone(), ai_observation.clone()];
    let first_source = FakeEvalSource::new(eval_job_extraction()).score_result(ScoredJob {
        evaluation: fake_evaluation(),
        observations: Some(observations.clone()),
        complete: true,
    });
    execute_evaluate_pipeline(&first, &first_source).await?;
    assert_eq!(first_source.modes(), ["discover"]);
    assert_eq!(first_source.score_calls(), 1);
    assert_eq!(first_source.fetch_calls(), 0);
    assert_eq!(first_source.extract_calls(), 0);
    let stored = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(first.id))
        .await?
        .expect("first extraction");
    assert!(stored.complete);

    let second = insert_fetched_pipeline(
        "https://example.com/jobs/staged-cache-2",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(description))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let second_source = FakeEvalSource::new(eval_job_extraction());
    execute_evaluate_pipeline(&second, &second_source).await?;
    assert_eq!(second_source.score_calls(), 1);
    assert_eq!(second_source.modes(), ["standard"]);
    assert_eq!(second_source.fetch_calls(), 0);
    assert_eq!(second_source.extract_calls(), 0);
    let extraction = KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(second.id))
        .await?
        .expect("second extraction");
    assert!(extraction.complete);
    let stored_observations: Vec<Observation> = serde_json::from_value(extraction.observations.clone().unwrap())?;
    assert_eq!(stored_observations, observations);
    let second_id = second.id;
    let ai_id = ai.id;
    let saved_topic_id: i64 = db::query!(
        "SELECT topic_id FROM knowledge_topic_pipeline WHERE pipeline_id = {second_id} AND topic_id = {ai_id}"
    )
    .scalar()
    .await?
    .expect("saved AI topic");
    let votes = pipeline_votes(second.id, ai.id).await?;
    assert_eq!(saved_topic_id, ai.id);
    assert_eq!(votes, 1);
    Ok(())
}

async fn write_newer_staged_result(url: &str) {
    let catalog = Catalog::load().await.unwrap();
    let job = staged_payload(Some(staged_description("Python required.")));
    let mut row = Pipeline::first_where(Pipeline::url.eq(url)).await.unwrap().unwrap();
    let status = PipelineStatus::Evaluated;
    let evaluated_at: Option<Timestamp> = Some(laravel::now().timestamp());
    let evaluation_started_at: Option<Timestamp> = None;
    let fetched_at: Option<Timestamp> = Some(laravel::now().timestamp());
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
        evaluation: Json(fake_evaluation()),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await
    .unwrap();
    knowledge_actions::replace(&catalog, &pipeline, &scan, &job, Some(&[]), true)
        .await
        .unwrap();
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_staged_stale_guards(_app: Application) -> laravel::Result<()> {
    for (url, fail) in [
        ("https://example.com/jobs/staged-race", false),
        ("https://example.com/jobs/staged-race-fail", true),
    ] {
        let pipeline = insert_fetched_pipeline(
            url,
            PipelineStatus::Fetched,
            Some(staged_payload(Some(staged_description("Rust required.")))),
            Some(laravel::now().timestamp()),
            None,
        )
        .await?;
        let hook = Box::pin(async move {
            write_newer_staged_result(url).await;
        });
        let source = FakeEvalSource::new(eval_job_extraction_with("ignored")).on_score(hook);
        if fail {
            source.fail_score("late failure");
        }
        execute_evaluate_pipeline(&pipeline, &source).await?;
        let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
        assert_eq!(reloaded.status, PipelineStatus::Evaluated);
        assert!(reloaded.evaluated_at.is_some());
        assert!(reloaded.error.is_none());
        assert_eq!(
            reloaded.payload.as_ref().unwrap()["description"],
            staged_description("Python required.")
        );
        assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());
        assert_eq!(
            stored_excerpt(&reloaded, "Python").await?.as_deref(),
            Some("Python required.")
        );
        assert!(stored_excerpt(&reloaded, "Rust").await?.is_none());
        assert_eq!(link_count(pipeline.id).await?, 1);
    }
    Ok(())
}

#[laravel::test]
async fn knowledge_scan_postgres_staged_standard_only(_app: Application) -> laravel::Result<()> {
    if app::testing::postgres_url().is_none() {
        return Ok(());
    }
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/staged-postgres",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(staged_description("Rust required.")))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    let source = FakeEvalSource::new(eval_job_extraction());
    execute_evaluate_pipeline(&pipeline, &source).await?;
    assert_eq!(source.score_calls(), 1);
    assert_eq!(source.modes(), ["standard"]);
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Evaluated);
    assert!(reloaded.evaluated_at.is_some());
    assert!(Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await?.is_some());
    Ok(())
}

#[derive(laravel::queue::Queueable)]
struct InvokeEvaluateFailure {
    pipeline_id: i64,
    message: String,
    started_at: Option<Timestamp>,
    payload: Option<serde_json::Value>,
}

#[laravel::queue::job]
impl InvokeEvaluateFailure {
    async fn handle(self, attempt: &laravel::queue::Attempt) -> laravel::Result<()> {
        let error = laravel::Error::new(500, std::io::Error::other(self.message));
        let job = EvaluatePipeline {
            pipeline_id: self.pipeline_id,
            ai_revision: None,
            attempt_started_at: self.started_at,
            attempt_payload: self.payload,
        };
        <EvaluatePipeline as laravel::queue::Job>::failed(job, &error, attempt).await
    }
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_queue_failure_preserves_newer_attempt(_app: Application) -> laravel::Result<()> {
    let snapshot_time: Timestamp = "2026-12-20T10:00:00Z".parse().unwrap();
    let newer_time: Timestamp = "2026-12-20T11:00:00Z".parse().unwrap();
    let first = staged_payload(Some("Rust required.".into()));
    let newer = staged_payload(Some("Python required.".into()));
    let snapshot_payload = Some(serde_json::to_value(&first)?);

    for (url, expected_payload, expected_time) in [
        (
            "https://example.com/jobs/queue-stale-payload",
            newer.clone(),
            snapshot_time,
        ),
        ("https://example.com/jobs/queue-stale-time", first.clone(), newer_time),
    ] {
        let pipeline = insert_fetched_pipeline(
            url,
            PipelineStatus::Fetched,
            Some(expected_payload.clone()),
            Some(expected_time),
            None,
        )
        .await?;
        InvokeEvaluateFailure {
            pipeline_id: pipeline.id,
            message: "J1 failed after newer result".into(),
            started_at: Some(snapshot_time),
            payload: snapshot_payload.clone(),
        }
        .dispatch_sync()
        .await?;
        let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
        assert_eq!(
            reloaded.payload,
            Some(serde_json::to_value(&expected_payload)?),
            "{url}"
        );
        assert_eq!(reloaded.evaluation_started_at, Some(expected_time), "{url}");
        assert!(reloaded.error.is_none(), "{url}: {:?}", reloaded.error);
    }

    let current = insert_fetched_pipeline(
        "https://example.com/jobs/queue-current",
        PipelineStatus::Fetched,
        Some(first.clone()),
        Some(snapshot_time),
        None,
    )
    .await?;
    InvokeEvaluateFailure {
        pipeline_id: current.id,
        message: "current queue failure".into(),
        started_at: Some(snapshot_time),
        payload: Some(serde_json::to_value(&first)?),
    }
    .dispatch_sync()
    .await?;
    let reloaded = Pipeline::find_or_fail(current.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.evaluation_started_at.is_none());
    assert_eq!(reloaded.error.as_deref(), Some("current queue failure"));
    assert_eq!(reloaded.payload, Some(serde_json::to_value(&first)?));
    Ok(())
}

#[laravel::test(app = sqlite)]
async fn knowledge_scan_execute_failure_records_current_attempt(_app: Application) -> laravel::Result<()> {
    let pipeline = insert_fetched_pipeline(
        "https://example.com/jobs/execute-error",
        PipelineStatus::Fetched,
        Some(staged_payload(Some(staged_description("Rust required.")))),
        Some(laravel::now().timestamp()),
        None,
    )
    .await?;
    db::query!("DROP TABLE cvs").statement().await?;
    let source = FakeEvalSource::new(eval_job_extraction());
    assert!(execute_evaluate_pipeline(&pipeline, &source).await.is_err());
    let reloaded = Pipeline::find_or_fail(pipeline.id).await?;
    assert_eq!(reloaded.status, PipelineStatus::Fetched);
    assert!(reloaded.error.is_some());
    assert!(reloaded.evaluation_started_at.is_none());
    assert_eq!(source.score_calls(), 0);
    Ok(())
}
