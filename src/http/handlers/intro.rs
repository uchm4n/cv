use laravel::http::File;
use laravel::prelude::*;

use crate::http::handlers::media_file;

pub async fn audio(request: Request) -> Response {
    media(request, "intro.mp3")
}

pub async fn video(request: Request) -> Response {
    media(request, "intro.mp4")
}

fn media(request: Request, name: &str) -> Response {
    let path = media_file(name);

    if wants_download(&request) {
        File::download(path).name(name).into_response()
    } else {
        File::new(path).into_response()
    }
}

fn wants_download(request: &Request) -> bool {
    request.uri().query().is_some_and(|query| {
        query.split('&').any(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = value.to_ascii_lowercase();

            key == "download" && matches!(value.as_str(), "1" | "true" | "on" | "yes")
        })
    })
}
