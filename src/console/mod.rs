mod fetch_sources;
mod inspire;
mod scan;
mod scan_login;
#[cfg(feature = "standalone")]
mod standalone_init;
#[cfg(feature = "standalone")]
mod workspace_export;
#[cfg(feature = "standalone")]
mod workspace_import;

use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    // The sample task is hosted-only: standalone descendants are fail-closed
    // outside the allowlist, so it must never be scheduled there.
    #[cfg(not(feature = "standalone"))]
    schedule.command("inspire").hourly();
    schedule.command("workflow:recover").every_five_minutes();
    schedule.command("workflow:prune").daily();
    #[cfg(feature = "standalone")]
    schedule.command("sources:fetch --scheduled").every_five_minutes();
    #[cfg(not(feature = "standalone"))]
    schedule.command("sources:fetch").every_five_minutes();
}
