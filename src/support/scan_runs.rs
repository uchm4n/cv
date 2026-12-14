use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::{ScanRun, ScanRunStatus};
use crate::services::job_scan::Outcome;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanCounts {
    pub evaluated: i64,
    pub skipped: i64,
    pub failed: i64,
    pub duplicates: i64,
}

impl ScanCounts {
    pub fn record(&mut self, outcome: &Outcome) {
        match outcome {
            Outcome::Evaluated { .. } => self.evaluated += 1,
            Outcome::Skipped { .. } => self.skipped += 1,
            Outcome::Failed { .. } => self.failed += 1,
            Outcome::Duplicate { .. } => self.duplicates += 1,
        }
    }

    pub fn record_failure(&mut self) {
        self.failed += 1;
    }

    pub fn record_duplicate(&mut self) {
        self.duplicates += 1;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ScanRunCard {
    pub scan_run_id: i64,
    pub cv_id: u64,
    pub status: ScanRunStatus,
    pub input: Vec<String>,
    pub force: bool,
    pub max_jobs: i64,
    pub counts: ScanCounts,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
}

impl From<&ScanRun> for ScanRunCard {
    fn from(run: &ScanRun) -> Self {
        Self {
            scan_run_id: run.id,
            cv_id: run.cv_id,
            status: run.status,
            input: run.input.0.clone(),
            force: run.force,
            max_jobs: run.max_jobs,
            counts: ScanCounts {
                evaluated: run.evaluated,
                skipped: run.skipped,
                failed: run.failed,
                duplicates: run.duplicates,
            },
            error: run.error.clone(),
            created_at: run.created_at,
            started_at: run.started_at,
            finished_at: run.finished_at,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScanRunFrame {
    Started { run: ScanRunCard },
    Progress { run: ScanRunCard },
    Completed { run: ScanRunCard },
    Failed { run: ScanRunCard },
}
