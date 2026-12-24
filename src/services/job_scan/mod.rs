use std::collections::HashSet;

use ::url::Url;
use laravel::db;
use laravel::model::{create, update};

use crate::actions::knowledge as knowledge_actions;
use crate::models::{
    Cv, Decision, Evaluation, JobPayload, KnowledgeExtraction, PageType, Pipeline, PipelineStatus, Scan,
};
use crate::services::job_scan::ai::{ExtractedJob, ScoredJob, truncate_chars};
use crate::services::job_scan::browser::auth_wall_reason;
use crate::services::job_scan::fetch::FetchError;
use crate::services::job_scan::source::JobSource;
use crate::services::job_scan::url::{is_public_host, normalize_url};
use crate::services::knowledge::{self, Catalog, extraction};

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

    if page.used_browser
        && let Some(reason) = auth_wall_reason(&page.text)
    {
        save_skipped(&normalized, raw_url, None, &page.text, PageType::NotJob, &reason).await?;
        outcomes.push(Outcome::Skipped {
            url: normalized,
            reason,
        });

        return Ok(InputReport {
            input_url: raw_url.into(),
            outcomes,
        });
    }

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
            let auth_reason = if page.used_browser {
                auth_wall_reason(&page.text)
            } else {
                None
            };
            let reason = auth_reason.unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
            save_skipped(&normalized, raw_url, None, &page.text, PageType::NotJob, &reason).await?;
            outcomes.push(Outcome::Skipped {
                url: normalized,
                reason,
            });
        }
        PageType::Listing => {
            Box::pin(process_listing(
                source,
                cv,
                &normalized,
                &page.final_url,
                extraction.jobs,
                options,
                &mut outcomes,
            ))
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

            outcomes.push(Box::pin(save_job(source, cv, &normalized, raw_url, None, &page.text, job)).await?);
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

        if page.used_browser
            && let Some(reason) = auth_wall_reason(&page.text)
        {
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
            continue;
        }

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
                    Box::pin(save_job(
                        source,
                        cv,
                        &normalized,
                        &child_original_url,
                        Some(listing_url),
                        &page.text,
                        job,
                    ))
                    .await?,
                );
            }
            PageType::NotJob => {
                let auth_reason = if page.used_browser {
                    auth_wall_reason(&page.text)
                } else {
                    None
                };
                let reason =
                    auth_reason.unwrap_or_else(|| extraction.reason.unwrap_or_else(|| "no job content".into()));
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

    let prepared = extraction::prepare(&payload).await?;
    let pipeline = save_pipeline(
        url,
        original_url,
        source_url,
        PipelineStatus::Fetched,
        Some(&payload),
        None,
        None,
    )
    .await?;
    let attempt = DirectAttempt {
        pipeline_id: pipeline.id,
        fetched_at: pipeline.fetched_at,
        payload: serde_json::to_value(&payload)?,
    };

    match extraction::evaluate(source, cv, &payload, &prepared).await {
        Ok(scored) => {
            let Some((scan_id, evaluation)) =
                Box::pin(complete_direct(&attempt, &payload, cv, source.model_id(), scored)).await?
            else {
                return Ok(Outcome::Skipped {
                    url: url.into(),
                    reason: "evaluation superseded by a newer result".into(),
                });
            };

            Ok(Outcome::Evaluated {
                pipeline_id: attempt.pipeline_id,
                scan_id,
                company,
                title,
                score: evaluation.score,
                decision: evaluation.decision,
            })
        }
        Err(error) => {
            let error = error.to_string();
            if Box::pin(fail_direct(&attempt, original_url, source_url, &error)).await? {
                Ok(Outcome::Failed { url: url.into(), error })
            } else {
                Ok(Outcome::Skipped {
                    url: url.into(),
                    reason: "evaluation superseded by a newer result".into(),
                })
            }
        }
    }
}

struct DirectAttempt {
    pipeline_id: i64,
    fetched_at: Option<laravel::time::Timestamp>,
    payload: serde_json::Value,
}

async fn complete_direct(
    attempt: &DirectAttempt,
    job: &JobPayload,
    cv: &Cv,
    model: &str,
    scored: ScoredJob,
) -> laravel::Result<Option<(i64, Evaluation)>> {
    let pipeline_id = attempt.pipeline_id;
    let attempt_fetched_at = attempt.fetched_at;
    let attempt_payload = attempt.payload.clone();
    let job = job.clone();
    let cv = cv.clone();
    let model = model.to_string();
    let evaluation = scored.evaluation;
    let evaluation_result = evaluation.clone();
    let observations = scored.observations;
    let complete = scored.complete;
    let payload = Some(attempt.payload.clone());

    let scan_id = db::transaction(async move |_| {
        let Some(mut row) = Pipeline::find(pipeline_id).await? else {
            return Ok(None);
        };
        if row.status != PipelineStatus::Fetched
            || row.fetched_at != attempt_fetched_at
            || row.payload.as_ref() != Some(&attempt_payload)
        {
            return Ok(None);
        }
        let catalog = if knowledge::enabled()? {
            Some(Box::pin(Catalog::load()).await?)
        } else {
            None
        };
        let scan = save_scan(&row, &cv, &model, &evaluation).await?;
        let status = PipelineStatus::Evaluated;
        let evaluated_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
        let error: Option<String> = None;
        let fetched_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
        update!(row {
            status,
            evaluated_at,
            error,
            payload,
            fetched_at
        })
        .await?;
        let refreshed = Pipeline::query().with(Pipeline::scan).find_or_fail(pipeline_id).await?;
        if let Some(catalog) = catalog.as_ref() {
            knowledge_actions::index_current(catalog, &refreshed, &scan, &job, observations.as_deref(), complete)
                .await?;
        }
        Ok(Some(scan.id))
    })
    .await?;

    Ok(scan_id.map(|scan_id| (scan_id, evaluation_result)))
}

async fn fail_direct(
    attempt: &DirectAttempt,
    original_url: &str,
    source_url: Option<&str>,
    error: &str,
) -> laravel::Result<bool> {
    let pipeline_id = attempt.pipeline_id;
    let attempt_fetched_at = attempt.fetched_at;
    let attempt_payload = attempt.payload.clone();
    let original_url = original_url.to_string();
    let source_url = source_url.map(str::to_string);
    let error = error.to_string();

    db::transaction(async move |_| {
        let Some(mut row) = Pipeline::find(pipeline_id).await? else {
            return Ok(false);
        };
        if row.status != PipelineStatus::Fetched
            || row.fetched_at != attempt_fetched_at
            || row.payload.as_ref() != Some(&attempt_payload)
        {
            return Ok(false);
        }
        let error = Some(error);
        let fetched_at: Option<laravel::time::Timestamp> = Some(laravel::now().into());
        update!(row {
            original_url,
            source_url,
            error,
            fetched_at
        })
        .await?;
        delete_scan(&mut row).await?;
        Ok(true)
    })
    .await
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
    let replacement = payload
        .as_ref()
        .and_then(|value| serde_json::from_value::<JobPayload>(value.clone()).ok())
        .map(|job| (job.title, job.description))
        .unwrap_or((None, None));
    let url = url.to_string();
    let original_url = original_url.to_string();
    let source_url = source_url.map(str::to_string);
    let error = error.map(str::to_string);
    let fetched_at: Option<laravel::time::Timestamp> =
        (status != PipelineStatus::Failed).then(|| laravel::now().into());

    db::transaction(
        async move |_| match Pipeline::first_where(Pipeline::url.eq(url.as_str())).await? {
            Some(mut pipeline) => {
                let changed = match pipeline.payload.as_ref() {
                    Some(value) => match serde_json::from_value::<JobPayload>(value.clone()) {
                        Ok(prior) => prior.title != replacement.0 || prior.description != replacement.1,
                        Err(_) => true,
                    },
                    None => replacement.0.is_some() || replacement.1.is_some(),
                };
                if changed
                    && knowledge::enabled()?
                    && let Some(old) =
                        KnowledgeExtraction::first_where(KnowledgeExtraction::pipeline_id.eq(pipeline.id)).await?
                {
                    old.delete().await?;
                }
                let id = pipeline.id;
                let source_id = source_id.or(pipeline.source_id);
                let url = url.clone();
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
        },
    )
    .await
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
