use std::path::PathBuf;

use laravel::console::{Console, command};

use crate::standalone::restore;

/// Import a validated workspace archive into a freshly migrated staging
/// database, transferring the destination owner/security snapshot from
/// the live snapshot copy. Internal role only: the supervisor spawns
/// this as a marked one-shot child while every service is drained; an
/// unmarked invocation never reaches here (standalone builds launch
/// the supervisor instead, Plan 03 rules).
#[command("workspace:import")]
pub async fn workspace_import(
    /// Archive chosen in the supervisor's native dialog (re-validated here).
    #[arg(long)]
    source: String,
    /// Freshly migrated staging database file (never the live database).
    #[arg(long)]
    staging_database: String,
    /// Consistent live snapshot the destination owner is transferred from.
    #[arg(long)]
    live_database: String,
    /// Expected SHA-256 of the archive file bytes.
    #[arg(long)]
    digest: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    let source = PathBuf::from(source);
    let staging = PathBuf::from(staging_database);
    let live = PathBuf::from(live_database);
    let imported =
        laravel::task::spawn_blocking(move || restore::import_records(&source, &staging, &live, &digest)).await;
    match imported {
        Ok(Ok(counts)) => {
            console.info(format!(
                "Imported {} profiles, {} pipelines and {} history records into staging.",
                counts.profiles,
                counts.pipelines,
                counts.scan_runs + counts.assistant_messages + counts.apply_runs
            ));
            Ok(0)
        }
        _ => {
            console.error("Workspace import failed.");
            Ok(1)
        }
    }
}
