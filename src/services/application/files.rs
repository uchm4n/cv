use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::models::{CoverLetter, Cv};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ApplyFiles {
    pub cv: PathBuf,
    pub cover_letter: Option<PathBuf>,
}

pub fn apply_dir(pipeline_id: i64) -> PathBuf {
    crate::config::services::apply_dir().join(pipeline_id.to_string())
}

pub async fn prepare(pipeline_id: i64, cv: &Cv, letter: Option<&CoverLetter>) -> laravel::Result<ApplyFiles> {
    let dir = apply_dir(pipeline_id);
    prepare_dir(&dir).await?;

    let cv_path = dir.join(format!("{} - CV.pdf", sanitize(&cv.full_name)));
    write_cv(&cv_path, cv).await?;

    let cover_letter = match letter {
        Some(letter) => {
            let path = dir.join(format!("{} - Cover Letter.pdf", sanitize(&cv.full_name)));
            write_cover_letter(&path, letter).await?;
            Some(path)
        }
        None => None,
    };

    Ok(ApplyFiles {
        cv: cv_path,
        cover_letter,
    })
}

pub(crate) async fn prepare_dir(dir: &Path) -> laravel::Result<()> {
    tokio::fs::create_dir_all(dir).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
    }

    Ok(())
}

pub(crate) async fn write_cv(path: &Path, cv: &Cv) -> laravel::Result<()> {
    let html = crate::http::handlers::cv::render(cv, true, false, false, "/cv.pdf")
        .await?
        .render()?
        .into_string();
    let pdf = crate::services::cv_pdf::generate(&html, &format!("{} · {}", cv.full_name, cv.role))
        .map_err(|error| pdf_error("CV", error))?;

    write_atomic(path, pdf).await
}

pub(crate) async fn write_cover_letter(path: &Path, letter: &CoverLetter) -> laravel::Result<()> {
    let html = crate::http::handlers::admin::cover_letters::render(letter)
        .await?
        .render()?
        .into_string();
    let pdf = crate::services::cv_pdf::generate(&html, &format!("{} · Cover Letter", letter.full_name))
        .map_err(|error| pdf_error("cover letter", error))?;

    write_atomic(path, pdf).await
}

async fn write_atomic(path: &Path, bytes: Vec<u8>) -> laravel::Result<()> {
    let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), next_temp_id()));
    tokio::fs::write(&temp, bytes).await?;

    if let Err(error) = tokio::fs::rename(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error.into());
    }

    Ok(())
}

fn next_temp_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn pdf_error(kind: &str, error: crate::services::cv_pdf::Error) -> laravel::Error {
    tracing::error!(%error, "Application {kind} PDF generation failed");

    laravel::abort_with(500, "The application files could not be generated.")
}

pub(crate) fn sanitize(name: &str) -> String {
    name.replace(['/', '\\', ':'], "-")
}
