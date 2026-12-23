use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use laravel::db::{self, Json, values};
use laravel::http::client;
use laravel::model::{create, update};
use laravel::time::{Dates, Timestamp, ToSpan};
use serde::Deserialize;
use url::Url;

use crate::config::services::Scan as ScanConfig;
use crate::models::KnowledgeExtraction;
use crate::models::{
    JobPayload, PICKED_MAPPING_VERSION, PageType, Pipeline, PipelineStatus, ScanSource, SourceKind, SourceMapping,
};
use crate::services::human_help;
use crate::services::job_scan::ai::truncate_chars;
use crate::services::job_scan::browser::{BrowserFetcher, BrowserSettings, auth_wall_reason};
use crate::services::job_scan::fetch::{FetchError, fetch_raw_page, html_to_text, preserves_text, structured_text};
use crate::services::job_scan::fetcher::{FetchMode, PageFetcher};
use crate::services::job_scan::mapping::{
    MappedJob, body_hash, detect_kind, ground_description, is_reserved_metadata_key, replay, split_description_html,
};
use crate::services::job_scan::url::{is_public_host, normalize_url};
use crate::services::knowledge;

pub const MAX_NEW_PER_FETCH: usize = 15;

const MIN_VISIBLE_TEXT: usize = 200;
const MAX_FAVICON_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub struct SourceFetch {
    pub final_url: Url,
    pub body: String,
    pub content_type: String,
    pub used_browser: bool,
}

#[allow(async_fn_in_trait)]
pub trait SourceFetcher {
    async fn fetch_source(&self, url: &Url, prefer_browser: bool) -> Result<SourceFetch, FetchError>;
}

#[derive(Clone, Copy, Debug)]
pub struct FetchOutcome {
    pub inserted: usize,
}

pub struct LiveSourceFetcher {
    mode: FetchMode,
    browser: Option<BrowserFetcher>,
    known_kind: Option<SourceKind>,
}

impl LiveSourceFetcher {
    pub fn new(config: &ScanConfig, base_path: &Path, known_kind: Option<SourceKind>) -> Result<Self, String> {
        let mode = FetchMode::parse(&config.fetcher)?;
        let browser = match mode {
            FetchMode::Http => None,
            _ => Some(BrowserFetcher::new(BrowserSettings::from_config(config, base_path)?)),
        };

        Ok(Self {
            mode,
            browser,
            known_kind,
        })
    }

    pub async fn close(&self) {
        if let Some(browser) = &self.browser {
            browser.close().await;
        }
    }

    fn can_browser(&self) -> bool {
        self.browser.is_some()
    }

    async fn fetch_browser(&self, url: &Url) -> Result<SourceFetch, FetchError> {
        match &self.browser {
            Some(browser) => {
                let page = browser.fetch(url).await?;
                Ok(SourceFetch {
                    final_url: page.final_url,
                    body: page.raw,
                    content_type: page.content_type,
                    used_browser: true,
                })
            }
            None => Err(FetchError::Request("browser fetcher is not configured".into())),
        }
    }
}

impl SourceFetcher for LiveSourceFetcher {
    async fn fetch_source(&self, url: &Url, prefer_browser: bool) -> Result<SourceFetch, FetchError> {
        let browser_first = (self.mode == FetchMode::Browser || prefer_browser)
            && !matches!(self.known_kind, Some(SourceKind::Json) | Some(SourceKind::Xml));
        if browser_first && self.can_browser() {
            // Unknown kind in browser-first mode: probe over HTTP so a JSON/XML
            // endpoint is never rendered through Chrome (which would misdetect
            // it as HTML). HTML probes fall through to the browser fetch.
            if self.known_kind.is_none()
                && let Ok(raw) = fetch_raw_page(url).await
                && detect_kind(&raw.content_type, &raw.body) != SourceKind::Html
            {
                return Ok(SourceFetch {
                    final_url: raw.final_url,
                    body: raw.body,
                    content_type: raw.content_type,
                    used_browser: false,
                });
            }

            return self.fetch_browser(url).await;
        }

        match fetch_raw_page(url).await {
            Ok(raw) => {
                let kind = detect_kind(&raw.content_type, &raw.body);
                let escalate = self.can_browser()
                    && kind == SourceKind::Html
                    && html_to_text(&raw.body).chars().count() < MIN_VISIBLE_TEXT;

                if escalate {
                    return self.fetch_browser(url).await;
                }

                Ok(SourceFetch {
                    final_url: raw.final_url,
                    body: raw.body,
                    content_type: raw.content_type,
                    used_browser: false,
                })
            }
            Err(FetchError::Status(403))
                if self.can_browser() && !matches!(self.known_kind, Some(SourceKind::Json) | Some(SourceKind::Xml)) =>
            {
                self.fetch_browser(url).await
            }
            Err(error) => Err(error),
        }
    }
}

pub async fn execute_fetch_source<S: SourceFetcher>(
    source: &ScanSource,
    fetcher: &S,
    force_favicon: bool,
) -> laravel::Result<FetchOutcome> {
    if !source.enabled {
        return Ok(no_op());
    }

    let mut source = source.clone();
    let mut state = SourceState::from(&source);

    if favicon_due(&state, force_favicon) {
        attempt_favicon(&source, &mut state).await;
        persist(&mut source, &state).await?;
    }

    let url = match Url::parse(&source.url) {
        Ok(url) => url,
        Err(error) => {
            state.last_error = Some(format!("invalid URL: {error}"));
            state.last_fetched_at = Some(now());
            persist(&mut source, &state).await?;
            return Ok(no_op());
        }
    };

    let fetched = match fetcher.fetch_source(&url, state.needs_browser).await {
        Ok(fetched) => fetched,
        Err(error) => {
            state.last_error = Some(human_help::fetch_error_message(&error));
            state.last_fetched_at = Some(now());
            persist(&mut source, &state).await?;
            return Ok(no_op());
        }
    };

    let kind = detect_kind(&fetched.content_type, &fetched.body);
    state.kind = Some(kind);
    if fetched.used_browser {
        state.needs_browser = true;
        if kind == SourceKind::Html
            && let Some(reason) = auth_wall_reason(&html_to_text(&fetched.body))
        {
            state.last_error = Some(reason);
            state.last_fetched_at = Some(now());
            persist(&mut source, &state).await?;
            return Ok(no_op());
        }
    }
    let hash = body_hash(&fetched.body);

    if state.body_hash.as_deref() == Some(hash.as_str()) {
        state.last_fetched_at = Some(now());
        persist(&mut source, &state).await?;
        return Ok(no_op());
    }

    let Some(mapping_json) = state.mapping.clone() else {
        state.last_error = Some("Pick fields to start gathering".into());
        state.last_fetched_at = Some(now());
        persist(&mut source, &state).await?;
        return Ok(no_op());
    };

    let mut mapping = mapping_json.0;
    let legacy = mapping.version < PICKED_MAPPING_VERSION;
    let jobs = replay(&mapping, &fetched.body, &fetched.final_url);
    let matched_items = jobs.len();
    let mut candidates = to_candidates(jobs, &fetched.final_url);

    if candidates.is_empty() {
        // Distinguish a dead list selector from a URL field that captures
        // nothing inside otherwise-matching items.
        state.last_error = Some(if matched_items > 0 {
            "Structure changed \u{2014} the URL field captures nothing inside list items. Re-pick the URL field.".into()
        } else {
            "Structure changed \u{2014} re-pick fields".into()
        });
        state.last_fetched_at = Some(now());
        persist(&mut source, &state).await?;
        return Ok(no_op());
    }

    // Legacy (AI-learned) mappings keep deterministic description grounding;
    // user-picked mappings are authoritative and never rewritten.
    if legacy && !has_description(&candidates) && ground_description(&mut mapping, &fetched.body).is_some() {
        let regrounded = to_candidates(replay(&mapping, &fetched.body, &fetched.final_url), &fetched.final_url);
        if has_description(&regrounded) {
            candidates = regrounded;
            state.mapping = Some(Json(mapping.clone()));
        }
    }

    let (inserted, remaining) = insert_candidates(&candidates, &source, &mapping, &fetched.final_url).await?;
    state.last_fetched_at = Some(now());
    state.last_error = None;
    if remaining == 0 {
        state.body_hash = Some(hash.clone());
    }
    persist(&mut source, &state).await?;

    Ok(FetchOutcome { inserted })
}

pub async fn record_source_failure(source: &ScanSource, message: &str) -> laravel::Result<()> {
    let mut source = source.clone();
    let mut state = SourceState::from(&source);
    state.last_error = Some(message.to_string());
    state.last_fetched_at = Some(now());
    persist(&mut source, &state).await
}

fn has_description(candidates: &[Candidate]) -> bool {
    candidates.iter().any(|candidate| {
        candidate
            .job
            .description
            .as_deref()
            .is_some_and(|d| !d.trim().is_empty())
    })
}

struct Candidate {
    job: MappedJob,
    url: String,
    resolved_url: String,
}

fn to_candidates(jobs: Vec<MappedJob>, final_url: &Url) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();

    for job in jobs {
        let Some(raw_url) = job.url.clone() else {
            continue;
        };
        let Ok(resolved) = final_url.join(&raw_url) else {
            continue;
        };
        let Ok(normalized) = normalize_url(resolved.as_str()) else {
            continue;
        };
        let Ok(parsed) = Url::parse(&normalized) else {
            continue;
        };
        if !is_public_host(&parsed) {
            continue;
        }
        if !seen.insert(normalized.clone()) {
            continue;
        }

        found.push(Candidate {
            job,
            resolved_url: resolved.to_string(),
            url: normalized,
        });
    }

    found
}

async fn insert_candidates(
    candidates: &[Candidate],
    source: &ScanSource,
    mapping: &SourceMapping,
    final_url: &Url,
) -> laravel::Result<(usize, usize)> {
    let mut inserted = 0;
    let mut remaining_new = 0;
    let preserve_structure = knowledge::enabled()?;

    for candidate in candidates {
        let mut captured = split_description_html(
            candidate.job.description.clone(),
            candidate.job.description_html.clone(),
        );
        if preserve_structure && let (Some(text), Some(html)) = &mut captured {
            let rendered = structured_text(html);
            // Replay puts the bullet on its own line when an item starts with a block.
            let original = text.split_inclusive('\n').flat_map(|line| match line {
                "•\n" => "•".chars(),
                _ => line.chars(),
            });
            if preserves_text(original, rendered.chars()) {
                *text = rendered;
            }
        }

        if let Some(existing) = Pipeline::first_where(Pipeline::url.eq(candidate.url.as_str())).await? {
            refresh_duplicate(&existing, source.id, mapping, &candidate.job, &captured).await?;
            continue;
        }
        if inserted == MAX_NEW_PER_FETCH {
            remaining_new += 1;
            continue;
        }

        let apply_url = candidate
            .job
            .apply_url
            .clone()
            .map(|value| final_url.join(&value).map(|url| url.to_string()).unwrap_or(value));
        let mut extra = serde_json::Map::new();
        for (key, value) in &candidate.job.metadata {
            if is_reserved_metadata_key(key) {
                continue;
            }
            extra.insert(key.clone(), serde_json::json!(value));
        }
        let (description, description_html) = &captured;
        if let Some(html) = description_html {
            extra.insert("description_html".into(), serde_json::Value::String(html.clone()));
        }
        let payload = JobPayload {
            title: candidate.job.title.clone(),
            company: candidate.job.company.clone(),
            location: candidate.job.location.clone(),
            description: description.clone(),
            employment_type: candidate.job.employment_type.clone(),
            salary: candidate.job.salary.clone(),
            posted_at: candidate.job.posted_at.clone(),
            apply_url,
            page_type: PageType::Job,
            raw_text: truncate_chars(description.as_deref().unwrap_or(""), 60_000),
            extra,
        };

        // An upsert here could overwrite a row inserted and claimed since the lookup.
        match create!(Pipeline {
            url: candidate.url.as_str(),
            original_url: candidate.resolved_url.as_str(),
            source_url: Some(source.url.clone()),
            status: PipelineStatus::Fetched,
            payload: Some(serde_json::to_value(&payload)?),
            fetched_at: Some(now()),
            source_id: Some(source.id),
        })
        .await
        {
            Ok(_) => inserted += 1,
            Err(error) => {
                // A concurrent tick may have inserted the same URL first.
                if let Some(existing) = Pipeline::first_where(Pipeline::url.eq(candidate.url.as_str())).await? {
                    refresh_duplicate(&existing, source.id, mapping, &candidate.job, &captured).await?;
                    continue;
                }
                return Err(error);
            }
        }
    }

    Ok((inserted, remaining_new))
}

async fn refresh_duplicate(
    existing: &Pipeline,
    source_id: i64,
    mapping: &SourceMapping,
    job: &MappedJob,
    (description, html): &(Option<String>, Option<String>),
) -> laravel::Result<()> {
    if html.is_none() && mapping.metadata.is_empty() {
        return Ok(());
    }
    db::transaction_with_attempts(3, async |_| {
        let Some(row) = db::table("pipelines")
            .filter(db::col("id").eq(existing.id))
            .lock_for_update()
            .first::<Pipeline>()
            .await?
        else {
            return Ok(());
        };
        let Some(value) = row.payload else {
            return Ok(());
        };
        if JobPayload::deserialize(&value).is_err() {
            return Ok(());
        }
        let serde_json::Value::Object(mut payload) = value.clone() else {
            return Ok(());
        };
        if let Some(html) = html
            && !payload.contains_key("description_html")
        {
            if payload.get("description").is_none_or(serde_json::Value::is_null) {
                if description.is_some() && knowledge::enabled()? {
                    KnowledgeExtraction::query()
                        .filter(KnowledgeExtraction::pipeline_id.eq(row.id))
                        .delete()
                        .await?;
                }
                payload.insert("description".into(), serde_json::json!(description));
            }
            payload.insert("description_html".into(), html.clone().into());
        }
        if row.source_id == Some(source_id)
            && row.status == PipelineStatus::Fetched
            && row.evaluation_started_at.is_none()
        {
            for key in mapping.metadata.keys() {
                if is_reserved_metadata_key(key) {
                    continue;
                }
                if let Some(values) = job.metadata.get(key) {
                    payload.insert(key.clone(), serde_json::json!(values));
                } else {
                    payload.remove(key);
                }
            }
        }
        let patched = serde_json::Value::Object(payload);
        if patched != value {
            db::table("pipelines")
                .filter(db::col("id").eq(row.id))
                .update(values! { payload: patched })
                .await?;
        }
        Ok(())
    })
    .await
}

fn favicon_due(state: &SourceState, force: bool) -> bool {
    state.favicon_path.is_none()
        && (force
            || state
                .favicon_attempted_at
                .is_none_or(|attempted| attempted < laravel::now().minus(24.hours()).timestamp()))
}

async fn attempt_favicon(source: &ScanSource, state: &mut SourceState) {
    state.favicon_attempted_at = Some(now());

    let Ok(mut url) = Url::parse(&source.url) else {
        return;
    };
    if !is_public_host(&url) {
        return;
    }
    url.set_path("/favicon.ico");
    url.set_query(None);

    let Ok(response) = client::get(url.as_str())
        .timeout(Duration::from_secs(5))
        .header("accept", "image/*")
        .await
    else {
        return;
    };
    if !response.successful() {
        return;
    }
    if Url::parse(response.url()).is_ok_and(|url| !is_public_host(&url)) {
        return;
    }

    let content_type = response.header("content-type").unwrap_or("").to_ascii_lowercase();
    if !content_type.starts_with("image/") {
        return;
    }

    let bytes = response.bytes();
    if bytes.is_empty() || bytes.len() > MAX_FAVICON_BYTES {
        return;
    }

    // The stored name keeps the legacy relative form; reads and writes both
    // resolve it through the favicon dir accessor (hosted layout unchanged).
    let relative = format!("storage/app/favicons/{}.{}", source.id, favicon_ext(&content_type));
    let full_path =
        crate::config::services::favicon_dir().join(format!("{}.{}", source.id, favicon_ext(&content_type)));
    let Some(dir) = full_path.parent() else {
        return;
    };

    if std::fs::create_dir_all(dir).is_ok() && std::fs::write(&full_path, &bytes[..]).is_ok() {
        #[cfg(feature = "standalone")]
        crate::standalone::storage::generated(&full_path, &bytes[..]);
        state.favicon_path = Some(relative);
        state.favicon_type = Some(content_type);
    }
}

fn favicon_ext(content_type: &str) -> &'static str {
    if content_type.contains("png") {
        "png"
    } else if content_type.contains("svg") {
        "svg"
    } else if content_type.contains("jpeg") {
        "jpg"
    } else if content_type.contains("gif") {
        "gif"
    } else if content_type.contains("webp") {
        "webp"
    } else {
        "ico"
    }
}

/// The mutable columns of a source, carried separately from the loaded model:
/// `update!` writes only the values that differ from the model's current fields,
/// so the new values must not be read back from the model being updated.
struct SourceState {
    kind: Option<SourceKind>,
    needs_browser: bool,
    mapping: Option<Json<SourceMapping>>,
    body_hash: Option<String>,
    favicon_path: Option<String>,
    favicon_type: Option<String>,
    favicon_attempted_at: Option<Timestamp>,
    last_fetched_at: Option<Timestamp>,
    last_error: Option<String>,
}

impl From<&ScanSource> for SourceState {
    fn from(source: &ScanSource) -> Self {
        Self {
            kind: source.kind,
            needs_browser: source.needs_browser,
            mapping: source.mapping.clone(),
            body_hash: source.body_hash.clone(),
            favicon_path: source.favicon_path.clone(),
            favicon_type: source.favicon_type.clone(),
            favicon_attempted_at: source.favicon_attempted_at,
            last_fetched_at: source.last_fetched_at,
            last_error: source.last_error.clone(),
        }
    }
}

async fn persist(source: &mut ScanSource, state: &SourceState) -> laravel::Result<()> {
    let kind = state.kind;
    let needs_browser = state.needs_browser;
    let mapping = state.mapping.clone();
    let body_hash = state.body_hash.clone();
    let favicon_path = state.favicon_path.clone();
    let favicon_type = state.favicon_type.clone();
    let favicon_attempted_at = state.favicon_attempted_at;
    let last_fetched_at = state.last_fetched_at;
    let last_error = state.last_error.clone();

    update!(source {
        kind,
        needs_browser,
        mapping,
        body_hash,
        favicon_path,
        favicon_type,
        favicon_attempted_at,
        last_fetched_at,
        last_error
    })
    .await?;

    Ok(())
}

fn no_op() -> FetchOutcome {
    FetchOutcome { inserted: 0 }
}

fn now() -> Timestamp {
    laravel::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use laravel::testing::prelude::*;
    use serde_json::json;

    #[laravel::test(app = crate::testing::create)]
    async fn picker_refresh_rechecks_stale_row(_app: Application) -> laravel::Result<()> {
        let source = ScanSource::factory().create().await?;
        let before = json!({"page_type":"job","raw_text":"","cities":["Paris"]});
        let stale = create!(Pipeline {
            url: "https://example.com/1",
            original_url: "https://example.com/1",
            source_id: Some(source.id),
            status: PipelineStatus::Fetched,
            payload: Some(before.clone()),
        })
        .await?;
        let mut claimed = Pipeline::find_or_fail(stale.id).await?;
        update!(claimed {
            evaluation_started_at: Some(now())
        })
        .await?;
        let mapping = serde_json::from_value(json!({
            "kind":"html","version":3,"list":"article","fields":{"url":{"select":"a","attr":"href"}},
            "metadata":{"cities":{"select":"i"}}
        }))?;
        let body = "<article><a href='/1'>Dev</a><i>Boston</i></article>";
        let job = replay(&mapping, body, &Url::parse(&stale.url).unwrap()).pop().unwrap();
        assert_eq!(job.metadata["cities"], ["Boston"]);
        refresh_duplicate(&stale, source.id, &mapping, &job, &(None, None)).await?;
        let after = Pipeline::find_or_fail(stale.id).await?.payload.unwrap();
        assert_eq!(after["cities"], before["cities"]);
        Ok(())
    }
}
