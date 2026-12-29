use std::path::Path;
use std::time::{Duration, Instant};

use ::url::Url;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::services::application::ApplyError;
use crate::services::application::tabs::{TabInfo, owned_new_targets};
use crate::services::browser::{BrowserHandle, BrowserSettings, BrowserWindow, public_http_url};

const SNAPSHOT_JS: &str = include_str!("snapshot.js");
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const READY_POLL: Duration = Duration::from_millis(100);
pub const FORM_WAIT: Duration = Duration::from_secs(8);
const CONTEXT_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
const CONTEXT_RETRY_DELAY: Duration = Duration::from_millis(250);
const CONTEXT_LOST: &str = "The page changed while Apply was reading it; click Resume to continue.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageSnapshot {
    pub url: String,
    pub title: String,
    pub text: String,
    #[serde(default)]
    pub language: String,
    pub has_form: bool,
    pub has_password: bool,
    pub has_captcha: bool,
    #[serde(default)]
    pub generation: String,
    pub dialog: Option<String>,
    pub elements: Vec<Element>,
}

impl PageSnapshot {
    fn form_signature(&self) -> String {
        let elements: Vec<String> = self
            .elements
            .iter()
            .map(|element| {
                format!(
                    "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{}|{:?}|{}|{}",
                    element.kind,
                    element.tag,
                    element.name,
                    element.label,
                    element.html,
                    element.hidden,
                    element.form_index,
                    element.required,
                    element.value,
                    element.checked,
                    element.options.len(),
                )
            })
            .collect();

        format!(
            "{}|{}|{}|{}|{}",
            self.url,
            self.has_form,
            self.has_password,
            self.has_captcha,
            elements.join("\n")
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Element {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub kind: String,
    pub tag: String,
    pub label: String,
    pub nearby: String,
    pub group_label: Option<String>,
    pub name: Option<String>,
    pub value: Option<String>,
    pub required: bool,
    pub checked: bool,
    pub options: Vec<String>,
    pub href: Option<String>,
    #[serde(default)]
    pub apply: bool,
    pub submit: bool,
    #[serde(default)]
    pub form_action: Option<String>,
    #[serde(default)]
    pub form_method: Option<String>,
    /// Visible text/email/tel/url/textarea/select/file inputs in the owning form.
    #[serde(default)]
    pub form_field_count: u32,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub html: String,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub dom_id: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub form_index: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldState {
    pub connected: bool,
    pub value: Option<String>,
    pub checked: Option<bool>,
    pub selected_text: Option<String>,
    pub file_count: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct FieldValue {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub value: Option<String>,
    pub checked: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldError {
    #[serde(rename = "ref")]
    pub reference: u32,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FillReport {
    pub filled: usize,
    pub errors: Vec<FieldError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadOutcome {
    Uploaded,
    Detached,
}

pub fn ensure_visible(settings: &BrowserSettings) -> Result<(), ApplyError> {
    if settings.window == BrowserWindow::Headless && settings.ws_url.is_none() {
        return Err(ApplyError::Headless);
    }

    Ok(())
}

pub struct ApplyBrowser {
    handle: BrowserHandle,
    page: Page,
    settle: Duration,
    user_agent: Option<String>,
    last: Option<PageSnapshot>,
    resumed: bool,
}

impl ApplyBrowser {
    pub async fn open(settings: &BrowserSettings, url: &Url) -> Result<Self, ApplyError> {
        if !public_http_url(url) {
            return Err(ApplyError::NonPublicUrl);
        }

        let handle = BrowserHandle::open(settings).await.map_err(ApplyError::Browser)?;
        let page = handle.new_page("about:blank").await.map_err(ApplyError::Browser)?;

        if let Some(user_agent) = &settings.user_agent
            && let Err(error) = page.set_user_agent(user_agent.as_str()).await
        {
            page.close().await.ok();
            return Err(ApplyError::Browser(error.to_string()));
        }

        if let Err(error) = page.goto(url.as_str()).await {
            page.close().await.ok();
            return Err(ApplyError::Browser(error.to_string()));
        }

        let final_url = page
            .url()
            .await
            .ok()
            .flatten()
            .and_then(|value| Url::parse(&value).ok());

        if final_url.as_ref().is_some_and(|url| !public_http_url(url)) {
            page.close().await.ok();
            return Err(ApplyError::NonPublicUrl);
        }

        if let Err(error) = handle.show(&page).await {
            page.close().await.ok();
            return Err(ApplyError::Browser(error));
        }

        if let Err(error) = page.bring_to_front().await {
            page.close().await.ok();
            return Err(ApplyError::Browser(error.to_string()));
        }

        let mut browser = Self {
            handle,
            page,
            settle: settings.settle,
            user_agent: settings.user_agent.clone(),
            last: None,
            resumed: false,
        };

        browser.wait_until_loaded().await;

        if let Err(error) = browser.snapshot().await {
            browser.page.close().await.ok();
            return Err(error);
        }

        Ok(browser)
    }

    /// Attaches to one existing page by target id; never opens a substitute page.
    pub async fn attach(settings: &BrowserSettings, target_id: &str, url: &Url) -> Result<Self, ApplyError> {
        if !public_http_url(url) {
            return Err(ApplyError::NonPublicUrl);
        }

        let handle = BrowserHandle::open(settings).await.map_err(ApplyError::Browser)?;
        let pages = handle.pages().await.map_err(ApplyError::Browser)?;

        let Some(page) = pages.into_iter().find(|page| page.target_id().as_ref() == target_id) else {
            return Err(ApplyError::TabClosed);
        };

        if let Err(error) = page.bring_to_front().await {
            return Err(ApplyError::Browser(error.to_string()));
        }

        let final_url = page
            .url()
            .await
            .ok()
            .flatten()
            .and_then(|value| Url::parse(&value).ok());

        if final_url.as_ref().is_some_and(|url| !public_http_url(url)) {
            return Err(ApplyError::NonPublicUrl);
        }

        let mut browser = Self {
            handle,
            page,
            settle: settings.settle,
            user_agent: settings.user_agent.clone(),
            last: None,
            resumed: true,
        };

        browser.wait_until_loaded().await;

        // Never close the human's page here; a failed snapshot must leave the tab intact.
        browser.snapshot().await?;

        Ok(browser)
    }

    pub fn target_id(&self) -> String {
        self.page.target_id().as_ref().to_owned()
    }

    pub fn last_url(&self) -> Option<String> {
        self.last.as_ref().map(|snapshot| snapshot.url.clone())
    }

    pub fn last_snapshot(&self) -> Option<&PageSnapshot> {
        self.last.as_ref()
    }

    pub fn resumed(&self) -> bool {
        self.resumed
    }

    pub async fn snapshot(&mut self) -> Result<PageSnapshot, ApplyError> {
        let raw: String = self.evaluate(SNAPSHOT_JS).await?;
        let snapshot: PageSnapshot = serde_json::from_str(&raw)
            .map_err(|error| ApplyError::Browser(format!("invalid page snapshot: {error}")))?;

        self.last = Some(snapshot.clone());
        Ok(snapshot)
    }

    pub async fn wait_for_form(&mut self, max_wait: Duration) -> Result<PageSnapshot, ApplyError> {
        const FIELD_KINDS: [&str; 10] = [
            "text", "email", "tel", "url", "textarea", "select", "checkbox", "radio", "file", "password",
        ];
        const POLL: Duration = Duration::from_millis(150);

        let deadline = Instant::now() + max_wait;
        let mut previous: Option<String> = None;

        loop {
            let snapshot = self.snapshot().await?;

            if snapshot.has_password || snapshot.has_captcha {
                return Ok(snapshot);
            }

            let signature = snapshot.form_signature();
            let has_field = snapshot
                .elements
                .iter()
                .any(|element| FIELD_KINDS.contains(&element.kind.as_str()));

            if has_field && previous.as_deref() == Some(signature.as_str()) {
                return Ok(snapshot);
            }

            if Instant::now() >= deadline {
                return Ok(snapshot);
            }

            previous = Some(signature);
            tokio::time::sleep(POLL).await;
        }
    }

    pub async fn wait_until_quiet(&self, idle: Duration, max_wait: Duration) -> Result<(), ApplyError> {
        const POLL: Duration = Duration::from_millis(50);

        let deadline = Instant::now() + max_wait;
        let mut last_seq: Option<u64> = None;
        let mut since = Instant::now();

        loop {
            let seq: u64 = self.evaluate("window.__applySeq || 0").await?;
            let now = Instant::now();

            if last_seq != Some(seq) {
                last_seq = Some(seq);
                since = now;
            } else if now.duration_since(since) >= idle {
                return Ok(());
            }

            if now >= deadline {
                return Ok(());
            }

            tokio::time::sleep(POLL).await;
        }
    }

    pub async fn element_is_connected(&self, reference: u32) -> Result<bool, ApplyError> {
        self.evaluate_bool(&format!(
            "!!(window.__applyResolve && window.__applyResolve({reference}))"
        ))
        .await
    }

    pub async fn read_field(&self, reference: u32) -> Result<FieldState, ApplyError> {
        let script = format!(
            r#"(() => {{
  const el = window.__applyResolve ? window.__applyResolve({reference}) : null;
  if (!el) return {{ connected: false, value: null, checked: null, selected_text: null, file_count: 0 }};
  const tag = el.tagName.toLowerCase();
  const type = tag === 'input' ? (el.type || '').toLowerCase() : '';
  const isFile = tag === 'input' && type === 'file';
  const isCheckable = tag === 'input' && (type === 'checkbox' || type === 'radio');
  const clean = (value) => (value || '').replace(/\s+/g, ' ').trim();
  const value = !isFile && typeof el.value === 'string' ? el.value : null;
  const checked = isCheckable ? el.checked === true : null;
  let selected = null;
  if (tag === 'select') {{
    const option = el.options[el.selectedIndex];
    selected = option ? clean(option.textContent) || null : null;
  }} else if ((el.getAttribute('role') || '').toLowerCase() === 'combobox') {{
    const current = tag === 'input' ? clean(el.value) : clean(el.innerText);
    selected = (clean(el.getAttribute('aria-valuetext')) || current).slice(0, 200) || null;
  }}
  const fileCount = isFile && el.files ? el.files.length : 0;
  return {{ connected: true, value, checked, selected_text: selected, file_count: fileCount }};
}})()"#
        );

        self.evaluate(&script).await
    }

    pub async fn choose_option(&mut self, reference: u32, value: &str) -> Result<bool, ApplyError> {
        if !self.click_resolved(reference).await? {
            return Ok(false);
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        let options: Vec<String> = loop {
            let options: Vec<String> = self
                .evaluate("window.__applyOptions ? window.__applyOptions() : []")
                .await?;
            if !options.is_empty() || Instant::now() >= deadline {
                break options;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        let wanted = normalize_option(value);
        let Some(matched) = options.into_iter().find(|option| normalize_option(option) == wanted) else {
            self.click_resolved(reference).await?;
            return Ok(false);
        };

        let matched = serde_json::to_string(&matched).map_err(|error| ApplyError::Browser(error.to_string()))?;
        self.evaluate_bool(&format!(
            "!!(window.__applyPickOption && window.__applyPickOption({matched}))"
        ))
        .await
    }

    async fn click_resolved(&self, reference: u32) -> Result<bool, ApplyError> {
        self.evaluate_bool(&format!(
            r#"(() => {{
  const el = window.__applyResolve ? window.__applyResolve({reference}) : null;
  if (!el) return false;
  el.scrollIntoView({{ block: 'center' }});
  el.click();
  return true;
}})()"#
        ))
        .await
    }

    pub async fn click(&mut self, reference: u32) -> Result<PageSnapshot, ApplyError> {
        let Some(element) = self.element(reference) else {
            return Err(ApplyError::Browser("Unknown ref; take a snapshot again.".into()));
        };

        if element.kind == "file" {
            return Err(ApplyError::Browser("Use the upload tool for file inputs.".into()));
        }

        let before = self.handle.tabs().await.unwrap_or_default();

        let resolved: bool = self
            .evaluate_bool(&format!(
                r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  return !!resolve({reference});
}})()"#
            ))
            .await?;

        if !resolved {
            return Err(ApplyError::Browser(
                "The element is no longer on the page; take a snapshot again.".into(),
            ));
        }

        let selector = format!("[data-apply-ref=\"{reference}\"]");
        let trusted = match self.page.find_element(selector.as_str()).await {
            Ok(element) => element.click().await.is_ok(),
            Err(_) => false,
        };

        if !trusted {
            let script = format!(
                r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  const el = resolve({reference});
  if (!el) return false;
  el.scrollIntoView({{ block: 'center' }});
  el.click();
  return true;
}})()"#
            );

            let clicked: bool = self.evaluate(&script).await?;

            if !clicked {
                return Err(ApplyError::Browser(
                    "The element is no longer on the page; take a snapshot again.".into(),
                ));
            }
        }

        self.wait_until_settled().await?;

        let after = self.handle.tabs().await.unwrap_or_default();

        let next = owned_new_targets(&before, &after, &self.target_id())
            .into_iter()
            .rev()
            .find(|id| {
                after.iter().any(|tab| {
                    &tab.target_id == id
                        && tab
                            .url
                            .as_deref()
                            .is_some_and(|url| !url.is_empty() && url != "about:blank")
                })
            });

        if let Some(id) = next {
            let pages = self.handle.pages().await.map_err(ApplyError::Browser)?;

            if let Some(page) = pages.into_iter().find(|page| page.target_id().as_ref() == id) {
                self.page = page;

                if let Some(user_agent) = &self.user_agent {
                    self.page
                        .set_user_agent(user_agent.as_str())
                        .await
                        .map_err(|error| ApplyError::Browser(error.to_string()))?;
                }

                self.page
                    .bring_to_front()
                    .await
                    .map_err(|error| ApplyError::Browser(error.to_string()))?;
            }
        }

        self.snapshot().await
    }

    pub async fn fill_fields(&mut self, fields: &[FieldValue]) -> Result<FillReport, ApplyError> {
        let mut filled = 0;
        let mut errors = Vec::new();
        let mut written_values: Vec<(u32, String)> = Vec::new();
        let mut written_checks: Vec<(u32, bool)> = Vec::new();

        for field in fields {
            let Some(element) = self.element(field.reference).cloned() else {
                errors.push(field_error(field.reference, "Unknown ref; take a snapshot again."));
                continue;
            };

            if is_consent_element(&element) {
                errors.push(field_error(
                    field.reference,
                    "Consent and legal choices are left for the human.",
                ));
                continue;
            }

            if element.kind == "password" {
                errors.push(field_error(field.reference, "Password fields are left for the human."));
                continue;
            }

            if element.kind == "file" {
                errors.push(field_error(field.reference, "Use the upload tool for file inputs."));
                continue;
            }

            let result = match element.kind.as_str() {
                "text" | "email" | "tel" | "url" | "textarea" => match &field.value {
                    Some(value) => self.set_text(field.reference, value).await,
                    None => Ok(false),
                },
                "select" => match &field.value {
                    Some(value) => self.set_select(field.reference, value).await,
                    None => Ok(false),
                },
                "checkbox" | "radio" => match field.checked {
                    Some(checked) => self.set_checked(field.reference, checked).await,
                    None => Ok(false),
                },
                _ => Ok(false),
            };

            match result {
                Ok(true) => {
                    filled += 1;

                    match element.kind.as_str() {
                        "checkbox" | "radio" => {
                            if let Some(checked) = field.checked {
                                written_checks.push((field.reference, checked));
                            }
                        }
                        "text" | "email" | "tel" | "url" | "textarea" | "select" => {
                            if let Some(value) = &field.value {
                                written_values.push((field.reference, value.clone()));
                            }
                        }
                        _ => {}
                    }
                }
                Ok(false) => errors.push(field_error(
                    field.reference,
                    "The field could not be filled; take a snapshot again.",
                )),
                Err(error) => return Err(error),
            }
        }

        if let Some(last) = self.last.as_mut() {
            for element in &mut last.elements {
                if let Some((_, value)) = written_values
                    .iter()
                    .find(|(reference, _)| *reference == element.reference)
                {
                    element.value = Some(value.clone());
                }

                if let Some((_, checked)) = written_checks
                    .iter()
                    .find(|(reference, _)| *reference == element.reference)
                {
                    element.checked = *checked;
                }
            }
        }

        Ok(FillReport { filled, errors })
    }

    pub async fn upload(&mut self, reference: u32, path: &Path) -> Result<UploadOutcome, ApplyError> {
        let Some(element) = self.element(reference) else {
            return Ok(UploadOutcome::Detached);
        };

        if element.kind != "file" {
            return Err(ApplyError::Browser("That element is not a file input.".into()));
        }

        let absolute = tokio::fs::canonicalize(path)
            .await
            .map_err(|error| ApplyError::Browser(format!("could not find {}: {error}", path.display())))?;

        let state: String = self
            .evaluate(&format!(
                r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  const el = resolve({reference});
  if (!el || !el.isConnected) return 'missing';
  const win = el.ownerDocument.defaultView;
  return win && el instanceof win.HTMLInputElement && el.type === 'file' ? 'file' : 'other';
}})()"#
            ))
            .await?;

        if state == "missing" {
            return Ok(UploadOutcome::Detached);
        }

        if state != "file" {
            return Err(ApplyError::Browser("That element is not a file input.".into()));
        }

        let evaluated = match self
            .page
            .execute(
                EvaluateParams::builder()
                    .expression(format!("window.__applyResolve({reference})"))
                    .return_by_value(false)
                    .build()
                    .map_err(ApplyError::Browser)?,
            )
            .await
        {
            Ok(evaluated) => evaluated,
            Err(error) if is_detached_node_error(&error.to_string()) => return Ok(UploadOutcome::Detached),
            Err(error) => return Err(ApplyError::Browser(error.to_string())),
        };

        let Some(object_id) = evaluated.result.result.object_id else {
            return Ok(UploadOutcome::Detached);
        };

        let params = SetFileInputFilesParams::builder()
            .file(absolute.to_string_lossy().into_owned())
            .object_id(object_id)
            .build()
            .map_err(ApplyError::Browser)?;

        match self.page.execute(params).await {
            Ok(_) => Ok(UploadOutcome::Uploaded),
            Err(error) if is_detached_node_error(&error.to_string()) => Ok(UploadOutcome::Detached),
            Err(error) => Err(ApplyError::Browser(error.to_string())),
        }
    }

    pub fn element(&self, reference: u32) -> Option<&Element> {
        self.last
            .as_ref()?
            .elements
            .iter()
            .find(|element| element.reference == reference)
    }

    async fn set_text(&self, reference: u32, value: &str) -> Result<bool, ApplyError> {
        let value = serde_json::to_string(value).map_err(|error| ApplyError::Browser(error.to_string()))?;

        self.evaluate_bool(&format!(
            r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  const el = resolve({reference});
  if (!el) return false;
  const value = {value};
  const win = el.ownerDocument.defaultView;
  const proto = el instanceof win.HTMLTextAreaElement ? win.HTMLTextAreaElement.prototype : win.HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
  if (!setter) return false;
  setter.call(el, value);
  el.dispatchEvent(new win.Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new win.Event('change', {{ bubbles: true }}));
  return true;
}})()"#
        ))
        .await
    }

    async fn set_select(&self, reference: u32, value: &str) -> Result<bool, ApplyError> {
        let value = serde_json::to_string(value).map_err(|error| ApplyError::Browser(error.to_string()))?;

        self.evaluate_bool(&format!(
            r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  const el = resolve({reference});
  if (!el || el.tagName.toLowerCase() !== 'select') return false;
  const value = {value};
  const normalize = (text) => (text || '').replace(/\s+/g, ' ').trim().toLowerCase();
  const wanted = normalize(value);
  const option = Array.from(el.options).find(
    (item) => item.value === value || normalize(item.textContent) === wanted,
  );
  if (!option) return false;
  el.value = option.value;
  const win = el.ownerDocument.defaultView;
  el.dispatchEvent(new win.Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new win.Event('change', {{ bubbles: true }}));
  return true;
}})()"#
        ))
        .await
    }

    async fn set_checked(&self, reference: u32, checked: bool) -> Result<bool, ApplyError> {
        self.evaluate_bool(&format!(
            r#"(() => {{
  const resolve = (ref) => (window.__applyResolve ? window.__applyResolve(ref) : document.querySelector('[data-apply-ref="' + ref + '"]'));
  const el = resolve({reference});
  if (!el || !('checked' in el)) return false;
  if (el.checked !== {checked}) el.click();
  return el.checked === {checked};
}})()"#
        ))
        .await
    }

    async fn evaluate_bool(&self, script: &str) -> Result<bool, ApplyError> {
        self.evaluate(script).await
    }

    /// Runs one page expression. A navigation can destroy the execution context between
    /// chromiumoxide's context lookup and the evaluation; retry that transient error briefly
    /// instead of turning it into a terminal failure.
    async fn evaluate<T: serde::de::DeserializeOwned>(&self, script: &str) -> Result<T, ApplyError> {
        let deadline = Instant::now() + CONTEXT_RETRY_TIMEOUT;

        loop {
            match self.page.evaluate_expression(script).await {
                Ok(result) => {
                    return result
                        .into_value::<T>()
                        .map_err(|error| ApplyError::Browser(error.to_string()));
                }
                Err(error) => {
                    let message = error.to_string();

                    if !is_transient_context_error(&message) {
                        return Err(ApplyError::Browser(message));
                    }

                    tracing::debug!(%message, "apply page context changed during evaluation");

                    if Instant::now() >= deadline {
                        return Err(ApplyError::Browser(CONTEXT_LOST.into()));
                    }

                    tokio::time::sleep(CONTEXT_RETRY_DELAY).await;
                }
            }
        }
    }

    async fn wait_until_loaded(&self) {
        let deadline = Instant::now() + READY_TIMEOUT;

        loop {
            if let Ok(state) = self.evaluate::<String>("document.readyState").await
                && (state == "interactive" || state == "complete")
            {
                return;
            }

            if Instant::now() >= deadline {
                return;
            }

            tokio::time::sleep(READY_POLL).await;
        }
    }

    /// Waits for the URL and readyState to stay unchanged for the settle interval, so a click that
    /// commits a new document is not read from the old execution context.
    async fn wait_until_settled(&self) -> Result<(), ApplyError> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let mut stable: Option<(Instant, String, String)> = None;

        loop {
            let (url, ready): (String, String) = self.evaluate("[location.href, document.readyState]").await?;
            let now = Instant::now();

            match &stable {
                Some((since, stable_url, stable_ready)) if *stable_url == url && *stable_ready == ready => {
                    if matches!(ready.as_str(), "interactive" | "complete") && now.duration_since(*since) >= self.settle
                    {
                        return Ok(());
                    }
                }
                _ => stable = Some((now, url, ready)),
            }

            if now >= deadline {
                return Ok(());
            }

            tokio::time::sleep(READY_POLL).await;
        }
    }
}

impl BrowserHandle {
    pub async fn tabs(&self) -> Result<Vec<TabInfo>, String> {
        let pages = self.pages().await?;
        let mut tabs = Vec::with_capacity(pages.len());

        for page in pages {
            tabs.push(TabInfo {
                target_id: page.target_id().as_ref().to_owned(),
                opener_id: page.opener_id().as_ref().map(|id| id.as_ref().to_owned()),
                url: page.url().await.ok().flatten(),
            });
        }

        Ok(tabs)
    }
}

fn is_detached_node_error(message: &str) -> bool {
    let message = message.to_lowercase();
    ["detached", "no node", "not connected"]
        .iter()
        .any(|marker| message.contains(marker))
}

/// CDP errors that only mean the page's execution context was replaced by a navigation.
pub fn is_transient_context_error(message: &str) -> bool {
    let message = message.to_lowercase();

    [
        "cannot find context",
        "execution context was destroyed",
        "inspected target navigated or closed",
    ]
    .iter()
    .any(|marker| message.contains(marker))
        || (message.contains("-32000") && message.contains("context"))
}

fn field_error(reference: u32, error: impl Into<String>) -> FieldError {
    FieldError {
        reference,
        error: error.into(),
    }
}

pub(crate) fn normalize_option(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub const APPLY_MARKERS: [&str; 14] = [
    "apply",
    "apply now",
    "easy apply",
    "quick apply",
    "start application",
    "respond",
    "відгукнутися",
    "відгукнутися на вакансію",
    "подати заявку",
    "подати відгук",
    "відкликатися",
    "откликнуться",
    "откликнуться на вакансию",
    "подать заявку",
];

pub fn is_apply_label(label: &str) -> bool {
    let label = label.to_lowercase();
    APPLY_MARKERS.iter().any(|marker| label.contains(marker))
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClickIntent {
    OpenApplication,
    AdvanceStep,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClickVerdict {
    Allow,
    Block(&'static str),
}

const ADVANCE_MARKERS: [&str; 13] = [
    "next",
    "continue",
    "save",
    "review",
    "proceed",
    "далі",
    "продовжити",
    "зберегти",
    "переглянути",
    "далее",
    "продолжить",
    "сохранить",
    "просмотреть",
];

const FINAL_MARKERS: [&str; 18] = [
    "submit",
    "send",
    "finish",
    "complete",
    "відгукнутися",
    "подати заявку",
    "відкликатися",
    "откликнуться",
    "подать заявку",
    "отправить",
    "завершить",
    "надіслати",
    "відправити",
    "завершити",
    "закінчити",
    "отправ",
    "заверш",
    "законч",
];

fn label_has(label: &str, markers: &[&str]) -> bool {
    markers.iter().any(|marker| label.contains(marker))
}

/// Decides whether a click may run at the observed stage. A final marker always wins, so the
/// model cannot talk its way through the final submit.
pub fn click_verdict(
    element: &Element,
    intent: Option<ClickIntent>,
    application_started: bool,
    snapshot: &PageSnapshot,
) -> ClickVerdict {
    let label = element.label.to_lowercase();

    if !application_started {
        if element.submit {
            return match intent {
                Some(ClickIntent::OpenApplication) if element.form_field_count == 0 => ClickVerdict::Allow,
                Some(ClickIntent::OpenApplication) => {
                    ClickVerdict::Block("That control would submit a form instead of opening the application.")
                }
                Some(ClickIntent::AdvanceStep) => {
                    ClickVerdict::Block("The application has not started yet; open it first.")
                }
                None => ClickVerdict::Block("Pass intent: open_application or advance_step."),
            };
        }

        return match intent {
            Some(ClickIntent::OpenApplication) => ClickVerdict::Allow,
            None if element.apply => ClickVerdict::Allow,
            Some(ClickIntent::AdvanceStep) => {
                ClickVerdict::Block("The application has not started yet; open it first.")
            }
            None => ClickVerdict::Block("Pass intent: open_application or advance_step."),
        };
    }

    if label_has(&label, &FINAL_MARKERS) {
        return ClickVerdict::Block("That is the final submit control. Leave it for the human.");
    }

    // "Apply and continue" / "Respond and continue" would submit the application even though
    // the label also carries an advance word.
    if element.submit && (is_apply_label(&label) || label.contains("respond")) {
        return ClickVerdict::Block("That control applies to or submits the application. Leave it for the human.");
    }

    if label_has(&label, &ADVANCE_MARKERS) {
        if element.submit && !snapshot.has_form {
            return ClickVerdict::Block(
                "That advance control may submit the application; no intermediate form is visible.",
            );
        }

        return ClickVerdict::Allow;
    }

    match intent {
        Some(ClickIntent::AdvanceStep) if !element.submit => ClickVerdict::Allow,
        Some(ClickIntent::AdvanceStep) => {
            ClickVerdict::Block("That control may submit the application. Leave it for the human.")
        }
        Some(ClickIntent::OpenApplication) => {
            ClickVerdict::Block("The application already started; advance the step instead.")
        }
        None => ClickVerdict::Block("Pass intent: open_application or advance_step."),
    }
}

pub fn is_consent_element(element: &Element) -> bool {
    if is_consent_label(&element.label) {
        return true;
    }

    if !matches!(element.kind.as_str(), "checkbox" | "radio" | "select") {
        return false;
    }

    element.name.as_deref().is_some_and(is_consent_label)
        || element.group_label.as_deref().is_some_and(is_consent_label)
}

pub fn is_consent_label(label: &str) -> bool {
    let label = label.to_lowercase();

    // "пол" is the Russian word for gender; match it exactly, never as a substring
    // (so "полный рабочий день" stays clean).
    if label == "пол" {
        return true;
    }

    const MARKERS: [&str; 38] = [
        // English
        "agree",
        "consent",
        "terms",
        "privacy",
        "certif",
        "acknowledg",
        "eeo",
        "veteran",
        "disabilit",
        "demographic",
        "race",
        "ethnicit",
        "gender",
        // Ukrainian
        "згод",
        "погодж",
        "дозвіл",
        "конфіденційн",
        "політик",
        "умов",
        "сертифік",
        "підтвердж",
        "ветеран",
        "інвалід",
        "демограф",
        "раса",
        "етніч",
        "стать",
        "гендер",
        // Russian
        "соглас",
        "погод",
        "конфиденциальн",
        "политик",
        "услов",
        "сертифик",
        "подтвержд",
        "ветеран",
        "инвалид",
        "этнич",
    ];

    MARKERS.iter().any(|marker| label.contains(marker))
}

pub fn blocked_reason(snapshot: &PageSnapshot) -> Option<String> {
    if snapshot.has_password {
        return Some("The page asks for a login. Sign in manually, then click Resume.".into());
    }

    if snapshot.has_captcha {
        return Some("The page has a CAPTCHA. Solve it manually, then click Resume.".into());
    }

    None
}
