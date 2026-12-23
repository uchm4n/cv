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
        let knowledge_vault =
            user.as_ref().is_some_and(|user| user.is_admin()) && crate::services::knowledge::enabled()?;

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

        let server_mode = crate::config::services::server_mode();
        let remote_browser_url = crate::config::services::remote_browser_url();
        let server_origin_url = crate::config::services::server_origin();
        #[cfg(feature = "standalone")]
        let realtime_audience =
            if server_mode && request.path() != "/admin/login" && user.as_ref().is_some_and(|user| user.is_admin()) {
                crate::models::LocalSession::current(request)
            } else {
                None
            };
        #[cfg(not(feature = "standalone"))]
        let realtime_audience: Option<String> = None;

        Ok(props! {
            name => laravel::config().app.name.clone(),
            status => request.session().ok().and_then(|session| session.get::<String>("status")),
            knowledge_conflict => request.session().ok().and_then(|session| {
                session.get::<crate::actions::knowledge_catalog::SpellingConflict>("knowledge_conflict")
            }),
            auth => json!({ "user": user }),
            local_password => local_password,
            local_standalone => local_standalone,
            serverMode => server_mode,
            remoteBrowserUrl => remote_browser_url,
            serverOriginUrl => server_origin_url,
            knowledge_vault => knowledge_vault,
            if let Some(realtime_audience) = realtime_audience {
                realtime_audience => realtime_audience,
            },
        })
    }

    fn configure(&self, config: inertia::Config) -> inertia::Config {
        config.encrypt_history(true)
    }

    fn error_page(&self) -> Option<&str> {
        Some("Error")
    }
}
