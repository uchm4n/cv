use crate::models::User;

#[cfg(feature = "standalone")]
pub mod ai_tests;
pub mod apply_runs;
pub mod assistant;
pub mod auth;
pub mod cover_letters;
pub mod cv;
pub mod cv_exports;
pub mod cv_imports;
pub mod cv_themes;
pub mod dashboard;
pub mod knowledge;
pub mod knowledge_archives;
pub mod knowledge_categories;
pub mod knowledge_chapters;
pub mod knowledge_indexes;
pub mod knowledge_lessons;
pub mod knowledge_matches;
pub mod knowledge_reclaims;
pub mod knowledge_reindexes;
pub mod knowledge_settings;
pub mod knowledge_subjects;
pub mod knowledge_suggestions;
#[cfg(feature = "standalone")]
pub mod local_password;
#[cfg(feature = "standalone")]
pub mod local_sessions;
#[cfg(feature = "standalone")]
pub mod onboarding;
pub mod picker;
pub mod pipeline_applications;
pub mod pipeline_rescans;
pub mod pipeline_tailored_cvs;
pub mod pipelines;
pub mod requests;
pub mod scan_runs;
pub mod scan_source_names;
pub mod scan_sources;
pub mod scans;
#[cfg(feature = "standalone")]
pub mod service_actions;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod updates;
#[cfg(feature = "standalone")]
pub mod workspace_transfers;

/// Whether an AI destination is usable right now, shared by the
/// hosted and standalone handlers that gate entry points on it.
pub(crate) fn ai_configured() -> bool {
    let ai = laravel::config().section::<crate::config::services::Ai>().clone();
    crate::services::ai::AiClient::new(&ai).is_ok()
}

pub fn ensure_knowledge_access(user: &User) -> laravel::Result<()> {
    if !crate::services::knowledge::enabled()? || !user.is_admin() {
        return Err(laravel::abort(404));
    }
    Ok(())
}
