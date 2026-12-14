use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use aisdk::core::tools::{Tool, ToolExecute};
use laravel::time::{Dates, ToSpan};
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;

use crate::actions::scan_runs::{self, ScanStartError};
use crate::models::{Decision, Pipeline, PipelineStatus, ScanRun};
use crate::support::assistant::AssistantResult;
use crate::support::cvs;
use crate::support::pipelines::PipelineCard;
use crate::support::scan_runs::ScanRunCard;

pub const TOOL_NAMES: [&str; 6] = [
    "search_pipelines",
    "get_pipeline",
    "start_scan",
    "rescan_pipeline",
    "tailor_cv",
    "get_scan_run",
];

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct SearchPipelinesInput {
    pub query: Option<String>,
    pub decision: Option<Decision>,
    pub status: Option<PipelineStatus>,
    pub min_score: Option<f32>,
    pub days: Option<u32>,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct PipelineInput {
    pub pipeline_id: i64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct StartScanInput {
    pub urls: Vec<String>,
    pub cv_id: Option<u64>,
    pub force: Option<bool>,
    pub max_jobs: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ScanRunInput {
    pub scan_run_id: i64,
}

pub fn tools(user_id: u64) -> Vec<Tool> {
    let context = laravel::context::Context::current().expect("assistant tools run in a job");
    let cache: ToolCache = Arc::new(Mutex::new(HashMap::new()));

    vec![
        Tool {
            name: "search_pipelines".into(),
            description: "Search scored pipelines with optional title/company query, decision, status, score, and recency filters. Use this for any question about existing jobs or scores.".into(),
            input_schema: schema_for!(SearchPipelinesInput),
            execute: scoped(context.clone(), user_id, cache.clone(), "search_pipelines", search_pipelines),
        },
        Tool {
            name: "get_pipeline".into(),
            description: "Read one pipeline with its full job payload and scan evaluation.".into(),
            input_schema: schema_for!(PipelineInput),
            execute: scoped(context.clone(), user_id, cache.clone(), "get_pipeline", get_pipeline),
        },
        Tool {
            name: "start_scan".into(),
            description: "Queue a scan for one or more URLs. Pass cv_id for a named base profile from BASE CV PROFILES; omit it to use the active CV's base profile. Returns a live run card; it does not wait for the scan.".into(),
            input_schema: schema_for!(StartScanInput),
            execute: scoped(context.clone(), user_id, cache.clone(), "start_scan", start_scan),
        },
        Tool {
            name: "rescan_pipeline".into(),
            description: "Re-fetch and re-score an existing pipeline. Returns a live run card.".into(),
            input_schema: schema_for!(PipelineInput),
            execute: scoped(context.clone(), user_id, cache.clone(), "rescan_pipeline", rescan_pipeline),
        },
        Tool {
            name: "tailor_cv".into(),
            description: "Create or regenerate a job-tailored CV for an evaluated pipeline. New CVs are saved disabled; regenerated CVs keep their status.".into(),
            input_schema: schema_for!(PipelineInput),
            execute: scoped(context.clone(), user_id, cache.clone(), "tailor_cv", tailor_cv),
        },
        Tool {
            name: "get_scan_run".into(),
            description: "Read the current status and counts of a scan run.".into(),
            input_schema: schema_for!(ScanRunInput),
            execute: scoped(context.clone(), user_id, cache, "get_scan_run", get_scan_run),
        },
    ]
}

type ToolCache = Arc<Mutex<HashMap<String, String>>>;

fn scoped<T, F, Fut>(
    context: laravel::context::Context,
    user_id: u64,
    cache: ToolCache,
    name: &'static str,
    call: F,
) -> ToolExecute
where
    T: for<'de> Deserialize<'de> + Send + 'static,
    F: Fn(u64, T) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = aisdk::Result<String>> + Send + 'static,
{
    ToolExecute::from_async(move |_ctx, input| {
        let context = context.clone();
        let call = call.clone();
        let cache = cache.clone();

        async move {
            // ponytail: per-turn cache for aisdk#114 — OpenRouter can replay a tool call, so
            // return the first result instead of running the tool twice. Remove when fixed upstream.
            let key = format!("{name}:{input}");

            if let Some(output) = cache.lock().expect("tool cache poisoned").get(&key).cloned() {
                return Ok(output);
            }

            let input = serde_json::from_value::<T>(input)
                .map_err(|error| aisdk::Error::ToolCallError(format!("invalid tool input: {error}")))?;

            let output = context.scope(call(user_id, input)).await;

            if let Ok(value) = &output {
                cache.lock().expect("tool cache poisoned").insert(key, value.clone());
            }

            output
        }
    })
}

pub async fn search_pipelines(user_id: u64, input: SearchPipelinesInput) -> aisdk::Result<String> {
    let _ = user_id;
    let days = input.days.unwrap_or(30).clamp(1, 90) as i64;
    let cutoff = laravel::now().minus(days.days()).timestamp();
    let pipelines = Pipeline::query()
        .with(Pipeline::scan)
        .filter(Pipeline::updated_at.ge(cutoff))
        .order_by(Pipeline::updated_at.desc())
        .limit(200)
        .get()
        .await
        .map_err(tool_error)?;

    let query = input.query.map(|query| query.to_lowercase());
    let status = input.status.unwrap_or(PipelineStatus::Evaluated);
    let mut cards: Vec<PipelineCard> = pipelines
        .iter()
        .map(|pipeline| PipelineCard::from_pipeline(pipeline, pipeline.scan.as_ref()))
        .filter(|card| card.status == status)
        .filter(|card| input.decision.is_none_or(|decision| card.decision == Some(decision)))
        .filter(|card| {
            input
                .min_score
                .is_none_or(|min| card.score.is_some_and(|score| score >= f64::from(min)))
        })
        .filter(|card| {
            query.as_ref().is_none_or(|query| {
                [card.company.as_deref(), card.title.as_deref(), card.summary.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|value| value.to_lowercase().contains(query))
            })
        })
        .collect();

    cards.sort_by(|left, right| {
        right
            .score
            .unwrap_or(0.0)
            .total_cmp(&left.score.unwrap_or(0.0))
            .then_with(|| right.display_at.cmp(&left.display_at))
    });
    cards.truncate(input.limit.unwrap_or(10).clamp(1, 25) as usize);

    json_result(AssistantResult::Pipelines { items: cards })
}

pub async fn get_pipeline(user_id: u64, input: PipelineInput) -> aisdk::Result<String> {
    let _ = user_id;
    let pipeline = Pipeline::query()
        .with(Pipeline::scan)
        .find(input.pipeline_id)
        .await
        .map_err(tool_error)?;

    let Some(pipeline) = pipeline else {
        return error_result("Pipeline not found.");
    };

    let card = PipelineCard::from_pipeline(&pipeline, pipeline.scan.as_ref());

    serde_json::to_string(&serde_json::json!({
        "kind": "pipeline",
        "item": card,
        "detail": pipeline,
    }))
    .map_err(|error| aisdk::Error::ToolCallError(error.to_string()))
}

pub async fn start_scan(user_id: u64, input: StartScanInput) -> aisdk::Result<String> {
    let mut seen = HashSet::new();
    let urls: Vec<String> = input
        .urls
        .into_iter()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty() && seen.insert(url.clone()))
        .collect();

    if urls.is_empty() {
        return error_result("Provide at least one URL to scan.");
    }

    if urls.len() > 20 {
        return error_result("Scan at most 20 URLs at a time.");
    }

    let cv = match input.cv_id {
        Some(id) => match cvs::base(id).await.map_err(tool_error)? {
            Some(cv) => cv,
            None => return error_result("Choose an existing base CV profile by its ID from BASE CV PROFILES."),
        },
        None => match cvs::scan_profile().await.map_err(tool_error)? {
            Some(cv) => cv,
            None => return error_result("No base CV profile. Activate a CV or add one in the CV editor."),
        },
    };
    let max_jobs = input.max_jobs.unwrap_or(20).clamp(1, 100) as usize;
    let force = input.force.unwrap_or(false);

    match scan_runs::start(user_id, &cv, urls, force, max_jobs).await {
        Ok(run) => json_result(AssistantResult::ScanRun {
            run: ScanRunCard::from(&run),
        }),
        Err(ScanStartError::AlreadyRunning) => error_result("A scan is already running."),
        Err(ScanStartError::Queue(_)) => {
            error_result("Could not queue the scan. Check the queue connection and worker logs.")
        }
        Err(ScanStartError::Framework(error)) => Err(tool_error(error)),
    }
}

pub async fn rescan_pipeline(user_id: u64, input: PipelineInput) -> aisdk::Result<String> {
    let Some(pipeline) = Pipeline::find(input.pipeline_id).await.map_err(tool_error)? else {
        return error_result("Pipeline not found.");
    };
    let Some(cv) = cvs::scan_profile().await.map_err(tool_error)? else {
        return error_result("No base CV profile. Add one in the CV editor.");
    };

    match scan_runs::rescan(user_id, &cv, &pipeline).await {
        Ok(run) => json_result(AssistantResult::ScanRun {
            run: ScanRunCard::from(&run),
        }),
        Err(ScanStartError::AlreadyRunning) => error_result("A scan is already running."),
        Err(ScanStartError::Queue(_)) => {
            error_result("Could not queue the scan. Check the queue connection and worker logs.")
        }
        Err(ScanStartError::Framework(error)) => Err(tool_error(error)),
    }
}

pub async fn tailor_cv(_user_id: u64, input: PipelineInput) -> aisdk::Result<String> {
    let pipeline = Pipeline::query()
        .with(Pipeline::scan)
        .find(input.pipeline_id)
        .await
        .map_err(tool_error)?;

    let Some(pipeline) = pipeline else {
        return error_result("Pipeline not found.");
    };

    match crate::actions::cv_tailoring::tailor(&pipeline).await {
        Ok(cv) => json_result(AssistantResult::TailoredCv {
            cv_id: cv.id,
            label: tailored_label(&pipeline),
            active: cv.is_active(),
        }),
        Err(error) => error_result(error.to_string()),
    }
}

fn tailored_label(pipeline: &Pipeline) -> String {
    let field = |key: &str| {
        pipeline
            .payload
            .as_ref()
            .and_then(|payload| payload.get(key))
            .and_then(serde_json::Value::as_str)
    };

    match (field("title"), field("company")) {
        (Some(title), Some(company)) => format!("Tailored · {title} at {company}"),
        (Some(title), None) => format!("Tailored · {title}"),
        _ => "Tailored CV".into(),
    }
}

pub async fn get_scan_run(user_id: u64, input: ScanRunInput) -> aisdk::Result<String> {
    let Some(run) = ScanRun::find(input.scan_run_id).await.map_err(tool_error)? else {
        return error_result("Scan run not found.");
    };

    if run.user_id != user_id {
        return error_result("Scan run not found.");
    }

    json_result(AssistantResult::ScanRun {
        run: ScanRunCard::from(&run),
    })
}

fn json_result(result: AssistantResult) -> aisdk::Result<String> {
    serde_json::to_string(&result).map_err(|error| aisdk::Error::ToolCallError(error.to_string()))
}

fn error_result(message: impl Into<String>) -> aisdk::Result<String> {
    json_result(AssistantResult::Error {
        message: message.into(),
    })
}

fn tool_error(error: impl std::fmt::Display) -> aisdk::Error {
    aisdk::Error::ToolCallError(error.to_string())
}
