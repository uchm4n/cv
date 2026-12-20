#![cfg(not(feature = "standalone"))]

use app::models::{Cv, CvType, Decision, ScanRun, ScanRunStatus, User};
use app::services::job_scan::Outcome;
use app::support::scan_runs::{ScanCounts, ScanRunCard};
use laravel::model::create;
use laravel::testing::prelude::*;

fn outcome_evaluated() -> Outcome {
    Outcome::Evaluated {
        pipeline_id: 1,
        scan_id: 2,
        company: "Acme".into(),
        title: "Rust Engineer".into(),
        score: 4.2,
        decision: Decision::Apply,
    }
}

#[laravel::test]
async fn a_new_scan_run_starts_queued_with_zero_counts(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    let run = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;

    assert_eq!(run.status, ScanRunStatus::Queued);
    assert_eq!(run.evaluated, 0);
    assert_eq!(run.max_jobs, 20);
    assert_eq!(ScanRunCard::from(&run).counts.evaluated, 0);

    Ok(())
}

#[laravel::test]
async fn counts_record_every_outcome(_app: Application) {
    let mut counts = ScanCounts::default();
    counts.record(&outcome_evaluated());
    counts.record_failure();
    counts.record_duplicate();

    assert_eq!(counts.evaluated, 1);
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.duplicates, 1);
}

use app::actions::scan_runs::{ScanStartError, active_run, start};
use app::jobs::RunScan;
#[path = "support/job_source.rs"]
mod job_source;
use app::services::job_scan::runs::{execute_scan_run, fail};
use laravel::broadcast;
use laravel::queue;
use laravel::time::Timestamp;

#[laravel::test]
async fn a_late_failure_does_not_erase_completed_scan_results(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query().first_or_fail().await?;
    let queued = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;
    execute_scan_run(queued.clone(), &job_source::one_job(), &cv).await?;
    let run = fail(queued, "late attempt").await?;
    assert_eq!(run.status, ScanRunStatus::Completed);
    assert_eq!(run.evaluated, 1);
    Ok(())
}

#[laravel::test]
async fn executing_a_run_updates_counts_and_broadcasts(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;
    let source = job_source::one_job();
    let broadcasts = broadcast::fake();

    let run = execute_scan_run(run, &source, &cv).await?;

    assert_eq!(run.status, ScanRunStatus::Completed);
    assert_eq!(run.evaluated, 1);
    assert!(run.finished_at.is_some());
    if app::testing::postgres_url().is_some() {
        assert_eq!(source.modes(), ["standard"]);
    } else {
        assert_eq!(source.modes(), ["discover"]);
    }

    let frames = broadcasts.broadcast_named("ScanRunStream");
    let types: Vec<_> = frames
        .iter()
        .map(|frame| frame.payload["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, vec!["started", "progress", "completed"]);
    assert_eq!(frames[0].channels, [format!("private-scan-runs.{}", user.id)]);

    Ok(())
}

fn bad_scan_config_app() -> Application {
    app::testing::configure()
        .with_env("AI_API_KEY", "test-key")
        .with_env("SCAN_FETCHER", "playwright")
        .create()
}

#[laravel::test(app = bad_scan_config_app)]
async fn a_run_with_a_bad_fetcher_config_fails_the_run(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;

    app.job(RunScan {
        scan_run_id: run.id,
        ai_revision: None,
    })
    .await
    .assert_failed();

    let run = ScanRun::find_or_fail(run.id).await?;
    assert_eq!(run.status, ScanRunStatus::Failed);
    assert!(run.error.is_some());

    Ok(())
}

fn valid_scan_form() -> Vec<(&'static str, &'static str)> {
    vec![
        ("urls", "https://example.com/jobs/1\nhttps://example.com/jobs/2"),
        ("cv_type", "full_stack_developer"),
        ("max_jobs", "20"),
    ]
}

#[laravel::test]
async fn ambiguous_legacy_scan_choice_is_rejected(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let _queue = queue::fake();
    let mut ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    laravel::model::update!(ai {
        cv_type: CvType::FullStackDeveloper
    })
    .await?;
    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form(valid_scan_form())
        .await
        .assert_redirect_back_with_errors(&["cv_type"]);
    assert_eq!(ScanRun::query().count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn custom_is_not_a_unique_scan_choice(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let _queue = queue::fake();
    let mut cv = Cv::query().first_or_fail().await?;
    laravel::model::update!(cv {
        cv_type: CvType::Custom
    })
    .await?;
    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form([("urls", "https://example.org/jobs/1"), ("cv_type", "custom")])
        .await
        .assert_redirect_back_with_errors(&["cv_type"]);
    assert_eq!(ScanRun::query().count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn starting_a_scan_creates_a_run_and_dispatches_the_job(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let queue = queue::fake();

    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form(valid_scan_form())
        .await
        .assert_redirect();

    let run = ScanRun::query().first_or_fail().await?;
    assert_eq!(run.status, ScanRunStatus::Queued);
    assert_eq!(
        run.input.0,
        vec!["https://example.com/jobs/1", "https://example.com/jobs/2"]
    );
    queue.assert_pushed_where::<RunScan>(|job| job.scan_run_id == run.id);

    Ok(())
}

#[laravel::test]
async fn scan_uses_selected_base(app: Application) -> laravel::Result<()> {
    use app::services::cv_tailoring::TailoredContent;

    let user = User::factory().create().await?;
    let queue = queue::fake();
    let selected = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let selected_id = selected.id.to_string();

    let pipeline = create!(app::models::Pipeline {
        url: "https://example.com/jobs/selected-tailored",
        original_url: "https://example.com/jobs/selected-tailored",
        source_url: None::<String>,
        status: app::models::PipelineStatus::Evaluated,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<laravel::time::Timestamp>,
    })
    .await?;
    let tailored = app::actions::cv_tailoring::save(
        &selected,
        &pipeline,
        TailoredContent {
            role: "Tailored role".into(),
            summary: selected.summary.clone(),
            work_history: selected.work_history.0.clone(),
            skills: selected.skills.0.clone(),
        },
    )
    .await?;

    for bad_id in [tailored.id.to_string(), "999999".to_string()] {
        let rejected = app
            .post("/admin/scans")
            .acting_as(&user)
            .from("/admin")
            .form([
                ("urls", "https://example.com/jobs/1"),
                ("cv_id", bad_id.as_str()),
                ("max_jobs", "20"),
            ])
            .await;
        rejected.assert_invalid(&["cv_id"]);
    }

    let rejected = app
        .post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form([
            ("urls", "https://example.com/jobs/1"),
            ("cv_id", selected_id.as_str()),
            ("cv_type", "ai_developer"),
        ])
        .await;
    rejected.assert_invalid(&["cv_id"]);

    let rejected = app
        .post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form([("urls", "https://example.com/jobs/1"), ("max_jobs", "20")])
        .await;
    rejected.assert_invalid(&["cv_id"]);
    assert_eq!(ScanRun::query().count().await?, 0);

    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form([
            ("urls", "https://example.com/jobs/1\nhttps://example.com/jobs/2"),
            ("cv_id", selected_id.as_str()),
            ("max_jobs", "20"),
        ])
        .await
        .assert_redirect();

    let run = ScanRun::query().first_or_fail().await?;
    assert_eq!(run.cv_id, selected.id);
    queue.assert_pushed_where::<RunScan>(|job| job.scan_run_id == run.id);

    Ok(())
}

#[laravel::test]
async fn a_second_scan_is_rejected_while_one_is_active(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;
    let queue = queue::fake();

    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form(valid_scan_form())
        .await
        .assert_redirect_back_with_errors(&["urls"]);

    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn rescanning_a_pipeline_creates_a_forced_run(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = create!(app::models::Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: app::models::PipelineStatus::Evaluated,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<laravel::time::Timestamp>,
    })
    .await?;
    let queue = queue::fake();

    app.post(format!("/admin/pipelines/{}/rescans", pipeline.id))
        .acting_as(&user)
        .await
        .assert_redirect();

    let run = ScanRun::query().first_or_fail().await?;
    assert!(run.force);
    assert_eq!(run.input.0, vec![pipeline.url]);
    queue.assert_pushed::<RunScan>();

    Ok(())
}

#[laravel::test]
async fn scan_run_json_is_private_to_its_owner(app: Application) -> laravel::Result<()> {
    let owner = User::factory().create().await?;
    let other = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: owner.id,
        cv_id: cv.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;

    app.get(format!("/admin/scan-runs/{}", run.id))
        .acting_as(&owner)
        .await
        .assert_ok()
        .assert_json_path("status", "queued");

    app.get(format!("/admin/scan-runs/{}", run.id))
        .acting_as(&other)
        .await
        .assert_status(404);

    Ok(())
}

fn ts(value: &str) -> Timestamp {
    value.parse().unwrap()
}

#[laravel::test]
async fn the_action_guard_prevents_a_second_active_run(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;
    let queue = queue::fake();

    let error = start(user.id, &cv, vec!["https://example.com/jobs/2".into()], false, 20)
        .await
        .unwrap_err();

    assert!(matches!(error, ScanStartError::AlreadyRunning));
    queue.assert_nothing_pushed();
    Ok(())
}

#[laravel::test]
async fn stale_runs_are_recovered_and_do_not_block_new_ones(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let stale = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/stale".into()]),
        created_at: ts("2020-01-01T00:00:00Z"),
        updated_at: ts("2020-01-01T00:00:00Z"),
    })
    .await?;
    let recent = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/recent".into()]),
    })
    .await?;
    let broadcasts = broadcast::fake();

    let active = active_run(user.id).await?.unwrap();
    assert_eq!(active.id, recent.id);

    let stale = ScanRun::find_or_fail(stale.id).await?;
    assert_eq!(stale.status, ScanRunStatus::Failed);
    assert!(stale.error.is_some());
    assert!(stale.finished_at.is_some());
    assert!(
        broadcasts
            .broadcast_named("ScanRunStream")
            .iter()
            .any(|frame| frame.payload["type"] == "failed")
    );

    Ok(())
}

#[laravel::test]
async fn the_shared_failure_path_marks_a_running_run_failed(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: user.id,
        cv_id: cv.id,
        status: ScanRunStatus::Running,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;

    let failed = fail(run, "worker died").await?;

    assert_eq!(failed.status, ScanRunStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some("worker died"));
    assert!(failed.finished_at.is_some());
    Ok(())
}

fn no_redis_app() -> Application {
    app::testing::configure()
        .with_env("QUEUE_CONNECTION", "redis")
        .with_env("REDIS_URL", "redis://127.0.0.1:1")
        .create()
}

#[laravel::test(app = no_redis_app)]
async fn a_queue_failure_is_a_form_error_not_a_500(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.post("/admin/scans")
        .acting_as(&user)
        .from("/admin")
        .form(valid_scan_form())
        .await
        .assert_redirect_back_with_errors(&["urls"]);

    let run = ScanRun::query().first_or_fail().await?;
    assert_eq!(run.status, ScanRunStatus::Failed);
    assert!(run.error.is_some());
    Ok(())
}
