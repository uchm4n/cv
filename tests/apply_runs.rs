#![cfg(not(feature = "standalone"))]

use app::models::{ApplyRun, ApplyRunStatus, ApplyRunStep, Cv, Pipeline, PipelineStatus, User};
use app::services::application::files::ApplyFiles;
use app::services::application::{ApplyOutcome, ApplyPhase, ApplySession, ApplyStatus};
use app::support::apply_runs::{ApplyRunCard, recover_stale, set_application_started, set_status};
use app::workflows::{ApplyCommand, ApplyToPipeline, apply_resume_token};
use laravel::model::{create, update};
#[cfg(debug_assertions)]
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};

#[laravel::test]
async fn apply_run_status_active_matches_the_drawer_rules(_app: Application) {
    assert!(ApplyRunStatus::Queued.is_active());
    assert!(ApplyRunStatus::Running.is_active());
    assert!(ApplyRunStatus::NeedsHuman.is_active());
    assert!(!ApplyRunStatus::Ready.is_active());
    assert!(!ApplyRunStatus::Failed.is_active());
    assert!(!ApplyRunStatus::Cancelled.is_active());
}

#[laravel::test]
async fn apply_run_cards_carry_the_timeline(_app: Application) {
    let card = ApplyRunCard {
        apply_run_id: 7,
        pipeline_id: 3,
        status: ApplyRunStatus::Running,
        message: Some("Filling the form".into()),
        error: None,
        current_url: Some("https://example.com/apply".into()),
        steps: vec![
            ApplyRunStep {
                step: "Opened the posting".into(),
                at: 1,
                url: Some("https://example.com/jobs/1".into()),
            },
            ApplyRunStep {
                step: "Clicked the apply entry".into(),
                at: 2,
                url: Some("https://example.com/apply".into()),
            },
        ],
        created_at: "2026-12-06T10:00:00Z".parse::<Timestamp>().unwrap(),
        finished_at: None,
    };

    let value = serde_json::to_value(&card).unwrap();

    assert_eq!(value["apply_run_id"], 7);
    assert_eq!(value["pipeline_id"], 3);
    assert_eq!(value["status"], "running");
    assert_eq!(value["steps"].as_array().unwrap().len(), 2);
    assert_eq!(value["steps"][0]["step"], "Opened the posting");
    assert_eq!(value["steps"][1]["url"], "https://example.com/apply");
}

#[laravel::test]
async fn the_application_latch_is_durable(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<Timestamp>,
    })
    .await?;

    let run = create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
    })
    .await?;

    assert!(!run.application_started);
    let updated_before = pipeline.updated_at;

    set_application_started(run.id, true).await?;

    let run = ApplyRun::find_or_fail(run.id).await?;
    assert!(run.application_started);

    let pipeline = Pipeline::find_or_fail(pipeline.id).await?;
    assert!(
        pipeline.applied_at.is_some(),
        "entering the form marks the pipeline applied"
    );
    assert_eq!(
        pipeline.updated_at, updated_before,
        "the scan map timestamp is untouched"
    );

    set_application_started(run.id, false).await?;
    assert!(
        Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_some(),
        "resetting the per-run latch never clears the pipeline stamp"
    );

    Ok(())
}

async fn queued_run() -> laravel::Result<ApplyRun> {
    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<Timestamp>,
    })
    .await?;

    create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
    })
    .await
}

#[laravel::test]
async fn a_step_without_a_url_keeps_the_last_url(_app: Application) -> laravel::Result<()> {
    use app::support::apply_runs::record_step;

    let run = queued_run().await?;
    record_step(run.id, "Opened the posting", Some("https://example.com/apply".into())).await?;
    record_step(run.id, "Filled 2 fields", None).await?;

    let run = ApplyRun::find_or_fail(run.id).await?;
    assert_eq!(run.current_url.as_deref(), Some("https://example.com/apply"));
    assert_eq!(run.steps.0.len(), 2);
    assert!(run.steps.0[1].url.is_none());
    Ok(())
}

async fn run_with_status(status: ApplyRunStatus) -> laravel::Result<(User, Pipeline, ApplyRun)> {
    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<Timestamp>,
    })
    .await?;

    let run = create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        status,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
    })
    .await?;

    Ok((user, pipeline, run))
}

#[laravel::test]
async fn a_ready_run_marks_the_pipeline_applied(_app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;
    let updated_before = pipeline.updated_at;

    set_status(run.id, ApplyRunStatus::Ready, Some("Filled the form."), None).await?;

    let pipeline = Pipeline::find_or_fail(pipeline.id).await?;
    assert!(pipeline.applied_at.is_some(), "the pipeline is marked applied");
    assert_eq!(
        pipeline.updated_at, updated_before,
        "the scan map timestamp is untouched"
    );
    Ok(())
}

#[laravel::test]
async fn a_cancelled_run_never_marks_the_pipeline_applied(_app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Cancelled).await?;

    set_status(run.id, ApplyRunStatus::Ready, Some("Late ready."), None).await?;

    assert!(Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_none());
    Ok(())
}

#[laravel::test]
async fn a_failed_run_never_marks_the_pipeline_applied(_app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Failed).await?;

    set_status(run.id, ApplyRunStatus::Ready, Some("Late ready."), None).await?;

    assert!(Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_none());
    Ok(())
}

#[laravel::test]
async fn a_repeated_ready_does_not_restamp_the_pipeline(app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;
    set_status(run.id, ApplyRunStatus::Ready, Some("Filled the form."), None).await?;
    let applied_at = Pipeline::find_or_fail(pipeline.id)
        .await?
        .applied_at
        .expect("the first ready stamps it");

    app.travel(1.hours());
    set_status(run.id, ApplyRunStatus::Ready, Some("Replayed ready."), None).await?;

    assert_eq!(
        Pipeline::find_or_fail(pipeline.id).await?.applied_at,
        Some(applied_at),
        "a replayed ready keeps the original apply time"
    );
    Ok(())
}

#[laravel::test]
async fn repeating_the_latch_keeps_the_first_applied_stamp(app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    set_application_started(run.id, true).await?;
    let applied_at = Pipeline::find_or_fail(pipeline.id)
        .await?
        .applied_at
        .expect("the latch stamps it");

    app.travel(1.hours());
    set_application_started(run.id, true).await?;

    assert_eq!(
        Pipeline::find_or_fail(pipeline.id).await?.applied_at,
        Some(applied_at),
        "a repeated latch keeps the original apply time"
    );
    Ok(())
}

#[laravel::test]
async fn a_latch_that_is_already_set_still_stamps_the_pipeline(_app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    let mut run = ApplyRun::find_or_fail(run.id).await?;
    update!(run {
        application_started: true
    })
    .await?;
    assert!(Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_none());

    set_application_started(run.id, true).await?;

    assert!(Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_some());
    Ok(())
}

#[laravel::test]
async fn cancelling_before_the_form_opens_leaves_the_pipeline_retryable(_app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    set_status(run.id, ApplyRunStatus::Cancelled, Some("Cancelled."), None).await?;

    assert!(Pipeline::find_or_fail(pipeline.id).await?.applied_at.is_none());
    Ok(())
}

#[laravel::test]
async fn ready_after_the_latch_keeps_the_latch_timestamp(app: Application) -> laravel::Result<()> {
    let (_, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    set_application_started(run.id, true).await?;
    let applied_at = Pipeline::find_or_fail(pipeline.id)
        .await?
        .applied_at
        .expect("the latch stamps it");

    app.travel(1.hours());
    set_status(run.id, ApplyRunStatus::Ready, Some("Filled the form."), None).await?;

    assert_eq!(
        Pipeline::find_or_fail(pipeline.id).await?.applied_at,
        Some(applied_at),
        "the ready fallback never restamps"
    );
    Ok(())
}

fn session() -> ApplySession {
    ApplySession {
        posting_url: "https://example.com/jobs/posting".into(),
        url: "https://example.com/jobs/apply".into(),
        target_id: None,
        application_started: false,
        system: "You are a careful assistant.".into(),
        files: ApplyFiles {
            cv: "/tmp/cv.pdf".into(),
            cover_letter: None,
        },
        documents: Default::default(),
        last_blocker: None,
    }
}

fn phase(status: ApplyStatus, message: &str) -> ApplyPhase {
    ApplyPhase {
        outcome: ApplyOutcome {
            status,
            message: message.to_string(),
        },
        session: session(),
        cancelled: false,
    }
}

#[laravel::test]
async fn replayed_checks_cannot_restart_a_cancelled_phase(app: Application) -> laravel::Result<()> {
    let row = queued_run().await?;
    set_status(row.id, ApplyRunStatus::Cancelled, Some("Interrupted"), None).await?;
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("check cancelled 1", false)
        .with_step("set phase 1", ())
        .await;
    run.assert_completed();
    set_status(row.id, ApplyRunStatus::Cancelled, Some("Late timeout"), None).await?;
    app::support::apply_runs::set_phase(row.id, 2).await?;
    app::support::apply_runs::record_step(row.id, "Late tool", None).await?;
    app::support::apply_runs::touch_tab(row.id, "late-tab", None).await?;
    set_application_started(row.id, true).await?;
    let row = ApplyRun::find_or_fail(row.id).await?;
    assert!(row.steps.0.is_empty());
    assert!(row.target_id.is_none());
    assert!(Pipeline::find_or_fail(row.pipeline_id).await?.applied_at.is_none());
    assert_eq!(row.phase, 1);
    assert_eq!(row.message.as_deref(), Some("Interrupted"));
    Ok(())
}

#[laravel::test]
async fn a_ready_agent_marks_the_run_ready(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::Ready, "Filled the form."))
        .await;

    run.assert_completed();
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.status, ApplyRunStatus::Ready);
    Ok(())
}

#[laravel::test]
async fn an_interrupted_phase_marks_the_run_failed_with_a_sanitized_error(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step(
            "agent phase 1",
            phase(ApplyStatus::Failed, "AI stream interrupted before a terminal event."),
        )
        .await;

    run.assert_completed();
    let run_row = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(run_row.status, ApplyRunStatus::Failed);
    assert_eq!(
        run_row.error.as_deref(),
        Some("AI stream interrupted before a terminal event.")
    );
    assert!(!run_row.error.unwrap().contains("synthetic-key"));
    Ok(())
}

#[laravel::test]
async fn a_needs_human_run_resumes_to_ready(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;
    let token = apply_resume_token(run_row.id);

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .with_step("agent phase 2", phase(ApplyStatus::Ready, "Done."))
        .await;

    run.assert_waiting_for(&token);
    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.status,
        ApplyRunStatus::NeedsHuman
    );

    run.resume(token, ApplyCommand::Resume { phase: 1 })
        .await
        .assert_completed();
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.status, ApplyRunStatus::Ready);
    Ok(())
}

#[laravel::test]
async fn two_needs_human_phases_resume_on_the_same_inbox(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;
    let token = apply_resume_token(run_row.id);

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "First block."))
        .with_step("agent phase 2", phase(ApplyStatus::NeedsHuman, "Second block."))
        .with_step("agent phase 3", phase(ApplyStatus::Ready, "Done."))
        .await;

    run.assert_waiting_for(&token);

    run.resume(token.clone(), ApplyCommand::Resume { phase: 1 })
        .await
        .assert_waiting_for(&token);
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.phase, 2);

    run.resume(token, ApplyCommand::Resume { phase: 2 })
        .await
        .assert_completed();
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.status, ApplyRunStatus::Ready);
    Ok(())
}

#[laravel::test]
async fn a_stale_phase_resume_is_ignored(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;
    let token = apply_resume_token(run_row.id);

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "First block."))
        .with_step("agent phase 2", phase(ApplyStatus::NeedsHuman, "Second block."))
        .with_step("agent phase 3", phase(ApplyStatus::Ready, "Done."))
        .await;

    run.resume(token.clone(), ApplyCommand::Resume { phase: 1 })
        .await
        .assert_waiting_for(&token);
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.phase, 2);

    // A stale phase-1 resume is ignored: the run keeps waiting at phase 2.
    run.resume(token.clone(), ApplyCommand::Resume { phase: 1 })
        .await
        .assert_waiting_for(&token);
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.phase, 2);

    run.resume(token, ApplyCommand::Resume { phase: 2 })
        .await
        .assert_completed();
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.status, ApplyRunStatus::Ready);
    Ok(())
}

#[laravel::test]
async fn terminal_statuses_are_not_reopened(_app: Application) -> laravel::Result<()> {
    let (user, pipeline, run) = run_with_status(ApplyRunStatus::Ready).await?;
    set_status(run.id, ApplyRunStatus::Running, Some("late"), None).await?;
    assert_eq!(ApplyRun::find_or_fail(run.id).await?.status, ApplyRunStatus::Ready);

    set_status(run.id, ApplyRunStatus::Failed, Some("late"), Some("late")).await?;
    assert_eq!(ApplyRun::find_or_fail(run.id).await?.status, ApplyRunStatus::Ready);

    let run = create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        status: ApplyRunStatus::Failed,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
    })
    .await?;
    set_status(run.id, ApplyRunStatus::Running, Some("late"), None).await?;
    assert_eq!(ApplyRun::find_or_fail(run.id).await?.status, ApplyRunStatus::Failed);

    let before = ApplyRun::find_or_fail(run.id).await?;
    set_status(run.id, ApplyRunStatus::Failed, Some("again"), Some("new error")).await?;
    let after = ApplyRun::find_or_fail(run.id).await?;
    assert_eq!(after.status, ApplyRunStatus::Failed);
    assert_eq!(after.message.as_deref(), Some("again"));
    assert_eq!(after.error.as_deref(), Some("new error"));
    assert_eq!(
        after.finished_at, before.finished_at,
        "a same-status rewrite keeps the finish time"
    );

    Ok(())
}

#[laravel::test]
async fn the_resume_window_expires_to_cancelled(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .await;

    run.assert_waiting_for(apply_resume_token(run_row.id));

    app.travel(1.hours());
    run.advance().await;

    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.status,
        ApplyRunStatus::Cancelled
    );
    Ok(())
}

#[laravel::test]
async fn cancel_is_not_overwritten_by_a_late_phase(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .await;

    run.assert_waiting_for(apply_resume_token(run_row.id));

    laravel::workflow::cancel(run.id()).await?;
    set_status(run_row.id, ApplyRunStatus::Cancelled, Some("Cancelled."), None).await?;

    run.advance().await;

    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.status,
        ApplyRunStatus::Cancelled
    );
    Ok(())
}

#[laravel::test]
async fn prepare_failure_marks_the_run_failed(app: Application) -> laravel::Result<()> {
    let run_row = queued_run().await?;

    for cv in Cv::query().get().await? {
        cv.delete().await?;
    }

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .await;

    run.assert_failed();
    assert_eq!(ApplyRun::find_or_fail(run_row.id).await?.status, ApplyRunStatus::Failed);
    Ok(())
}

#[laravel::test]
async fn a_user_can_read_the_latest_apply_run_in_the_pipeline_detail(app: Application) -> laravel::Result<()> {
    let (user, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run.apply_run_id", run.id);

    Ok(())
}

#[laravel::test]
async fn resume_requires_needs_human(app: Application) -> laravel::Result<()> {
    let (user, pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    app.post(format!("/admin/apply-runs/{}/resume", run.id))
        .acting_as(&user)
        .await
        .assert_conflict();

    for status in [ApplyRunStatus::Ready, ApplyRunStatus::Cancelled] {
        let other = create!(ApplyRun {
            user_id: user.id,
            pipeline_id: pipeline.id,
            status,
            phase: 1,
            steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
        })
        .await?;
        app.post(format!("/admin/apply-runs/{}/resume", other.id))
            .acting_as(&user)
            .await
            .assert_conflict();
    }

    Ok(())
}

#[laravel::test]
async fn apply_auth_walls_require_manual_action_without_local_commands(_app: Application) {
    use app::services::application::browser::{PageSnapshot, blocked_reason};

    let mut snapshot = PageSnapshot {
        url: "https://example.com/apply".into(),
        title: "Apply".into(),
        text: String::new(),
        language: String::new(),
        has_form: false,
        has_password: true,
        has_captcha: false,
        generation: String::new(),
        dialog: None,
        elements: vec![],
    };

    let password = blocked_reason(&snapshot).expect("password wall");
    assert!(password.contains("login"), "{password}");
    assert!(password.contains("manually"), "{password}");
    assert!(password.contains("click Resume"), "{password}");
    assert!(!password.to_ascii_lowercase().contains("scan:login"));

    snapshot.has_password = false;
    snapshot.has_captcha = true;
    let captcha = blocked_reason(&snapshot).expect("captcha wall");
    assert!(captcha.contains("CAPTCHA"), "{captcha}");
    assert!(captcha.contains("manually"), "{captcha}");
    assert!(captcha.contains("click Resume"), "{captcha}");
    assert!(!captcha.to_ascii_lowercase().contains("scan:login"));
}

#[laravel::test]
async fn apply_tools_never_solve_captchas_or_click_final_submit(_app: Application) {
    use app::services::application::browser::{ClickIntent, ClickVerdict, Element, PageSnapshot, click_verdict};
    use app::services::application::prompt::system_prompt;

    let prompt = system_prompt();
    assert!(prompt.contains("Never submit an application."));
    assert!(prompt.contains("Never log in, create an account, enter a password, or solve a CAPTCHA."));
    assert!(prompt.contains("call `done(needs_human, ...)`"));
    assert!(prompt.contains("Solve the CAPTCHA manually, then click Resume."));

    let snapshot = PageSnapshot {
        url: "https://example.com/apply".into(),
        title: "Apply".into(),
        text: String::new(),
        language: String::new(),
        has_form: true,
        has_password: false,
        has_captcha: false,
        generation: "1".into(),
        dialog: None,
        elements: vec![],
    };
    let submit = Element {
        reference: 1,
        kind: "button".into(),
        tag: "button".into(),
        label: "Submit application".into(),
        nearby: String::new(),
        group_label: None,
        name: None,
        value: None,
        required: false,
        checked: false,
        options: vec![],
        href: None,
        apply: false,
        submit: true,
        form_action: None,
        form_method: None,
        form_field_count: 4,
        target: None,
        html: String::new(),
        section: None,
        dom_id: None,
        hidden: false,
        form_index: 0,
    };

    assert!(matches!(
        click_verdict(&submit, Some(ClickIntent::AdvanceStep), true, &snapshot),
        ClickVerdict::Block(_)
    ));
}

#[cfg(unix)]
fn unresponsive_owned_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("cv-apply-runs-unresponsive-owned-{}", std::process::id()))
}

#[cfg(unix)]
fn unresponsive_owned_app() -> Application {
    use std::os::unix::fs::PermissionsExt;

    let dir = unresponsive_owned_dir();
    let _ = std::fs::remove_dir_all(&dir);
    let profile = dir.join("profile");
    std::fs::create_dir_all(&profile).expect("profile fixture");
    let script = dir.join("slow-browser.py");
    std::fs::write(&script, "import time\ntime.sleep(30)\n").expect("slow browser fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("script mode");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
        listener.local_addr().expect("addr").port()
    };

    app::testing::configure()
        .with_env("BROWSER_WINDOW", "visible")
        .with_env("BROWSER_WS_URL", "")
        .with_env("BROWSER_PROFILE_DIR", profile.to_string_lossy().into_owned())
        .with_env("BROWSER_PATH", script.to_string_lossy().into_owned())
        .with_env("BROWSER_DEBUG_PORT", port.to_string())
        .with_env("BROWSER_TIMEOUT_SECONDS", "2")
        .create()
}

#[cfg(unix)]
struct OwnedProcessFixture {
    child: std::process::Child,
    dir: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for OwnedProcessFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
#[laravel::test(app = unresponsive_owned_app)]
async fn resume_and_detail_classify_unresponsive_owned_browser_as_unavailable(app: Application) -> laravel::Result<()> {
    let (profile, script, port) = {
        let config = laravel::config();
        let scan = config.section::<app::config::services::Scan>();
        (
            std::path::PathBuf::from(scan.profile_dir.clone()),
            std::path::PathBuf::from(scan.executable.clone().expect("test browser script")),
            scan.debug_port,
        )
    };
    let fixture = OwnedProcessFixture {
        child: std::process::Command::new("python3")
            .arg(&script)
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--remote-debugging-port={port}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn unresponsive browser fixture"),
        dir: unresponsive_owned_dir(),
    };
    let pid = fixture.child.id();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let started = {
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
        )
        .expect("sysinfo");
        system
            .process(sysinfo::Pid::from(pid as usize))
            .expect("spawned fixture process")
            .start_time()
    };
    let parent = profile.parent().expect("profile parent");
    let identity_path = parent.join(format!(
        ".{}.browser-identity.json",
        profile.file_name().expect("profile name").to_string_lossy()
    ));
    let identity = app::services::browser::BrowserIdentity {
        pid,
        started,
        port,
        profile: profile.clone(),
        browser_id: "UNRESPONSIVE-BROWSER-ID".into(),
    };
    std::fs::write(&identity_path, serde_json::to_vec_pretty(&identity)?).expect("identity fixture");

    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let token = apply_resume_token(run_row.id);
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .await;

    run.assert_waiting_for(&token);
    let mut row = ApplyRun::find_or_fail(run_row.id).await?;
    update!(row {
        target_id: Some("live-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
    })
    .await?;
    let before = ApplyRun::find_or_fail(run_row.id).await?;

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", "unavailable");

    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict()
        .assert_json_path("tab_state", "unavailable")
        .assert_json_path(
            "message",
            "The automation browser is unavailable; check the browser window and retry.",
        );

    let after = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(after.status, ApplyRunStatus::NeedsHuman);
    assert_eq!(after.message.as_deref(), Some("Needs you."));
    assert_eq!(after.message, before.message);
    assert_ne!(
        after.message.as_deref(),
        Some("The application tab was closed. Start Apply again.")
    );
    run.advance().await.assert_waiting_for(&token);
    app.post(format!("/admin/apply-runs/{}/cancel", run_row.id))
        .acting_as(&user)
        .await
        .assert_accepted();
    drop(fixture);
    Ok(())
}

fn missing_browser_app() -> Application {
    let profile = std::env::temp_dir().join(format!("cv-apply-runs-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    app::testing::configure()
        .with_env("BROWSER_WINDOW", "visible")
        .with_env("BROWSER_WS_URL", "")
        .with_env("BROWSER_PROFILE_DIR", profile.to_string_lossy().into_owned())
        .create()
}

#[laravel::test(app = missing_browser_app)]
async fn resume_requires_verified_live_tab_and_persists_tab_lost_evidence(app: Application) -> laravel::Result<()> {
    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let token = apply_resume_token(run_row.id);
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step(
            "agent phase 1",
            phase(
                ApplyStatus::NeedsHuman,
                "Solve the CAPTCHA manually, then click Resume.",
            ),
        )
        .await;

    run.assert_waiting_for(&token);
    let mut row = ApplyRun::find_or_fail(run_row.id).await?;
    update!(row {
        target_id: Some("closed-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
    })
    .await?;
    let before = ApplyRun::find_or_fail(run_row.id).await?;

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run.status", "needs_human")
        .assert_json_path("apply_run_tab", "missing");

    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict()
        .assert_json_path("tab_state", "missing")
        .assert_json_path("message", "The application tab was closed. Start Apply again.");

    let after = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(after.status, ApplyRunStatus::NeedsHuman);
    assert_eq!(
        after.message.as_deref(),
        Some("The application tab was closed. Start Apply again.")
    );
    assert_eq!(after.target_id, before.target_id);
    assert_eq!(after.phase, before.phase);
    run.advance().await.assert_waiting_for(&token);
    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.steps.0.len(),
        before.steps.0.len()
    );

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path(
            "apply_run.message",
            "The application tab was closed. Start Apply again.",
        )
        .assert_json_path("apply_run_tab", "missing");

    app.post(format!("/admin/apply-runs/{}/cancel", run_row.id))
        .acting_as(&user)
        .await
        .assert_accepted();
    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.status,
        ApplyRunStatus::Cancelled
    );
    Ok(())
}

#[laravel::test]
async fn needs_human_stays_reviewable_without_automatic_resubmit(app: Application) -> laravel::Result<()> {
    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let token = apply_resume_token(run_row.id);
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step(
            "agent phase 1",
            phase(
                ApplyStatus::NeedsHuman,
                "The page has a CAPTCHA. Solve it manually, then click Resume.",
            ),
        )
        .await;

    run.assert_waiting_for(&token);
    let before = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(before.status, ApplyRunStatus::NeedsHuman);

    let detail = app
        .get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await;
    detail
        .assert_ok()
        .assert_json_path("apply_run.status", "needs_human")
        .assert_json_path(
            "apply_run.message",
            "The page has a CAPTCHA. Solve it manually, then click Resume.",
        );

    run.advance().await.assert_waiting_for(&token);
    let after = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(after.status, ApplyRunStatus::NeedsHuman);
    assert_eq!(after.phase, before.phase);
    assert_eq!(after.steps.0.len(), before.steps.0.len());

    set_status(run_row.id, ApplyRunStatus::Cancelled, Some("Cancelled."), None).await?;
    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict();
    app.post(format!("/admin/apply-runs/{}/cancel", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict();
    Ok(())
}

#[laravel::test]
async fn resume_returns_conflict_when_no_workflow_is_waiting(app: Application) -> laravel::Result<()> {
    let (user, _pipeline, run) = run_with_status(ApplyRunStatus::NeedsHuman).await?;

    app.post(format!("/admin/apply-runs/{}/resume", run.id))
        .acting_as(&user)
        .await
        .assert_conflict();

    Ok(())
}

#[laravel::test]
async fn cancel_marks_an_active_run_cancelled(app: Application) -> laravel::Result<()> {
    let (user, _pipeline, run) = run_with_status(ApplyRunStatus::Running).await?;

    app.post(format!("/admin/apply-runs/{}/cancel", run.id))
        .acting_as(&user)
        .await
        .assert_accepted();

    assert_eq!(ApplyRun::find_or_fail(run.id).await?.status, ApplyRunStatus::Cancelled);
    Ok(())
}

#[laravel::test]
async fn cancel_rejects_a_finished_run(app: Application) -> laravel::Result<()> {
    let (user, _pipeline, run) = run_with_status(ApplyRunStatus::Ready).await?;

    app.post(format!("/admin/apply-runs/{}/cancel", run.id))
        .acting_as(&user)
        .await
        .assert_conflict();

    Ok(())
}

#[laravel::test]
async fn another_user_cannot_resume_or_cancel(app: Application) -> laravel::Result<()> {
    let (_owner, _pipeline, run) = run_with_status(ApplyRunStatus::NeedsHuman).await?;
    let other = User::factory().create().await?;

    app.post(format!("/admin/apply-runs/{}/resume", run.id))
        .acting_as(&other)
        .await
        .assert_not_found();

    app.post(format!("/admin/apply-runs/{}/cancel", run.id))
        .acting_as(&other)
        .await
        .assert_not_found();

    Ok(())
}

fn unreachable_browser_app() -> Application {
    app::testing::configure()
        .with_env("BROWSER_WINDOW", "visible")
        .with_env("BROWSER_WS_URL", "ws://127.0.0.1:1")
        .create()
}

#[laravel::test(app = unreachable_browser_app)]
async fn resume_rejects_unavailable_browser_without_tab_lost_claim(app: Application) -> laravel::Result<()> {
    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let token = apply_resume_token(run_row.id);
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .await;

    run.assert_waiting_for(&token);
    let mut row = ApplyRun::find_or_fail(run_row.id).await?;
    update!(row {
        target_id: Some("live-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
    })
    .await?;
    let before = ApplyRun::find_or_fail(run_row.id).await?;

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", "unavailable");

    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict()
        .assert_json_path("tab_state", "unavailable")
        .assert_json_path(
            "message",
            "The automation browser is unavailable; check the browser window and retry.",
        );

    let after = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(after.status, ApplyRunStatus::NeedsHuman);
    assert_eq!(after.message.as_deref(), Some("Needs you."));
    assert_eq!(after.message, before.message);
    run.advance().await.assert_waiting_for(&token);
    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.steps.0.len(),
        before.steps.0.len()
    );

    app.post(format!("/admin/apply-runs/{}/cancel", run_row.id))
        .acting_as(&user)
        .await
        .assert_accepted();
    Ok(())
}

#[cfg(debug_assertions)]
#[laravel::test]
async fn resume_rejects_ambiguous_tabs_and_persists_evidence(app: Application) -> laravel::Result<()> {
    use app::services::application::tabs::TabInfo;

    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let token = apply_resume_token(run_row.id);
    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .await;

    run.assert_waiting_for(&token);
    let mut row = ApplyRun::find_or_fail(run_row.id).await?;
    update!(row {
        target_id: Some("gone-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
    })
    .await?;
    let _tabs = app::testing::apply_tabs_override_for(
        run_row.id,
        vec![
            TabInfo {
                target_id: "child-1".into(),
                opener_id: Some("gone-tab".into()),
                url: Some("https://example.com/apply/1".into()),
            },
            TabInfo {
                target_id: "child-2".into(),
                opener_id: Some("gone-tab".into()),
                url: Some("https://example.com/apply/2".into()),
            },
        ],
    );

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", "ambiguous");

    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_conflict()
        .assert_json_path("tab_state", "ambiguous");

    let after = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(after.status, ApplyRunStatus::NeedsHuman);
    assert_eq!(
        after.message.as_deref(),
        Some("More than one page looks like your application. Close the extra tabs in Chrome, then click Resume.")
    );
    run.advance().await.assert_waiting_for(&token);

    app.post(format!("/admin/apply-runs/{}/cancel", run_row.id))
        .acting_as(&user)
        .await
        .assert_accepted();
    assert_eq!(
        ApplyRun::find_or_fail(run_row.id).await?.status,
        ApplyRunStatus::Cancelled
    );
    Ok(())
}

#[laravel::test]
async fn readonly_live_tab_check_is_bounded(_app: Application) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _hold = stream;
            let _ = stop_rx.recv_timeout(std::time::Duration::from_secs(5));
        }
    });
    let settings = app::services::browser::BrowserSettings {
        window: app::services::browser::BrowserWindow::Visible,
        profile_dir: std::path::PathBuf::from("/tmp/cv-readonly-tab-test"),
        executable: None,
        ws_url: Some(format!("ws://127.0.0.1:{port}")),
        debug_port: 7002,
        timeout: std::time::Duration::from_secs(30),
        settle: std::time::Duration::from_millis(10),
        no_sandbox: false,
        user_agent: None,
    };

    #[cfg(debug_assertions)]
    assert!(!app::services::browser::BrowserHandle::has_cached_host(&settings));

    let started = std::time::Instant::now();
    let result = app::services::application::verify_live_tab_readonly(
        &settings,
        Some("tab"),
        Some("https://example.com/jobs/1/apply"),
        "https://example.com/jobs/1",
    )
    .await;

    assert!(result.is_err(), "{result:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "read-only tab check exceeded its bound: {:?}",
        started.elapsed()
    );
    #[cfg(debug_assertions)]
    assert!(
        !app::services::browser::BrowserHandle::has_cached_host(&settings),
        "read-only tab check must not populate the process host cache"
    );
    let _ = stop_tx.send(());
    server.join().ok();
}

#[cfg(debug_assertions)]
#[laravel::test]
async fn a_waiting_run_resumes_to_accepted_and_completes(app: Application) -> laravel::Result<()> {
    use app::services::application::tabs::TabInfo;

    let (user, pipeline, run_row) = run_with_status(ApplyRunStatus::Queued).await?;
    let _queue = queue::fake();

    let run = app
        .workflow(ApplyToPipeline {
            apply_run_id: run_row.id,
            ai_revision: None,
        })
        .with_step("prepare", Some(session()))
        .with_step("agent phase 1", phase(ApplyStatus::NeedsHuman, "Needs you."))
        .with_step("agent phase 2", phase(ApplyStatus::Ready, "Done."))
        .await;

    run.assert_waiting_for(apply_resume_token(run_row.id));

    let mut row = ApplyRun::find_or_fail(run_row.id).await?;
    update!(row {
        workflow_run_id: Some(run.id()),
        target_id: Some("live-tab".to_string()),
        current_url: Some("https://example.com/jobs/1/apply".to_string()),
    })
    .await?;
    let tabs = app::testing::apply_tabs_override_for(
        run_row.id,
        vec![TabInfo {
            target_id: "live-tab".into(),
            opener_id: None,
            url: Some("https://example.com/jobs/1/apply".into()),
        }],
    );

    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", "live");

    app.post(format!("/admin/apply-runs/{}/resume", run_row.id))
        .acting_as(&user)
        .await
        .assert_accepted();

    run.advance().await.assert_completed();
    let ready = ApplyRun::find_or_fail(run_row.id).await?;
    assert_eq!(ready.status, ApplyRunStatus::Ready);
    drop(tabs);
    app.get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&user)
        .await
        .assert_ok()
        .assert_json_path("apply_run_tab", serde_json::Value::Null);
    Ok(())
}

fn ts(value: &str) -> Timestamp {
    value.parse().unwrap()
}

#[laravel::test]
async fn recover_stale_spares_a_live_run_with_a_fresh_updated_at(_app: Application) -> laravel::Result<()> {
    let _broadcasts = laravel::broadcast::fake();

    let user = User::factory().create().await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/1",
        original_url: "https://example.com/jobs/1",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None::<serde_json::Value>,
        error: None::<String>,
        fetched_at: None::<Timestamp>,
    })
    .await?;

    let live = create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        status: ApplyRunStatus::Running,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
        created_at: ts("2020-01-01T00:00:00Z"),
        updated_at: laravel::now().timestamp(),
    })
    .await?;

    let stale = create!(ApplyRun {
        user_id: user.id,
        pipeline_id: pipeline.id,
        status: ApplyRunStatus::Queued,
        phase: 1,
        steps: laravel::db::Json(Vec::<ApplyRunStep>::new()),
        created_at: ts("2020-01-01T00:00:00Z"),
        updated_at: ts("2020-01-01T00:00:00Z"),
    })
    .await?;

    recover_stale(user.id).await?;

    assert_eq!(ApplyRun::find_or_fail(live.id).await?.status, ApplyRunStatus::Running);
    assert_eq!(ApplyRun::find_or_fail(stale.id).await?.status, ApplyRunStatus::Failed);
    Ok(())
}
