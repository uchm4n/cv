use laravel::config;
use laravel::console::{Console, command};

use crate::config::services::{Ai as AiConfig, Scan as ScanConfig};
use crate::models::{Cv, CvType};
use crate::services::job_scan::ai::AiClient;
use crate::services::job_scan::fetcher::Fetcher;
use crate::services::job_scan::source::WebJobSource;
use crate::services::job_scan::{Outcome, ScanOptions, prepare_inputs, scan_url};
use crate::support::cvs;

/// Scan job URLs, extract postings, and score them against a CV.
#[command("scan")]
pub async fn scan(
    /// One or more job posting or careers page URLs.
    #[arg(required = true)]
    urls: Vec<String>,
    /// Base CV profile ID to score against, or a legacy type: full-stack-developer or ai-developer.
    #[arg(long, value_name = "ID|TYPE")]
    cv: Option<String>,
    /// Refetch and re-score URLs that already exist.
    #[arg(long)]
    force: bool,
    /// Maximum jobs discovered per listing page.
    #[arg(long, default_value_t = 20)]
    max_jobs: usize,
    console: &mut Console,
) -> laravel::Result<u8> {
    let cv = match cv {
        Some(value) => {
            if let Ok(id) = value.trim().parse::<u64>() {
                match cvs::base(id).await? {
                    Some(base) => base,
                    None => {
                        console.error("The CV id must identify an existing base profile.");
                        return Ok(1);
                    }
                }
            } else if let Ok(cv_type) = value.parse::<CvType>() {
                let Some(base) = cvs::legacy_profile(cv_type).await? else {
                    console.error("The CV type must identify exactly one base profile.");
                    return Ok(1);
                };
                base
            } else {
                console.error(format!(
                    "unknown CV `{value}`: give a base profile id or a legacy type (full-stack-developer, ai-developer)"
                ));
                return Ok(1);
            }
        }
        None => match cvs::scan_profile().await? {
            Some(cv) => cv,
            None => {
                console.error("No base CV profile. Add one in the CV editor.");
                return Ok(1);
            }
        },
    };

    let ai = match AiClient::new(config().section::<AiConfig>()) {
        Ok(ai) => ai,
        Err(error) => {
            console.error(error.to_string());
            return Ok(1);
        }
    };

    let app_config = config();
    let scan_config = app_config.section::<ScanConfig>();
    let fetcher = match Fetcher::from_config(scan_config, &app_config.app.base_path) {
        Ok(fetcher) => fetcher,
        Err(error) => {
            console.error(error);
            return Ok(1);
        }
    };

    let source = WebJobSource::new(ai, fetcher);
    let options = ScanOptions {
        force,
        max_jobs: max_jobs.min(100),
    };

    let result = run_scan(&source, &cv, urls, options, console).await;
    source.close().await;
    result
}

async fn run_scan(
    source: &WebJobSource,
    cv: &Cv,
    urls: Vec<String>,
    options: ScanOptions,
    console: &mut Console,
) -> laravel::Result<u8> {
    let prepared = prepare_inputs(&urls);
    let mut evaluated = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut duplicates = 0;

    for (url, error) in prepared.failures {
        failed += 1;
        console.error(format!("failed {url}: {error}"));
    }

    for url in prepared.duplicates {
        duplicates += 1;
        console.info(format!("skipped {url}: duplicate input"));
    }

    for url in prepared.urls {
        let report = scan_url(source, cv, &url, &options).await?;

        for outcome in report.outcomes {
            match outcome {
                Outcome::Evaluated {
                    pipeline_id,
                    scan_id,
                    company,
                    title,
                    score,
                    decision,
                } => {
                    evaluated += 1;
                    console.line(format!("+ {company} — {title}"));
                    console.line(format!("  score {score:.1}/5 — {}", decision.label()));
                    console.line(format!("  pipeline #{pipeline_id}, scan #{scan_id}"));
                }
                Outcome::Skipped { url, reason } => {
                    skipped += 1;
                    console.info(format!("skipped {url}: {reason}"));
                }
                Outcome::Failed { url, error } => {
                    failed += 1;
                    console.error(format!("failed {url}: {error}"));
                }
                Outcome::Duplicate { url } => {
                    duplicates += 1;
                    console.info(format!("skipped {url}: already in pipeline"));
                }
            }
        }
    }

    console.line(format!(
        "Summary: {evaluated} evaluated, {skipped} skipped, {failed} failed, {duplicates} duplicates"
    ));

    Ok(if evaluated + skipped + duplicates > 0 { 0 } else { 1 })
}
