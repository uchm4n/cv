use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use laravel::config;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::services::Scan as ScanConfig;
use crate::models::{SourceKind, SourceMapping};
use crate::services::job_scan::ai::ExtractedJob;
use crate::services::job_scan::mapping::{detect_kind, picker_html_snapshot, replay};
use crate::services::job_scan::sources::{LiveSourceFetcher, SourceFetcher};
use crate::services::job_scan::url::{is_public_host, normalize_url};

#[derive(Clone, Debug, Serialize)]
pub struct PickerSessionView {
    pub id: String,
    pub kind: SourceKind,
    pub final_url: String,
    pub used_browser: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PickerMeta {
    kind: SourceKind,
    final_url: String,
    created_at: i64,
    #[serde(default)]
    used_browser: bool,
}

impl PickerMeta {
    fn expired(&self, now: i64) -> bool {
        self.created_at < now - 24 * 60 * 60
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PickerData {
    pub kind: SourceKind,
    pub final_url: String,
    pub body: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PickerPreviewItem {
    pub title: Option<String>,
    pub url: Option<String>,
    pub description: Option<String>,
    pub salary: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub posted_at: Option<String>,
    pub employment_type: Option<String>,
    pub apply_url: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PickerPreview {
    pub count: usize,
    pub items: Vec<PickerPreviewItem>,
}

fn picker_dir() -> PathBuf {
    crate::config::services::picker_dir()
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())
}

pub async fn create_session(raw_url: &str, kind: Option<SourceKind>) -> Result<PickerSessionView, String> {
    let app_config = config();
    let mut config = app_config.section::<ScanConfig>().clone();
    config.window = "visible".into();
    let fetcher = LiveSourceFetcher::new(&config, &app_config.app.base_path, kind)?;
    // Unknown sources can spend up to 20 seconds probing for JSON/XML first.
    let budget = Duration::from_secs(config.timeout_seconds.clamp(1, 120) + 20);
    let result = tokio::time::timeout(budget, create_session_with(raw_url, &fetcher)).await;
    if tokio::time::timeout(Duration::from_secs(3), fetcher.close())
        .await
        .is_err()
    {
        tracing::warn!("timed out closing the picker tab");
    }
    result.map_err(|_| "The picker timed out. Check the automation browser and retry.".to_string())?
}

pub async fn create_session_with<S: SourceFetcher>(raw_url: &str, fetcher: &S) -> Result<PickerSessionView, String> {
    let normalized = normalize_url(raw_url).map_err(|error| error.to_string())?;
    let parsed = Url::parse(&normalized).map_err(|error| error.to_string())?;
    if !is_public_host(&parsed) {
        return Err("Enter a URL on a public host.".into());
    }

    cleanup_stale_sessions();

    // The picker is an interactive mapping view: HTML pages should be
    // fetched through the dedicated browser profile so logged-in
    // sessions are visible. LiveSourceFetcher still probes JSON/XML
    // feeds over HTTP before touching the browser.
    let fetched = fetcher
        .fetch_source(&parsed, true)
        .await
        .map_err(|error| error.to_string())?;

    let kind = detect_kind(&fetched.content_type, &fetched.body);
    let id = laravel::str::random(32);
    let dir = picker_dir();
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;

    let meta = PickerMeta {
        kind,
        final_url: fetched.final_url.to_string(),
        created_at: laravel::now().timestamp().as_second(),
        used_browser: fetched.used_browser,
    };
    let meta_json = serde_json::to_string(&meta).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(format!("{id}.json")), &meta_json).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(format!("{id}.body")), &fetched.body).map_err(|error| error.to_string())?;
    #[cfg(feature = "standalone")]
    {
        crate::standalone::storage::generated(&dir.join(format!("{id}.json")), meta_json.as_bytes());
        crate::standalone::storage::generated(&dir.join(format!("{id}.body")), fetched.body.as_bytes());
    }

    Ok(PickerSessionView {
        id,
        kind,
        final_url: fetched.final_url.to_string(),
        used_browser: fetched.used_browser,
    })
}

/// Whether the picker session was captured through the dedicated browser
/// (and therefore needs the browser profile for future scheduled fetches).
pub fn session_used_browser(id: &str) -> bool {
    load_session(id).is_some_and(|(meta, _)| meta.used_browser)
}

pub fn load_session_data(id: &str) -> Option<PickerData> {
    let (meta, body) = load_session(id)?;
    Some(PickerData {
        kind: meta.kind,
        final_url: meta.final_url,
        body,
    })
}

pub fn load_session_page(id: &str) -> Option<String> {
    let (meta, body) = load_session(id)?;
    if meta.kind != SourceKind::Html {
        return None;
    }
    let final_url = Url::parse(&meta.final_url).ok()?;

    Some(picker_html_snapshot(&body, &final_url))
}

pub fn preview_mapping(id: &str, mapping: &SourceMapping) -> Option<PickerPreview> {
    let (meta, body) = load_session(id)?;
    preview_snapshot(mapping, &body, &meta.final_url)
}

/// Return the browser requirement from the same snapshot that validated the picks.
pub(crate) fn validate_session_for_save(id: &str, mapping: &SourceMapping) -> Result<bool, &'static str> {
    let (meta, body) =
        load_session(id).ok_or("This picker session has expired. Reopen the picker, then save again.")?;
    if meta.kind != mapping.kind {
        return Err("The source is no longer the same kind of page. Restart the picker to pick its fields again.");
    }
    if preview_snapshot(mapping, &body, &meta.final_url).is_none_or(|preview| preview.count == 0) {
        return Err("No items match this mapping — check the list and URL picks.");
    }
    Ok(meta.used_browser)
}

fn preview_snapshot(mapping: &SourceMapping, body: &str, final_url: &str) -> Option<PickerPreview> {
    let base = Url::parse(final_url).ok()?;
    let jobs = replay(mapping, body, &base);

    // Count only real candidates: items whose URL resolves to a public posting.
    // Raw replay matches (every span, every empty row) are not previews.
    let candidates: Vec<_> = jobs
        .into_iter()
        .filter(|job| {
            job.url
                .as_deref()
                .and_then(|url| base.join(url).ok())
                .and_then(|url| normalize_url(url.as_str()).ok())
                .and_then(|url| Url::parse(&url).ok())
                .is_some_and(|url| is_public_host(&url))
        })
        .collect();

    Some(PickerPreview {
        count: candidates.len(),
        items: candidates.iter().take(5).map(preview_item).collect(),
    })
}

fn preview_item(job: &ExtractedJob) -> PickerPreviewItem {
    PickerPreviewItem {
        title: job.title.clone(),
        url: job.url.clone(),
        description: job.description.clone(),
        salary: job.salary.clone(),
        company: job.company.clone(),
        location: job.location.clone(),
        posted_at: job.posted_at.clone(),
        employment_type: job.employment_type.clone(),
        apply_url: job.apply_url.clone(),
        metadata: job.metadata.clone(),
    }
}

fn load_session(id: &str) -> Option<(PickerMeta, String)> {
    if !valid_session_id(id) {
        return None;
    }
    let dir = picker_dir();
    let meta: PickerMeta = serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{id}.json"))).ok()?).ok()?;
    if meta.expired(laravel::now().timestamp().as_second()) {
        return None;
    }
    let body = std::fs::read_to_string(dir.join(format!("{id}.body"))).ok()?;

    Some((meta, body))
}

pub(crate) fn expired(path: &std::path::Path, now: i64) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<PickerMeta>(&text).ok())
        .is_some_and(|meta| meta.expired(now))
}

fn cleanup_stale_sessions() {
    let Ok(entries) = std::fs::read_dir(picker_dir()) else {
        return;
    };
    let now = laravel::now().timestamp().as_second();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext == "json") {
            continue;
        }
        #[cfg(feature = "standalone")]
        if let Some(config) = crate::config::services::local_config_dir() {
            let _ = crate::standalone::storage::discard_expired_picker(&config, &path, now);
            continue;
        }
        if expired(&path, now)
            && let Some(stem) = path.file_stem()
        {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(picker_dir().join(format!("{}.body", stem.to_string_lossy())));
        }
    }
}
