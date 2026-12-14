use laravel::config;
use laravel::config::Env;
use laravel::config::cors::{Allowed, Cors};
use laravel::time::ToSpan;

#[config::section]
#[cfg_attr(not(feature = "standalone"), allow(unused_mut, unused_variables))]
fn cors(env: &Env) -> Cors {
    let mut cors = Cors {
        paths: vec!["api/*".to_owned()],
        methods: Allowed::Any,
        origins: Allowed::Any,
        origin_patterns: Vec::new(),
        headers: Allowed::Any,
        exposed_headers: Vec::new(),
        max_age: Some(0.seconds().into()),
        credentials: false,
    };

    // Standalone serves one exact loopback origin (the supervisor's
    // APP_URL); no other origin may call it cross-origin.
    #[cfg(feature = "standalone")]
    {
        let origin = env
            .get::<String>("APP_URL")
            .and_then(|value| url::Url::parse(&value).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https") && !url.authority().is_empty())
            .map(|url| format!("{}://{}", url.scheme(), url.authority()));
        cors.origins = match origin {
            Some(origin) => Allowed::only([origin]),
            None => Allowed::Only(Vec::new()),
        };
    }

    cors
}
