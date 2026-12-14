pub mod evaluate_pipeline;
pub mod fetch_scan_source;
pub mod run_assistant_turn;
pub mod run_scan;

pub use evaluate_pipeline::{EvaluatePipeline, execute_evaluate_pipeline};
pub use fetch_scan_source::FetchScanSource;
pub use run_assistant_turn::RunAssistantTurn;
pub use run_scan::RunScan;

use laravel::queue::{Attempt, Next, middleware};
#[cfg(feature = "standalone")]
use laravel::time::ToSpan;

/// Re-validate attempt admission before every job execution
/// (standalone): the supervisor revokes the attempt marker at drain,
/// and a worker that reserved a job just before revocation must not
/// start it against storage that is about to move. The job is
/// released back to the queue unstarted (never deleted, never run);
/// in-flight jobs already past this gate complete gracefully.
#[middleware]
pub async fn standalone_admission(attempt: &Attempt, next: Next) -> laravel::Result<()> {
    #[cfg(feature = "standalone")]
    if !crate::standalone::control::web_admitted() {
        attempt.release(2.seconds());
        return Ok(());
    }
    #[cfg(not(feature = "standalone"))]
    let _ = attempt;
    next.run().await
}
