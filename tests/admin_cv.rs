#![cfg(not(feature = "standalone"))]

use app::actions::cv_tailoring::save;
use app::models::{Cv, CvType, Pipeline, PipelineStatus, ScanRun, User, WorkType};
use app::services::cv_tailoring::TailoredContent;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

fn cv_payload() -> Value {
    json!({
        "full_name": "Alex Example",
        "role": "Full Stack Engineer",
        "location": "Brookhaven, Exampleland",
        "linkedin_url": "https://linkedin.com/in/alex-example",
        "github_url": "https://github.com/alex-example",
        "summary": "Updated <strong>summary</strong>",
        "work_history": [
            {
                "company": "Paper Lantern",
                "company_url": "https://lantern.example.org",
                "position": "Lead Engineer",
                "tagline": "Library software",
                "location": "Brookhaven",
                "work_type": "remote",
                "start_date": "2023-04",
                "end_date": null,
                "bullets": ["Updated <strong>bullet</strong>"]
            }
        ],
        "skills": [{ "title": "Languages", "items": ["Rust"] }],
        "projects": [{ "name": "Project", "url": "https://example.com", "description": "Description" }],
        "education": [{ "institution": "Meadow College", "location": "Brookhaven", "start_date": "2015", "end_date": "2016", "description": "Information Retrieval" }],
        "certificates": [{ "name": "Cert", "url": "https://example.com/cert" }]
    })
}

#[laravel::test]
async fn cv_admin_routes_require_authentication(app: Application) {
    app.get("/admin/cv").await.assert_redirect_to("/admin/login");
    app.get("/admin/cv/1").await.assert_redirect_to("/admin/login");
    app.get("/admin/cv/1/preview").await.assert_redirect_to("/admin/login");
    app.patch("/admin/cv/1").await.assert_redirect_to("/admin/login");
    app.post("/admin/cv/1/activate")
        .await
        .assert_redirect_to("/admin/login");
    app.delete("/admin/cv/1").await.assert_redirect_to("/admin/login");
}

#[laravel::test]
async fn tailoring_rejects_a_pipeline_without_an_evaluation(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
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

    app.post(format!("/admin/pipelines/{}/tailored-cvs", pipeline.id))
        .acting_as(&admin)
        .from("/admin")
        .await
        .assert_redirect();

    assert_eq!(Cv::query().filter(Cv::pipeline_id.eq(pipeline.id)).count().await?, 0);

    Ok(())
}

#[laravel::test]
async fn pipeline_detail_includes_the_tailored_cv_id(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/tailored",
        original_url: "https://example.com/jobs/tailored",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(json!({ "title": "Rust Engineer", "company": "Acme" })),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;
    let tailored = save(
        &base,
        &pipeline,
        TailoredContent {
            role: "Tailored Engineer".into(),
            summary: "Tailored summary".into(),
            work_history: base.work_history.0.clone(),
            skills: base.skills.0.clone(),
        },
    )
    .await?;

    let response = app
        .get(format!("/admin/pipelines/{}", pipeline.id))
        .acting_as(&admin)
        .await;

    response.assert_ok();
    assert!(
        response.text().contains(&format!("\"tailored_cv_id\":{}", tailored.id)),
        "tailored_cv_id missing from {}",
        response.text()
    );

    Ok(())
}

#[laravel::test]
async fn activating_a_cv_disables_the_previous_one(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let full_stack = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    assert_eq!(full_stack.status, Cv::ACTIVE);

    app.post(format!("/admin/cv/{}/activate", ai.id))
        .acting_as(&admin)
        .await
        .assert_redirect();

    assert_eq!(Cv::find_or_fail(ai.id).await?.status, Cv::ACTIVE);
    assert_eq!(Cv::find_or_fail(full_stack.id).await?.status, Cv::DISABLED);
    assert_eq!(Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?, 1);

    Ok(())
}

#[laravel::test]
async fn cv_index_lists_both_variants(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let base = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let skill_count: usize = base.skills.0.iter().map(|group| group.items.len()).sum();

    let response = app.get("/admin/cv").acting_as(&admin).await;
    let page = response.assert_ok().assert_inertia();

    assert_eq!(page.page().component.as_str(), "admin/Cv/Index");
    page.has_count("cvs", 2)
        .equals("cvs.0.label", "Full Stack Developer")
        .equals("cvs.0.active", true)
        .equals("cvs.0.pipeline_id", None::<u64>)
        .equals("cvs.0.work_entries", base.work_history.0.len())
        .equals("cvs.0.skills", skill_count)
        .equals("cvs.0.projects", base.projects.0.len())
        .has("cvs.0.updated_at")
        .equals("cvs.1.label", "AI Developer")
        .equals("cvs.1.active", false);

    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/index",
        original_url: "https://example.com/jobs/index",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(json!({ "title": "Rust Engineer", "company": "Acme" })),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;
    save(
        &base,
        &pipeline,
        TailoredContent {
            role: "Tailored Engineer".into(),
            summary: "Tailored summary".into(),
            work_history: base.work_history.0.clone(),
            skills: base.skills.0.clone(),
        },
    )
    .await?;

    let response = app.get("/admin/cv").acting_as(&admin).await;
    let page = response.assert_ok().assert_inertia();

    page.has_count("cvs", 3)
        .equals("cvs.2.label", "Tailored · Rust Engineer at Acme")
        .equals("cvs.2.active", false)
        .equals("cvs.2.pipeline_id", pipeline.id);

    Ok(())
}

#[laravel::test]
async fn cv_index_lists_the_active_variant_first(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    app.post(format!("/admin/cv/{}/activate", ai.id))
        .acting_as(&admin)
        .await
        .assert_redirect();

    let response = app.get("/admin/cv").acting_as(&admin).await;
    let page = response.assert_ok().assert_inertia();

    page.has_count("cvs", 2)
        .equals("cvs.0.label", "AI Developer")
        .equals("cvs.0.active", true)
        .equals("cvs.1.label", "Full Stack Developer")
        .equals("cvs.1.active", false);

    Ok(())
}

#[laravel::test]
async fn cv_editor_loads_the_selected_variant(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    let response = app.get(format!("/admin/cv/{}", ai.id)).acting_as(&admin).await;
    let page = response.assert_ok().assert_inertia();

    assert_eq!(page.page().component.as_str(), "admin/Cv/Edit");
    page.equals("cv.cv_type", "ai_developer")
        .equals("label", "AI Developer");

    Ok(())
}

#[laravel::test]
async fn cv_update_saves_scalar_and_nested_fields(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let url = format!("/admin/cv/{}", cv.id);

    app.patch(&url)
        .acting_as(&admin)
        .json(cv_payload())
        .await
        .assert_redirect_to(&url)
        .assert_session_has("status", "CV saved.");

    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    assert_eq!(cv.summary, "Updated <strong>summary</strong>");
    assert_eq!(cv.profile_name, "Full Stack Developer");
    assert_eq!(cv.github_url, "https://github.com/alex-example");
    assert_eq!(cv.work_history.0[0].company_url, "https://lantern.example.org");
    assert_eq!(cv.work_history.0.len(), 1);
    assert_eq!(cv.work_history.0[0].company, "Paper Lantern");
    assert_eq!(cv.work_history.0[0].end_date, None);
    assert_eq!(cv.work_history.0[0].work_type, WorkType::Remote);
    assert_eq!(cv.skills.0[0].items[0], "Rust");

    Ok(())
}

#[laravel::test]
async fn cv_update_rejects_invalid_nested_fields(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let mut payload = cv_payload();
    payload["work_history"][0]["company"] = json!("");

    app.patch(format!("/admin/cv/{}", cv.id))
        .acting_as(&admin)
        .json(payload)
        .await
        .assert_unprocessable()
        .assert_invalid(&["work_history.0.company"]);

    Ok(())
}

#[laravel::test]
async fn cv_update_strips_unsafe_html(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let mut payload = cv_payload();
    payload["summary"] = json!("<script>alert(1)</script>Safe <strong>text</strong>");
    payload["work_history"][0]["bullets"] = json!(["<script>alert(1)</script>Safe <strong>bullet</strong>"]);

    app.patch(format!("/admin/cv/{}", cv.id))
        .acting_as(&admin)
        .json(payload)
        .await
        .assert_redirect();

    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    assert!(!cv.summary.contains("script"));
    assert!(cv.summary.contains("<strong>text</strong>"));
    assert!(!cv.work_history.0[0].bullets[0].contains("script"));
    assert!(cv.work_history.0[0].bullets[0].contains("<strong>bullet</strong>"));

    Ok(())
}

#[laravel::test]
async fn cv_preview_renders_the_selected_variant(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let pdf_link = format!("href=\"/admin/cv/{}/pdf\"", ai.id);

    app.get(format!("/admin/cv/{}/preview", ai.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_see("Applied AI Engineer")
        .assert_see(&pdf_link);

    app.get(format!("/admin/cv/{}/pdf", ai.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_header("content-type", "application/pdf")
        .assert_download("cv.pdf");

    Ok(())
}

#[laravel::test]
async fn deleting_an_inactive_cv_removes_it_when_unreferenced(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    app.delete(format!("/admin/cv/{}", ai.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect_to("/admin/cv")
        .assert_session_has("status", "AI Developer deleted.");

    assert!(Cv::find(ai.id).await?.is_none());

    Ok(())
}

#[laravel::test]
async fn deleting_a_cv_referenced_by_a_scan_run_is_refused(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    let run = create!(ScanRun {
        user_id: admin.id,
        cv_id: ai.id,
        input: laravel::db::Json(vec!["https://example.com/jobs/1".into()]),
    })
    .await?;

    app.delete(format!("/admin/cv/{}", ai.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect_to("/admin/cv")
        .assert_session_has("status", "This CV can't be deleted because scan runs reference it.");

    assert!(Cv::find(ai.id).await?.is_some());
    assert!(ScanRun::find(run.id).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn deleting_the_active_cv_is_refused(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let active = Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).first_or_fail().await?;

    app.delete(format!("/admin/cv/{}", active.id))
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_redirect_to("/admin/cv")
        .assert_session_has("status", "The active CV can't be deleted. Activate another CV first.");

    assert!(Cv::find(active.id).await?.is_some());

    Ok(())
}

#[laravel::test]
async fn deleting_a_missing_cv_returns_404(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;

    app.delete("/admin/cv/999999")
        .acting_as(&admin)
        .await
        .assert_not_found();

    Ok(())
}

#[laravel::test]
async fn unspecified_work_is_not_onsite(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query().first_or_fail().await?;
    let url = format!("/admin/cv/{}", cv.id);
    let mut payload = json!({
        "profile_name": "Clinical", "full_name": "Sam Example", "role": "Nurse", "github_url": "",
        "work_history": [{ "company": "Fern Clinic", "position": "Nurse", "start_date": "2023-01", "bullets": [] }],
        "skills": [], "projects": [{ "name": "Care plan", "description": "Patient guidance" }],
        "education": [{ "institution": "Fern College", "start_date": "2020-01", "end_date": "2022" }],
        "certificates": [{ "name": "First aid" }]
    });
    app.patch(&url)
        .acting_as(&admin)
        .json(payload.clone())
        .await
        .assert_redirect_to(&url);
    let saved = Cv::find_or_fail(cv.id).await?;
    assert_eq!(saved.profile_name, "Clinical");
    assert_eq!(json!(saved.work_history.0[0].work_type), "unspecified");
    assert_eq!(saved.work_history.0[0].company_url, "");
    assert_eq!(saved.summary, "");
    app.get(format!("{url}/preview"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_see("Fern Clinic")
        .assert_see("Care plan")
        .assert_see("First aid")
        .assert_dont_see("Onsite")
        .assert_dont_see("Unspecified")
        .assert_dont_see("href=\"\"")
        .assert_dont_see("class=\"edu-loc\"")
        .assert_dont_see("class=\"summary\"")
        .assert_dont_see("class=\"lines skills\"");
    let pdf = app.get(format!("{url}/pdf")).acting_as(&admin).await;
    assert!(pdf.assert_ok().text().starts_with("%PDF"));

    payload["work_history"][0]["work_type"] = json!("hybrid");
    payload["github_url"] = json!("https://example.org/sam");
    app.patch(&url).acting_as(&admin).json(payload).await.assert_redirect();
    app.get(format!("{url}/preview"))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_see("Hybrid")
        .assert_see("href=\"https://example.org/sam\"")
        .assert_dont_see("class=\"sep\"");
    Ok(())
}

#[laravel::test]
async fn non_https_links_are_rejected(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query().first_or_fail().await?;
    let mut payload = cv_payload();
    payload["github_url"] = json!("http://example.org");
    payload["linkedin_url"] = json!("ftp://example.org");
    payload["work_history"][0]["company_url"] = json!("http://example.org");
    payload["projects"][0]["url"] = json!("javascript:alert(1)");
    payload["certificates"][0]["url"] = json!("http://example.org");
    app.patch(format!("/admin/cv/{}", cv.id))
        .acting_as(&admin)
        .json(payload)
        .await
        .assert_invalid(&[
            "github_url",
            "linkedin_url",
            "work_history.0.company_url",
            "projects.0.url",
            "certificates.0.url",
        ]);
    Ok(())
}

#[laravel::test]
async fn optional_contacts_do_not_relax_identity_or_dates(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query().first_or_fail().await?;
    let url = format!("/admin/cv/{}", cv.id);
    let mut payload = cv_payload();
    payload["work_history"][0]["end_date"] = json!("2023-03");
    payload["education"][0]["end_date"] = json!("2014");
    app.patch(&url)
        .acting_as(&admin)
        .json(payload)
        .await
        .assert_invalid(&["work_history.0.end_date", "education.0.end_date"]);
    let mut payload = cv_payload();
    for key in ["profile_name", "full_name", "role"] {
        payload[key] = json!(" ");
    }
    app.patch(&url)
        .acting_as(&admin)
        .json(payload)
        .await
        .assert_invalid(&["profile_name", "full_name", "role"]);
    Ok(())
}
