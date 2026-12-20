use crate::models::{Cv, JobPayload, KnowledgeExtraction, Observation, Pipeline, PipelineStatus};
use crate::services::job_scan::ai::{AiError, ScoreMode, ScoredJob, truncate_chars};
use crate::services::job_scan::mapping::body_hash;
use crate::services::job_scan::source::JobSource;

use super::{Catalog, Field, key};

pub const EXTRACTION_CONTRACT: i64 = 1;
const SCORING_DESCRIPTION_CHARS: usize = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Prepared {
    pub mode: ScoreMode,
    pub cached: Option<Vec<Observation>>,
}

pub fn fingerprint(job: &JobPayload) -> String {
    let input = serde_json::to_string(&(&job.title, &job.description)).unwrap_or_default();
    body_hash(&input)
}

pub async fn prepare(job: &JobPayload) -> laravel::Result<Prepared> {
    if !super::enabled()? {
        return Ok(standard());
    }

    match cached(job).await {
        Ok(Some(observations)) => Ok(Prepared {
            mode: ScoreMode::Standard,
            cached: Some(observations),
        }),
        Ok(None) => match known_spellings(job).await {
            Ok(known) => Ok(Prepared {
                mode: ScoreMode::Discover(known),
                cached: None,
            }),
            Err(error) => {
                report_lookup_failure(&error);
                Ok(standard())
            }
        },
        Err(error) => {
            report_lookup_failure(&error);
            Ok(standard())
        }
    }
}

pub async fn evaluate<S: JobSource>(
    source: &S,
    cv: &Cv,
    job: &JobPayload,
    prepared: &Prepared,
) -> Result<ScoredJob, AiError> {
    let scored = source.score(cv, job, &prepared.mode).await?;
    Ok(match &prepared.cached {
        Some(cached) => ScoredJob {
            evaluation: scored.evaluation,
            observations: Some(cached.clone()),
            complete: true,
        },
        None => scored,
    })
}

fn standard() -> Prepared {
    Prepared {
        mode: ScoreMode::Standard,
        cached: None,
    }
}

fn report_lookup_failure(error: &laravel::Error) {
    tracing::warn!(
        status = error.status().as_u16(),
        error_type = error.type_name(),
        "knowledge extraction reuse lookup failed; using standard scoring"
    );
}

async fn cached(job: &JobPayload) -> laravel::Result<Option<Vec<Observation>>> {
    let fingerprint = fingerprint(job);
    let candidates = KnowledgeExtraction::query()
        .filter(KnowledgeExtraction::contract.eq(EXTRACTION_CONTRACT))
        .filter(KnowledgeExtraction::fingerprint.eq(&fingerprint))
        .filter(KnowledgeExtraction::complete.eq(true))
        .order_by(KnowledgeExtraction::id.asc())
        .get()
        .await?;

    for candidate in candidates {
        if candidate.contract != EXTRACTION_CONTRACT || !candidate.complete {
            continue;
        }
        let Some(value) = candidate.observations.as_ref() else {
            continue;
        };
        let Ok(observations) = serde_json::from_value::<Vec<Observation>>(value.clone()) else {
            continue;
        };

        let Some(pipeline) = Pipeline::query()
            .with(Pipeline::scan)
            .find(candidate.pipeline_id)
            .await?
        else {
            continue;
        };
        if pipeline.status != PipelineStatus::Evaluated
            || pipeline.scan.as_ref().map(|scan| scan.id) != Some(candidate.scan_id)
        {
            continue;
        }
        let Some(payload) = pipeline.payload.as_ref() else {
            continue;
        };
        let Ok(saved) = serde_json::from_value::<JobPayload>(payload.clone()) else {
            continue;
        };
        if saved.title == job.title && saved.description == job.description {
            return Ok(Some(observations));
        }
    }

    Ok(None)
}

async fn known_spellings(job: &JobPayload) -> laravel::Result<Vec<String>> {
    let catalog = Catalog::load().await?;
    let title = job.title.as_deref().unwrap_or_default();
    let description = job.description.as_deref().unwrap_or_default();
    let visible_description = truncate_chars(description, SCORING_DESCRIPTION_CHARS);
    let mut spellings: Vec<String> = Vec::new();

    for mention in catalog.mentions(job) {
        let (text, visible_end) = match mention.field {
            Field::Title => (title, title.len()),
            Field::Description => (description, visible_description.len()),
        };
        if mention.span.end > visible_end {
            continue;
        }
        let Some(surface) = text.get(mention.span) else {
            continue;
        };
        let spelling_key = key(surface);
        if !spellings.iter().any(|existing| key(existing.as_str()) == spelling_key) {
            spellings.push(surface.to_string());
        }
    }

    Ok(spellings)
}
