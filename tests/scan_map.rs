#![cfg(not(feature = "standalone"))]

use app::models::{Confidence, Cv, CvType, Decision, JobPayload, PageType, Pipeline, PipelineStatus, Scan, User};
use app::services::scan_map::{load, utc_day_range};
use app::support::pipelines::{PipelineCard, host_of};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::time::civil::Date;
use serde_json::json;

fn ts(value: &str) -> Timestamp {
    value.parse().unwrap()
}

async fn pipeline_with_payload(url: &str) -> laravel::Result<Pipeline> {
    let payload = JobPayload {
        title: Some("Senior Rust Engineer".into()),
        company: Some("Acme".into()),
        location: Some("Remote".into()),
        description: None,
        employment_type: None,
        salary: Some("€90k".into()),
        apply_url: Some("https://example.com/apply".into()),
        posted_at: None,
        page_type: PageType::Job,
        raw_text: String::new(),
        extra: Default::default(),
    };

    create!(Pipeline {
        url,
        original_url: url,
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(serde_json::to_value(payload)?),
        error: None::<String>,
        applied_at: Some(ts("2026-12-06T10:30:00Z")),
        fetched_at: Some(ts("2026-12-06T10:05:00Z")),
        created_at: ts("2026-12-06T10:00:00Z"),
        updated_at: ts("2026-12-06T10:10:00Z"),
    })
    .await
}

#[laravel::test]
async fn pipeline_card_uses_the_last_scan_event(_app: Application) -> laravel::Result<()> {
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline_with_payload("https://www.example.com/jobs/1").await?;
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 4.2,
        decision: Decision::Apply,
        archetype: "full_stack",
        confidence: Confidence::High,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 4.2, "decision": "apply", "archetype": "full_stack",
            "confidence": "high", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: ts("2026-12-06T10:20:00Z"),
    })
    .await?;

    let card = PipelineCard::from_pipeline(&pipeline, Some(&scan));

    assert_eq!(card.pipeline_id, pipeline.id);
    assert_eq!(card.host, "example.com");
    assert_eq!(card.applied_at, Some(ts("2026-12-06T10:30:00Z")));
    assert_eq!(card.display_at, ts("2026-12-06T10:20:00Z"));
    assert_eq!(card.evaluated_at, Some(ts("2026-12-06T10:20:00Z")));
    assert_eq!(card.title.as_deref(), Some("Senior Rust Engineer"));
    assert_eq!(card.company.as_deref(), Some("Acme"));
    assert_eq!(card.score, Some(4.2));
    assert_eq!(card.decision, Some(Decision::Apply));

    Ok(())
}

#[laravel::test]
async fn pipeline_card_falls_back_to_fetch_then_creation_time(_app: Application) -> laravel::Result<()> {
    let fetched = pipeline_with_payload("https://example.com/jobs/2").await?;
    let failed = create!(Pipeline {
        url: "https://example.com/jobs/3",
        original_url: "https://example.com/jobs/3",
        source_url: None::<String>,
        status: PipelineStatus::Failed,
        payload: None::<serde_json::Value>,
        error: Some("boom"),
        fetched_at: None::<Timestamp>,
        created_at: ts("2026-12-06T08:00:00Z"),
        updated_at: ts("2026-12-06T08:00:00Z"),
    })
    .await?;

    let fetched_card = PipelineCard::from_pipeline(&fetched, None);
    let failed_card = PipelineCard::from_pipeline(&failed, None);

    assert_eq!(fetched_card.display_at, ts("2026-12-06T10:05:00Z"));
    assert_eq!(failed_card.display_at, ts("2026-12-06T08:00:00Z"));
    assert_eq!(failed_card.host, "example.com");
    assert!(failed_card.title.is_none());

    Ok(())
}

#[laravel::test]
async fn host_of_strips_www_and_handles_garbage(_app: Application) {
    assert_eq!(host_of("https://www.example.com/jobs/1"), "example.com");
    assert_eq!(host_of("https://jobs.lever.co/acme/1"), "jobs.lever.co");
    assert_eq!(host_of("not a url"), "unknown");
}

#[laravel::test]
async fn utc_day_range_is_midnight_to_midnight(_app: Application) -> laravel::Result<()> {
    let date: Date = "2026-12-06".parse()?;
    let (from, to) = utc_day_range(date)?;

    assert_eq!(from, ts("2026-12-06T00:00:00Z"));
    assert_eq!(to, ts("2026-12-07T00:00:00Z"));
    Ok(())
}

#[laravel::test]
async fn load_returns_only_pipelines_updated_in_the_range(_app: Application) -> laravel::Result<()> {
    let inside = pipeline_with_payload("https://example.com/jobs/inside").await?;
    let outside = create!(Pipeline {
        url: "https://example.com/jobs/outside",
        original_url: "https://example.com/jobs/outside",
        source_url: None::<String>,
        status: PipelineStatus::Failed,
        payload: None::<serde_json::Value>,
        error: Some("boom"),
        fetched_at: None::<Timestamp>,
        created_at: ts("2026-12-07T09:00:00Z"),
        updated_at: ts("2026-12-07T09:00:00Z"),
    })
    .await?;

    let cards = load(ts("2026-12-06T09:00:00Z"), ts("2026-12-06T11:00:00Z")).await?;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].pipeline_id, inside.id);
    assert_ne!(cards[0].pipeline_id, outside.id);

    Ok(())
}

fn dashboard_url(from: &str, to: &str) -> String {
    format!("/admin?view=day&from={from}&to={to}")
}

#[laravel::test]
async fn dashboard_lists_every_base_by_stable_id(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let mut active = app::support::cvs::active().await?.unwrap();
    laravel::model::update!(active {
        cv_type: CvType::AiDeveloper
    })
    .await?;
    app.get("/admin")
        .acting_as(&user)
        .await
        .assert_inertia()
        .has_count("cv_options", 2)
        .equals("cv_options.0.id", active.id)
        .equals("cv_options.0.label", "Full Stack Developer")
        .equals("active_base_cv_id", active.id)
        .equals("active_cv_id", active.id);
    Ok(())
}

#[laravel::test]
async fn active_tailored_resolves_parent(app: Application) -> laravel::Result<()> {
    use app::services::cv_tailoring::TailoredContent;

    let user = User::factory().create().await?;
    let parent = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline_with_payload("https://example.com/jobs/active-tailored").await?;
    let tailored = app::actions::cv_tailoring::save(
        &parent,
        &pipeline,
        TailoredContent {
            role: "Tailored role".into(),
            summary: parent.summary.clone(),
            work_history: parent.work_history.0.clone(),
            skills: parent.skills.0.clone(),
        },
    )
    .await?;
    app::support::cvs::activate(&tailored).await?;

    assert_eq!(app::support::cvs::scan_profile().await?.unwrap().id, parent.id);

    app.get("/admin")
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_inertia()
        .equals("active_cv_id", tailored.id)
        .equals("active_base_cv_id", parent.id);

    Ok(())
}

fn empty_app() -> Application {
    app::testing::unseeded().create()
}

#[laravel::test(app = empty_app)]
async fn no_profile_exposes_empty_state(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    let page = app.get("/admin").acting_as(&user).await.assert_ok().assert_inertia();
    page.equals("active_base_cv_id", serde_json::Value::Null)
        .equals("active_cv_id", serde_json::Value::Null)
        .has_count("cv_options", 0);

    Ok(())
}

#[laravel::test]
async fn dashboard_returns_map_entries_for_the_requested_range(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    pipeline_with_payload("https://example.com/jobs/1").await?;

    app.get(dashboard_url("2026-12-06T09:00:00Z", "2026-12-06T11:00:00Z"))
        .acting_as(&user)
        .await
        .assert_inertia()
        .component("admin/Dashboard")
        .has("scan_map.entries")
        .equals("scan_map.view", "day")
        .equals("stats.applied_jobs", 1)
        .equals("scan_map.date_provided", false)
        .has_count("scan_map.entries", 1);

    Ok(())
}

#[laravel::test]
async fn dashboard_applied_count_is_all_time(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    pipeline_with_payload("https://example.com/jobs/applied-inside").await?;

    create!(Pipeline {
        url: "https://example.com/jobs/applied-outside",
        original_url: "https://example.com/jobs/applied-outside",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        applied_at: Some(ts("2026-11-01T10:00:00Z")),
        fetched_at: None::<Timestamp>,
        created_at: ts("2026-11-01T10:00:00Z"),
        updated_at: ts("2026-11-01T10:00:00Z"),
    })
    .await?;

    create!(Pipeline {
        url: "https://example.com/jobs/unapplied-outside",
        original_url: "https://example.com/jobs/unapplied-outside",
        source_url: None::<String>,
        status: PipelineStatus::Failed,
        payload: None::<serde_json::Value>,
        error: Some("old"),
        applied_at: None::<Timestamp>,
        fetched_at: None::<Timestamp>,
        created_at: ts("2026-11-02T10:00:00Z"),
        updated_at: ts("2026-11-02T10:00:00Z"),
    })
    .await?;

    app.get(dashboard_url("2026-12-06T09:00:00Z", "2026-12-06T11:00:00Z"))
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("stats.applied_jobs", 2)
        .has_count("scan_map.entries", 1);

    Ok(())
}

#[laravel::test]
async fn dashboard_lists_applied_timestamps_inside_the_requested_range(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    pipeline_with_payload("https://example.com/jobs/applied-inside").await?;

    for (slug, applied_at) in [
        ("applied-before", "2026-12-06T08:59:59Z"),
        ("applied-at-end", "2026-12-06T11:00:00Z"),
        ("applied-outside", "2026-11-01T10:00:00Z"),
    ] {
        create!(Pipeline {
            url: format!("https://example.com/jobs/{slug}"),
            original_url: format!("https://example.com/jobs/{slug}"),
            source_url: None::<String>,
            status: PipelineStatus::Evaluated,
            payload: None::<serde_json::Value>,
            error: None::<String>,
            applied_at: Some(ts(applied_at)),
            fetched_at: None::<Timestamp>,
            created_at: ts(applied_at),
            updated_at: ts(applied_at),
        })
        .await?;
    }

    app.get(dashboard_url("2026-12-06T09:00:00Z", "2026-12-06T11:00:00Z"))
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("stats.applied_jobs", 4)
        .satisfies("stats.applied_in_range", |values: Vec<String>| {
            values.len() == 1 && values[0].starts_with("2026-12-06T10:30:00")
        });

    Ok(())
}

#[laravel::test]
async fn dashboard_uses_the_client_range_verbatim(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/2025",
        original_url: "https://example.com/jobs/2025",
        source_url: None::<String>,
        status: PipelineStatus::Failed,
        payload: None::<serde_json::Value>,
        error: Some("old"),
        fetched_at: None::<Timestamp>,
        created_at: ts("2025-03-10T10:00:00Z"),
        updated_at: ts("2025-03-10T10:00:00Z"),
    })
    .await?;

    app.get("/admin?view=day&from=2025-03-10T09:00:00Z&to=2025-03-10T11:00:00Z")
        .acting_as(&user)
        .await
        .assert_inertia()
        .satisfies("scan_map.from", |value: String| {
            value.starts_with("2025-03-10T09:00:00")
        })
        .satisfies("scan_map.to", |value: String| value.starts_with("2025-03-10T11:00:00"))
        .has_count("scan_map.entries", 1)
        .satisfies("scan_map.entries", |entries: Vec<serde_json::Value>| {
            entries[0]["pipeline_id"] == pipeline.id
        });

    Ok(())
}

#[laravel::test]
async fn dashboard_falls_back_to_the_date_day_when_the_range_is_invalid(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    pipeline_with_payload("https://example.com/jobs/fallback").await?;
    let invalid = "/admin?view=day&date=2026-12-06&from=2026-12-06T11:00:00Z&to=2026-12-06T09:00:00Z";

    app.get(invalid)
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("scan_map.date_provided", true)
        .satisfies("scan_map.from", |value: String| {
            value.starts_with("2026-12-06T00:00:00")
        })
        .has_count("scan_map.entries", 1);

    app.get("/admin?view=day&date=2026-12-06&from=2026-12-06T09:00:00Z")
        .acting_as(&user)
        .await
        .assert_inertia()
        .satisfies("scan_map.from", |value: String| {
            value.starts_with("2026-12-06T00:00:00")
        })
        .has_count("scan_map.entries", 1);

    Ok(())
}

#[laravel::test]
async fn dashboard_redirects_guests(app: Application) {
    app.get("/admin").await.assert_redirect();
}

#[laravel::test]
async fn dashboard_stats_count_distinct_hosts_and_average_scores(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    for (url, score) in [
        ("https://example.com/jobs/1", 4.0),
        ("https://jobs.lever.co/acme/2", 2.0),
    ] {
        let pipeline = pipeline_with_payload(url).await?;
        create!(Scan {
            pipeline_id: pipeline.id,
            cv_id: cv.id,
            score,
            decision: Decision::Consider,
            archetype: "full_stack",
            confidence: Confidence::Medium,
            summary: "Fit",
            evaluation: laravel::db::Json(serde_json::from_value(json!({
                "score": score, "decision": "consider", "archetype": "full_stack",
                "confidence": "medium", "summary": "Fit",
                "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
                "requirements": [], "next_action": "Review."
            }))?),
            model: "test/model",
            evaluated_at: laravel::now().timestamp(),
        })
        .await?;
    }

    app.get(dashboard_url("2026-12-06T00:00:00Z", "2026-12-07T00:00:00Z"))
        .acting_as(&user)
        .await
        .assert_inertia()
        .satisfies("stats.tracked_sites", |sites: u64| sites == 2)
        .satisfies("stats.average_score", |score: f64| (score - 3.0).abs() < 0.01)
        .satisfies("stats.scans_this_week", |count: u64| count >= 2);

    Ok(())
}

#[laravel::test]
async fn pipeline_detail_returns_the_loaded_scan(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline_with_payload("https://example.com/jobs/detail").await?;
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: cv.id,
        score: 4.2,
        decision: Decision::Apply,
        archetype: "full_stack",
        confidence: Confidence::High,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 4.2, "decision": "apply", "archetype": "full_stack",
            "confidence": "high", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: ts("2026-12-06T10:20:00Z"),
    })
    .await?;

    let response = app
        .get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await;
    response
        .assert_ok()
        .assert_json_path("id", pipeline.id)
        .assert_json_path("payload.title", "Senior Rust Engineer")
        .assert_json_path("scan.score", 4.2);
    assert!(
        response.json()["applied_at"]
            .as_str()
            .is_some_and(|value| value.starts_with("2026-12-06T10:30:00")),
        "the detail carries applied_at"
    );

    Ok(())
}

#[laravel::test]
async fn pipeline_detail_redirects_guests(app: Application) -> laravel::Result<()> {
    let pipeline = pipeline_with_payload("https://example.com/jobs/detail").await?;

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .await
        .assert_redirect();

    Ok(())
}
