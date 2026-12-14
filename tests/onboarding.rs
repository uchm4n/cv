#![cfg(feature = "standalone")]

use std::path::PathBuf;

use app::models::{Cv, LocalWorkspace, OnboardingStep, User};
use app::standalone::handoff::{Destination, issue_at};
use laravel::db;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

const ORIGIN: &str = "http://127.0.0.1:7000";
const GENERATION: &str = "test-generation-0001";

fn config_dir() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "cv-onboarding-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("onboarding fixture config dir");
    dir
}

fn local_app() -> Application {
    app::testing::unseeded()
        .with_env("APP_URL", ORIGIN)
        .with_env("STANDALONE_CONFIG_DIR", config_dir().to_string_lossy().into_owned())
        .with_env("STANDALONE_GENERATION", GENERATION)
        .with_env("CV_DISABLE_STARTUP_REGISTRATION", "1")
        .with_env("AI_API_KEY", "")
        .with_env("SESSION_COOKIE", "cv_local_testfixture")
        .with_env("SESSION_SAME_SITE", "strict")
        .with_env("SESSION_EXPIRE_ON_CLOSE", "true")
        .with_env("SESSION_DRIVER", "database")
        .create()
}

async fn owner(step: &str) -> laravel::Result<User> {
    let owner = User::factory().admin().create().await?;
    let user_id = owner.id;
    let now = laravel::now();
    db::query!(
        "INSERT INTO local_workspaces (id, user_id, password_enabled, session_epoch, onboarding_step, created_at, updated_at) VALUES (1, {user_id}, false, 0, {step}, {now}, {now})"
    )
    .insert()
    .await?;
    Ok(owner)
}

async fn workspace() -> laravel::Result<LocalWorkspace> {
    LocalWorkspace::owner().await
}

fn ticket_for(target: Destination) -> String {
    let binding = laravel::config();
    let paths = binding.section::<app::config::services::RuntimePaths>();
    let dir = paths
        .standalone_config_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(config_dir);
    let generation = paths
        .standalone_generation
        .as_deref()
        .filter(|generation| !generation.is_empty())
        .unwrap_or(GENERATION);
    let url = issue_at(&dir, "127.0.0.1:7000", target, generation).expect("issue ticket");
    url.fragment().expect("fragment ticket").to_owned()
}

fn redeem(app: &Application, ticket: &str) -> laravel::testing::TestRequest {
    app.post("/local/session")
        .header("origin", ORIGIN)
        .json(json!({ "ticket": ticket }))
}

async fn onboarding_page(
    app: &Application,
    owner: &User,
    from: Option<&laravel::testing::TestResponse>,
) -> (laravel::testing::TestResponse, String) {
    let mut request = app.get("/admin/onboarding").acting_as(owner);
    if let Some(from) = from {
        request = request.with_cookies_from(from);
    }
    let response = request.await;
    let page = response.assert_ok().assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Onboarding");
    let attempt = page.page().props["wizard_attempt"]
        .as_str()
        .expect("wizard attempt nonce")
        .to_owned();
    (response, attempt)
}

async fn patch_onboarding(
    app: &Application,
    owner: &User,
    from: &laravel::testing::TestResponse,
    body: Value,
) -> laravel::testing::TestResponse {
    app.patch("/admin/onboarding")
        .acting_as(owner)
        .header("origin", ORIGIN)
        .with_cookies_from(from)
        .json(body)
        .await
}

fn cv_payload(wizard_attempt: Option<&str>) -> Value {
    let mut payload = json!({
        "profile_name": "First Profile",
        "full_name": "Alex Example",
        "role": "Engineer",
        "location": "",
        "linkedin_url": "",
        "github_url": "",
        "summary": "",
        "work_history": [],
        "skills": [],
        "projects": [],
        "education": [],
        "certificates": [],
    });
    if let Some(attempt) = wizard_attempt {
        payload["from_wizard"] = json!(true);
        payload["expected_step"] = json!("profile");
        payload["wizard_attempt"] = json!(attempt);
    }
    payload
}

/// Drive a fresh owner to the Profile step and return the last page
/// response (for cookies) plus the live wizard attempt nonce.
async fn at_profile_step(app: &Application, owner: &User) -> (laravel::testing::TestResponse, String) {
    let (page, _attempt) = onboarding_page(app, owner, None).await;
    let advanced = patch_onboarding(
        app,
        owner,
        &page,
        json!({ "expected_step": "welcome", "action": "next" }),
    )
    .await;
    advanced.assert_redirect();
    assert_eq!(workspace().await.unwrap().onboarding_step, OnboardingStep::Profile);
    onboarding_page(app, owner, Some(&advanced)).await
}

#[laravel::test(app = local_app)]
async fn onboarding_profile_save_is_idempotent(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, attempt) = at_profile_step(&app, &owner).await;

    let first = app
        .post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&page)
        .json(cv_payload(Some(&attempt)))
        .await;
    first.assert_redirect_to("/admin/onboarding");

    let saved = workspace().await?;
    assert_eq!(saved.onboarding_step, OnboardingStep::Ai);

    // Double-click / back-button replay of the same wizard form: the
    // nonce is consumed and the checkpoint has moved, so no second
    // profile is created.
    let replay = app
        .post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&first)
        .json(cv_payload(Some(&attempt)))
        .await;
    replay.assert_redirect();

    let profiles_after_two_submits = Cv::query().count().await?;
    assert_eq!(profiles_after_two_submits, 1);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Ai);

    // Ordinary CV management (no wizard fields) still works afterwards
    // and does not touch wizard state.
    app.post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .json(cv_payload(None))
        .await
        .assert_redirect();
    assert_eq!(Cv::query().count().await?, 2);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Ai);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn skip_all_has_no_fake_profile(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, attempt) = onboarding_page(&app, &owner, None).await;

    // Full skip from Welcome completes setup without a profile.
    let skipped = patch_onboarding(
        &app,
        &owner,
        &page,
        json!({ "expected_step": "welcome", "action": "skip" }),
    )
    .await;
    skipped.assert_redirect_to("/admin");
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Complete);

    // Reopen is explicit and mints a fresh attempt nonce.
    let reopened = patch_onboarding(
        &app,
        &owner,
        &skipped,
        json!({ "expected_step": "complete", "action": "reopen" }),
    )
    .await;
    reopened.assert_redirect_to("/admin/onboarding");
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Welcome);
    let (_page, fresh_attempt) = onboarding_page(&app, &owner, Some(&reopened)).await;
    assert_ne!(fresh_attempt, attempt);

    // Skip every remaining step in turn; still no fake profile.
    let mut last = _page;
    for (expected, action, step) in [
        ("welcome", "next", OnboardingStep::Profile),
        ("profile", "skip", OnboardingStep::Ai),
        ("ai", "skip", OnboardingStep::Browser),
        ("browser", "skip", OnboardingStep::Preferences),
        ("preferences", "finish", OnboardingStep::Complete),
    ] {
        let response = patch_onboarding(
            &app,
            &owner,
            &last,
            json!({ "expected_step": expected, "action": action }),
        )
        .await;
        response.assert_redirect();
        assert_eq!(workspace().await?.onboarding_step, step);
        last = response;
    }

    let skip_all_profile_count = Cv::query().count().await?;
    assert_eq!(skip_all_profile_count, 0);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn completed_workspace_stays_complete(app: Application) -> laravel::Result<()> {
    let _owner = owner("complete").await?;

    let ticket = ticket_for(Destination::Dashboard);
    let relaunch = redeem(&app, &ticket).await;
    relaunch.assert_ok();
    let relaunch_destination = relaunch.text().to_owned();
    assert!(
        relaunch_destination.contains("\"to\":\"/admin\""),
        "{relaunch_destination}"
    );
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Complete);

    // Explicit Settings destination stays the plain settings path.
    let settings_ticket = ticket_for(Destination::Settings);
    redeem(&app, &settings_ticket)
        .await
        .assert_ok()
        .assert_json_path("to", "/admin/settings");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn fresh_owner_relaunch_returns_to_last_checkpoint(app: Application) -> laravel::Result<()> {
    let owner = owner("ai").await?;

    let ticket = ticket_for(Destination::Dashboard);
    redeem(&app, &ticket)
        .await
        .assert_ok()
        .assert_json_path("to", "/admin/onboarding");

    let (page, _attempt) = onboarding_page(&app, &owner, None).await;
    page.assert_ok().assert_inertia().equals("step", "ai");
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Ai);
    Ok(())
}

#[laravel::test(app = local_app)]
async fn stale_onboarding_patch_does_not_advance(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, _attempt) = onboarding_page(&app, &owner, None).await;

    // Expected checkpoint no longer matches: nothing moves.
    patch_onboarding(
        &app,
        &owner,
        &page,
        json!({ "expected_step": "preferences", "action": "next" }),
    )
    .await
    .assert_redirect();
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Welcome);

    // Unknown actions are rejected and also move nothing.
    app.patch("/admin/onboarding")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&page)
        .json(json!({ "expected_step": "welcome", "action": "explode" }))
        .await
        .assert_invalid(&["action"]);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Welcome);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn historic_wizard_form_replay_after_reopen_is_rejected(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, attempt) = at_profile_step(&app, &owner).await;

    let first = app
        .post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&page)
        .json(cv_payload(Some(&attempt)))
        .await;
    first.assert_redirect_to("/admin/onboarding");
    assert_eq!(Cv::query().count().await?, 1);

    // Complete the wizard, reopen it (fresh nonce replaces the old one
    // in the session), and walk back to Profile.
    let mut last = first;
    for (expected, action) in [
        ("ai", "skip"),
        ("browser", "skip"),
        ("preferences", "finish"),
        ("complete", "reopen"),
        ("welcome", "next"),
    ] {
        let response = patch_onboarding(
            &app,
            &owner,
            &last,
            json!({ "expected_step": expected, "action": action }),
        )
        .await;
        response.assert_redirect();
        last = response;
    }
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Profile);

    // The historic completed form carries the consumed nonce: reject.
    app.post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&last)
        .json(cv_payload(Some(&attempt)))
        .await
        .assert_redirect();
    assert_eq!(Cv::query().count().await?, 1);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Profile);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn standalone_root_without_cv_redirects_to_dashboard(app: Application) -> laravel::Result<()> {
    let owner = owner("complete").await?;
    assert_eq!(Cv::query().count().await?, 0);

    app.get("/").acting_as(&owner).await.assert_redirect_to("/admin");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn onboarding_routes_are_owner_only(app: Application) -> laravel::Result<()> {
    let _owner = owner("welcome").await?;
    let other = User::factory().create().await?;

    app.get("/admin/onboarding").acting_as(&other).await.assert_status(403);
    app.patch("/admin/onboarding")
        .acting_as(&other)
        .header("origin", ORIGIN)
        .json(json!({ "expected_step": "welcome", "action": "next" }))
        .await
        .assert_status(403);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Welcome);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn wizard_cv_save_rejects_unknown_branch(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, attempt) = at_profile_step(&app, &owner).await;

    // The CV-store branch mirrors the PATCH allowlist: an unknown branch
    // is a field error and neither creates a profile nor moves the step.
    let mut payload = cv_payload(Some(&attempt));
    payload["branch"] = json!("bogus-branch");
    app.post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&page)
        .json(payload)
        .await
        .assert_invalid(&["branch"]);
    assert_eq!(Cv::query().count().await?, 0);
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Profile);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn pdf_configuration_returns_to_profile(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, _attempt) = at_profile_step(&app, &owner).await;

    // Sanitized panel props ride along for the wizard steps, with no
    // page-level key shadowing the shared flash `status` or `auth`:
    // those stay the shared string/null and user object.
    let props = page.assert_ok().assert_inertia().page().props.clone();
    assert_eq!(props["aiConfigured"], json!(false));
    assert!(props["browserDetected"].is_boolean());
    assert!(props["panels"]["settings"]["revision"].is_number());
    assert!(props["panels"]["providers"].is_array());
    assert!(props["panels"]["security"]["password_enabled"].is_boolean());
    assert!(props["status"].is_null() || props["status"].is_string());
    assert!(props["auth"]["user"].is_object());

    // Configuring AI for a PDF import detours Profile -> Ai; stepping
    // back returns to Profile so the import can be retried there.
    let to_ai = patch_onboarding(
        &app,
        &owner,
        &page,
        json!({ "expected_step": "profile", "action": "next" }),
    )
    .await;
    to_ai.assert_redirect();
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Ai);

    let back = patch_onboarding(&app, &owner, &to_ai, json!({ "expected_step": "ai", "action": "back" })).await;
    back.assert_redirect();
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Profile);

    Ok(())
}

#[laravel::test(app = local_app)]
async fn resume_after_browser_setup(app: Application) -> laravel::Result<()> {
    let owner = owner("browser").await?;

    // Relaunch resumes at the browser checkpoint, not from the start.
    let (page, _attempt) = onboarding_page(&app, &owner, None).await;
    page.assert_ok().assert_inertia().equals("step", "browser");

    let advanced = patch_onboarding(
        &app,
        &owner,
        &page,
        json!({ "expected_step": "browser", "action": "next" }),
    )
    .await;
    advanced.assert_redirect();
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Preferences);

    let (resumed, _attempt) = onboarding_page(&app, &owner, Some(&advanced)).await;
    resumed.assert_ok().assert_inertia().equals("step", "preferences");

    Ok(())
}

#[laravel::test(app = local_app)]
async fn finish_replay_after_complete_is_a_noop(app: Application) -> laravel::Result<()> {
    let owner = owner("welcome").await?;
    let (page, attempt) = at_profile_step(&app, &owner).await;

    let saved = app
        .post("/admin/cv")
        .acting_as(&owner)
        .header("origin", ORIGIN)
        .with_cookies_from(&page)
        .json(cv_payload(Some(&attempt)))
        .await;
    saved.assert_redirect_to("/admin/onboarding");
    assert_eq!(Cv::query().count().await?, 1);

    let mut last = saved;
    for (expected, action) in [("ai", "skip"), ("browser", "skip"), ("preferences", "finish")] {
        let response = patch_onboarding(
            &app,
            &owner,
            &last,
            json!({ "expected_step": expected, "action": action }),
        )
        .await;
        response.assert_redirect();
        last = response;
    }
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Complete);

    // Replaying the finish form (double-click / back button) after
    // completion: the CAS loses, nothing moves, no duplicate profile.
    patch_onboarding(
        &app,
        &owner,
        &last,
        json!({ "expected_step": "preferences", "action": "finish" }),
    )
    .await
    .assert_redirect();
    assert_eq!(workspace().await?.onboarding_step, OnboardingStep::Complete);
    assert_eq!(Cv::query().count().await?, 1);

    Ok(())
}
