use std::path::PathBuf;

use laravel::prelude::*;

use crate::config::services::Cv;

pub mod admin;
pub mod cv;
pub mod cv_pdf;
pub mod intro;
pub(crate) mod requests;

pub(crate) fn has_query_flag(request: &Request, name: &str) -> bool {
    request.uri().query().is_some_and(|query| {
        query
            .split('&')
            .any(|pair| pair == name || pair.starts_with(&format!("{name}=")))
    })
}

pub(crate) fn media_file(name: &str) -> PathBuf {
    let media_path = laravel::config().section::<Cv>().media_path.clone();
    let path = std::path::Path::new(&media_path);
    // Media names are plain file names; never let one escape the media root.
    let name = std::path::Path::new(name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    if path.is_absolute() {
        path.join(&name)
    } else {
        laravel::config().app.base_path.join(path).join(&name)
    }
}
