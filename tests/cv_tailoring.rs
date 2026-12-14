#![cfg(not(feature = "standalone"))]

use std::collections::HashSet;

use app::actions::cv_tailoring::{TailorError, create_if_missing, save, tailor, tailor_with_base};
use app::models::{Cv, CvType, Pipeline, PipelineStatus, SkillGroup};
use app::services::cv_tailoring::{TailoredContent, TailoredDraft, TailoredWorkHistory, apply_draft, system_prompt};
use app::support::cvs;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn tailor_action_rejects_an_unevaluated_pipeline(_app: Application) -> laravel::Result<()> {
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/unloaded",
        original_url: "https://example.com/jobs/unloaded",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;

    let error = tailor(&pipeline).await.unwrap_err();

    assert!(matches!(error, TailorError::MissingEvaluation));

    Ok(())
}

#[laravel::test]
async fn hard_rules_come_first_in_the_system_prompt(_app: Application) {
    let prompt = system_prompt();

    assert!(prompt.starts_with("# HARD RULES"));
    assert!(prompt.to_ascii_lowercase().contains("never submit"));
}

#[laravel::test]
async fn draft_only_reorders_source_bullets_and_discards_invented_skills(_app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let first = &base.work_history.0[0];
    let second = &base.work_history.0[1];
    let first_group = &base.skills.0[0];
    let second_group = &base.skills.0[1];

    let draft = TailoredDraft {
        role: "Staff Rust Engineer".into(),
        summary: "<strong>Rust</strong><script>bad()</script>".into(),
        work_history: vec![
            TailoredWorkHistory {
                bullets: vec![1, 0, 99],
            },
            TailoredWorkHistory { bullets: vec![0] },
        ],
        skills: vec![
            SkillGroup {
                title: second_group.title.clone(),
                items: second_group.items.iter().rev().cloned().collect(),
            },
            SkillGroup {
                title: first_group.title.clone(),
                items: vec![first_group.items[1].clone(), "Kubernetes".into()],
            },
        ],
    };

    let content = apply_draft(&base, &draft);

    assert_eq!(content.role, "Staff Rust Engineer");
    assert!(content.summary.contains("<strong>Rust</strong>"));
    assert!(!content.summary.contains("script"));

    assert_eq!(content.work_history.len(), base.work_history.0.len());
    assert_eq!(content.work_history[0].company, first.company);
    assert_eq!(
        content.work_history[0].bullets,
        vec![first.bullets[1].clone(), first.bullets[0].clone()]
    );
    assert_eq!(content.work_history[1].company, second.company);
    assert_eq!(content.work_history[1].bullets, vec![second.bullets[0].clone()]);
    assert_eq!(content.work_history[2].bullets, base.work_history.0[2].bullets);

    assert_eq!(content.skills[0].title, second_group.title);
    assert_eq!(
        content.skills[1].items[0..2],
        [first_group.items[1].clone(), first_group.items[0].clone()]
    );

    let base_items = base
        .skills
        .0
        .iter()
        .flat_map(|group| group.items.iter().cloned())
        .collect::<HashSet<_>>();
    let tailored_items = content
        .skills
        .iter()
        .flat_map(|group| group.items.iter().cloned())
        .collect::<HashSet<_>>();

    assert_eq!(tailored_items, base_items);
    assert!(!tailored_items.contains("Kubernetes"));

    Ok(())
}

#[laravel::test]
async fn duplicate_employers_keep_their_own_bullets(_app: Application) -> laravel::Result<()> {
    let mut base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    base.work_history.0[1].company = base.work_history.0[0].company.clone();
    let first_bullets = base.work_history.0[0].bullets.clone();
    let second_bullets = base.work_history.0[1].bullets.clone();

    let draft = TailoredDraft {
        role: base.role.clone(),
        summary: base.summary.clone(),
        work_history: vec![
            TailoredWorkHistory { bullets: vec![1] },
            TailoredWorkHistory { bullets: vec![0] },
        ],
        skills: Vec::new(),
    };

    let content = apply_draft(&base, &draft);

    assert_eq!(content.work_history[0].bullets, vec![first_bullets[1].clone()]);
    assert_eq!(content.work_history[1].bullets, vec![second_bullets[0].clone()]);

    Ok(())
}

async fn pipeline(url: &str) -> laravel::Result<Pipeline> {
    create!(Pipeline {
        url,
        original_url: url,
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(json!({ "title": "Rust Engineer", "company": "Acme" })),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await
}

fn content_from(base: &Cv, role: &str) -> TailoredContent {
    TailoredContent {
        role: role.into(),
        summary: "Tailored <strong>summary</strong>".into(),
        work_history: base.work_history.0.clone(),
        skills: base.skills.0.clone(),
    }
}

#[laravel::test]
async fn saving_a_draft_creates_a_disabled_row_and_leaves_the_live_cv_alone(app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/tailor").await?;
    let saved = save(&base, &pipeline, content_from(&base, "Staff Rust Engineer")).await?;

    assert_eq!(saved.status, Cv::DISABLED);
    assert_eq!(saved.pipeline_id, Some(pipeline.id));
    assert_eq!(saved.role, "Staff Rust Engineer");
    assert_eq!(saved.full_name, base.full_name);
    assert_eq!(saved.summary, "Tailored <strong>summary</strong>");
    assert_eq!(saved.work_history.0, base.work_history.0);
    assert_eq!(saved.skills.0, base.skills.0);
    assert_eq!(saved.projects.0, base.projects.0);
    assert_eq!(saved.education.0, base.education.0);
    assert_eq!(saved.certificates.0, base.certificates.0);
    assert_eq!(Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).count().await?, 1);
    assert_eq!(cvs::active().await?.map(|cv| cv.id), Some(base.id));

    app.get("/")
        .await
        .assert_ok()
        .assert_see("Full Stack Engineer")
        .assert_dont_see("Staff Rust Engineer");

    Ok(())
}

#[laravel::test]
async fn regeneration_rejects_a_different_root_without_overwriting_content(_app: Application) -> laravel::Result<()> {
    let base = cvs::active().await?.unwrap();
    let other = cvs::legacy_profile(CvType::AiDeveloper).await?.unwrap();
    let pipeline = pipeline("https://example.org/jobs/cross-root").await?;
    let saved = save(&base, &pipeline, content_from(&base, "Original role")).await?;
    cvs::activate(&other).await?;

    assert!(
        save(&other, &pipeline, content_from(&other, "Wrong role"))
            .await
            .is_err()
    );
    let stored = Cv::find_or_fail(saved.id).await?;
    assert_eq!(stored.base_cv_id, Some(base.id));
    assert_eq!(stored.role, "Original role");
    Ok(())
}

fn offline() -> Application {
    app::testing::configure().with_env("AI_API_KEY", "").create()
}

#[laravel::test(app = offline)]
async fn generation_checks_the_scan_root_before_calling_ai(_app: Application) -> laravel::Result<()> {
    use app::models::{Confidence, Decision, Scan};
    use app::services::job_scan::ai::AiError;

    let base = cvs::active().await?.unwrap();
    let other = cvs::legacy_profile(CvType::AiDeveloper).await?.unwrap();
    let job = pipeline("https://example.org/jobs/scan-root").await?;
    let mut scan = create!(Scan {
        pipeline_id: job.id,
        cv_id: base.id,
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
        model: "example",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;
    save(&base, &job, content_from(&base, "Original")).await?;
    cvs::activate(&other).await?;
    assert!(matches!(tailor(&job).await, Err(TailorError::Ai(AiError::MissingKey))));
    assert!(matches!(
        tailor_with_base(&other, &job).await,
        Err(TailorError::ProfileMismatch)
    ));
    laravel::model::update!(scan { cv_id: other.id }).await?;
    // The scan now pins `other`: regenerating with the pinned base passes the pre-AI gate
    // (and only fails here on the missing AI key), while the stale root still rejects.
    assert!(matches!(tailor(&job).await, Err(TailorError::Ai(AiError::MissingKey))));
    assert!(matches!(
        tailor_with_base(&other, &job).await,
        Err(TailorError::Ai(AiError::MissingKey))
    ));
    assert!(matches!(
        tailor_with_base(&base, &job).await,
        Err(TailorError::ProfileMismatch)
    ));
    Ok(())
}

#[laravel::test]
async fn regenerating_with_evaluated_base_replaces_the_stale_tailored_cv(_app: Application) -> laravel::Result<()> {
    use app::models::{Confidence, Decision, Scan};

    let base = cvs::active().await?.unwrap();
    let other = cvs::legacy_profile(CvType::AiDeveloper).await?.unwrap();
    let job = pipeline("https://example.org/jobs/regen-stale").await?;
    let mut scan = create!(Scan {
        pipeline_id: job.id,
        cv_id: base.id,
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
        model: "example",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;
    let saved = save(&base, &job, content_from(&base, "Original role")).await?;

    laravel::model::update!(scan { cv_id: other.id }).await?;
    assert!(save(&base, &job, content_from(&base, "Wrong role")).await.is_err());
    assert_eq!(Cv::find_or_fail(saved.id).await?.role, "Original role");

    let replaced = save(&other, &job, content_from(&other, "Regenerated role")).await?;
    assert_eq!(replaced.id, saved.id);
    assert_eq!(replaced.base_cv_id, Some(other.id));
    assert_eq!(replaced.role, "Regenerated role");
    assert_eq!(replaced.full_name, other.full_name);
    assert_eq!(Cv::query().filter(Cv::pipeline_id.eq(job.id)).count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn regenerating_preserves_the_row_and_its_status(_app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/regenerate").await?;
    let saved = save(&base, &pipeline, content_from(&base, "First role")).await?;
    cvs::activate(&saved).await?;

    assert_eq!(base.base_id(), Some(base.id));
    assert_eq!(saved.base_cv_id, Some(base.id));
    assert_eq!(saved.profile_name, "Full Stack Developer");
    let again = save(&saved, &pipeline, content_from(&saved, "Second role")).await?;

    assert_eq!(again.base_id(), Some(base.id));
    assert_eq!(again.id, saved.id);
    assert_eq!(again.status, Cv::ACTIVE);
    assert_eq!(again.role, "Second role");
    assert_eq!(Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn scanning_uses_the_base_profile_of_the_active_cv(app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/profile").await?;
    let tailored = save(&base, &pipeline, content_from(&base, "Tailored role")).await?;
    cvs::activate(&tailored).await?;

    let profile = cvs::scan_profile().await?.expect("expected a scan profile");

    assert_eq!(profile.id, base.id);
    assert_eq!(profile.cv_type, base.cv_type);
    assert!(profile.pipeline_id.is_none());

    let admin = app::models::User::factory().admin().create().await?;
    app.delete(format!("/admin/cv/{}", base.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect_to("/admin/cv")
        .assert_session_has("status", "Delete this profile's tailored CVs first.");
    assert!(Cv::find(base.id).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn tailor_with_base_rejects_an_unevaluated_pipeline_before_generating(_app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/tailor-base-unscored",
        original_url: "https://example.com/jobs/tailor-base-unscored",
        source_url: None::<String>,
        status: PipelineStatus::Fetched,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;

    let error = tailor_with_base(&base, &pipeline).await.unwrap_err();

    assert!(matches!(error, TailorError::MissingEvaluation));

    Ok(())
}

#[laravel::test]
async fn tailoring_copies_the_passed_base_profile(_app: Application) -> laravel::Result<()> {
    // tailor_with_base persists through save(), so this covers base copying offline; the AI leg
    // needs a provider.
    let passed = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/tailor-passed-base").await?;

    let saved = save(&passed, &pipeline, content_from(&passed, "AI Engineer")).await?;

    assert_eq!(saved.cv_type, passed.cv_type);
    assert_eq!(saved.full_name, passed.full_name);
    assert_eq!(saved.role, "AI Engineer");

    Ok(())
}

#[laravel::test]
async fn create_if_missing_keeps_the_row_created_elsewhere(_app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/tailor-create").await?;
    let winner = save(&base, &pipeline, content_from(&base, "Manual winner")).await?;

    let (stored, created) = create_if_missing(&base, &pipeline, content_from(&base, "Late generator")).await?;

    assert!(!created);
    assert_eq!(stored.id, winner.id);
    assert_eq!(stored.role, "Manual winner");
    assert_eq!(Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn empty_draft_fields_fall_back_to_the_source_cv(_app: Application) -> laravel::Result<()> {
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let draft = TailoredDraft {
        role: "  ".into(),
        summary: String::new(),
        work_history: Vec::new(),
        skills: Vec::new(),
    };

    let content = apply_draft(&base, &draft);

    assert_eq!(content.role, base.role);
    assert_eq!(content.summary, base.summary);
    assert_eq!(content.work_history, base.work_history.0);
    assert_eq!(content.skills, base.skills.0);

    Ok(())
}
