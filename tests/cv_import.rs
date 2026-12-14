#[cfg(not(feature = "standalone"))]
use app::models::{
    Certificate, Cv, CvType, Education, Pipeline, PipelineStatus, Project, SkillGroup, User, WorkExperience, WorkType,
};
#[cfg(not(feature = "standalone"))]
use laravel::db::Json;
#[cfg(not(feature = "standalone"))]
use laravel::http::client::Attachment;
#[cfg(not(feature = "standalone"))]
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

#[cfg(not(feature = "standalone"))]
async fn make_cv(pipeline_id: Option<i64>, base_cv_id: Option<u64>) -> laravel::Result<Cv> {
    create!(Cv {
        cv_type: CvType::Custom,
        profile_name: "日本語 プロフィール",
        base_cv_id,
        full_name: "Jürgen 日本語",
        role: "Ingénieur Logiciel",
        location: String::new(),
        linkedin_url: String::new(),
        github_url: "https://github.com/jurgen",
        summary: "Résumé <strong>日本語</strong> über alles.",
        work_history: Json(vec![WorkExperience {
            company: "Papierlaterne GmbH".into(),
            company_url: String::new(),
            position: "Lead Engineer".into(),
            tagline: String::new(),
            location: "Köln".into(),
            work_type: WorkType::Remote,
            start_date: "2023-04".into(),
            end_date: None,
            bullets: vec!["日本語の箇条書き <strong>bullet</strong>".into()],
        }]),
        skills: Json(vec![SkillGroup {
            title: "Sprachen".into(),
            items: vec!["Rust".into(), "日本語".into()],
        }]),
        projects: Json(vec![Project {
            name: "Übersicht".into(),
            url: String::new(),
            description: "Description with ünicode.".into(),
        }]),
        education: Json(vec![Education {
            institution: "Meadow College".into(),
            location: String::new(),
            start_date: "2015".into(),
            end_date: "2019".into(),
            description: String::new(),
        }]),
        certificates: Json(vec![Certificate {
            name: "Certificat".into(),
            url: String::new(),
        }]),
        status: Cv::DISABLED,
        pipeline_id,
    })
    .await
}

fn profile_value() -> Value {
    json!({
        "format": "cv.profile",
        "version": 1,
        "profile": {
            "profile_name": "Imported Ünïcode",
            "full_name": "Jürgen 日本語",
            "role": "Ingénieur Logiciel",
            "location": "",
            "linkedin_url": "",
            "github_url": "https://github.com/jurgen",
            "summary": "Résumé <strong>日本語</strong>",
            "work_history": [{
                "company": "Papierlaterne GmbH",
                "company_url": "",
                "position": "Lead Engineer",
                "tagline": "",
                "location": "Köln",
                "work_type": "remote",
                "start_date": "2023-04",
                "end_date": null,
                "bullets": ["日本語の箇条書き"]
            }],
            "skills": [{ "title": "Sprachen", "items": ["Rust", "日本語"] }],
            "projects": [{ "name": "Übersicht", "url": "", "description": "Description" }],
            "education": [{
                "institution": "Meadow College",
                "location": "",
                "start_date": "2015",
                "end_date": "2019",
                "description": ""
            }],
            "certificates": [{ "name": "Certificat", "url": "" }]
        }
    })
}

#[cfg(not(feature = "standalone"))]
fn draft_handle(response: &laravel::testing::TestResponse) -> String {
    let location = response
        .header("location")
        .expect("import redirects to the create preview");
    location
        .split("draft=")
        .nth(1)
        .expect("redirect carries a draft handle")
        .to_owned()
}

#[cfg(not(feature = "standalone"))]
#[laravel::test]
async fn tailored_export_imports_as_new_base(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let base = make_cv(None, None).await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/export",
        original_url: "https://example.com/jobs/export",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: Some(json!({ "title": "Rust Engineer", "company": "Acme" })),
        error: None::<String>,
        fetched_at: Some(laravel::now().timestamp()),
    })
    .await?;
    let tailored = make_cv(Some(pipeline.id), Some(base.id)).await?;
    let active_before = Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?;

    let export = app
        .get(format!("/admin/cv/{}/export", tailored.id))
        .acting_as(&admin)
        .await;
    export
        .assert_ok()
        .assert_download("cv-profile.json")
        .assert_header("cache-control", "private, no-store")
        .assert_header_contains("content-type", "application/json");

    let file: Value = serde_json::from_str(&export.text()).expect("export is JSON");
    assert_eq!(file["format"], "cv.profile");
    assert_eq!(file["version"], 1);
    for key in ["id", "base_cv_id", "pipeline_id", "status", "user_id", "password"] {
        assert!(file["profile"].get(key).is_none(), "{key} must not be exported");
    }
    assert_eq!(file["profile"]["full_name"], "Jürgen 日本語");
    assert_eq!(file["profile"]["summary"], "Résumé <strong>日本語</strong> über alles.");
    assert_eq!(file["profile"]["linkedin_url"], "");
    assert_eq!(file["profile"]["work_history"][0]["end_date"], Value::Null);
    assert_eq!(file["profile"]["work_history"][0]["company_url"], "");
    assert_eq!(
        file["profile"]["work_history"][0]["bullets"][0],
        "日本語の箇条書き <strong>bullet</strong>"
    );
    assert_eq!(file["profile"]["skills"][0]["items"][1], "日本語");

    let count_before = Cv::query().count().await?;
    let bytes = export.text().into_bytes();
    let import = app
        .post("/admin/cv-imports/json")
        .acting_as(&admin)
        .attach("file", Attachment::from_data(bytes, "cv-profile.json"))
        .await;
    import.assert_redirect_contains("/admin/cv/create?draft=");
    let handle = draft_handle(&import);
    assert_eq!(handle.len(), 64);
    assert_eq!(Cv::query().count().await?, count_before, "preview creates no row");

    let preview = app
        .get(format!("/admin/cv/create?draft={handle}"))
        .acting_as(&admin)
        .with_cookies_from(&import)
        .await;
    let page = preview.assert_ok().assert_inertia();
    assert_eq!(page.page().component.as_str(), "admin/Cv/Edit");
    page.equals("draft.profile_name", "日本語 プロフィール")
        .equals("draft.full_name", "Jürgen 日本語")
        .equals("draft.work_history.0.end_date", Value::Null)
        .equals("draft.work_history.0.company_url", "")
        .equals("draft.skills.0.items.1", "日本語");

    let created_response = app
        .post("/admin/cv")
        .acting_as(&admin)
        .json(file["profile"].clone())
        .await;
    created_response.assert_redirect();

    let created = Cv::query()
        .filter(Cv::profile_name.eq("日本語 プロフィール"))
        .order_by(Cv::id.desc())
        .first_or_fail()
        .await?;
    assert_ne!(created.id, tailored.id);
    assert_ne!(created.id, base.id);
    assert!(created.pipeline_id.is_none() && created.base_cv_id.is_none());
    assert_eq!(created.summary, "Résumé <strong>日本語</strong> über alles.");
    assert_eq!(
        created.work_history.0[0].bullets[0],
        "日本語の箇条書き <strong>bullet</strong>"
    );
    assert_eq!(created.work_history.0[0].end_date, None);
    assert_eq!(Cv::find_or_fail(tailored.id).await?.pipeline_id, Some(pipeline.id));
    assert_eq!(
        Cv::query().filter(Cv::status.eq(Cv::ACTIVE)).count().await?,
        active_before,
        "importing must not change the active selection"
    );

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test]
async fn reject_unknown_profile_fields(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let count_before = Cv::query().count().await?;

    let mut with_id = profile_value();
    with_id["profile"]["id"] = json!(99);
    let mut nested_id = profile_value();
    nested_id["profile"]["work_history"][0]["id"] = json!(7);
    let mut wrong_format = profile_value();
    wrong_format["format"] = json!("cv.other");
    let mut wrong_version = profile_value();
    wrong_version["version"] = json!(2);
    let mut top_level = profile_value();
    top_level["extra"] = json!(true);
    let mut non_https = profile_value();
    non_https["profile"]["github_url"] = json!("http://github.com/jurgen");

    for (label, file) in [
        ("profile id", with_id),
        ("nested id", nested_id),
        ("format", wrong_format),
        ("version", wrong_version),
        ("top level", top_level),
        ("non-https", non_https),
    ] {
        let bytes = serde_json::to_vec(&file).expect("serializes");
        app.post("/admin/cv-imports/json")
            .acting_as(&admin)
            .from("/admin/cv")
            .attach("file", Attachment::from_data(bytes, "profile.json"))
            .await
            .assert_invalid(&["file"]);
        let _ = label;
    }

    let duplicate = br#"{"format":"cv.profile","format":"cv.profile","version":1,"profile":{}}"#;
    app.post("/admin/cv-imports/json")
        .acting_as(&admin)
        .from("/admin/cv")
        .attach("file", Attachment::from_data(duplicate.to_vec(), "profile.json"))
        .await
        .assert_invalid(&["file"]);

    app.post("/admin/cv-imports/json")
        .acting_as(&admin)
        .from("/admin/cv")
        .attach("file", Attachment::from_data(vec![0xff, 0xfe, 0x00], "profile.json"))
        .await
        .assert_invalid(&["file"]);

    assert_eq!(Cv::query().count().await?, count_before);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test]
async fn json_validates_before_preview(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let count_before = Cv::query().count().await?;

    let mut bad_dates = profile_value();
    bad_dates["profile"]["work_history"][0]["end_date"] = json!("2023-03");
    let mut blank_name = profile_value();
    blank_name["profile"]["full_name"] = json!("");

    for file in [bad_dates, blank_name] {
        let bytes = serde_json::to_vec(&file).expect("serializes");
        let response = app
            .post("/admin/cv-imports/json")
            .acting_as(&admin)
            .from("/admin/cv")
            .attach("file", Attachment::from_data(bytes, "profile.json"))
            .await;
        response.assert_invalid(&["file"]);
        assert_eq!(
            Cv::query().count().await?,
            count_before,
            "invalid import creates no row"
        );
    }

    let bytes = serde_json::to_vec(&profile_value()).expect("serializes");
    app.post("/admin/cv-imports/json")
        .acting_as(&admin)
        .from("/admin/cv")
        .attach("file", Attachment::from_data(bytes, "profile.txt"))
        .await
        .assert_invalid(&["file"]);

    app.post("/admin/cv-imports/json")
        .acting_as(&admin)
        .from("/admin/cv")
        .attach("file", Attachment::fake("profile.json", 3000))
        .await
        .assert_invalid(&["file"]);

    app.post("/admin/cv-imports/json")
        .acting_as(&admin)
        .from("/admin/cv")
        .await
        .assert_invalid(&["file"]);

    assert_eq!(Cv::query().count().await?, count_before);

    Ok(())
}

#[cfg(not(feature = "standalone"))]
#[laravel::test]
async fn import_requires_owner(app: Application) -> laravel::Result<()> {
    let owner = User::factory().admin().create().await?;
    let other = User::factory().admin().create().await?;

    app.get("/admin/cv/1/export").await.assert_redirect_to("/admin/login");
    app.post("/admin/cv-imports/json")
        .await
        .assert_redirect_to("/admin/login");

    let bytes = serde_json::to_vec(&profile_value()).expect("serializes");
    let import = app
        .post("/admin/cv-imports/json")
        .acting_as(&owner)
        .attach("file", Attachment::from_data(bytes, "profile.json"))
        .await;
    import.assert_redirect_contains("/admin/cv/create?draft=");
    let handle = draft_handle(&import);

    let stolen = app
        .get(format!("/admin/cv/create?draft={handle}"))
        .acting_as(&other)
        .with_cookies_from(&import)
        .await;
    if stolen.status() == 200 {
        stolen.assert_inertia().equals("draft", Value::Null);
    }
    assert!(!stolen.text().contains("Imported Ünïcode"));

    let bogus = app
        .get("/admin/cv/create?draft=not-a-handle")
        .acting_as(&owner)
        .with_cookies_from(&import)
        .await;
    if bogus.status() == 200 {
        bogus.assert_inertia().equals("draft", Value::Null);
    }

    Ok(())
}

#[laravel::test]
async fn bom_prefixed_profile_parses_identically(_app: Application) -> laravel::Result<()> {
    use app::services::cv_import::parse_profile;

    let bytes = serde_json::to_vec(&profile_value()).expect("serializes");
    let plain = parse_profile(&bytes).await.unwrap_or_else(|error| panic!("{error}"));

    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(&bytes);
    let prefixed = parse_profile(&bom).await.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(prefixed, plain);

    assert!(
        parse_profile(&[0xEF, 0xBB, 0xBF]).await.is_err(),
        "BOM-only still rejects"
    );
    let mut garbage = vec![0xEF, 0xBB, 0xBF];
    garbage.extend_from_slice(b"not json");
    assert!(parse_profile(&garbage).await.is_err(), "BOM+garbage still rejects");

    Ok(())
}

#[laravel::test]
async fn staged_draft_is_owner_bound_and_expires(app: Application) -> laravel::Result<()> {
    use app::services::cv_import::{load_draft, parse_profile, stage_draft};

    let bytes = serde_json::to_vec(&profile_value()).expect("serializes");
    let draft = parse_profile(&bytes).await.unwrap_or_else(|error| panic!("{error}"));
    let handle = stage_draft(7, &draft).await?;

    assert_eq!(load_draft(7, &handle), Some(draft.clone()));
    assert_eq!(load_draft(8, &handle), None);

    app.travel(16.minutes());
    assert_eq!(load_draft(7, &handle), None);

    Ok(())
}
