use std::cmp::Ordering;
use std::collections::BTreeMap;

use laravel::db;
use laravel::time::{Dates, Timestamp, ToSpan};
use laravel::validation::Sometimes;
use serde::{Deserialize, Serialize};

use crate::models::{JobPayload, Pipeline, PipelineStatus, ScanSource, ScanSourceSettings, SourceKind, SourceMapping};

pub const ITEMS_PAGE_SIZE: usize = 25;
pub const DEFAULT_SCAN_INTERVAL_SECONDS: i64 = 300;
pub const SCAN_INTERVAL_PRESETS: [i64; 11] = [30, 60, 120, 300, 900, 1800, 3600, 7200, 18000, 43200, 86400];

pub fn is_scan_interval_preset(seconds: i64) -> bool {
    SCAN_INTERVAL_PRESETS.contains(&seconds)
}

#[derive(Clone, Debug, Serialize, Deserialize, laravel::validation::Validate)]
pub struct SourceGroupSettings {
    pub start_folded: bool,
    #[serde(default)]
    #[validate(max_items(100), each(max_length(100)))]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned_at: Option<Timestamp>,
    #[serde(default = "default_scan_interval_seconds")]
    pub scan_interval_seconds: i64,
}

fn default_scan_interval_seconds() -> i64 {
    DEFAULT_SCAN_INTERVAL_SECONDS
}

#[derive(Clone, Debug, Deserialize, laravel::validation::Validate)]
pub struct SourceGroupSettingsInput {
    pub start_folded: bool,
    #[serde(default)]
    #[validate(max_items(100), each(max_length(100)))]
    pub tags: Vec<String>,
    pub pinned_at: Sometimes<Option<Timestamp>>,
    #[serde(default)]
    pub scan_interval_seconds: Option<i64>,
}

impl Default for SourceGroupSettings {
    fn default() -> Self {
        Self {
            start_folded: true,
            tags: Vec::new(),
            pinned_at: None,
            scan_interval_seconds: DEFAULT_SCAN_INTERVAL_SECONDS,
        }
    }
}

impl From<&ScanSourceSettings> for SourceGroupSettings {
    fn from(settings: &ScanSourceSettings) -> Self {
        Self {
            start_folded: settings.start_folded,
            tags: settings.tags.0.clone(),
            pinned_at: settings.pinned_at,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ScanSourceCard {
    pub id: i64,
    pub url: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub kind: Option<SourceKind>,
    pub needs_browser: bool,
    pub has_mapping: bool,
    /// The owner's current mapping, for reopening picks and formatting stored values.
    pub mapping: Option<SourceMapping>,
    pub last_fetched_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub fetched_count: u64,
    pub evaluated_count: u64,
    pub fresh_count: u64,
    pub settings: SourceGroupSettings,
}

const DESCRIPTION_EXCERPT_CHARS: usize = 300;
const METADATA_CARD_ENTRIES: usize = 12;
const METADATA_CARD_VALUE_CHARS: usize = 200;

#[derive(Clone, Debug, Serialize)]
pub struct ScheduledItemCard {
    pub id: i64,
    pub url: String,
    pub title: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub salary: Option<String>,
    pub score: Option<f64>,
    pub metadata: BTreeMap<String, Vec<String>>,
    pub metadata_truncated: bool,
    pub posted_at: Option<String>,
    pub status: PipelineStatus,
    pub error: Option<String>,
    pub evaluated_at: Option<Timestamp>,
    pub evaluation_started_at: Option<Timestamp>,
    pub fetched_at: Option<Timestamp>,
    pub matched_tags: Vec<String>,
}

pub fn matched_tags(payload: Option<&serde_json::Value>, tags: &[String]) -> Vec<String> {
    let Some(job) = payload.and_then(|value| serde_json::from_value::<JobPayload>(value.clone()).ok()) else {
        return Vec::new();
    };

    let title = job.title.as_deref().unwrap_or_default().to_lowercase();
    let description = job.description.as_deref().unwrap_or_default().to_lowercase();

    tags.iter()
        .filter(|tag| {
            let needle = tag.trim().to_lowercase();

            !needle.is_empty() && (title.contains(&needle) || description.contains(&needle))
        })
        .cloned()
        .collect()
}

impl ScheduledItemCard {
    pub fn from_pipeline(pipeline: &Pipeline, tags: &[String], mapping: Option<&SourceMapping>) -> Self {
        let mut card = Self::build(pipeline, mapping);
        card.matched_tags = matched_tags(pipeline.payload.as_ref(), tags);

        card
    }

    fn build(pipeline: &Pipeline, mapping: Option<&SourceMapping>) -> Self {
        let job = pipeline
            .payload
            .as_ref()
            .and_then(|payload| serde_json::from_value::<JobPayload>(payload.clone()).ok());
        let (metadata, metadata_truncated) = card_metadata(job.as_ref(), mapping);

        Self {
            id: pipeline.id,
            url: pipeline.url.clone(),
            title: job.as_ref().and_then(|job| job.title.clone()),
            company: job.as_ref().and_then(|job| job.company.clone()),
            location: job.as_ref().and_then(|job| job.location.clone()),
            description: job
                .as_ref()
                .and_then(|job| job.description.clone())
                .map(|text| text.chars().take(DESCRIPTION_EXCERPT_CHARS).collect()),
            salary: job.as_ref().and_then(|job| job.salary.clone()),
            score: pipeline.scan.as_ref().map(|scan| scan.score),
            metadata,
            metadata_truncated,
            posted_at: job.as_ref().and_then(|job| job.posted_at.clone()),
            status: pipeline.status,
            error: pipeline.error.clone(),
            evaluated_at: pipeline.evaluated_at,
            evaluation_started_at: pipeline.evaluation_started_at,
            fetched_at: pipeline.fetched_at,
            matched_tags: Vec::new(),
        }
    }
}

impl From<&Pipeline> for ScheduledItemCard {
    fn from(pipeline: &Pipeline) -> Self {
        Self::build(pipeline, None)
    }
}

fn metadata_entries(job: Option<&JobPayload>, mapping: Option<&SourceMapping>) -> Vec<(String, Vec<String>)> {
    let Some(job) = job else {
        return Vec::new();
    };

    let mut entries: Vec<(String, Vec<String>)> = match mapping {
        Some(mapping) => mapping
            .metadata
            .keys()
            .filter(|key| !is_internal_metadata_key(key))
            .filter_map(|key| normalize_metadata_value(job.extra.get(key)).map(|values| (key.clone(), values)))
            .collect(),
        None => job
            .extra
            .iter()
            .filter(|(key, _)| !is_internal_metadata_key(key))
            .filter_map(|(key, value)| normalize_metadata_value(Some(value)).map(|values| (key.clone(), values)))
            .collect(),
    };
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn card_metadata(job: Option<&JobPayload>, mapping: Option<&SourceMapping>) -> (BTreeMap<String, Vec<String>>, bool) {
    let mut entries = metadata_entries(job, mapping);
    let mut truncated = entries.len() > METADATA_CARD_ENTRIES;
    entries.truncate(METADATA_CARD_ENTRIES);

    let mut metadata = BTreeMap::new();
    for (key, values) in entries {
        let (values, clipped) = clip_metadata_values(values);
        truncated |= clipped;
        metadata.insert(key, values);
    }

    (metadata, truncated)
}

/// Full metadata for the detail drawer: same mapping filtering as cards,
/// without clipping the values to the table cell budget.
pub(crate) fn detail_metadata(
    payload: Option<&serde_json::Value>,
    mapping: Option<&SourceMapping>,
) -> BTreeMap<String, Vec<String>> {
    let job = payload.and_then(|value| serde_json::from_value::<JobPayload>(value.clone()).ok());

    metadata_entries(job.as_ref(), mapping).into_iter().collect()
}

fn normalize_metadata_value(value: Option<&serde_json::Value>) -> Option<Vec<String>> {
    match value? {
        serde_json::Value::String(text) => Some(vec![text.clone()]),
        serde_json::Value::Array(items) => {
            let values: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect();

            (!values.is_empty()).then_some(values)
        }
        _ => None,
    }
}

fn clip_metadata_values(values: Vec<String>) -> (Vec<String>, bool) {
    let mut remaining = METADATA_CARD_VALUE_CHARS;
    let mut clipped = false;
    let mut kept = Vec::new();

    for value in values {
        if remaining == 0 {
            clipped = true;
            break;
        }
        let length = value.chars().count();
        if length <= remaining {
            kept.push(value);
            remaining -= length;
        } else {
            kept.push(value.chars().take(remaining).collect());
            remaining = 0;
            clipped = true;
        }
    }

    (kept, clipped)
}

fn is_internal_metadata_key(key: &str) -> bool {
    matches!(key, "page_type" | "raw_text" | "description_html")
}

#[derive(Clone, Debug, Serialize)]
pub struct ItemsPage {
    pub data: Vec<ScheduledItemCard>,
    pub total: u64,
    pub page: usize,
    pub per_page: usize,
    pub last_page: usize,
    pub evaluation_timeout_seconds: u32,
}

pub async fn cards_for_user(user_id: u64) -> laravel::Result<Vec<ScanSourceCard>> {
    let sources = ScanSource::query()
        .filter(ScanSource::user_id.eq(user_id))
        .with(ScanSource::settings)
        .order_by(ScanSource::id.asc())
        .get()
        .await?;

    let mut cards = Vec::with_capacity(sources.len());
    for source in &sources {
        let fetched_count = Pipeline::query()
            .filter(Pipeline::source_id.eq(source.id))
            .filter(Pipeline::status.eq(PipelineStatus::Fetched))
            .count()
            .await?;
        let evaluated_count = Pipeline::query()
            .filter(Pipeline::source_id.eq(source.id))
            .filter(Pipeline::status.eq(PipelineStatus::Evaluated))
            .count()
            .await?;
        let fresh_count = Pipeline::query()
            .filter(Pipeline::source_id.eq(source.id))
            .filter(Pipeline::status.eq(PipelineStatus::Fetched))
            .filter(Pipeline::fetched_at.gt(laravel::now().minus(1.hours())))
            .count()
            .await?;

        let mut settings = source
            .settings
            .as_ref()
            .map(SourceGroupSettings::from)
            .unwrap_or_default();
        settings.scan_interval_seconds = source.scan_interval_seconds;

        cards.push(ScanSourceCard {
            id: source.id,
            url: source.url.clone(),
            name: source.name.clone(),
            enabled: source.enabled,
            kind: source.kind,
            needs_browser: source.needs_browser,
            has_mapping: source.mapping.is_some(),
            mapping: source.mapping.as_ref().map(|mapping| mapping.0.clone()),
            last_fetched_at: source.last_fetched_at,
            last_error: source.last_error.clone(),
            fetched_count,
            evaluated_count,
            fresh_count,
            settings,
        });
    }

    cards.sort_by(|a, b| match (&a.settings.pinned_at, &b.settings.pinned_at) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });

    Ok(cards)
}

pub async fn items_page(source: &ScanSource, page: usize, q: &str, tab: &str) -> laravel::Result<ItemsPage> {
    let page = page.max(1);
    let q = q.trim();
    let status = if tab == "evaluated" {
        PipelineStatus::Evaluated
    } else {
        PipelineStatus::Fetched
    };

    let mut query = Pipeline::query()
        .with(Pipeline::scan)
        .filter(Pipeline::source_id.eq(source.id))
        .filter(Pipeline::status.eq(status));

    if !q.is_empty() {
        query = query.filter(db::any([db::col("url").contains(q), db::col("payload").contains(q)]));
    }

    let total = query.count().await?;
    let rows = query
        .order_by(Pipeline::fetched_at.desc())
        .order_by(Pipeline::id.desc())
        .for_page(page as u64, ITEMS_PAGE_SIZE as u64)
        .get()
        .await?;
    let tags = ScanSourceSettings::first_where(ScanSourceSettings::scan_source_id.eq(source.id))
        .await?
        .map(|row| row.tags.0)
        .unwrap_or_default();

    let last_page = (total as usize).div_ceil(ITEMS_PAGE_SIZE).max(1);
    let mapping = source.mapping.as_ref().map(|mapping| &mapping.0);

    Ok(ItemsPage {
        data: rows
            .iter()
            .map(|pipeline| ScheduledItemCard::from_pipeline(pipeline, &tags, mapping))
            .collect(),
        total,
        page,
        per_page: ITEMS_PAGE_SIZE,
        last_page,
        evaluation_timeout_seconds: laravel::config()
            .section::<crate::config::services::AiEvaluation>()
            .effective_timeout_seconds(),
    })
}
