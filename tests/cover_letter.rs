#![cfg(not(feature = "standalone"))]

use app::actions::cover_letter::{CoverLetterError, base_cv as scanned_base_cv, create_if_missing, generate, save};
use app::models::{
    Confidence, CoverLetter, CoverLetterContent, Cv, CvType, Decision, Pipeline, PipelineStatus, Scan, User,
};
use app::services::cover_letter::{sanitize, system_prompt};
use app::support::cvs;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::json;

fn content() -> CoverLetterContent {
    CoverLetterContent {
        greeting: "Dear Hiring Team,".into(),
        opening: "Opening paragraph.".into(),
        highlights: vec!["A highlight.".into()],
        body: vec!["A body paragraph.".into()],
        closing: "Closing paragraph.".into(),
    }
}

async fn base_cv() -> laravel::Result<Cv> {
    Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await
}

async fn pipeline(url: &str, status: PipelineStatus) -> laravel::Result<Pipeline> {
    create!(Pipeline {
        url,
        original_url: url,
        source_url: None::<String>,
        status,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await
}

#[laravel::test]
async fn only_one_cover_letter_per_pipeline(_app: Application) -> laravel::Result<()> {
    let base = base_cv().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-unique", PipelineStatus::Fetched).await?;

    let first = create!(CoverLetter {
        pipeline_id: pipeline.id,
        cv_id: base.id,
        full_name: base.full_name.clone(),
        role: base.role.clone(),
        location: base.location.clone(),
        linkedin_url: base.linkedin_url.clone(),
        github_url: base.github_url.clone(),
        content: laravel::db::Json(content()),
    })
    .await?;

    let duplicate = create!(CoverLetter {
        pipeline_id: pipeline.id,
        cv_id: base.id,
        full_name: base.full_name.clone(),
        role: base.role.clone(),
        location: base.location.clone(),
        linkedin_url: base.linkedin_url.clone(),
        github_url: base.github_url.clone(),
        content: laravel::db::Json(content()),
    })
    .await;

    assert!(duplicate.is_err());
    assert_eq!(CoverLetter::query().count().await?, 1);
    assert!(first.id > 0);
    Ok(())
}

#[laravel::test]
async fn sparse_cover_letter_uses_only_supplied_evidence(_app: Application) {
    let prompt = system_prompt();
    assert!(prompt.contains("Include a metric or technology only if the CV supplies it"));
    assert!(prompt.contains("Mention availability, location or remote status only when explicitly supplied"));
    assert!(prompt.contains("Use fewer highlights or none"));
}

#[laravel::test]
async fn the_prompt_carries_the_length_and_fact_rules(_app: Application) {
    let prompt = system_prompt();

    assert!(prompt.contains("250"));
    assert!(prompt.to_ascii_lowercase().contains("never invent"));
    assert!(prompt.to_ascii_lowercase().contains("never submit"));
}

#[laravel::test]
async fn sanitize_keeps_strong_tags_and_drops_empty_or_unsafe_fields(_app: Application) {
    let content = CoverLetterContent {
        greeting: "  Dear <strong>Acme</strong> team,  ".into(),
        opening: "<script>bad()</script>Opening.".into(),
        highlights: vec!["<strong>Rust</strong>".into(), "   ".into()],
        body: vec!["<em>Body</em>".into(), "".into()],
        closing: "  Closing.  ".into(),
    };

    let clean = sanitize(content);

    assert_eq!(clean.greeting, "Dear <strong>Acme</strong> team,");
    assert!(!clean.opening.contains("script"));
    assert!(clean.opening.contains("Opening."));
    assert_eq!(clean.highlights, vec!["<strong>Rust</strong>"]);
    assert_eq!(clean.body, vec!["<em>Body</em>"]);
    assert_eq!(clean.closing, "Closing.");
}

#[laravel::test]
async fn the_base_cv_comes_from_the_scan(_app: Application) -> laravel::Result<()> {
    let active = cvs::active().await?.unwrap();
    let other = Cv::query()
        .filter(Cv::pipeline_id.is_null())
        .filter(Cv::id.ne(active.id))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/letter-base", PipelineStatus::Evaluated).await?;
    let scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: other.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "ai",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 3.0, "decision": "consider", "archetype": "ai",
            "confidence": "medium", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;

    let base = scanned_base_cv(&scan).await.unwrap();

    assert_eq!(base.id, other.id);
    assert_ne!(base.id, active.id);
    Ok(())
}

#[laravel::test]
async fn generating_rejects_an_unevaluated_pipeline(_app: Application) -> laravel::Result<()> {
    let pipeline = pipeline("https://example.com/jobs/letter-unscored", PipelineStatus::Fetched).await?;

    let error = generate(&pipeline).await.unwrap_err();

    assert!(matches!(error, CoverLetterError::MissingEvaluation));
    Ok(())
}

#[laravel::test]
async fn saving_updates_the_one_letter_for_a_pipeline(_app: Application) -> laravel::Result<()> {
    let base = base_cv().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-save", PipelineStatus::Evaluated).await?;
    let first = save(&base, &pipeline, content()).await?;

    let mut changed = content();
    changed.opening = "Changed opening.".into();
    let second = save(&base, &pipeline, changed).await?;

    assert_eq!(first.id, second.id);
    assert_eq!(CoverLetter::query().count().await?, 1);
    assert_eq!(second.content.0.opening, "Changed opening.");
    assert_eq!(second.full_name, base.full_name);
    Ok(())
}

#[laravel::test]
async fn saving_a_letter_for_a_different_base_is_rejected(_app: Application) -> laravel::Result<()> {
    let base = base_cv().await?;
    let other = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/letter-mismatch", PipelineStatus::Evaluated).await?;
    create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: base.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "full_stack",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 3.0, "decision": "consider", "archetype": "full_stack",
            "confidence": "medium", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;
    let letter = save(&base, &pipeline, content()).await?;

    assert!(save(&other, &pipeline, content()).await.is_err());
    assert_eq!(CoverLetter::find_or_fail(letter.id).await?.cv_id, base.id);

    let loaded = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline.id).await?;
    assert!(
        app::actions::cover_letter::generate_with_base(&loaded, &other)
            .await
            .is_err()
    );
    assert_eq!(CoverLetter::find_or_fail(letter.id).await?.cv_id, base.id);

    Ok(())
}

#[laravel::test]
async fn regenerating_with_evaluated_base_replaces_the_stale_letter(_app: Application) -> laravel::Result<()> {
    let base = base_cv().await?;
    let other = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = pipeline("https://example.com/jobs/letter-regen-stale", PipelineStatus::Evaluated).await?;
    let mut scan = create!(Scan {
        pipeline_id: pipeline.id,
        cv_id: base.id,
        score: 3.0,
        decision: Decision::Consider,
        archetype: "full_stack",
        confidence: Confidence::Medium,
        summary: "Strong fit",
        evaluation: laravel::db::Json(serde_json::from_value(json!({
            "score": 3.0, "decision": "consider", "archetype": "full_stack",
            "confidence": "medium", "summary": "Strong fit",
            "dimensions": [], "strengths": [], "gaps": [], "red_flags": [],
            "requirements": [], "next_action": "Apply."
        }))?),
        model: "test/model",
        evaluated_at: laravel::now().timestamp(),
    })
    .await?;
    let letter = save(&base, &pipeline, content()).await?;

    laravel::model::update!(scan { cv_id: other.id }).await?;
    assert!(save(&base, &pipeline, content()).await.is_err());
    assert_eq!(CoverLetter::find_or_fail(letter.id).await?.cv_id, base.id);

    let mut regenerated = content();
    regenerated.opening = "Regenerated opening.".into();
    let replaced = save(&other, &pipeline, regenerated).await?;
    assert_eq!(replaced.id, letter.id);
    assert_eq!(replaced.cv_id, other.id);
    assert_eq!(replaced.content.0.opening, "Regenerated opening.");
    assert_eq!(CoverLetter::query().count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn create_if_missing_keeps_the_existing_letter(_app: Application) -> laravel::Result<()> {
    let base = base_cv().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-create", PipelineStatus::Evaluated).await?;
    let winner = save(&base, &pipeline, content()).await?;

    let mut late = content();
    late.opening = "Late opening.".into();
    let (stored, created) = create_if_missing(&base, &pipeline, late).await?;

    assert!(!created);
    assert_eq!(stored.id, winner.id);
    assert_eq!(stored.content.0.opening, "Opening paragraph.");
    assert_eq!(CoverLetter::query().count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn pipeline_detail_includes_the_cover_letter_id(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let base = base_cv().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-detail", PipelineStatus::Evaluated).await?;
    let letter = save(&base, &pipeline, content()).await?;

    let response = app
        .get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&admin)
        .await;

    response.assert_ok();
    assert!(response.text().contains(&format!("\"cover_letter_id\":{}", letter.id)));
    Ok(())
}

#[laravel::test]
async fn generating_for_an_unevaluated_pipeline_creates_nothing(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-unscored", PipelineStatus::Fetched).await?;

    app.post(format!("/admin/pipelines/{}/cover-letters", pipeline.id))
        .acting_as(&admin)
        .json(json!({}))
        .await
        .assert_status(422);

    assert_eq!(CoverLetter::query().count().await?, 0);
    Ok(())
}

#[laravel::test]
async fn optional_contacts_in_cover_letter(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let mut cv = base_cv().await?;
    cv.role = "Nurse".into();
    cv.location.clear();
    cv.linkedin_url.clear();
    cv.github_url.clear();
    let job = pipeline("https://example.org/nurse", PipelineStatus::Evaluated).await?;
    let letter = save(&cv, &job, content()).await?;
    app.get(format!("/admin/cover-letters/{}", letter.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_see("Nurse")
        .assert_dont_see("href=\"\"")
        .assert_dont_see("class=\"contact\"");
    Ok(())
}

#[laravel::test]
async fn the_cover_letter_renders_and_downloads(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let base = base_cv().await?;
    let pipeline = pipeline("https://example.com/jobs/letter-view", PipelineStatus::Evaluated).await?;
    let letter = save(
        &base,
        &pipeline,
        CoverLetterContent {
            greeting: "Dear Hiring Team,".into(),
            opening: "<strong>Rust</strong> opening.".into(),
            highlights: vec!["<script>bad()</script>Highlight.".into()],
            body: vec!["Body.".into()],
            closing: "Closing.".into(),
        },
    )
    .await?;

    let view = app
        .get(format!("/admin/cover-letters/{}", letter.id))
        .acting_as(&admin)
        .await;

    view.assert_ok()
        .assert_see("Dear Hiring Team,")
        .assert_see("<strong>Rust</strong>")
        .assert_see("Highlight.");
    assert!(!view.text().contains("bad()"));

    app.get(format!("/admin/cover-letters/{}/pdf", letter.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_header("content-type", "application/pdf")
        .assert_download("cover-letter.pdf");

    Ok(())
}
