use std::path::PathBuf;

use laravel::console::{Console, command};

use crate::standalone::Paths;
use crate::standalone::backup;

/// Export the standalone workspace as a portable archive. Internal
/// role only: the supervisor spawns this as a marked one-shot child
/// with a read-only snapshot URL; an unmarked invocation never reaches
/// here (standalone builds launch the supervisor instead).
#[command("workspace:export")]
pub async fn workspace_export(
    /// Destination `.zip` path chosen in the supervisor's Save dialog.
    #[arg(long)]
    destination: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    let Some(paths) = paths_from_env() else {
        console.error("Workspace export failed.");
        return Ok(1);
    };
    let destination = PathBuf::from(destination);
    let exported = laravel::task::spawn_blocking(move || backup::export(&paths, &destination)).await;
    match exported {
        Ok(Ok(summary)) => {
            console.info(format!(
                "Exported {} profiles, {} pipelines and {} documents ({} bytes).",
                summary.profiles, summary.pipelines, summary.documents, summary.bytes
            ));
            Ok(0)
        }
        _ => {
            console.error("Workspace export failed.");
            Ok(1)
        }
    }
}

/// Reconstruct the supervisor's resolved paths from the child-config
/// sections it handed down (child envs are framework config, not
/// process env). Every root is supervisor-controlled; a missing piece
/// fails the export instead of guessing a location.
fn paths_from_env() -> Option<Paths> {
    use crate::config::services::{Cv, RuntimePaths, Scan};

    let runtime = laravel::config().section::<RuntimePaths>().clone();
    let data = PathBuf::from(runtime.standalone_data_dir.filter(|value| !value.trim().is_empty())?);
    let pick = |value: &Option<String>, name: &str| {
        value
            .clone()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data.join(name))
    };
    Some(Paths {
        config: PathBuf::from(runtime.standalone_config_dir.filter(|value| !value.trim().is_empty())?),
        cache: pick(&runtime.cache_dir, "cache"),
        logs: pick(&runtime.standalone_logs_dir, "logs"),
        browser_profile: PathBuf::from(laravel::config().section::<Scan>().clone().profile_dir),
        documents: pick(&runtime.documents_dir, "documents"),
        media: PathBuf::from(laravel::config().section::<Cv>().clone().media_path),
        backups: pick(&runtime.standalone_backups_dir, "backups"),
        data,
        database: PathBuf::from(
            runtime
                .standalone_database_path
                .filter(|value| !value.trim().is_empty())?,
        ),
    })
}
