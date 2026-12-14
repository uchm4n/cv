use laravel::config;
use laravel::queue::{IntoMiddleware, Queueable, job};

use crate::config::services::{Ai as AiConfig, Scan as ScanConfig};
use crate::models::{Cv, ScanRun, ScanRunStatus};
use crate::services::job_scan::ai::{AiClient, ai_pin_mismatch};
use crate::services::job_scan::fetcher::Fetcher;
use crate::services::job_scan::runs::{execute_scan_run, fail};
use crate::services::job_scan::source::WebJobSource;
use crate::services::realtime::broadcast_scan_run;
use crate::support::scan_runs::{ScanRunCard, ScanRunFrame};

#[derive(Queueable)]
pub struct RunScan {
    pub scan_run_id: i64,
    #[serde(default)]
    pub ai_revision: Option<u64>,
}

#[job(queue = "scans", timeout = 30.minutes())]
impl RunScan {
    fn middleware(&self) -> impl IntoMiddleware {
        crate::jobs::standalone_admission
    }

    async fn handle(self) -> laravel::Result<()> {
        let Some(run) = ScanRun::find(self.scan_run_id).await? else {
            return Ok(());
        };

        if matches!(run.status, ScanRunStatus::Completed | ScanRunStatus::Failed) {
            return Ok(());
        }

        if let Some(message) = ai_pin_mismatch(self.ai_revision) {
            return fail_run(run, message).await;
        }

        let cv = Cv::find_or_fail(run.cv_id).await?;
        let app_config = config();
        let ai = match AiClient::new(app_config.section::<AiConfig>()) {
            Ok(ai) => ai,
            Err(error) => return fail_run(run, error.to_string()).await,
        };
        let fetcher = match Fetcher::from_config(app_config.section::<ScanConfig>(), &app_config.app.base_path) {
            Ok(fetcher) => fetcher,
            Err(error) => return fail_run(run, error).await,
        };
        let source = WebJobSource::new(ai, fetcher);

        let result = execute_scan_run(run, &source, &cv).await;
        source.close().await;

        result.map(|_| ())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(run) = ScanRun::find(self.scan_run_id).await? {
            let failed = fail(run, &error.to_string()).await?;
            if failed.status != ScanRunStatus::Failed {
                return Ok(());
            }
            broadcast_scan_run(
                failed.user_id,
                ScanRunFrame::Failed {
                    run: ScanRunCard::from(&failed),
                },
            )
            .await;
        }

        Ok(())
    }
}

async fn fail_run(run: ScanRun, error: String) -> laravel::Result<()> {
    let failed = fail(run, &error).await?;
    if failed.status != ScanRunStatus::Failed {
        return Ok(());
    }
    broadcast_scan_run(
        failed.user_id,
        ScanRunFrame::Failed {
            run: ScanRunCard::from(&failed),
        },
    )
    .await;

    Err(laravel::Error::msg(error))
}
