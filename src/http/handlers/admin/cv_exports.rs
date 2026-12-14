use laravel::http::Download;

use crate::models::Cv;
use crate::services::cv_import::ProfileFile;

pub async fn show(cv: Cv) -> laravel::Result<Download> {
    let file = ProfileFile::from_cv(&cv);
    let bytes = serde_json::to_vec_pretty(&file)
        .map_err(|_| laravel::Error::new(500, std::io::Error::other("export serialization failed")))?;

    Ok(Download::new("cv-profile.json", bytes).with_header("cache-control", "private, no-store"))
}
