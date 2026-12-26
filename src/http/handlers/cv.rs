use laravel::prelude::*;
use laravel::view::{Html, View, view};

use crate::http::handlers::{has_query_flag, media_file};
use crate::models::Cv;
#[cfg(feature = "standalone")]
use crate::models::LocalWorkspace;
use crate::support::cvs;
pub use crate::support::rich_text::{rich_text, sanitize_rich_text};

#[cfg(not(feature = "standalone"))]
pub async fn show(request: Request) -> laravel::Result<View> {
    show_public_with(request).await
}

/// Public CV rendering: only the selected active profile, with the
/// hosted 503 outcome when none is active. No owner or session state.
pub async fn show_public() -> laravel::Result<View> {
    page(false, false, false).await
}

/// Public CV page with the media query flags kept from the hosted route.
pub async fn show_public_with(request: Request) -> laravel::Result<View> {
    let has_audio = wants_media(&request, "audio", "withAudio", "intro.mp3").await;
    let has_video = wants_media(&request, "video", "withVideo", "intro.mp4").await;

    page(false, has_audio, has_video).await
}

/// Standalone desktop `/` is owner-authenticated: with no active profile
/// it lands where the launch flow would — the wizard checkpoint while
/// setup is incomplete, otherwise the dashboard — instead of the hosted
/// 503. The no-active-CV branch guarantees `has_active_cv` is false, so
/// the shared landing rule reduces to the step check.
#[cfg(feature = "standalone")]
pub async fn show_owner(request: Request) -> laravel::Result<Response> {
    if cvs::active().await?.is_none() {
        if let Some(workspace) = LocalWorkspace::current().await? {
            return Ok(Redirect::to(workspace.onboarding_step.landing(false)).into_response());
        }
        return Ok(page(false, false, false).await?.into_response());
    }
    Ok(show_public_with(request).await?.into_response())
}

pub async fn page(for_pdf: bool, has_audio: bool, has_video: bool) -> laravel::Result<View> {
    let Some(cv) = cvs::active().await? else {
        return Err(laravel::abort_with(503, "No active CV is configured."));
    };

    render(&cv, for_pdf, has_audio, has_video, "/cv.pdf").await
}

pub async fn render(cv: &Cv, for_pdf: bool, has_audio: bool, has_video: bool, pdf_url: &str) -> laravel::Result<View> {
    let css = tokio::fs::read_to_string(css_path()).await?;
    let theme = crate::support::cv_themes::active().await?;
    let css = format!("{css}\n{}", crate::support::cv_themes::palette_css(&theme.tokens));
    let template = format!("cv.{}", theme.key);

    Ok(view(template, data! { cv, theme, for_pdf, has_audio, has_video, pdf_url }).with_html("css", Html::raw(css)))
}

pub fn date_range(start: String, end: Option<String>) -> String {
    let start_label = month_year(&start);
    let end_label = end.as_deref().map(month_year).unwrap_or_else(|| "Present".into());

    match end.as_deref().and_then(|end| duration_label(&start, end)) {
        Some(duration) => format!("{start_label} – {end_label} · {duration}"),
        None => format!("{start_label} – {end_label}"),
    }
}

fn month_year(value: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let Some((year, month)) = year_month(value) else {
        return value.into();
    };
    let Some(label) = month.checked_sub(1).and_then(|index| MONTHS.get(index as usize)) else {
        return value.into();
    };

    format!("{label} {year}")
}

fn duration_label(start: &str, end: &str) -> Option<String> {
    let (start_year, start_month) = year_month(start)?;
    let (end_year, end_month) = year_month(end)?;
    let months = (end_year - start_year) * 12 + (end_month - start_month);

    if months <= 0 {
        return None;
    }

    let years = months / 12;
    let months = months % 12;
    let mut parts = Vec::new();

    if years > 0 {
        parts.push(format!("{years} {}", if years == 1 { "yr" } else { "yrs" }));
    }
    if months > 0 {
        parts.push(format!("{months} {}", if months == 1 { "mo" } else { "mos" }));
    }

    Some(parts.join(" "))
}

fn year_month(value: &str) -> Option<(i32, i32)> {
    let mut parts = value.split('-');

    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

async fn wants_media(request: &Request, flag: &str, alias: &str, name: &str) -> bool {
    (has_query_flag(request, flag) || has_query_flag(request, alias))
        && tokio::fs::metadata(media_file(name))
            .await
            .is_ok_and(|metadata| metadata.is_file())
}

pub(crate) fn css_path() -> std::path::PathBuf {
    laravel::config().app.base_path.join("resources/css/cv.css")
}
