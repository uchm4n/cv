#![cfg(not(feature = "standalone"))]

use std::fs;
use std::path::PathBuf;

use app::models::{Cv, CvTheme, CvType, User, WorkType};
use app::support::cvs;
use laravel::model::update;
use laravel::testing::prelude::*;

const HIDDEN_MEDIA: &str = "storage/app/testing/cv-media-hidden";
const MISSING_MEDIA: &str = "storage/app/testing/cv-media-missing";
const ALIAS_MEDIA: &str = "storage/app/testing/cv-media-alias";
const STREAMING_MEDIA: &str = "storage/app/testing/cv-media-streaming";
const AUDIO_DOWNLOAD_MEDIA: &str = "storage/app/testing/cv-media-audio-download";
const VIDEO_MEDIA: &str = "storage/app/testing/cv-media-video";
const EMPTY_MEDIA: &str = "storage/app/testing/cv-media-empty";
const PAGE_MEDIA: &str = "storage/app/testing/cv-media-page";
const AUTHOR: &str = "Alex Example · Full Stack Engineer";

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn media_dir(path: &str) -> PathBuf {
    project_root().join(path)
}

fn write_media(path: &str) {
    let dir = media_dir(path);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("intro.mp3"), [b'a'; 100]).unwrap();
    fs::write(dir.join("intro.mp4"), [b'a'; 100]).unwrap();
}

fn clean_media(path: &str) {
    let _ = fs::remove_dir_all(media_dir(path));
}

macro_rules! media_app {
    ($name:ident, $path:expr) => {
        fn $name() -> Application {
            app::testing::configure()
                .with_env("CV_MEDIA_PATH", $path)
                .create()
        }
    };
}

media_app!(hidden_media_app, HIDDEN_MEDIA);
media_app!(missing_media_app, MISSING_MEDIA);
media_app!(alias_media_app, ALIAS_MEDIA);
media_app!(streaming_media_app, STREAMING_MEDIA);
media_app!(audio_download_media_app, AUDIO_DOWNLOAD_MEDIA);
media_app!(video_media_app, VIDEO_MEDIA);
media_app!(empty_media_app, EMPTY_MEDIA);
media_app!(page_media_app, PAGE_MEDIA);

fn ai_cv_app() -> Application {
    app::testing::configure().with_env("CV_TYPE", "ai_developer").create()
}

#[laravel::test]
async fn optional_contacts_render_cleanly(_app: Application) -> laravel::Result<()> {
    let mut cv = cvs::active().await?.unwrap();
    cv.full_name = "Sam Example".into();
    cv.role = "Nurse".into();
    cv.cv_type = CvType::Custom;
    cv.location.clear();
    cv.linkedin_url.clear();
    cv.github_url.clear();
    cv.work_history.0.clear();
    cv.projects.0.clear();
    cv.education.0.clear();
    cv.certificates.0.clear();
    let html = app::http::handlers::cv::render(&cv, true, false, false, "")
        .await?
        .render()?
        .into_string();
    assert!(!html.contains("href=\"\""));
    assert!(!html.contains("class=\"contact\""));
    assert!(html.contains("<h2>Skills</h2>"));
    for heading in ["Work History", "Projects", "Education", "Certificates"] {
        assert!(!html.contains(&format!("<h2>{heading}</h2>")));
    }
    let pdf = app::services::cv_pdf::generate(&html, "Sam Example").unwrap();
    assert!(pdf.starts_with(b"%PDF"));
    Ok(())
}

#[laravel::test]
async fn the_cv_page_renders(app: Application) {
    app.get("/")
        .await
        .assert_ok()
        .assert_see("<title>Alex Example · Full Stack Engineer</title>")
        .assert_see("Alex Example")
        .assert_see("href=\"/cv.pdf\"")
        .assert_see("target=\"_blank\"")
        .assert_see("rel=\"noopener noreferrer\"")
        .assert_see("--accent: #b85045")
        .assert_see("Work History")
        .assert_see("Technical Skills")
        .assert_see("Projects")
        .assert_see("Education")
        .assert_see("Certificates")
        .assert_see("Jan 2020 – Mar 2023 · 3 yrs 2 mos")
        .assert_see("catalog indexing to background workers")
        .assert_see("<strong>12+</strong> years")
        .assert_see("<p class=\"summary\">")
        .assert_dont_see("<h2></h2>")
        .assert_see("linkedin.com/in/alex-example")
        .assert_dont_see("&lt;strong&gt;")
        .assert_dont_see("/build/assets")
        .assert_dont_see("id=\"cv-audio-toggle\"")
        .assert_dont_see("id=\"cv-video-toggle\"")
        .assert_dont_see("cv-frame");
}

#[laravel::test]
async fn changing_the_role_updates_the_page_title(app: Application) -> laravel::Result<()> {
    let mut cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    update!(cv {
        role: "Principal Engineer"
    })
    .await?;

    app.get("/")
        .await
        .assert_ok()
        .assert_see("<title>Alex Example · Principal Engineer</title>");

    Ok(())
}

#[laravel::test]
async fn the_cv_round_trips_structured_json(_app: Application) -> laravel::Result<()> {
    let cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;

    assert_eq!(cv.cv_type, CvType::FullStackDeveloper);
    assert_eq!(cv.status, Cv::ACTIVE);
    assert!(cv.is_active());
    assert!(cv.pipeline_id.is_none());
    assert_eq!(cv.work_history.0.len(), 5);
    assert_eq!(cv.work_history.0[0].company, "Paper Lantern");
    assert_eq!(cv.work_history.0[0].work_type, WorkType::Remote);
    assert_eq!(cv.skills.0.len(), 6);
    assert_eq!(cv.certificates.0.len(), 2);

    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;
    assert_eq!(ai.status, Cv::DISABLED);

    Ok(())
}

#[laravel::test(app = ai_cv_app)]
async fn a_fresh_seed_activates_the_configured_cv_type(app: Application) -> laravel::Result<()> {
    let mut cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    assert_eq!(cv.status, Cv::ACTIVE);

    update!(cv {
        role: "AI Developer",
        summary: "AI-focused CV",
    })
    .await?;

    app.get("/")
        .await
        .assert_ok()
        .assert_see("<title>Alex Example · AI Developer</title>")
        .assert_see("AI-focused CV")
        .assert_dont_see("I build accessible tools for community libraries");

    Ok(())
}

#[laravel::test]
async fn reseeding_does_not_reset_the_manually_active_cv(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    app.post(format!("/admin/cv/{}/activate", ai.id))
        .acting_as(&admin)
        .await
        .assert_redirect();

    app::testing::fixtures::cv().await?;

    let active = cvs::active().await?.expect("expected an active CV");
    assert_eq!(active.id, ai.id);

    Ok(())
}

#[laravel::test]
async fn activating_a_cv_changes_the_public_page(app: Application) -> laravel::Result<()> {
    let admin = User::factory().admin().create().await?;
    let ai = Cv::query()
        .filter(Cv::cv_type.eq(CvType::AiDeveloper))
        .first_or_fail()
        .await?;

    app.post(format!("/admin/cv/{}/activate", ai.id))
        .acting_as(&admin)
        .await
        .assert_redirect();

    app.get("/")
        .await
        .assert_ok()
        .assert_see("<title>Alex Example · Applied AI Engineer</title>");

    Ok(())
}

#[laravel::test]
async fn rich_text_keeps_formatting_and_strips_scripts(app: Application) -> laravel::Result<()> {
    let mut cv = Cv::query()
        .filter(Cv::cv_type.eq(CvType::FullStackDeveloper))
        .first_or_fail()
        .await?;
    update!(cv {
        summary: "<strong>Bold</strong><script>window.pwned = true</script>",
    })
    .await?;

    app.get("/")
        .await
        .assert_ok()
        .assert_see("<strong>Bold</strong>")
        .assert_dont_see("window.pwned");

    Ok(())
}

#[laravel::test]
async fn the_cv_seeder_is_idempotent(_app: Application) -> laravel::Result<()> {
    app::testing::fixtures::cv().await?;

    assert_eq!(Cv::query().count().await?, 2);

    Ok(())
}

#[laravel::test(app = hidden_media_app)]
async fn the_cv_page_hides_media_without_flags_even_when_files_exist(app: Application) {
    clean_media(HIDDEN_MEDIA);
    write_media(HIDDEN_MEDIA);

    app.get("/")
        .await
        .assert_ok()
        .assert_dont_see("id=\"cv-audio-toggle\"")
        .assert_dont_see("id=\"cv-video-toggle\"");

    clean_media(HIDDEN_MEDIA);
}

#[laravel::test(app = missing_media_app)]
async fn the_cv_page_hides_media_when_the_file_is_missing(app: Application) {
    clean_media(MISSING_MEDIA);

    app.get("/?audio=1&video=1")
        .await
        .assert_ok()
        .assert_dont_see("id=\"cv-audio-toggle\"")
        .assert_dont_see("id=\"cv-video-toggle\"");
}

#[laravel::test(app = alias_media_app)]
async fn the_cv_page_accepts_with_audio_and_with_video_aliases(app: Application) {
    clean_media(ALIAS_MEDIA);
    write_media(ALIAS_MEDIA);

    app.get("/?withAudio=1&withVideo=1")
        .await
        .assert_ok()
        .assert_see("id=\"cv-audio-toggle\"")
        .assert_see("src=\"/intro.mp3\"")
        .assert_see("id=\"cv-video-toggle\"")
        .assert_see("src=\"/intro.mp4\"");

    clean_media(ALIAS_MEDIA);
}

#[laravel::test]
async fn the_cv_pdf_downloads(app: Application) {
    let response = app.get("/cv.pdf").await;

    response
        .assert_ok()
        .assert_header("content-type", "application/pdf")
        .assert_header_contains("cache-control", "no-store")
        .assert_download("cv.pdf");

    assert!(response.text().starts_with("%PDF"));
}

#[laravel::test]
async fn the_cv_pdf_carries_only_the_author_metadata(_app: Application) {
    let html = app::http::handlers::cv::page(true, false, false)
        .await
        .unwrap()
        .render()
        .unwrap()
        .into_string();
    let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
    let document = lopdf::Document::load_mem(&pdf).unwrap();
    let info = document.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let info = document.get_object(info).unwrap().as_dict().unwrap();

    let keys = info.iter().map(|(key, _)| key.as_slice()).collect::<Vec<_>>();

    assert_eq!(keys, [b"Author".as_slice()]);
    assert_eq!(lopdf::decode_text_string(info.get(b"Author").unwrap()).unwrap(), AUTHOR);
}

#[laravel::test]
async fn the_cv_pdf_is_cached_until_the_content_changes(_app: Application) {
    let dir = project_root().join("storage/app/testing/cv-pdf-cache");
    let _ = fs::remove_dir_all(&dir);

    let html = "<p>cached CV PDF</p>";
    let first = app::services::cv_pdf::generate_cached(&dir, html, AUTHOR)
        .await
        .unwrap();
    assert!(first.starts_with(b"%PDF"));

    let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let mut cached = fs::read(&path).unwrap();
    cached.extend_from_slice(b"%CACHE-SENTINEL");
    fs::write(&path, cached).unwrap();

    let second = app::services::cv_pdf::generate_cached(&dir, html, AUTHOR)
        .await
        .unwrap();
    assert!(
        second.ends_with(b"%CACHE-SENTINEL"),
        "expected the cached PDF to be served"
    );

    fs::remove_dir_all(&dir).unwrap();
    let regenerated = app::services::cv_pdf::generate_cached(&dir, html, AUTHOR)
        .await
        .unwrap();
    assert!(regenerated.starts_with(b"%PDF"));
    assert!(!regenerated.ends_with(b"%CACHE-SENTINEL"));

    let changed = app::services::cv_pdf::generate_cached(&dir, html, "Different Author")
        .await
        .unwrap();
    let document = lopdf::Document::load_mem(&changed).unwrap();
    let info = document.trailer.get(b"Info").unwrap().as_reference().unwrap();
    let info = document.get_object(info).unwrap().as_dict().unwrap();
    assert_eq!(
        lopdf::decode_text_string(info.get(b"Author").unwrap()).unwrap(),
        "Different Author"
    );
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        1,
        "expected the old cache entry to be pruned"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[laravel::test]
async fn the_cv_pdf_contains_the_resume_and_no_controls(_app: Application) {
    let html = app::http::handlers::cv::page(true, false, false)
        .await
        .unwrap()
        .render()
        .unwrap()
        .into_string();
    let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
    let document = lopdf::Document::load_mem(&pdf).unwrap();
    let pages: Vec<u32> = document.get_pages().keys().copied().collect();

    assert_eq!(pages.len(), 2);

    let extracted = document.extract_text(&pages).unwrap();
    let compact = extracted
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_uppercase();

    assert!(compact.contains("ALEXEXAMPLE"));
    assert!(compact.contains("WORKHISTORY"));
    assert!(compact.contains("TECHNICALSKILLS"));
    assert!(compact.contains("PROJECTS"));
    assert!(compact.contains("EDUCATION"));
    assert!(compact.contains("CERTIFICATES"));
    assert!(compact.contains("PAPERLANTERN"));
    assert!(compact.contains("MAPLEWORKS"));
    assert!(compact.contains("FIELDNOTES"));
    assert!(compact.contains("INKMILL"));
    assert!(compact.contains("BROOKHAVENINSTITUTE"));
    assert!(compact.contains("CLOUDARCHITECTURE"));
    assert!(!compact.contains("DOWNLOADCVASPDF"));
    assert!(!compact.contains("PLAYINTROAUDIO"));
    assert!(!compact.contains("PLAYINTROVIDEO"));
}

#[laravel::test]
async fn the_cv_print_html_hides_the_controls(_app: Application) {
    let html = app::http::handlers::cv::page(true, false, false)
        .await
        .unwrap()
        .render()
        .unwrap()
        .into_string();

    assert!(!html.contains("id=\"cv-audio-toggle\""));
    assert!(!html.contains("id=\"cv-video-toggle\""));
    assert!(!html.contains("<audio"));
    assert!(!html.contains("<video"));
    assert!(!html.contains("class=\"cv-control"));
    assert!(!html.contains("href=\"/cv.pdf\""));
    assert!(!html.contains("<script"));
}

#[laravel::test]
async fn the_cv_pdf_extracts_clean_section_headings(_app: Application) {
    let html = app::http::handlers::cv::page(true, false, false)
        .await
        .unwrap()
        .render()
        .unwrap()
        .into_string();
    let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
    let dir = project_root().join("storage/app/testing/pdf-text");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cv.pdf");
    fs::write(&path, &pdf).unwrap();

    let output = std::process::Command::new("pdftotext").arg(&path).arg("-").output();

    if let Ok(output) = output
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);

        assert!(text.contains("FULL STACK ENGINEER"));
        assert!(text.contains("WORK HISTORY"));
        assert!(text.contains("TECHNICAL SKILLS"));
        assert!(text.contains("PROJECTS"));
        assert!(text.contains("EDUCATION"));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[laravel::test(app = streaming_media_app)]
async fn the_intro_audio_streams_with_range_support(app: Application) {
    clean_media(STREAMING_MEDIA);
    write_media(STREAMING_MEDIA);

    app.get("/intro.mp3")
        .await
        .assert_ok()
        .assert_header("content-type", "audio/mpeg")
        .assert_header("accept-ranges", "bytes")
        .assert_header_missing("content-disposition");

    app.get("/intro.mp3")
        .header("range", "bytes=0-9")
        .await
        .assert_status(206)
        .assert_header("content-type", "audio/mpeg")
        .assert_header("content-length", "10");

    clean_media(STREAMING_MEDIA);
}

#[laravel::test(app = audio_download_media_app)]
async fn the_intro_audio_downloads_with_the_flag(app: Application) {
    clean_media(AUDIO_DOWNLOAD_MEDIA);
    write_media(AUDIO_DOWNLOAD_MEDIA);

    app.get("/intro.mp3?download=1")
        .await
        .assert_ok()
        .assert_header("content-type", "audio/mpeg")
        .assert_download("intro.mp3");

    for url in [
        "/intro.mp3?download=0",
        "/intro.mp3?download=false",
        "/intro.mp3?download",
    ] {
        app.get(url)
            .await
            .assert_ok()
            .assert_header_missing("content-disposition");
    }

    clean_media(AUDIO_DOWNLOAD_MEDIA);
}

#[laravel::test(app = video_media_app)]
async fn the_intro_video_streams_with_range_support_and_downloads(app: Application) {
    clean_media(VIDEO_MEDIA);
    write_media(VIDEO_MEDIA);

    app.get("/intro.mp4")
        .await
        .assert_ok()
        .assert_header("content-type", "video/mp4")
        .assert_header("accept-ranges", "bytes")
        .assert_header_missing("content-disposition");

    app.get("/intro.mp4")
        .header("range", "bytes=0-9")
        .await
        .assert_status(206)
        .assert_header("content-type", "video/mp4")
        .assert_header("content-length", "10");

    app.get("/intro.mp4?download=1")
        .await
        .assert_ok()
        .assert_header("content-type", "video/mp4")
        .assert_download("intro.mp4");

    clean_media(VIDEO_MEDIA);
}

#[laravel::test(app = empty_media_app)]
async fn the_media_routes_return_404_when_files_are_missing(app: Application) {
    clean_media(EMPTY_MEDIA);

    app.get("/intro.mp3").await.assert_not_found();
    app.get("/intro.mp4").await.assert_not_found();
}

#[laravel::test(app = page_media_app)]
async fn the_cv_page_shows_audio_and_video_when_requested_and_present(app: Application) {
    clean_media(PAGE_MEDIA);
    write_media(PAGE_MEDIA);

    app.get("/?audio=1&video=1")
        .await
        .assert_ok()
        .assert_see("id=\"cv-audio-toggle\"")
        .assert_see("aria-pressed=\"false\"")
        .assert_see("src=\"/intro.mp3\"")
        .assert_see("id=\"cv-video-toggle\"")
        .assert_see("aria-expanded=\"false\"")
        .assert_see("cv-control-video with-audio")
        .assert_see("cv-video-panel with-audio hidden")
        .assert_see("src=\"/intro.mp4\"");

    app.get("/?audio=1")
        .await
        .assert_ok()
        .assert_see("id=\"cv-audio-toggle\"")
        .assert_dont_see("id=\"cv-video-toggle\"");

    app.get("/?video=1")
        .await
        .assert_ok()
        .assert_see("id=\"cv-video-toggle\"")
        .assert_dont_see("id=\"cv-audio-toggle\"");

    app.get("/?audio&video")
        .await
        .assert_ok()
        .assert_see("id=\"cv-audio-toggle\"")
        .assert_see("id=\"cv-video-toggle\"");

    clean_media(PAGE_MEDIA);
}

#[laravel::test(app = missing_media_app)]
async fn the_cv_pdf_downloads_when_the_media_directory_is_missing(app: Application) {
    clean_media(MISSING_MEDIA);

    app.get("/cv.pdf")
        .await
        .assert_ok()
        .assert_header("content-type", "application/pdf")
        .assert_download("cv.pdf");
}

#[laravel::test]
async fn the_cv_pdf_embeds_the_bundled_fonts(_app: Application) {
    let html = app::http::handlers::cv::page(true, false, false)
        .await
        .unwrap()
        .render()
        .unwrap()
        .into_string();
    let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
    let text = String::from_utf8_lossy(&pdf);

    assert!(text.contains("Inter"), "expected the PDF to embed the Inter font");
    assert!(
        text.contains("Inter-SemiBold"),
        "expected the PDF to embed Inter SemiBold"
    );
    assert!(text.contains("IBMPlexMono"), "expected the PDF to embed IBM Plex Mono");
    assert!(
        text.contains("IBMPlexMono-SemiBold"),
        "expected the PDF to embed IBM Plex Mono SemiBold"
    );
}

#[laravel::test]
async fn ironpress_loads_the_cv_stylesheet_font_faces(_app: Application) {
    let css = std::fs::read_to_string(project_root().join("resources/css/cv.css")).unwrap();
    let html = format!("<style>{css}</style><p>Hello from the full stylesheet</p>");
    let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
    let text = String::from_utf8_lossy(&pdf);

    assert!(text.contains("Inter"), "expected the full CV stylesheet to embed Inter");
}

#[laravel::test]
async fn the_cv_pdf_annotates_all_links(_app: Application) {
    let mut expected: Vec<&str> = vec![
        "https://linkedin.com/in/alex-example",
        "https://github.com/alex-example",
        "https://lantern.example.org",
        "https://maple.example.org",
        "https://river.example.org",
        "https://field.example.org",
        "https://mill.example.org",
        "https://example.org/shelf",
        "https://example.org/atlas",
        "https://example.org/index",
        "https://example.org/cloud",
        "https://example.org/design",
    ];
    expected.sort_unstable();

    for theme in ["classic", "column", "editorial", "notebook"] {
        CvTheme::set_active(theme).await.unwrap();
        let html = app::http::handlers::cv::page(true, false, false)
            .await
            .unwrap()
            .render()
            .unwrap()
            .into_string();
        let pdf = app::services::cv_pdf::generate(&html, AUTHOR).unwrap();
        let document = lopdf::Document::load_mem(&pdf).unwrap();

        let mut links = Vec::new();
        for (_, page_id) in document.get_pages() {
            let page = document.get_dictionary(page_id).unwrap();
            let Ok(annots) = page.get(b"Annots") else {
                continue;
            };
            for annot in annots.as_array().unwrap() {
                let object = match annot {
                    lopdf::Object::Reference(id) => document.get_object(*id).unwrap(),
                    other => other,
                };
                let dict = object.as_dict().unwrap();
                if dict.get(b"Subtype").and_then(lopdf::Object::as_name).ok() != Some(b"Link") {
                    continue;
                }
                let action = dict.get(b"A").unwrap().as_dict().unwrap();
                assert!(
                    matches!(action.get(b"NewWindow"), Ok(lopdf::Object::Boolean(true))),
                    "{theme}: link annotation missing /NewWindow true"
                );
                let uri = action.get(b"URI").unwrap().as_str().unwrap();
                links.push(String::from_utf8(uri.to_vec()).unwrap());
            }
        }
        links.sort_unstable();

        for url in &expected {
            assert!(
                links.iter().any(|link| link == url),
                "{theme}: missing PDF link annotation for {url}"
            );
        }
        assert!(
            links.iter().all(|link| expected.iter().any(|url| url == link)),
            "{theme}: unexpected PDF link annotation: {links:?}"
        );
    }
}

fn unseeded_app() -> Application {
    app::testing::unseeded().create()
}

#[laravel::test(app = unseeded_app)]
async fn hosted_root_without_active_cv_keeps_the_503(_app: Application) {
    _app.get("/").await.assert_status(503);
}
