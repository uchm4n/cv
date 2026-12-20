#![cfg(not(feature = "standalone"))]

use app::actions::assistant::{history, recover_stale};
use app::jobs::RunAssistantTurn;
use app::models::{
    AssistantMessage, AssistantRole, AssistantStatus, Confidence, Cv, CvType, Decision, JobPayload, PageType, Pipeline,
    PipelineStatus, Scan, ScanRun, ScanRunStatus, User,
};
use app::services::assistant::state::AssistantTurnState;
use app::services::assistant::tools::{
    PipelineInput, SearchPipelinesInput, StartScanInput, TOOL_NAMES, get_pipeline, get_scan_run, rescan_pipeline,
    search_pipelines, start_scan, tailor_cv, tools,
};
use app::services::assistant::turn::{abandon_turn, finish_message, parse_tool_output, persist_progress};
use app::services::assistant::{SYSTEM_PROMPT, build_history, build_recent_results};
use app::support::assistant::{AssistantFrame, AssistantMessageView, AssistantResult};
use app::support::pipelines::PipelineCard;
use app::support::scan_runs::ScanRunCard;
use laravel::broadcast;
use laravel::model::create;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use serde_json::Value;
use serde_json::json;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

mod support;

use support::ai_http::{CapturedRequest, serve_responses, serve_sse_sequence};

#[laravel::test]
async fn a_new_assistant_message_streams_with_empty_content(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;

    assert_eq!(message.status, AssistantStatus::Streaming);
    assert_eq!(message.content, "");
    assert!(message.activities.0.is_empty());
    assert!(message.results.0.is_empty());
    Ok(())
}

#[laravel::test]
async fn assistant_frames_serialize_with_a_type_tag(_app: Application) {
    let frame = AssistantFrame::TextDelta {
        message_id: 7,
        delta: "hello".into(),
    };
    assert_eq!(
        serde_json::to_value(&frame).unwrap(),
        json!({ "type": "text_delta", "message_id": 7, "delta": "hello" })
    );
}

#[laravel::test]
async fn assistant_views_omit_internal_fields(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::User,
        status: AssistantStatus::Complete,
        content: "hello",
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;

    let view = AssistantMessageView::from(&message);
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["role"], "user");
    assert!(json.get("user_id").is_none());
    Ok(())
}

#[laravel::test]
async fn results_are_tagged_cards(_app: Application) {
    let result = AssistantResult::Error { message: "nope".into() };
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({ "kind": "error", "message": "nope" })
    );

    let result = AssistantResult::TailoredCv {
        cv_id: 9,
        label: "Rust Engineer at Acme".into(),
        active: false,
    };
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({
            "kind": "tailored_cv",
            "cv_id": 9,
            "label": "Rust Engineer at Acme",
            "active": false
        })
    );
}

async fn scored_pipeline(url: &str, score: f64) -> laravel::Result<Pipeline> {
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let payload = JobPayload {
        title: Some("Rust Engineer".into()),
        company: Some("Acme".into()),
        location: Some("Remote".into()),
        description: Some("Build Rust services.".into()),
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };
    let pipeline = create!(Pipeline {
        url,
        original_url: url,
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(serde_json::to_value(payload)?),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score,
        decision: Decision::Apply,
        archetype: "full_stack",
        confidence: Confidence::High,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": score, "decision": "apply", "archetype": "full_stack",
            "confidence": "high", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;

    Ok(pipeline)
}

#[laravel::test]
async fn search_pipelines_returns_scored_cards(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    scored_pipeline("https://example.com/jobs/rust", 4.2).await?;

    let raw = search_pipelines(
        user.id,
        SearchPipelinesInput {
            query: Some("Rust".into()),
            decision: None,
            status: None,
            min_score: Some(3.0),
            days: Some(30),
            limit: Some(10),
        },
    )
    .await
    .unwrap();

    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "pipelines");
    assert_eq!(value["items"][0]["title"], "Rust Engineer");
    Ok(())
}

#[laravel::test]
async fn scan_tool_defaults_only_when_cv_id_is_omitted(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();
    let mut cv = app::support::cvs::active().await?.unwrap();
    laravel::model::update!(cv { status: Cv::DISABLED }).await?;
    for cv_id in [None, Some(u64::MAX)] {
        let raw = start_scan(
            user.id,
            StartScanInput {
                urls: vec!["https://example.org/jobs/1".into()],
                cv_id,
                force: None,
                max_jobs: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&raw)?["kind"], "error");
    }
    queue.assert_nothing_pushed();

    let raw = start_scan(
        user.id,
        StartScanInput {
            urls: vec!["https://example.org/jobs/1".into()],
            cv_id: Some(cv.id),
            force: None,
            max_jobs: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&raw)?["kind"], "scan_run");
    assert_eq!(ScanRun::query().first_or_fail().await?.cv_id, cv.id);
    Ok(())
}

#[laravel::test]
async fn start_scan_tool_dispatches_a_run_and_returns_a_card(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();

    let raw = start_scan(
        user.id,
        StartScanInput {
            urls: vec!["https://example.com/jobs/1".into()],
            cv_id: None,
            force: None,
            max_jobs: None,
        },
    )
    .await
    .unwrap();

    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "scan_run");
    let run = ScanRun::query().first_or_fail().await?;
    queue.assert_pushed::<app::jobs::RunScan>();
    assert_eq!(value["run"]["scan_run_id"], run.id);
    Ok(())
}

#[laravel::test]
async fn assistant_history_endpoint_returns_the_range(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = message_at(user.id, "inside", ts("2026-12-07T12:00:00Z")).await?;

    _app.get("/admin/assistant/messages?from=2026-12-07T00:00:00Z&to=2026-12-08T00:00:00Z")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("has_more", false)
        .assert_json_path("messages.0.id", message.id);

    Ok(())
}

#[laravel::test]
async fn assistant_history_endpoint_rejects_an_empty_range(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    _app.get("/admin/assistant/messages?from=2026-12-07T00:00:00Z&to=2026-12-07T00:00:00Z")
        .acting_as(&user)
        .await
        .assert_status(400);

    Ok(())
}

#[laravel::test]
async fn a_replayed_tool_call_reuses_the_first_result(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();
    let tool = tools(user.id)
        .into_iter()
        .find(|tool| tool.name == "start_scan")
        .unwrap();
    let input = json!({ "urls": ["https://example.com/jobs/replayed"] });

    let first = tool
        .execute
        .call(aisdk::core::tools::ToolContext::default(), input.clone())
        .await
        .unwrap();
    let second = tool
        .execute
        .call(aisdk::core::tools::ToolContext::default(), input)
        .await
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(ScanRun::query().count().await?, 1);
    queue.assert_pushed_times::<app::jobs::RunScan>(1);

    Ok(())
}

#[laravel::test]
async fn tailor_cv_tool_rejects_an_unevaluated_pipeline(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/unscored",
        original_url: "https://example.com/jobs/unscored",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;

    let raw = tailor_cv(
        user.id,
        PipelineInput {
            pipeline_id: pipeline.id,
        },
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();

    assert_eq!(value["kind"], "error");
    assert!(
        value["message"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("evaluat")
    );

    Ok(())
}

#[laravel::test]
async fn a_tool_keeps_the_laravel_context_when_executed_from_a_spawned_task(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    scored_pipeline("https://example.com/jobs/spawn", 4.0).await?;
    let tool = tools(user.id)
        .into_iter()
        .find(|tool| tool.name == "search_pipelines")
        .unwrap();

    let output = tokio::spawn(async move {
        tool.execute
            .call(aisdk::core::tools::ToolContext::default(), json!({ "limit": 5 }))
            .await
    })
    .await
    .unwrap()
    .unwrap();

    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["kind"], "pipelines");
    Ok(())
}

#[laravel::test]
async fn tools_expose_the_predetermined_abilities(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let names: Vec<_> = tools(user.id).into_iter().map(|tool| tool.name).collect();
    assert_eq!(names, TOOL_NAMES);
    Ok(())
}

#[laravel::test]
async fn get_scan_run_rejects_another_users_run(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: other.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com".into()]),
    })
    .await?;

    let raw = get_scan_run(
        user.id,
        app::services::assistant::tools::ScanRunInput { scan_run_id: run.id },
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "error");
    Ok(())
}

#[laravel::test]
async fn an_active_scan_makes_the_start_tool_return_an_error(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: app::models::ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/jobs/active".into()]),
    })
    .await?;
    let queue = queue::fake();

    let raw = start_scan(
        user.id,
        StartScanInput {
            urls: vec!["https://example.com/jobs/2".into()],
            cv_id: None,
            force: None,
            max_jobs: None,
        },
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "error");
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn get_pipeline_tool_returns_the_card(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = scored_pipeline("https://example.com/jobs/detail", 4.1).await?;

    let raw = get_pipeline(
        user.id,
        PipelineInput {
            pipeline_id: pipeline.id,
        },
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "pipeline");
    assert_eq!(value["item"]["pipeline_id"], pipeline.id);
    Ok(())
}

#[laravel::test]
async fn rescan_tool_dispatches_a_forced_run(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = scored_pipeline("https://example.com/jobs/rescan", 4.0).await?;
    let queue = queue::fake();

    let raw = rescan_pipeline(
        user.id,
        PipelineInput {
            pipeline_id: pipeline.id,
        },
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(value["kind"], "scan_run");
    let run = ScanRun::query().first_or_fail().await?;
    assert!(run.force);
    assert_eq!(run.input.0, vec![pipeline.url]);
    queue.assert_pushed::<app::jobs::RunScan>();
    Ok(())
}

#[laravel::test]
async fn the_prompt_lists_every_tool(_app: Application) {
    for tool in TOOL_NAMES {
        assert!(SYSTEM_PROMPT.contains(tool), "missing ability: {tool}");
    }
    assert!(
        SYSTEM_PROMPT.to_lowercase().contains("never invent"),
        "prompt must forbid invented facts"
    );
}

#[laravel::test]
async fn recent_results_keep_previous_card_ids_for_followups(_app: Application) {
    use app::models::PipelineStatus;

    fn card(id: i64) -> PipelineCard {
        PipelineCard {
            pipeline_id: id,
            url: "https://example.com/jobs/1".into(),
            original_url: "https://example.com/jobs/1".into(),
            source_url: None,
            host: "example.com".into(),
            status: PipelineStatus::Evaluated,
            company: Some("Acme".into()),
            title: Some("Rust Engineer".into()),
            location: None,
            salary: None,
            apply_url: None,
            score: Some(4.2),
            decision: Some(Decision::Apply),
            confidence: Some(Confidence::High),
            summary: Some("Strong fit".into()),
            created_at: laravel::now().timestamp(),
            applied_at: None,
            fetched_at: None,
            evaluated_at: Some(laravel::now().timestamp()),
            display_at: laravel::now().timestamp(),
        }
    }

    let message = AssistantMessageView {
        id: 3,
        role: AssistantRole::Assistant,
        status: AssistantStatus::Complete,
        content: "Found one".into(),
        reasoning: None,
        activities: vec![],
        results: vec![AssistantResult::Pipeline { item: card(42) }],
        error: None,
        created_at: laravel::now().timestamp(),
    };

    let summary = build_recent_results(&[message], 10);
    assert!(summary.contains("pipeline #42"));
    assert!(summary.contains("Rust Engineer"));
}

#[laravel::test]
async fn turn_state_buffers_and_drains_reasoning_and_text(_app: Application) {
    let mut state = AssistantTurnState::new(9);
    state.push_reasoning("thinking");
    state.push_text("hello");
    assert!(!state.should_flush(Duration::from_millis(10)));

    let frames = state.drain_frames();
    assert_eq!(frames.len(), 2);
    assert!(matches!(&frames[0], AssistantFrame::ReasoningDelta { message_id: 9, delta } if delta == "thinking"));
    assert!(matches!(&frames[1], AssistantFrame::TextDelta { message_id: 9, delta } if delta == "hello"));
    assert!(state.reasoning == "thinking");
    assert!(state.text == "hello");
    assert!(state.drain_frames().is_empty());
}

#[laravel::test]
async fn turn_state_flushes_after_200_chars(_app: Application) {
    let mut state = AssistantTurnState::new(9);
    state.push_text(&"a".repeat(201));
    assert!(state.should_flush(Duration::from_millis(1)));
}

#[laravel::test]
async fn turn_state_records_tool_activity_and_results(_app: Application) {
    let mut state = AssistantTurnState::new(9);
    state.tool_started("search_pipelines", serde_json::json!({"query": "Rust"}));
    let result = AssistantResult::Error {
        message: "no matches".into(),
    };
    let raw = serde_json::to_string(&result).unwrap();
    let output = serde_json::Value::String(raw);
    let parsed = state.tool_finished("search_pipelines", &output);

    let replay = state.tool_finished("search_pipelines", &output);

    assert_eq!(parsed, Some(result.clone()));
    assert_eq!(replay, parsed);
    assert_eq!(state.results, vec![result]);
    assert_eq!(state.activities.len(), 1);
    assert_eq!(state.activities[0].tool, "search_pipelines");
    assert!(state.activities[0].output.is_some());
    assert_eq!(state.activities[0].error.as_deref(), Some("no matches"));
}

#[laravel::test]
async fn turn_state_pairs_simultaneous_tool_results_in_order(_app: Application) {
    let mut state = AssistantTurnState::new(9);
    state.tool_started("search_pipelines", json!({"query": "first"}));
    state.tool_started("search_pipelines", json!({"query": "second"}));

    let first = json!({"kind": "error", "message": "first-result"});
    let second = json!({"kind": "error", "message": "second-result"});
    state.tool_finished("search_pipelines", &first);
    assert_eq!(state.activities[0].output, Some(first));
    assert!(state.activities[1].output.is_none());

    state.tool_finished("search_pipelines", &second);
    assert_eq!(state.activities[1].output, Some(second));
}

#[laravel::test]
async fn history_skips_incomplete_assistant_messages(_app: Application) {
    let base = AssistantMessageView {
        id: 1,
        role: AssistantRole::User,
        status: AssistantStatus::Complete,
        content: "hello".into(),
        reasoning: None,
        activities: vec![],
        results: vec![],
        error: None,
        created_at: laravel::now().timestamp(),
    };
    let complete = AssistantMessageView {
        id: 2,
        role: AssistantRole::Assistant,
        status: AssistantStatus::Complete,
        content: "hi".into(),
        ..base.clone()
    };
    let streaming = AssistantMessageView {
        id: 3,
        role: AssistantRole::Assistant,
        status: AssistantStatus::Streaming,
        content: "partial".into(),
        ..base.clone()
    };

    assert_eq!(build_history(&[base, complete, streaming], true).len(), 2);
}

#[laravel::test]
async fn history_replays_completed_assistant_reasoning(_app: Application) {
    use aisdk::core::Message;
    use aisdk::core::language_model::LanguageModelResponseContentType;

    let base = AssistantMessageView {
        id: 1,
        role: AssistantRole::User,
        status: AssistantStatus::Complete,
        content: "hello".into(),
        reasoning: None,
        activities: vec![],
        results: vec![],
        error: None,
        created_at: laravel::now().timestamp(),
    };
    let assistant = AssistantMessageView {
        id: 2,
        role: AssistantRole::Assistant,
        content: "answer".into(),
        reasoning: Some("thought".into()),
        ..base.clone()
    };

    let history = build_history(&[base.clone(), assistant.clone()], true);
    assert_eq!(history.len(), 3);

    match &history[1] {
        Message::Assistant(message) => match &message.content {
            LanguageModelResponseContentType::Reasoning { content, .. } => {
                assert_eq!(content, "thought");
            }
            other => panic!("expected reasoning message, got {other:?}"),
        },
        other => panic!("expected assistant message, got {other:?}"),
    }
    match &history[2] {
        Message::Assistant(message) => match &message.content {
            LanguageModelResponseContentType::Text(content) => assert_eq!(content, "answer"),
            other => panic!("expected text message, got {other:?}"),
        },
        other => panic!("expected assistant message, got {other:?}"),
    }

    let without_reasoning = build_history(&[base, assistant], false);
    assert_eq!(without_reasoning.len(), 2);
    assert!(matches!(
        &without_reasoning[1],
        Message::Assistant(message)
            if matches!(
                &message.content,
                LanguageModelResponseContentType::Text(content) if content == "answer"
            )
    ));
}

#[laravel::test]
async fn progress_and_finish_persist_the_turn(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;
    let mut state = AssistantTurnState::new(message.id);
    state.push_reasoning("thinking");
    state.push_text("hello");

    let progress = persist_progress(&message, &state).await?;
    assert_eq!(progress.content, "hello");
    assert_eq!(progress.reasoning.as_deref(), Some("thinking"));

    let finished = finish_message(&progress, &state, "test/model").await?;
    assert_eq!(finished.status, AssistantStatus::Complete);
    assert_eq!(finished.model.as_deref(), Some("test/model"));
    Ok(())
}

fn openai_chunk(delta: serde_json::Value, finish_reason: Option<&str>) -> String {
    format!(
        "data: {}\n\n",
        json!({
            "id": "chatcmpl-probe",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "test-model",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish_reason }]
        })
    )
}

static INTERRUPTED_BASE_URL: OnceLock<String> = OnceLock::new();
static INTERRUPTED_REQUESTS: Mutex<Option<std::sync::mpsc::Receiver<CapturedRequest>>> = Mutex::new(None);
static REJECTED_BASE_URL: OnceLock<String> = OnceLock::new();
static REJECTED_REQUESTS: Mutex<Option<std::sync::mpsc::Receiver<CapturedRequest>>> = Mutex::new(None);

fn interrupted_stream_app() -> Application {
    let base_url = INTERRUPTED_BASE_URL.get_or_init(|| {
        let step1 = [
            openai_chunk(json!({ "role": "assistant", "content": "working" }), None),
            openai_chunk(
                json!({ "tool_calls": [{ "index": 0, "id": "call_search", "type": "function", "function": { "name": "search_pipelines", "arguments": "{\"limit\":" } }] }),
                None,
            ),
            openai_chunk(
                json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "5}" } }] }),
                None,
            ),
            openai_chunk(json!({}), Some("tool_calls")),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        // A clean stop with no text: the provider never emits a terminal TextEnd.
        let stop = [
            openai_chunk(json!({}), Some("stop")),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();

        let (base_url, requests) = serve_sse_sequence(vec![step1, stop]);
        *INTERRUPTED_REQUESTS.lock().unwrap() = Some(requests);
        base_url
    });

    app::testing::configure()
        .with_env("AI_PROVIDER", "openai")
        .with_env("AI_API_KEY", "synthetic-key")
        .with_env("AI_MODEL", "test-model")
        .with_env("AI_BASE_URL", format!("{base_url}/v1"))
        .with_env("SCAN_FETCHER", "http")
        .create()
}

#[laravel::test(app = interrupted_stream_app)]
async fn interrupted_assistant_turn_finishes(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;
    let broadcasts = broadcast::fake();

    app.job(RunAssistantTurn {
        message_id: message.id,
        ai_revision: None,
    })
    .await
    .assert_failed();

    let message = AssistantMessage::find_or_fail(message.id).await?;
    assert_eq!(message.status, AssistantStatus::Failed);
    let error = message.error.clone().expect("interrupted turn records an error");
    assert!(error.contains("interrupted"), "{error}");
    assert!(!error.contains("synthetic-key"), "{error}");
    assert!(
        message.content.contains("working"),
        "partial text is persisted: {:?}",
        message.content
    );
    assert_eq!(message.activities.0.len(), 1);
    assert_eq!(message.activities.0[0].tool, "search_pipelines");

    let frames = broadcasts.broadcast_named("AssistantStream");
    assert_eq!(frames.last().unwrap().payload["type"], "failed");

    let mut requests = Vec::new();
    if let Some(receiver) = INTERRUPTED_REQUESTS.lock().unwrap().as_ref() {
        while let Ok(request) = receiver.try_recv() {
            requests.push(request);
        }
    }
    assert_eq!(requests.len(), 2);

    Ok(())
}

fn no_key_app() -> Application {
    app::testing::configure()
        .with_env("AI_API_KEY", "")
        .with_env("SCAN_FETCHER", "http")
        .create()
}

fn rejected_stream_app() -> Application {
    let base_url = REJECTED_BASE_URL.get_or_init(|| {
        let rejection = json!({
            "error": {
                "message": "upstream-canary-secret reasoning_content must be passed back"
            }
        })
        .to_string();
        let (base_url, requests) = serve_responses(vec![(400, "application/json", rejection)]);
        *REJECTED_REQUESTS.lock().unwrap() = Some(requests);
        base_url
    });

    app::testing::configure()
        .with_env("AI_PROVIDER", "openai")
        .with_env("AI_API_KEY", "synthetic-key")
        .with_env("AI_MODEL", "test-model")
        .with_env("AI_BASE_URL", format!("{base_url}/v1"))
        .with_env("SCAN_FETCHER", "http")
        .create()
}

#[laravel::test(app = rejected_stream_app)]
async fn rejected_assistant_turn_reports_a_sanitized_provider_error(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;
    let broadcasts = broadcast::fake();

    app.job(RunAssistantTurn {
        message_id: message.id,
        ai_revision: None,
    })
    .await
    .assert_failed();

    let message = AssistantMessage::find_or_fail(message.id).await?;
    assert_eq!(message.status, AssistantStatus::Failed);
    let error = message.error.clone().expect("rejected turn records an error");
    assert_eq!(error, "AI provider rejected the request (HTTP 400).");
    assert!(!error.contains("upstream-canary-secret"), "{error}");

    let frames = broadcasts.broadcast_named("AssistantStream");
    let failed = frames.last().expect("failed frame");
    assert_eq!(failed.payload["type"], "failed");
    assert_eq!(failed.payload["error"], "AI provider rejected the request (HTTP 400).");

    Ok(())
}

#[laravel::test(app = no_key_app)]
async fn a_turn_without_an_ai_key_fails_cleanly(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(app::models::AssistantMessage {
        user_id: user.id,
        role: app::models::AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;
    let broadcasts = broadcast::fake();

    app.job(RunAssistantTurn {
        message_id: message.id,
        ai_revision: None,
    })
    .await
    .assert_failed();

    let message = app::models::AssistantMessage::find_or_fail(message.id).await?;
    assert_eq!(message.status, AssistantStatus::Failed);
    assert!(message.error.is_some());
    let frames = broadcasts.broadcast_named("AssistantStream");
    assert_eq!(frames.last().unwrap().payload["type"], "failed");

    Ok(())
}

fn ts(value: &str) -> Timestamp {
    value.parse().unwrap()
}

async fn message_at(user_id: u64, content: &str, at: Timestamp) -> laravel::Result<AssistantMessage> {
    create!(AssistantMessage {
        user_id,
        role: AssistantRole::User,
        status: AssistantStatus::Complete,
        content,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
        created_at: at,
        updated_at: at,
    })
    .await
}

#[laravel::test]
async fn assistant_history_filters_by_range_and_excludes_other_users(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let other = User::factory().create().await?;
    let from = ts("2026-12-07T00:00:00Z");
    let to = ts("2026-12-08T00:00:00Z");
    let at_from = message_at(user.id, "at from", from).await?;
    let inside = message_at(user.id, "inside", ts("2026-12-07T12:00:00Z")).await?;
    message_at(user.id, "at to", to).await?;
    message_at(user.id, "before", ts("2026-12-06T23:59:59Z")).await?;
    message_at(other.id, "other user", ts("2026-12-07T12:00:00Z")).await?;

    let page = history(user.id, from, to, None).await?;

    let ids: Vec<i64> = page.messages.iter().map(|message| message.id).collect();
    assert_eq!(ids, vec![at_from.id, inside.id]);
    assert!(!page.has_more);
    Ok(())
}

#[laravel::test]
async fn assistant_history_pages_older_messages_without_overlap(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let from = ts("2026-12-07T00:00:00Z");
    let to = ts("2026-12-08T00:00:00Z");
    let at = ts("2026-12-07T12:00:00Z");

    for index in 0..31 {
        message_at(user.id, &format!("message {index}"), at).await?;
    }

    let first = history(user.id, from, to, None).await?;
    assert_eq!(first.messages.len(), 30);
    assert!(first.has_more);

    let oldest_loaded = first.messages[0].id;
    let second = history(user.id, from, to, Some(oldest_loaded)).await?;

    assert_eq!(second.messages.len(), 1);
    assert!(!second.has_more);
    assert!(second.messages[0].id < oldest_loaded);
    Ok(())
}

fn run_card(id: i64) -> ScanRunCard {
    ScanRunCard {
        scan_run_id: id,
        cv_id: 1,
        status: ScanRunStatus::Queued,
        input: vec!["https://example.com".into()],
        force: false,
        max_jobs: 20,
        counts: Default::default(),
        error: None,
        created_at: laravel::now().timestamp(),
        started_at: None,
        finished_at: None,
    }
}

#[laravel::test]
async fn stale_streaming_messages_are_recovered(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
        created_at: ts("2020-01-01T00:00:00Z"),
        updated_at: ts("2020-01-01T00:00:00Z"),
    })
    .await?;
    let broadcasts = broadcast::fake();

    recover_stale(user.id).await?;

    let message = AssistantMessage::find_or_fail(message.id).await?;
    assert_eq!(message.status, AssistantStatus::Failed);
    assert!(message.error.is_some());
    assert!(
        broadcasts
            .broadcast_named("AssistantStream")
            .iter()
            .any(|frame| frame.payload["type"] == "failed")
    );
    Ok(())
}

#[laravel::test]
async fn parse_tool_output_keeps_json_and_surfaces_errors(_app: Application) {
    let success = Value::String(serde_json::to_string(&AssistantResult::ScanRun { run: run_card(7) }).unwrap());
    let (parsed, error) = parse_tool_output(&success);
    assert_eq!(parsed["kind"], "scan_run");
    assert!(error.is_none());

    let (parsed, error) = parse_tool_output(&Value::String("Error: boom".into()));
    assert_eq!(parsed, Value::String("Error: boom".into()));
    assert_eq!(error.as_deref(), Some("boom"));
}

#[laravel::test]
async fn abandoning_a_turn_persists_its_results_and_fails(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let message = create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;
    let mut state = AssistantTurnState::new(message.id);
    state.push_text("partial answer");
    state.tool_started("start_scan", json!({"urls": ["https://example.com"]}));
    state.tool_finished(
        "start_scan",
        &Value::String(serde_json::to_string(&AssistantResult::ScanRun { run: run_card(8) }).unwrap()),
    );

    let failed = abandon_turn(&message, &state, "stream broke").await?;

    assert_eq!(failed.status, AssistantStatus::Failed);
    assert_eq!(failed.content, "partial answer");
    assert_eq!(failed.activities.0.len(), 1);
    assert_eq!(failed.results.0.len(), 1);
    assert_eq!(failed.error.as_deref(), Some("stream broke"));
    Ok(())
}

#[laravel::test]
async fn posting_a_message_saves_both_rows_and_queues_the_turn(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();

    _app.post("/admin/assistant/messages")
        .acting_as(&user)
        .json(json!({ "message": "What should I apply to?" }))
        .await
        .assert_ok()
        .assert_json_path("user_message.content", "What should I apply to?")
        .assert_json_path("assistant_message.status", "streaming");

    queue.assert_pushed_where::<RunAssistantTurn>(|job| job.message_id > 0);

    let messages = AssistantMessage::query().get().await?;
    assert_eq!(messages.len(), 2);
    Ok(())
}

#[laravel::test]
async fn a_second_turn_is_rejected_while_one_streams(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    create!(AssistantMessage {
        user_id: user.id,
        role: AssistantRole::Assistant,
        status: AssistantStatus::Streaming,
        activities: laravel::db::Json(Vec::new()),
        results: laravel::db::Json(Vec::new()),
    })
    .await?;

    _app.post("/admin/assistant/messages")
        .acting_as(&user)
        .json(json!({ "message": "again" }))
        .await
        .assert_status(409);

    Ok(())
}

#[laravel::test]
async fn an_empty_assistant_message_is_rejected(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    _app.post("/admin/assistant/messages")
        .acting_as(&user)
        .json(json!({ "message": "   " }))
        .await
        .assert_status(422);

    Ok(())
}

#[laravel::test]
async fn dashboard_shows_the_assistant_history(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    message_at(user.id, "hello", laravel::now().timestamp()).await?;
    message_at(user.id, "old", ts("2020-01-01T00:00:00Z")).await?;

    _app.get("/admin")
        .acting_as(&user)
        .await
        .assert_inertia()
        .has("assistant_messages")
        .has_count("assistant_messages", 1)
        .equals("assistant_has_more", false);

    Ok(())
}
