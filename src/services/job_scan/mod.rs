use std::collections::HashSet;

use ::url::Url;
use laravel::db;
use laravel::model::{create, update};

use crate::models::{Cv, Decision, Evaluation, JobPayload, PageType, Pipeline, PipelineStatus, Scan};
use crate::services::job_scan::ai::{ExtractedJob, ScoreMode, truncate_chars};
use crate::services::job_scan::browser::auth_wall_reason;
use crate::services::job_scan::fetch::FetchError;
use crate::services::job_scan::source::JobSource;
use crate::services::job_scan::url::{is_public_host, normalize_url};

pub mod ai;
pub mod browser;
pub mod fetch;
pub mod fetcher;
pub mod mapping;
pub mod runs;
pub mod source;
pub mod sources;
pub mod url;

pub struct PreparedInputs {
    pub urls: Vec<String>,
    pub failures: Vec<(String, String)>,
    pub duplicates: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct ScanOptions {
    pub force: bool,
    pub max_jobs: usize,
}

#[derive(Debug)]
pub enum Outcome {
    Evaluated {
        pipeline_id: i64,
        scan_id: i64,
        company: String,
        title: String,
        score: f64,
        decision: Decision,
    },
    Skipped {
        url: String,
        reason: String,
    },
    Failed {
        url: String,
        error: String,
    },
    Duplicate {
        url: String,
    },
}

#[derive(Debug)]
pub struct InputReport {
    pub input_url: String,
    pub outcomes: Vec<Outcome>,
}

pub fn prepare_inputs(raw: &[String]) -> PreparedInputs {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    let mut failures = Vec::new();
    let mut duplicates = Vec::new();

    for input in raw {
        match normalize_url(input) {
            Ok(normalized) => {
                if seen.insert(normalized.clone()) {
                    urls.push(normalized);
                } else {
                    duplicates.push(input.clone());
                }
            }
            Err(error) => failures.push((input.clone(), error.to_string())),
        }
    }

    PreparedInputs {
        urls,
        failures,
        duplicates,
    }
}

pub async fn scan_url<S: JobSource>(
    source: &S,
    cv: &Cv,
    raw_url: &str,
    options: &ScanOptions,
) -> laravel::Result<InputReport> {
    let mut outcomes = Vec::new();

    let normalized = match normalize_url(raw_url) {
        Ok(url) => url,
        Err(error) => {
            outcomes.push(Outcome::Failed {
                url: raw_url.into(),
                error: error.to_string(),
            });

            return Ok(InputReport {
                input_url: raw_url.into(),
                outcomes,
            });
        }
    };

    if !options.force
        && Pipeline::first_where(Pipeline::url.eq(normalized.as_str()))
            .await?
            .is_some()
    {
        outcomes.push(Outcome::Duplicate { url: normalized });

        return Ok(InputReport {
            input_url: raw_url.into(),
            outcomes,
        });
    }

    let url = match Url::parse(&normalized) {
        Ok(url) => url,
        Err(error) => {
            outcomes.push(Outcome::Failed {
                url: normalized,
                error: format!("invalid URL: {error}"),
            });

            return Ok(InputReport {
                input_url: raw_url.into(),
                outcomes,
            });
        }
    };

    if !is_public_host(&url) {
        outcomes.push(Outcome::Failed {
            url: normalized,
            error: "only public web addresses are supported".into(),
        });

        return Ok(InputReport {
            input_url: raw_url.into(),
            outcomes,
        });
    }

    let page = match source.fetch(&url).await {
        Ok(page) => page,
        Err(error) => {
            if let Some(reason) = skip_reason(&error) {
                skip_pipeline(&normalized, raw_url, None, &reason).await?;
                outcomes.push(Outcome::Skipped {
                    url: normalized,
                    reason,
                });
            } else {
                let error = error.to_string();
                fail_pipeline(&normalized, raw_url, None, &error).await?;
                outcomes.push(Outcome::Failed { url: normalized, error });
            }

            return Ok(InputReport {
                input_url: raw_url.into(),
                outcomes,
            });
        }
    };

    let extraction = match source.extract(&page.text, page.final_url.as_str()).await {
        Ok(extraction) => extraction,
        Err(error) => {
            let error = error.to_string();
            fail_pipeline(&normalized, raw_url, None, &error).await?;
            outcomes.push(Outcome::Failed { url: normalized, error });

            return Ok(InputReport {
                input_url: raw_url.into(),
                outcomes,
            });
        }
    };

    match extraction.page_type {
        PageType::NotJob => {
            let reason = auth_wall_reason(&page.text)
                .unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
            save_skipped(&normalized, raw_url, None, &page.text, PageType::NotJob, &reason).await?;
            outcomes.push(Outcome::Skipped {
                url: normalized,
                reason,
            });
        }
        PageType::Listing => {
            process_listing(
                source,
                cv,
                &normalized,
                &page.final_url,
                extraction.jobs,
                options,
                &mut outcomes,
            )
            .await?;
        }
        PageType::Job => {
            let Some(job) = extraction.jobs.into_iter().next() else {
                let error = "job page returned no job data".to_string();
                fail_pipeline(&normalized, raw_url, None, &error).await?;
                outcomes.push(Outcome::Failed { url: normalized, error });

                return Ok(InputReport {
                    input_url: raw_url.into(),
                    outcomes,
                });
            };

            outcomes.push(save_job(source, cv, &normalized, raw_url, None, &page.text, job).await?);
        }
    }

    Ok(InputReport {
        input_url: raw_url.into(),
        outcomes,
    })
}

async fn process_listing<S: JobSource>(
    source: &S,
    cv: &Cv,
    listing_url: &str,
    listing: &Url,
    jobs: Vec<ExtractedJob>,
    options: &ScanOptions,
    outcomes: &mut Vec<Outcome>,
) -> laravel::Result<()> {
    if options.force
        && let Some(pipeline) = Pipeline::first_where(Pipeline::url.eq(listing_url)).await?
    {
        pipeline.delete().await?;
    }

    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let final_listing = normalize_url(listing.as_str()).unwrap_or_else(|_| listing.to_string());

    for job in jobs {
        let Some(raw_url) = job.url else {
            outcomes.push(Outcome::Skipped {
                url: listing_url.into(),
                reason: "listing entry has no URL".into(),
            });
            continue;
        };

        let resolved = match listing.join(&raw_url) {
            Ok(url) => url,
            Err(error) => {
                outcomes.push(Outcome::Skipped {
                    url: raw_url,
                    reason: format!("invalid listing link: {error}"),
                });
                continue;
            }
        };

        let normalized = match normalize_url(resolved.as_str()) {
            Ok(url) => url,
            Err(error) => {
                outcomes.push(Outcome::Skipped {
                    url: resolved.to_string(),
                    reason: error.to_string(),
                });
                continue;
            }
        };

        if normalized == listing_url || normalized == final_listing {
            outcomes.push(Outcome::Skipped {
                url: normalized,
                reason: "listing links to itself".into(),
            });
            continue;
        }

        if !seen.insert(normalized.clone()) {
            outcomes.push(Outcome::Duplicate { url: normalized });
            continue;
        }

        if !options.force
            && Pipeline::first_where(Pipeline::url.eq(normalized.as_str()))
                .await?
                .is_some()
        {
            outcomes.push(Outcome::Duplicate { url: normalized });
            continue;
        }

        let url = match Url::parse(&normalized) {
            Ok(url) => url,
            Err(error) => {
                outcomes.push(Outcome::Skipped {
                    url: normalized,
                    reason: format!("invalid URL: {error}"),
                });
                continue;
            }
        };

        if !is_public_host(&url) {
            outcomes.push(Outcome::Skipped {
                url: normalized,
                reason: "only public web addresses are supported".into(),
            });
            continue;
        }

        candidates.push((normalized, resolved.to_string(), url));
    }

    if candidates.is_empty() {
        outcomes.push(Outcome::Skipped {
            url: listing_url.into(),
            reason: "no job links found".into(),
        });

        return Ok(());
    }

    for (normalized, child_original_url, url) in candidates.into_iter().take(options.max_jobs.min(100)) {
        let page = match source.fetch(&url).await {
            Ok(page) => page,
            Err(error) => {
                if let Some(reason) = skip_reason(&error) {
                    skip_pipeline(&normalized, &child_original_url, Some(listing_url), &reason).await?;
                    outcomes.push(Outcome::Skipped {
                        url: normalized,
                        reason,
                    });
                } else {
                    let error = error.to_string();
                    fail_pipeline(&normalized, &child_original_url, Some(listing_url), &error).await?;
                    outcomes.push(Outcome::Failed { url: normalized, error });
                }
                continue;
            }
        };

        let extraction = match source.extract(&page.text, page.final_url.as_str()).await {
            Ok(extraction) => extraction,
            Err(error) => {
                let error = error.to_string();
                fail_pipeline(&normalized, &child_original_url, Some(listing_url), &error).await?;
                outcomes.push(Outcome::Failed { url: normalized, error });
                continue;
            }
        };

        match extraction.page_type {
            PageType::Job => {
                let Some(job) = extraction.jobs.into_iter().next() else {
                    let error = "job page returned no job data".to_string();
                    fail_pipeline(&normalized, &child_original_url, Some(listing_url), &error).await?;
                    outcomes.push(Outcome::Failed { url: normalized, error });
                    continue;
                };

                outcomes.push(
                    save_job(
                        source,
                        cv,
                        &normalized,
                        &child_original_url,
                        Some(listing_url),
                        &page.text,
                        job,
                    )
                    .await?,
                );
            }
            PageType::NotJob => {
                let reason = auth_wall_reason(&page.text)
                    .unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
                save_skipped(
                    &normalized,
                    &child_original_url,
                    Some(listing_url),
                    &page.text,
                    PageType::NotJob,
                    &reason,
                )
                .await?;
                outcomes.push(Outcome::Skipped {
                    url: normalized,
                    reason,
                });
            }
            PageType::Listing => {
                let reason = "nested listing not followed".to_string();
                save_skipped(
                    &normalized,
                    &child_original_url,
                    Some(listing_url),
                    &page.text,
                    PageType::Listing,
                    &reason,
                )
                .await?;
                outcomes.push(Outcome::Skipped {
                    url: normalized,
                    reason,
                });
            }
        }
    }

    Ok(())
}

async fn save_skipped(
    url: &str,
    original_url: &str,
    source_url: Option<&str>,
    page_text: &str,
    page_type: PageType,
    reason: &str,
) -> laravel::Result<Pipeline> {
    let payload = empty_payload(page_text, page_type);
    let mut pipeline = save_pipeline(
        url,
        original_url,
        source_url,
        PipelineStatus::Skipped,
        Some(&payload),
        Some(reason),
        None,
    )
    .await?;
    delete_scan(&mut pipeline).await?;

    Ok(pipeline)
}

async fn save_job<S: JobSource>(
    source: &S,
    cv: &Cv,
    url: &str,
    original_url: &str,
    source_url: Option<&str>,
    page_text: &str,
    job: ExtractedJob,
) -> laravel::Result<Outcome> {
    let company = job.company.clone().unwrap_or_default();
    let title = job.title.clone().unwrap_or_default();

    let mut extra = serde_json::Map::new();
    for (key, value) in &job.metadata {
        if crate::services::job_scan::mapping::is_reserved_metadata_key(key) {
            continue;
        }
        extra.insert(key.clone(), serde_json::Value::String(value.clone()));
    }
    let (description, description_html) = crate::services::job_scan::mapping::split_description_html(
        job.description.clone(),
        job.description_html.clone(),
    );
    if let Some(html) = description_html {
        extra.insert("description_html".into(), serde_json::Value::String(html));
    }

    let payload = JobPayload {
        title: job.title,
        company: job.company,
        location: job.location,
        description,
        employment_type: job.employment_type,
        salary: job.salary,
        posted_at: job.posted_at,
        apply_url: job.apply_url,
        page_type: PageType::Job,
        raw_text: truncate_chars(page_text, 60_000),
        extra,
    };

    let mut pipeline = save_pipeline(
        url,
        original_url,
        source_url,
        PipelineStatus::Fetched,
        Some(&payload),
        None,
        None,
    )
    .await?;

    match source.score(cv, &payload, &ScoreMode::Standard).await {
        Ok(scored) => {
            let evaluation = scored.evaluation;
            let scan = save_scan(&pipeline, cv, source.model_id(), &evaluation).await?;
            let mut evaluated = save_pipeline(
                url,
                original_url,
                source_url,
                PipelineStatus::Evaluated,
                Some(&payload),
                None,
                None,
            )
            .await?;
            let evaluated_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
            update!(evaluated { evaluated_at }).await?;

            Ok(Outcome::Evaluated {
                pipeline_id: pipeline.id,
                scan_id: scan.id,
                company,
                title,
                score: evaluation.score,
                decision: evaluation.decision,
            })
        }
        Err(error) => {
            let error = error.to_string();
            save_pipeline(
                url,
                original_url,
                source_url,
                PipelineStatus::Fetched,
                Some(&payload),
                Some(&error),
                None,
            )
            .await?;
            delete_scan(&mut pipeline).await?;

            Ok(Outcome::Failed { url: url.into(), error })
        }
    }
}

fn skip_reason(error: &FetchError) -> Option<String> {
    match error {
        FetchError::NeedsBrowser(count) => {
            Some(format!("page needs a browser; only {count} characters of visible text"))
        }
        FetchError::RenderedTooLittle(text) => {
            Some(auth_wall_reason(text).unwrap_or_else(|| "page rendered too little usable text".into()))
        }
        _ => None,
    }
}

async fn skip_pipeline(
    url: &str,
    original_url: &str,
    source_url: Option<&str>,
    reason: &str,
) -> laravel::Result<Pipeline> {
    let mut pipeline = save_pipeline(
        url,
        original_url,
        source_url,
        PipelineStatus::Skipped,
        None,
        Some(reason),
        None,
    )
    .await?;
    delete_scan(&mut pipeline).await?;

    Ok(pipeline)
}

async fn fail_pipeline(
    url: &str,
    original_url: &str,
    source_url: Option<&str>,
    error: &str,
) -> laravel::Result<Pipeline> {
    let mut pipeline = save_pipeline(
        url,
        original_url,
        source_url,
        PipelineStatus::Failed,
        None,
        Some(error),
        None,
    )
    .await?;
    delete_scan(&mut pipeline).await?;

    Ok(pipeline)
}

async fn save_pipeline(
    url: &str,
    original_url: &str,
    source_url: Option<&str>,
    status: PipelineStatus,
    payload: Option<&JobPayload>,
    error: Option<&str>,
    source_id: Option<i64>,
) -> laravel::Result<Pipeline> {
    let payload = payload.map(serde_json::to_value).transpose()?;
    let source_url = source_url.map(str::to_string);
    let error = error.map(str::to_string);
    let fetched_at: Option<laravel::time::Timestamp> =
        (status != PipelineStatus::Failed).then(|| laravel::now().into());

    match Pipeline::first_where(Pipeline::url.eq(url)).await? {
        Some(mut pipeline) => {
            let id = pipeline.id;
            let source_id = source_id.or(pipeline.source_id);
            update!(pipeline {
                url,
                original_url,
                source_url,
                status,
                payload,
                error,
                fetched_at,
                source_id
            })
            .await?;

            Ok(Pipeline::find_or_fail(id).await?)
        }
        None => {
            create!(Pipeline {
                url,
                original_url,
                source_url,
                status,
                payload,
                error,
                fetched_at,
                source_id,
            })
            .await
        }
    }
}

pub(crate) async fn save_scan(
    pipeline: &Pipeline,
    cv: &Cv,
    model: &str,
    evaluation: &Evaluation,
) -> laravel::Result<Scan> {
    let cv_id = cv.id;
    let score = evaluation.score;
    let decision = evaluation.decision;
    let archetype = evaluation.archetype.clone();
    let confidence = evaluation.confidence;
    let summary = evaluation.summary.clone();
    let model = model.to_string();
    let evaluated_at: laravel::time::Timestamp = laravel::now().into();

    match Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await? {
        Some(mut scan) => {
            let id = scan.id;
            let evaluation = db::Json(evaluation.clone());
            update!(scan {
                cv_id,
                score,
                decision,
                archetype,
                confidence,
                summary,
                evaluation,
                model,
                evaluated_at
            })
            .await?;

            Ok(Scan::find_or_fail(id).await?)
        }
        None => {
            let evaluation = db::Json(evaluation.clone());
            create!(Scan {
                pipeline_id: pipeline.id,
                cv_id,
                score,
                decision,
                archetype,
                confidence,
                summary,
                evaluation,
                model,
                evaluated_at,
            })
            .await
        }
    }
}

async fn delete_scan(pipeline: &mut Pipeline) -> laravel::Result<()> {
    if let Some(scan) = Scan::first_where(Scan::pipeline_id.eq(pipeline.id)).await? {
        scan.delete().await?;
    }

    // Invariant: `evaluated_at` is set exactly when a Scan row exists.
    let evaluated_at: Option<laravel::time::Timestamp> = None;
    update!(pipeline { evaluated_at }).await?;

    Ok(())
}

fn empty_payload(page_text: &str, page_type: PageType) -> JobPayload {
    JobPayload {
        title: None,
        company: None,
        location: None,
        description: None,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        page_type,
        raw_text: truncate_chars(page_text, 60_000),
        extra: Default::default(),
    }
}
