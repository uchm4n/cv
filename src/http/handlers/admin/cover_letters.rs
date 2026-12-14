use laravel::http::{Download, Json, StatusCode};
use laravel::prelude::*;
use laravel::view::{Html, View, view};
use serde::Serialize;

use crate::actions::cover_letter;
use crate::http::handlers::cv::css_path;
use crate::models::{CoverLetter, Pipeline};

#[derive(Serialize)]
pub struct CoverLetterResponse {
    pub id: u64,
}

pub async fn store(pipeline: Pipeline) -> laravel::Result<Response> {
    match cover_letter::generate(&pipeline).await {
        Ok(letter) => Ok(Json(CoverLetterResponse { id: letter.id }).into_response()),
        Err(error) => Ok(Json(serde_json::json!({ "message": error.to_string() }))
            .into_response()
            .with_status(StatusCode::UNPROCESSABLE_ENTITY)),
    }
}

pub async fn show(cover_letter: CoverLetter) -> laravel::Result<View> {
    render(&cover_letter).await
}

pub async fn pdf(cover_letter: CoverLetter) -> laravel::Result<Download> {
    let html = render(&cover_letter).await?.render()?.into_string();
    let author = format!("{} · Cover Letter", cover_letter.full_name);
    let cache_dir = crate::config::services::file_cache_dir("cover-letter");

    let pdf = match crate::services::cv_pdf::generate_cached(&cache_dir, &html, &author).await {
        Ok(pdf) => pdf,
        Err(error) => {
            tracing::error!(%error, "Cover letter PDF generation failed");
            return Err(laravel::abort_with(503, "The cover letter PDF could not be generated."));
        }
    };

    Ok(Download::new("cover-letter.pdf", pdf).with_header("cache-control", "no-store, max-age=0"))
}

pub(crate) async fn render(cover_letter: &CoverLetter) -> laravel::Result<View> {
    let css = tokio::fs::read_to_string(css_path()).await?;

    Ok(view("cover_letter", data! { cover_letter }).with_html("css", Html::raw(css)))
}
