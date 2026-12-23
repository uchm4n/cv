use laravel::http::File;
use laravel::prelude::*;

use crate::http::handlers::media_file;

pub async fn audio(request: Request) -> Response {
    media(request, "intro.mp3").await
}

pub async fn video(request: Request) -> Response {
    media(request, "intro.mp4").await
}

async fn media(request: Request, name: &str) -> Response {
    let path = media_file(name);
    if !tokio::fs::metadata(&path)
        .await
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Response::new("Not Found")
            .with_status(StatusCode::NOT_FOUND)
            .with_header("content-type", "text/plain; charset=utf-8");
    }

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
