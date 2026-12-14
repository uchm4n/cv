#![cfg(not(feature = "standalone"))]

#[cfg(not(feature = "standalone"))]
use std::process::Command;

use app::{
    models::{Confidence, Cv, CvType, Decision, Evaluation, Pipeline, PipelineStatus, Scan, User},
    support::cvs,
    testing,
};
use laravel::{model::create, testing::prelude::*};
use serde_json::{Value, json};

fn empty_app() -> Application {
    testing::unseeded().create()
}

fn payload(profile_name: &str, role: &str) -> Value {
    json!({
        "profile_name": profile_name,
        "full_name": "Alex Example",
        "role": role,
        "location": "",
        "linkedin_url": "",
        "github_url": "",
        "summary": "",
        "work_history": [],
        "skills": [],
        "projects": [],
        "education": [],
        "certificates": [],
    })
}

async fn admin() -> laravel::Result<User> {
    User::factory().admin().create().await
}

#[laravel::test(app = empty_app)]
async fn first_create_activates_once(app: Application) -> laravel::Result<()> {
    let admin = admin().await?;

    let page = app
        .get("/admin/cv/create")
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Cv/Edit");
    page.equals("mode", "create")
        .equals("draft", Value::Null)
        .equals("cv", Value::Null)
        .equals("preview_url", Value::Null);

    let response = app
        .post("/admin/cv")
        .acting_as(&admin)
        .json(payload("First Profile", "Engineer"))
        .await;
    response.assert_redirect();

    let first = Cv::query().first_or_fail().await?;
    response.assert_redirect_to(format!("/admin/cv/{}", first.id));
    assert!(first.is_active());
    assert_eq!(first.profile_name, "First Profile");
    assert_eq!(first.cv_type, CvType::Custom);
    assert_eq!(Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?, 1);
    assert_eq!(cvs::active().await?.unwrap().id, first.id);

    let page = app
        .get(format!("/admin/cv/{}", first.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_inertia();
    page.equals("mode", "edit").equals("cv.id", first.id);

    Ok(())
}

#[laravel::test(app = empty_app)]
async fn second_profile_same_role_is_distinct(app: Application) -> laravel::Result<()> {
    let admin = admin().await?;

    app.post("/admin/cv")
        .acting_as(&admin)
        .json(payload("First Profile", "Engineer"))
        .await
        .assert_redirect();
    let first = Cv::query().first_or_fail().await?;

    let mut second_payload = payload("  Second Profile  ", "Engineer");
    second_payload["id"] = json!(999999);
    second_payload["status"] = json!(1);
    second_payload["cv_type"] = json!("ai_developer");
    second_payload["pipeline_id"] = json!(4242);
    second_payload["base_cv_id"] = json!(first.id);
    app.post("/admin/cv")
        .acting_as(&admin)
        .json(second_payload)
        .await
        .assert_redirect();

    let second = Cv::query()
        .filter(Cv::profile_name.eq("Second Profile"))
        .first_or_fail()
        .await?;
    assert_ne!(second.id, first.id);
    assert_ne!(second.id, 999999);
    assert_eq!(second.role, first.role);
    assert!(!second.is_active());
    assert_eq!(second.pipeline_id, None);
    assert_eq!(second.base_cv_id, None);
    assert_eq!(second.cv_type, CvType::Custom);
    assert_eq!(Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?, 1);
    assert_eq!(cvs::active().await?.unwrap().id, first.id);

    app.delete(format!("/admin/cv/{}", second.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect();
    assert!(Cv::find(second.id).await?.is_none());

    Ok(())
}

#[laravel::test(app = empty_app)]
async fn create_rejects_guests_and_invalid_names(app: Application) -> laravel::Result<()> {
    app.get("/admin/cv/create").await.assert_redirect_to("/admin/login");
    app.post("/admin/cv").await.assert_redirect_to("/admin/login");

    let admin = admin().await?;
    let mut missing = payload("", "Engineer");
    missing.as_object_mut().unwrap().remove("profile_name");
    for invalid in [
        missing,
        payload("   ", "Engineer"),
        payload(&"x".repeat(256), "Engineer"),
    ] {
        app.post("/admin/cv")
            .acting_as(&admin)
            .json(invalid)
            .await
            .assert_invalid(&["profile_name"]);
    }
    assert_eq!(Cv::query().count().await?, 0);

    Ok(())
}

#[laravel::test(app = empty_app)]
async fn referenced_base_cannot_be_deleted(app: Application) -> laravel::Result<()> {
    let admin = admin().await?;
    app.post("/admin/cv")
        .acting_as(&admin)
        .json(payload("Active Profile", "Engineer"))
        .await
        .assert_redirect();
    app.post("/admin/cv")
        .acting_as(&admin)
        .json(payload("Referenced Profile", "Engineer"))
        .await
        .assert_redirect();
    let referenced = Cv::query()
        .filter(Cv::profile_name.eq("Referenced Profile"))
        .first_or_fail()
        .await?;

    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/referenced",
        original_url: "https://example.com/jobs/referenced",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(json!({ "title": "Engineer", "company": "Acme" })),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;
    let evaluation = Evaluation {
        score: 8.0,
        decision: Decision::Apply,
        archetype: "engineer".into(),
        confidence: Confidence::High,
        summary: "Strong fit".into(),
        dimensions: vec![],
        requirements: vec![],
        strengths: vec![],
        gaps: vec![],
        red_flags: vec![],
        next_action: "Apply".into(),
    };
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: referenced.id,
        score: evaluation.score,
        decision: evaluation.decision,
        archetype: evaluation.archetype.clone(),
        confidence: evaluation.confidence,
        summary: evaluation.summary.clone(),
        evaluation: laravel::db::Json(evaluation),
        model: "test/model",
        evaluated_at: laravel::now(),
    })
    .await?;

    app.delete(format!("/admin/cv/{}", referenced.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect_to("/admin/cv")
        .assert_session_has("status", "This CV can't be deleted because scans reference it.");

    assert!(Cv::find(referenced.id).await?.is_some());
    assert!(Scan::find(scan.id).await?.is_some());

    Ok(())
}

// Outside the transaction-rolled test harness: two apps, two pools, one file database.
struct FileDatabase {
    dir: tempfile::TempDir,
    url: String,
}

impl FileDatabase {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.sqlite");
        let url = format!(
            "sqlite://{}?mode=rwc&journal_mode=wal&busy_timeout=5000",
            path.display()
        );
        let db = Self { dir, url };
        #[cfg(not(feature = "standalone"))]
        {
            let output = Command::new(env!("CARGO_BIN_EXE_cv-rust"))
                .args(["migrate", "--force"])
                .current_dir(db.dir.path())
                .env_clear()
                .env("APP_ENV", "testing")
                .env("APP_KEY", "01234567890123456789012345678901")
                .env("CV_TYPE", "full_stack_developer")
                .env("CV_SEED_DIR", "")
                .env("DATABASE_URL", &db.url)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "migrate failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        #[cfg(feature = "standalone")]
        {
            // Standalone builds never boot unmarked: migrate runs as a
            // supervised child with an explicit stdin configuration.
            let runtime =
                app::standalone::assets::prepare(&db.dir.path().join("data")).expect("prepare runtime assets");
            let config = app::standalone::child::ChildConfig {
                executable: std::path::PathBuf::from(env!("CARGO_BIN_EXE_cv-rust")),
                runtime,
                config_file: db.dir.path().join("child.json"),
                overrides: vec![
                    ("APP_ENV".to_owned(), "testing".to_owned()),
                    ("APP_KEY".to_owned(), "01234567890123456789012345678901".to_owned()),
                    ("CV_TYPE".to_owned(), "full_stack_developer".to_owned()),
                    ("CV_SEED_DIR".to_owned(), String::new()),
                    ("DATABASE_URL".to_owned(), db.url.clone()),
                ],
            };
            let mut child =
                app::standalone::child::run("migrate", &["--force"], &config).expect("spawn supervised migrate");
            let status = child.wait().expect("supervised migrate runs");
            assert!(status.success(), "migrate failed: {status}");
        }
        db
    }

    fn app(&self) -> Application {
        app::configure()
            .for_testing(self.dir.path())
            .with_envs([
                ("DATABASE_URL", self.url.as_str()),
                ("CV_SEED_DIR", ""),
                ("CV_TYPE", "full_stack_developer"),
                ("QUEUE_CONNECTION", "sync"),
                ("SESSION_DRIVER", "memory"),
                ("CACHE_STORE", "memory"),
            ])
            .create()
    }
}

#[tokio::test]
async fn concurrent_first_profiles_leave_one_active() -> laravel::Result<()> {
    let db = FileDatabase::new();
    let first_app = db.app();
    let second_app = db.app();

    let admin = first_app.scope(async || User::factory().admin().create().await).await?;

    let first = first_app
        .post("/admin/cv")
        .acting_as(&admin)
        .json(payload("Concurrent One", "Engineer"));
    let second = second_app
        .post("/admin/cv")
        .acting_as(&admin)
        .json(payload("Concurrent Two", "Engineer"));
    let (first_response, second_response) = tokio::join!(first, second);
    first_response.assert_redirect();
    second_response.assert_redirect();

    first_app
        .scope(async || {
            assert_eq!(Cv::query().count().await?, 2);
            assert_eq!(Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?, 1);
            let active = cvs::active().await?.unwrap();
            assert!(["Concurrent One", "Concurrent Two"].contains(&active.profile_name.as_str()));
            Ok::<(), laravel::Error>(())
        })
        .await?;

    Ok(())
}
