use laravel::inertia::{self, Props, props};
use laravel::prelude::*;
use serde_json::json;

#[cfg(feature = "standalone")]
use crate::models::LocalWorkspace;
use crate::models::User;

pub struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, request: &Request) -> laravel::Result<Props> {
        let user: Option<User> = request.user().await?;

        // Whether standalone password protection is on. Never the
        // credential itself — just the mode, so the login page and the
        // admin chrome can adapt (no remember-me locally, Lock button).
        #[cfg(feature = "standalone")]
        let local_password = match LocalWorkspace::current().await {
            Ok(Some(workspace)) => workspace.password_enabled,
            _ => false,
        };
        #[cfg(not(feature = "standalone"))]
        let local_password = false;

        // Standalone chrome (Settings nav) only inside a local
        // workspace; password mode above stays independent of it.
        #[cfg(feature = "standalone")]
        let local_standalone = matches!(LocalWorkspace::current().await, Ok(Some(_)));
        #[cfg(not(feature = "standalone"))]
        let local_standalone = false;

        // A visible update notice version for the admin chrome banner.
        // Version string only; links live on the Settings About surface.
        #[cfg(feature = "standalone")]
        let update_version = crate::config::services::local_config_dir().and_then(|config| {
            crate::standalone::updates::visible_notice(&crate::standalone::updates::load_state(&config))
                .map(|notice| notice.version)
        });
        #[cfg(not(feature = "standalone"))]
        let update_version: Option<String> = None;

        Ok(props! {
            name => laravel::config().app.name.clone(),
            status => request.session().ok().and_then(|session| session.get::<String>("status")),
            auth => json!({ "user": user }),
            local_password => local_password,
            local_standalone => local_standalone,
            update_version => update_version,
        })
    }

    fn configure(&self, config: inertia::Config) -> inertia::Config {
        config.encrypt_history(true)
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
