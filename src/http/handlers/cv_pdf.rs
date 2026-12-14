use laravel::http::Download;

use crate::http::handlers::cv;
use crate::models::Cv;
use crate::services::cv_pdf;
use crate::support::cvs;

pub async fn show() -> laravel::Result<Download> {
    let Some(cv) = cvs::active().await? else {
        return Err(laravel::abort_with(503, "No active CV is configured."));
    };

    show_for(&cv).await
}

pub async fn show_for(cv: &Cv) -> laravel::Result<Download> {
    let html = cv::render(cv, true, false, false, "/cv.pdf")
        .await?
        .render()?
        .into_string();
    let author = format!("{} · {}", cv.full_name, cv.role);

    let cache_dir = crate::config::services::file_cache_dir("cv");

    let pdf = match cv_pdf::generate_cached(&cache_dir, &html, &author).await {
        Ok(pdf) => pdf,
        Err(error) => {
            tracing::error!(%error, "CV PDF generation failed");
            return Err(laravel::abort_with(503, "The CV PDF could not be generated."));
        }
    };

    Ok(Download::new("cv.pdf", pdf).with_header("cache-control", "no-store, max-age=0"))
}
