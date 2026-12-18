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
    #[serde(default)]
    pub claim_token: Option<String>,
}

#[job(queue = "scans", timeout = 10.minutes())]
impl FetchScanSource {
    fn middleware(&self) -> impl IntoMiddleware {
        crate::jobs::standalone_admission
    }

    async fn handle(self) -> laravel::Result<()> {
        let source_id = self.scan_source_id;
        let claim_token = self.claim_token.clone();
        let result = async {
            #[cfg(feature = "standalone")]
            if self.scheduled && !crate::standalone::Settings::scheduled_scans_enabled()? {
                return Ok(());
            }
            let Some(source) = ScanSource::find(source_id).await? else {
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
        .await;

        if let Err(error) = crate::actions::scan_sources::clear_fetch_claim(source_id, claim_token.as_deref()).await {
            tracing::warn!(source_id, %error, "could not clear scan source fetch claim");
        }

        result
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(source) = ScanSource::find(self.scan_source_id).await? {
            let _ = record_source_failure(&source, &error.to_string()).await;
        }
        if let Err(error) =
            crate::actions::scan_sources::clear_fetch_claim(self.scan_source_id, self.claim_token.as_deref()).await
        {
            tracing::warn!(source_id = self.scan_source_id, %error, "could not clear scan source fetch claim");
        }

        Ok(())
    }
}
