#![cfg(not(feature = "standalone"))]

use std::collections::BTreeMap;

use app::actions::cover_letter::save;
use app::models::{CoverLetterContent, Cv, CvTheme, CvType, Pipeline, PipelineStatus, User};
use app::support::cv_themes;
use laravel::db::{self, values};
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::json;

#[laravel::test]
async fn seeded_themes_start_with_classic_active(_app: Application) -> laravel::Result<()> {
    let themes = CvTheme::query().order_by(CvTheme::id.asc()).get().await?;
    let keys: Vec<_> = themes.iter().map(|theme| theme.key.as_str()).collect();
    assert_eq!(keys, ["classic", "column", "editorial", "notebook"]);
    assert_eq!(themes.iter().filter(|theme| theme.active).count(), 1);
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "classic");
    assert_eq!(themes[0].tokens.0["accent"], "#b85045");
    assert_eq!(themes[1].tokens.0["accent"], "#345d7d");
    assert_eq!(themes[2].tokens.0["accent"], "#386150");
    assert_eq!(themes[3].tokens.0["accent"], "#1f4e8c");
    Ok(())
}

#[laravel::test]
async fn setting_active_theme_moves_the_single_flag(_app: Application) -> laravel::Result<()> {
    let switched = CvTheme::set_active("column").await?.expect("column theme");
    assert_eq!(switched.key, "column");
    assert_eq!(CvTheme::query().filter(CvTheme::active.eq(true)).count().await?, 1);
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "column");

    assert!(CvTheme::set_active("missing").await?.is_none());
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "column");
    Ok(())
}

#[laravel::test]
async fn missing_active_row_falls_back_to_classic(_app: Application) -> laravel::Result<()> {
    db::table("cv_themes").update(values! { active: false }).await?;
    let active = cv_themes::active().await?;
    assert_eq!(active.key, "classic");
    assert!(active.tokens.is_empty());
    assert_eq!(cv_themes::palette_css(&active.tokens), "");

    let options = cv_themes::options().await?;
    assert_eq!(options.len(), 4);
    assert_eq!(options[0].key, "classic");
    assert_eq!(options[0].name, "Classic");
    Ok(())
}

#[laravel::test]
async fn palette_css_emits_custom_properties_and_skips_bad_names(_app: Application) -> laravel::Result<()> {
    let tokens = BTreeMap::from([
        ("accent".to_string(), "#345d7d".to_string()),
        ("bad name".to_string(), "#000".to_string()),
    ]);
    let css = cv_themes::palette_css(&tokens);
    assert!(css.contains("--accent: #345d7d;"));
    assert!(!css.contains("bad name"));
    Ok(())
}

#[laravel::test]
async fn classic_renders_through_core_and_theme_view(app: Application) -> laravel::Result<()> {
    app.get("/")
        .await
        .assert_ok()
        .assert_see("class=\"theme-classic\"")
        .assert_see("--accent: #b85045")
        .assert_see("<p class=\"summary\">")
        .assert_see("Work History");
    Ok(())
}

#[laravel::test]
async fn active_column_theme_selects_template_palette_and_column_markup(app: Application) -> laravel::Result<()> {
    CvTheme::set_active("column").await?;
    let response = app.get("/").await;
    response
        .assert_ok()
        .assert_see("class=\"theme-column\"")
        .assert_see("--accent: #345d7d")
        .assert_see("class=\"cv-columns\"")
        .assert_see("class=\"cv-main\"")
        .assert_see("class=\"cv-rail\"");
    let html = response.text();
    let work = html.find("Work History").expect("work heading");
    let skills = html.find("Technical Skills").expect("skills heading");
    assert!(work < skills, "main content should precede the rail in DOM order");
    Ok(())
}

#[laravel::test]
async fn editorial_theme_renders_date_gutter_and_pdf(app: Application) -> laravel::Result<()> {
    CvTheme::set_active("editorial").await?;
    let response = app.get("/").await;
    response
        .assert_ok()
        .assert_see("class=\"theme-editorial\"")
        .assert_see("--accent: #386150")
        .assert_see("class=\"cv-editorial-header\"")
        .assert_see("class=\"cv-gutter-entry\"")
        .assert_see("class=\"cv-entry-dates\"")
        .assert_see("Certificates");
    let pdf = app::services::cv_pdf::generate(&response.text(), "Alex Example").unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    Ok(())
}

#[laravel::test]
async fn no_active_theme_row_still_renders_classic(app: Application) -> laravel::Result<()> {
    db::table("cv_themes").update(values! { active: false }).await?;
    app.get("/").await.assert_ok().assert_see("class=\"theme-classic\"");
    Ok(())
}

#[laravel::test]
async fn active_theme_reaches_editor_preview_and_not_cover_letters(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let pipeline = create!(Pipeline {
        url: "https://example.com/jobs/theme-letter",
        original_url: "https://example.com/jobs/theme-letter",
        source_url: None::<String>,
        status: PipelineStatus::Evaluated,
        payload: None,
        error: None::<String>,
        fetched_at: None,
    })
    .await?;
    let letter = save(
        &cv,
        &pipeline,
        CoverLetterContent {
            greeting: "Dear Hiring Team,".into(),
            opening: "Opening.".into(),
            highlights: vec![],
            body: vec!["Body.".into()],
            closing: "Closing.".into(),
        },
    )
    .await?;

    CvTheme::set_active("column").await?;
    app.get(format!("/admin/cv/{}/preview", cv.id))
        .acting_as(&admin)
        .await
        .assert_ok()
        .assert_see("class=\"theme-column\"");
    let cover = app
        .get(format!("/admin/cover-letters/{}", letter.id))
        .acting_as(&admin)
        .await;
    cover
        .assert_ok()
        .assert_dont_see("class=\"theme-column\"")
        .assert_dont_see("--accent: #345d7d");
    Ok(())
}

#[laravel::test]
async fn theme_css_is_scoped_and_editorial_fonts_embed(_app: Application) -> laravel::Result<()> {
    let cv = app::support::cvs::active().await?.expect("active cv");
    let classic = app::http::handlers::cv::render(&cv, false, false, false, "")
        .await?
        .render()?
        .into_string();
    assert!(classic.contains(".theme-column .cv-columns"));
    assert!(classic.contains(".theme-editorial .cv-gutter-entry"));

    CvTheme::set_active("editorial").await?;
    let editorial = app::http::handlers::cv::render(&cv, false, false, false, "")
        .await?
        .render()?
        .into_string();
    let pdf = app::services::cv_pdf::generate(&editorial, "Alex Example").unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(
        text.contains("InstrumentSans-SemiBold"),
        "expected Editorial semibold sans font embedded"
    );
    assert!(
        text.contains("InstrumentSans-Bold"),
        "expected Editorial bold sans font embedded"
    );
    assert!(
        text.contains("InstrumentSerif"),
        "expected Editorial serif font embedded"
    );
    Ok(())
}

#[laravel::test]
async fn switching_theme_requires_authentication(app: Application) {
    app.patch("/admin/cv-theme").await.assert_redirect_to("/admin/login");
}

#[laravel::test]
async fn admin_switches_the_global_theme(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    app.patch("/admin/cv-theme")
        .acting_as(&admin)
        .from("/admin/cv/1")
        .json(json!({ "key": "column" }))
        .await
        .assert_redirect_to("/admin/cv/1")
        .assert_session_has("status", "Theme applied.");
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "column");
    app.get("/").await.assert_ok().assert_see("class=\"theme-column\"");
    Ok(())
}

#[laravel::test]
async fn unknown_theme_key_is_rejected_without_changing_active(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    app.patch("/admin/cv-theme")
        .acting_as(&admin)
        .json(json!({ "key": "missing" }))
        .await
        .assert_unprocessable();
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "classic");
    Ok(())
}

#[laravel::test]
async fn cv_editor_exposes_theme_picker_props(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    let response = app.get(format!("/admin/cv/{}", cv.id)).acting_as(&admin).await;
    let page = response.assert_ok().assert_inertia();
    page.equals("theme", "classic")
        .has_count("themes", 4)
        .equals("themes.0.key", "classic")
        .equals("themes.0.name", "Classic")
        .equals("themes.0.tokens.accent", "#b85045")
        .equals("themes.1.key", "column")
        .equals("themes.2.key", "editorial")
        .equals("themes.3.key", "notebook")
        .equals("themes.3.name", "Notebook")
        .equals("themes.3.tokens.accent", "#1f4e8c");

    let create = app.get("/admin/cv/create").acting_as(&admin).await;
    create
        .assert_ok()
        .assert_inertia()
        .equals("theme", "classic")
        .has_count("themes", 4);
    Ok(())
}

#[laravel::test]
async fn active_notebook_theme_renders_doodle_markup_and_kalam_pdf(app: Application) -> laravel::Result<()> {
    CvTheme::set_active("notebook").await?;
    let response = app.get("/").await;
    response
        .assert_ok()
        .assert_see("class=\"theme-notebook\"")
        .assert_see("--accent: #1f4e8c")
        .assert_see("class=\"cv-header nb-masthead\"")
        .assert_see("class=\"nb-contact\"");
    let html = response.text();
    assert!(html.contains(".theme-notebook .nb-masthead"));
    assert!(html.contains(".theme-notebook h2::before"));
    assert!(html.contains(".theme-notebook .skills .line"));
    assert!(html.contains("Kalam"));
    assert!(!html.contains("data:image/png;base64,"));
    assert!(!html.contains("repeating-linear-gradient"));

    let cv = app::support::cvs::active().await?.expect("active cv");
    let pdf_html = app::http::handlers::cv::render(&cv, true, false, false, "/cv.pdf")
        .await?
        .render()?
        .into_string();
    assert!(pdf_html.contains("class=\"cv-header nb-masthead\""));
    let pdf = app::services::cv_pdf::generate(&pdf_html, "Alex Example").unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(
        text.contains("Kalam"),
        "expected Notebook hand-lettered font embedded in PDF"
    );
    assert!(
        text.contains("InstrumentSans-SemiBold"),
        "expected Notebook work-history titles in semibold sans"
    );
    Ok(())
}
