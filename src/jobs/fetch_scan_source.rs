use laravel::config;
use laravel::queue::{IntoMiddleware, Queueable, job};

use crate::config::services::Scan as ScanConfig;
use crate::models::ScanSource;
use crate::services::job_scan::ai::ai_pin_mismatch;
use crate::services::job_scan::sources::{LiveSourceFetcher, execute_fetch_source, record_source_failure};

#[derive(Queueable)]
pub struct FetchScanSource {
    pub scan_source_id: i64,
    pub force_favicon: bool,
    #[serde(default)]
    pub scheduled: bool,
    #[serde(default)]
    pub ai_revision: Option<u64>,
}

#[job(queue = "scans", timeout = 10.minutes())]
impl FetchScanSource {
    fn middleware(&self) -> impl IntoMiddleware {
        crate::jobs::standalone_admission
    }

    async fn handle(self) -> laravel::Result<()> {
        #[cfg(feature = "standalone")]
        if self.scheduled && !crate::standalone::Settings::scheduled_scans_enabled()? {
            return Ok(());
        }
        let Some(source) = ScanSource::find(self.scan_source_id).await? else {
            return Ok(());
        };

        if !source.enabled {
            return Ok(());
        }

        if let Some(message) = ai_pin_mismatch(self.ai_revision) {
            record_source_failure(&source, &message).await?;
            return Ok(());
        }

        let app_config = config();
        let fetcher = match LiveSourceFetcher::new(
            app_config.section::<ScanConfig>(),
            &app_config.app.base_path,
            source.kind,
        ) {
            Ok(fetcher) => fetcher,
            Err(error) => {
                record_source_failure(&source, &error).await?;
                return Ok(());
            }
        };

        let result = execute_fetch_source(&source, &fetcher, self.force_favicon).await;
        fetcher.close().await;

        result.map(|_| ())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(source) = ScanSource::find(self.scan_source_id).await? {
            let _ = record_source_failure(&source, &error.to_string()).await;
        }

        Ok(())
    }
}
