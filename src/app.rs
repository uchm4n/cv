use laravel::foundation::ApplicationBuilder;
use laravel::{Application, inertia, model};

use crate::http::handlers::cv::{date_range, rich_text};
use crate::http::middleware::HandleInertiaRequests;
#[cfg(not(feature = "standalone"))]
use crate::http::middleware::example_middleware;
use crate::models::User;
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn configure() -> ApplicationBuilder {
    let builder = Application::configure().with_migrations(migrations());

    // Standalone runs the transactional Rust migrations only; an external
    // schema dump would need a SQLite CLI the release does not ship.
    #[cfg(not(feature = "standalone"))]
    let builder = builder.with_schema(laravel::db::schema!("database/schema"));

    // Server mode is production: never render debug/error internals even if
    // an ambient development environment enabled debug output.
    #[cfg(feature = "standalone")]
    let builder = builder.with_config(|config, _| {
        if config
            .get::<crate::config::services::StandaloneBoot>()
            .is_some_and(|boot| boot.server)
        {
            config.app.debug = false;
            config.session.driver = laravel::config::session::Driver::Database;
            config.session.lifetime = std::time::Duration::from_secs(120 * 60).into();
            config.session.expire_on_close = true;
            config.session.path = "/".to_owned();
            config.session.domain = None;
            config.session.secure = Some(true);
            config.session.http_only = true;
            config.session.same_site = laravel::cookie::SameSite::Strict;
            if !config.session.cookie.starts_with("__Host-") {
                let config_dir = config
                    .section::<crate::config::services::RuntimePaths>()
                    .standalone_config_dir
                    .clone();
                let suffix = config_dir
                    .and_then(|dir| crate::standalone::settings::installation_id(std::path::Path::new(&dir)).ok())
                    .map(|id| id.chars().take(16).collect::<String>())
                    .filter(|suffix| !suffix.is_empty())
                    .unwrap_or_else(|| "server".to_owned());
                config.session.cookie = format!("__Host-cv_{suffix}");
            }
        }
    });

    let builder = builder
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|routing, config| {
            #[cfg(feature = "standalone")]
            let server = config.section::<crate::config::services::StandaloneBoot>().server;
            #[cfg(not(feature = "standalone"))]
            let server = {
                let _ = config;
                false
            };
            routing
                .web(move |route| routes::web::routes(route, server))
                .channels(move |channels| routes::channels::routes(channels, server));
            if server {
                // Server mode exposes no non-public APIs; keep the JSON
                // 404 fallback under `/api` but register no handlers.
                routing.api(|_| {});
            } else {
                routing.api(routes::api::routes);
            }
            if !server {
                routing.health("/up");
            }
        })
        .with_middleware(|middleware, config| {
            #[cfg(feature = "standalone")]
            let server = config.section::<crate::config::services::StandaloneBoot>().server;
            #[cfg(feature = "standalone")]
            {
                if server {
                    middleware.trust_proxies(["127.0.0.1"]);
                    middleware.remove::<laravel::http::middleware::HandleCors>();
                    match crate::http::middleware::ServerIngress::from_config(config) {
                        Some(ingress) => {
                            middleware.trust_hosts([ingress.host]);
                        }
                        None => {
                            middleware.trust_hosts(Vec::<String>::new());
                        }
                    }
                } else {
                    middleware.trust_hosts(["127.0.0.1"]);
                }
                middleware.append(crate::http::middleware::local_admission);
                if server {
                    middleware.append(crate::http::middleware::server_admission);
                }
            }
            #[cfg(not(feature = "standalone"))]
            {
                let _ = config;
                middleware.trust_proxies(["127.0.0.1"]).trust_hosts([
                    "cv.nuc.ge",
                    "cv.lamart.ge",
                    "uchm4n.ge",
                    "*.uchm4n.ge",
                ]);
            }
            middleware.replace(laravel::http::middleware::TrimStrings::except(["vault_lesson.*"]));
            middleware.replace(laravel::http::middleware::ConvertEmptyStringsToNull::except([
                "vault_lesson.*",
            ]));
            middleware.web(|web| {
                #[cfg(feature = "standalone")]
                if server {
                    web.prepend(crate::http::middleware::server_response);
                }
                web.append(inertia::middleware(HandleInertiaRequests));
                #[cfg(feature = "standalone")]
                if !server {
                    web.append(crate::http::middleware::ensure_local_origin);
                }
                #[cfg(feature = "standalone")]
                web.append(crate::http::middleware::local_owner);
                #[cfg(not(feature = "standalone"))]
                web.append(example_middleware);
            });
            #[cfg(feature = "standalone")]
            if server {
                middleware.api(|api| {
                    api.append(crate::http::middleware::server_response);
                });
            }
        })
        .with_views(|views, config| {
            views.share("app_name", config.app.name.clone());
            let (reverb_key, reverb_host, reverb_port, reverb_scheme) = reverb_public(config);
            views.share("reverb_key", reverb_key);
            views.share("reverb_host", reverb_host);
            views.share("reverb_port", reverb_port);
            views.share("reverb_scheme", reverb_scheme);
            views.minijinja(|environment| {
                environment.add_filter("rich_text", rich_text);
                environment.add_function("date_range", date_range);
            });
        })
        .with_errors(|errors, config| {
            #[cfg(feature = "standalone")]
            if config.section::<crate::config::services::StandaloneBoot>().server {
                errors.respond(|response, _error, _request| crate::http::middleware::harden_error_response(response));
            }
            #[cfg(not(feature = "standalone"))]
            let _ = config;
            errors.render(
                |conflict: &crate::actions::knowledge_catalog::SpellingConflict, request, _| {
                    use laravel::http::{IntoResponse, Json, Redirect, StatusCode};
                    use laravel::validation::InvalidInput;

                    let invalid = InvalidInput::new().with(conflict.field.clone(), conflict.message.clone());
                    if request.expects_json() {
                        let body = serde_json::json!({
                            "message": conflict.message,
                            "errors": invalid,
                            "conflict": conflict,
                        });
                        return Some(Json(body).into_response().with_status(StatusCode::UNPROCESSABLE_ENTITY));
                    }
                    let redirect = Redirect::back()
                        .with_errors(&invalid)
                        .with("knowledge_conflict", conflict)
                        .with_input(request);
                    Some(redirect.into_response())
                },
            );
        });
    // Standalone queue/scheduler children signal post-boot readiness
    // and hold intake until their attempt is published (see
    // `child::worker_booted`); every other child passes through.
    #[cfg(feature = "standalone")]
    let builder = builder.booted(crate::standalone::child::worker_booted);
    builder
}

pub fn create() -> Application {
    configure().create()
}

/// Public Reverb fields for the root view's runtime Echo config: the browser
/// key, host, port, and scheme only — never the app secret. Empty outside
/// standalone builds, where the hosted/dev `VITE_*` Echo defaults apply.
#[cfg(feature = "standalone")]
fn reverb_public(config: &laravel::config::Config) -> (String, String, String, String) {
    use laravel::config::broadcasting::ConnectionConfig;

    if let Some(ConnectionConfig::Reverb(settings)) = config.broadcasting.connections.get("reverb")
        && !settings.key.is_empty()
    {
        // Server mode terminates TLS at the canonical proxy: the browser
        // connects to the public HTTPS endpoint while the publisher keeps
        // using the loopback Reverb connection.
        let server_mode = config.section::<crate::config::services::StandaloneBoot>().server;
        if server_mode {
            return match crate::http::middleware::ServerIngress::from_config(config) {
                Some(ingress) => (settings.key.clone(), ingress.host, "443".to_owned(), "https".to_owned()),
                None => (String::new(), String::new(), String::new(), String::new()),
            };
        }
        if let Ok(endpoint) = url::Url::parse(&settings.endpoint) {
            let host = endpoint.host_str().unwrap_or_default().to_owned();
            let port = endpoint.port().map(|port| port.to_string()).unwrap_or_default();
            return (settings.key.clone(), host, port, endpoint.scheme().to_owned());
        }
    }
    (String::new(), String::new(), String::new(), String::new())
}

#[cfg(not(feature = "standalone"))]
fn reverb_public(config: &laravel::config::Config) -> (String, String, String, String) {
    let _ = config;
    (String::new(), String::new(), String::new(), String::new())
}
