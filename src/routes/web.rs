use laravel::auth::{Authenticate, RedirectIfAuthenticated};
use laravel::http::middleware::{LimitUploads, Timeout};
use laravel::prelude::*;
use laravel::time::ToSpan;

use crate::http::handlers::{admin, cv, cv_pdf, intro};

/// Internal loopback boot proof: returns the SHA-256 hex digest of the
/// one-boot nonce the supervisor gave only this web child. The nonce
/// itself never travels over HTTP. Inert (404) without a nonce, which is
/// every hosted boot.
#[cfg(feature = "standalone")]
pub(crate) async fn boot_proof() -> laravel::Result<String> {
    use sha2::{Digest as _, Sha256};

    match crate::config::services::boot_nonce() {
        Some(nonce) => {
            let digest = Sha256::digest(nonce.as_bytes());
            Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
        }
        None => Err(laravel::abort(404)),
    }
}

pub fn routes(route: &mut Router) {
    #[cfg(feature = "standalone")]
    route.get("/local/boot-proof", boot_proof);
    #[cfg(feature = "standalone")]
    route.get("/local/launch", admin::local_sessions::show);
    #[cfg(feature = "standalone")]
    route.post("/local/session", admin::local_sessions::store);
    #[cfg(not(feature = "standalone"))]
    route.get("/", cv::show);
    #[cfg(not(feature = "standalone"))]
    route.get("/cv.pdf", cv_pdf::show);
    #[cfg(not(feature = "standalone"))]
    route.get("/intro.mp3", intro::audio);
    #[cfg(not(feature = "standalone"))]
    route.get("/intro.mp4", intro::video);
    #[cfg(feature = "standalone")]
    route.middleware(Authenticate).group(|route| {
        route.get("/", cv::show);
        route.get("/cv.pdf", cv_pdf::show);
        route.get("/intro.mp3", intro::audio);
        route.get("/intro.mp4", intro::video);
    });

    route.prefix("/admin").group(|route| {
        route.middleware(RedirectIfAuthenticated).group(|route| {
            route.get("/login", admin::auth::show_login);
            #[cfg(feature = "standalone")]
            route.post("/login", admin::auth::local_login);
            #[cfg(not(feature = "standalone"))]
            route.post("/login", admin::auth::login);
        });

        route.middleware(Authenticate).group(|route| {
            route.get("/", admin::dashboard::index);
            route.get("/pipelines/{pipeline}", admin::pipelines::show);
            route.post("/apply-runs/{apply_run}/resume", admin::apply_runs::resume);
            route.post("/apply-runs/{apply_run}/cancel", admin::apply_runs::cancel);
            route.post("/pipelines/{pipeline}/rescans", admin::pipeline_rescans::store);
            route.post(
                "/pipelines/{pipeline}/tailored-cvs",
                admin::pipeline_tailored_cvs::store,
            );
            route.post("/pipelines/{pipeline}/cover-letters", admin::cover_letters::store);
            route.post(
                "/pipelines/{pipeline}/applications",
                admin::pipeline_applications::store,
            );
            route.get("/cover-letters/{cover_letter}", admin::cover_letters::show);
            route.get("/cover-letters/{cover_letter}/pdf", admin::cover_letters::pdf);
            route.post("/scans", admin::scans::store);
            route.get("/knowledge-vault", admin::knowledge::index);
            route.get("/knowledge-vault/topics/{topic}", admin::knowledge::show);
            route.patch("/knowledge-vault/topics/{topic}", admin::knowledge::update);
            route.post("/knowledge-vault/lessons", admin::knowledge_lessons::store);
            route.patch("/knowledge-vault/lessons/{chapter}", admin::knowledge_lessons::update);
            route
                .post(
                    "/knowledge-vault/topics/{topic}/chapters",
                    admin::knowledge_chapters::store,
                )
                .middleware(Timeout::after(3.minutes()));
            route.get("/knowledge-vault/suggestions", admin::knowledge_suggestions::index);
            route.delete("/knowledge-vault/suggestions", admin::knowledge_suggestions::destroy);
            route.patch(
                "/knowledge-vault/suggestions/{topic}",
                admin::knowledge_suggestions::update,
            );
            route.get("/knowledge-vault/settings", admin::knowledge_settings::index);
            route.post("/knowledge-vault/subjects", admin::knowledge_subjects::store);
            route.patch("/knowledge-vault/subjects/{subject}", admin::knowledge_subjects::update);
            route.post("/knowledge-vault/reclaims/{topic}", admin::knowledge_reclaims::store);
            route.post(
                "/knowledge-vault/archives/{kind}/{id}",
                admin::knowledge_archives::store,
            );
            route.patch(
                "/knowledge-vault/archives/{kind}/{id}",
                admin::knowledge_archives::update,
            );
            route.delete(
                "/knowledge-vault/archives/{kind}/{id}",
                admin::knowledge_archives::destroy,
            );
            route.post("/knowledge-vault/categories", admin::knowledge_categories::store);
            route.patch(
                "/knowledge-vault/categories/{category}",
                admin::knowledge_categories::update,
            );
            route.delete(
                "/knowledge-vault/categories/{category}",
                admin::knowledge_categories::destroy,
            );
            route.patch(
                "/knowledge-vault/topics/{topic}/matches/{pipeline}",
                admin::knowledge_matches::update,
            );
            route.post("/knowledge-vault/indexes", admin::knowledge_indexes::store);
            route.post("/knowledge-vault/reindexes", admin::knowledge_reindexes::store);
            route.patch("/knowledge-vault/reindexes/{run}", admin::knowledge_reindexes::update);
            route.get("/scheduled-scans", admin::scan_sources::index);
            route.post("/scheduled-scans", admin::scan_sources::store);
            route.delete("/scheduled-scans/{scan_source}", admin::scan_sources::destroy);
            route.patch("/scheduled-scans/{scan_source}", admin::scan_sources::toggle);
            route.patch(
                "/scheduled-scans/{scan_source}/settings",
                admin::scan_sources::update_settings,
            );
            route.delete(
                "/scheduled-scans/{scan_source}/settings",
                admin::scan_sources::reset_settings,
            );
            route.post("/scheduled-scans/{scan_source}/refresh", admin::scan_sources::refresh);
            route.post(
                "/scheduled-scans/{scan_source}/mapping",
                admin::scan_sources::save_mapping,
            );
            // Let the picker return its own timeout and close the tab before the HTTP deadline.
            route
                .post("/scheduled-scans/picker-sessions", admin::picker::create_session)
                .middleware(Timeout::after(3.minutes()));
            route.get("/scheduled-scans/picker-sessions/{id}/page", admin::picker::page);
            route.get("/scheduled-scans/picker-sessions/{id}/data", admin::picker::data);
            route.post("/scheduled-scans/picker-sessions/{id}/preview", admin::picker::preview);
            route.get("/scheduled-scans/{scan_source}/items", admin::scan_sources::items);
            route.post("/scheduled-scans/evaluate", admin::scan_sources::evaluate);
            route.post(
                "/scheduled-scans/{scan_source}/evaluate-all",
                admin::scan_sources::evaluate_all,
            );
            route.get("/scheduled-scans/{scan_source}/favicon", admin::scan_sources::favicon);
            route.get("/scan-runs/{scan_run}", admin::scan_runs::show);
            route.get("/assistant/messages", admin::assistant::index);
            route.post("/assistant/messages", admin::assistant::store);
            route.post("/logout", admin::auth::logout);
            #[cfg(feature = "standalone")]
            route.put("/settings/password", admin::local_password::update);
            #[cfg(feature = "standalone")]
            route.delete("/settings/password", admin::local_password::destroy);
            #[cfg(feature = "standalone")]
            route.post("/settings/ai-tests", admin::ai_tests::store);
            #[cfg(feature = "standalone")]
            route.get("/settings", admin::settings::index);
            #[cfg(feature = "standalone")]
            route.patch("/settings/{section}", admin::settings::update);
            #[cfg(feature = "standalone")]
            route.get("/update", admin::updates::show);
            #[cfg(feature = "standalone")]
            route.post("/service-actions", admin::service_actions::store);
            #[cfg(feature = "standalone")]
            route.get(
                "/service-actions/restore-preview",
                admin::service_actions::restore_preview,
            );
            #[cfg(feature = "standalone")]
            route.get("/onboarding", admin::onboarding::show);
            #[cfg(feature = "standalone")]
            route.patch("/onboarding", admin::onboarding::update);
            route.get("/cv", admin::cv::index);
            route.get("/cv/create", admin::cv::create);
            route.post("/cv", admin::cv::store);
            route.get("/cv/{cv}", admin::cv::edit);
            route.patch("/cv/{cv}", admin::cv::update);
            route.get("/cv/{cv}/preview", admin::cv::preview);
            route.get("/cv/{cv}/pdf", admin::cv::pdf);
            route.get("/cv/{cv}/export", admin::cv_exports::show);
            route.post("/cv-imports/json", admin::cv_imports::store);
            route
                .post("/cv-imports/pdf", admin::cv_imports::store_pdf)
                .middleware(LimitUploads::bytes(
                    crate::services::cv_import::PDF_MAX_BYTES + 1024 * 1024,
                ));
            route.delete("/cv-imports/{handle}", admin::cv_imports::destroy_pdf);
            route.post("/cv-imports/{handle}/draft", admin::cv_imports::store_draft);
            route.post("/cv-imports/discard", admin::cv_imports::destroy);
            route.post("/cv/{cv}/activate", admin::cv::activate);
            route.delete("/cv/{cv}", admin::cv::destroy);
        });
    });

    route.fallback(async || laravel::abort(404));
}
