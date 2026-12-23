use std::time::{Duration, Instant};

use ::url::Url;
use chromiumoxide::Page;
use tokio::sync::{Mutex, MutexGuard};

use crate::services::job_scan::fetch::{FetchError, FetchedPage, html_to_text};
use crate::services::job_scan::fetcher::PageFetcher;

pub use crate::services::browser::{
    BrowserHandle, BrowserIdentity, BrowserSettings, BrowserWindow, launch_args, owned_browser, public_http_url,
};

const MIN_TEXT: usize = 200;
const MAX_BYTES: usize = 2_000_000;
const MAX_FRAMES: usize = 3;
const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub fn auth_wall_reason(text: &str) -> Option<String> {
    if text.chars().count() >= 400 {
        return None;
    }

    let text = text.to_ascii_lowercase();
    const MARKERS: [&str; 10] = [
        "sign in",
        "signin",
        "log in",
        "login",
        "create an account",
        "continue with google",
        "session expired",
        "please log in",
        "authentication required",
        "access denied",
    ];

    MARKERS
        .iter()
        .any(|marker| text.contains(marker))
        .then(crate::services::human_help::manual_sign_in_message)
}

pub struct BrowserFetcher {
    settings: BrowserSettings,
    page: Mutex<Option<Page>>,
}

impl BrowserFetcher {
    pub fn new(settings: BrowserSettings) -> Self {
        Self {
            settings,
            page: Mutex::new(None),
        }
    }

    pub async fn open_for_login(&self, url: &Url) -> Result<(BrowserHandle, Page), FetchError> {
        if !public_http_url(url) {
            return Err(FetchError::NonPublicUrl);
        }

        let handle = BrowserHandle::open(&self.settings).await.map_err(FetchError::Request)?;
        let guard = self.ensure_page(&handle).await?;
        let page = guard
            .as_ref()
            .ok_or_else(|| FetchError::Request("browser page was not created".into()))?
            .clone();

        page.goto(url.as_str())
            .await
            .map_err(|error| FetchError::Request(error.to_string()))?;

        let final_url = page
            .url()
            .await
            .ok()
            .flatten()
            .and_then(|value| Url::parse(&value).ok());

        if final_url.as_ref().is_some_and(|url| !public_http_url(url)) {
            return Err(FetchError::NonPublicUrl);
        }

        Ok((handle, page))
    }

    async fn ensure_page(&self, handle: &BrowserHandle) -> Result<MutexGuard<'_, Option<Page>>, FetchError> {
        let mut guard = self.page.lock().await;

        if guard.is_none() {
            // Register the tab before further awaits so a timed-out picker can still close it.
            let page = guard.insert(handle.new_page("about:blank").await.map_err(FetchError::Request)?);
            let window = match self.settings.window {
                BrowserWindow::Visible => handle.show(page).await,
                // A headless scan can reuse the headed profile opened by the picker.
                BrowserWindow::Minimized | BrowserWindow::Headless => handle.minimize(page).await,
            };
            if let Err(error) = window {
                tracing::warn!("could not set Chrome window state: {error}");
            }

            if let Some(user_agent) = &self.settings.user_agent
                && let Err(error) = page.set_user_agent(user_agent.as_str()).await
            {
                if let Some(page) = guard.take() {
                    page.close().await.ok();
                }
                return Err(FetchError::Request(error.to_string()));
            }
        }

        Ok(guard)
    }
}

impl PageFetcher for BrowserFetcher {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        if !public_http_url(url) {
            return Err(FetchError::NonPublicUrl);
        }

        let deadline = Instant::now() + self.settings.timeout;
        let handle = BrowserHandle::open(&self.settings).await.map_err(FetchError::Request)?;
        let guard = self.ensure_page(&handle).await?;
        let page = guard
            .as_ref()
            .ok_or_else(|| FetchError::Request("browser page was not created".into()))?;

        tokio::time::timeout(remaining(deadline), page.goto(url.as_str()))
            .await
            .map_err(|_| FetchError::Request("browser timed out".into()))?
            .map_err(|error| FetchError::Request(error.to_string()))?;

        let mut text = wait_for_text(page, deadline, self.settings.settle).await?;
        let mut final_url = page
            .url()
            .await
            .map_err(|error| FetchError::Request(error.to_string()))?
            .and_then(|value| Url::parse(&value).ok())
            .unwrap_or_else(|| url.clone());

        if !public_http_url(&final_url) {
            return Err(FetchError::NonPublicUrl);
        }

        let html = match tokio::time::timeout(remaining(deadline), page.content()).await {
            Ok(Ok(html)) if html.len() <= MAX_BYTES => Some(html),
            Ok(Ok(_)) => {
                tracing::warn!("browser page HTML exceeded 2 MB; using stabilized text");
                None
            }
            Ok(Err(error)) => {
                tracing::warn!("could not read browser page HTML: {error}");
                None
            }
            Err(_) => {
                tracing::warn!("browser page HTML read timed out; using stabilized text");
                None
            }
        };

        let mut raw = None;
        if let Some(html) = html {
            let rendered = html_to_text(&html);
            if rendered.chars().count() > text.chars().count() {
                text = rendered;
            }
            raw = Some(html);
        }

        if text.chars().count() < MIN_TEXT
            && let Some((frame_text, frame_url, frame_raw)) =
                frame_fallback(&handle, page, &final_url, deadline, &self.settings).await?
            && public_http_url(&frame_url)
            && frame_text.chars().count() > text.chars().count()
        {
            text = frame_text;
            final_url = frame_url;
            raw = Some(frame_raw);
        }

        if text.chars().count() < MIN_TEXT {
            return Err(FetchError::RenderedTooLittle(text));
        }

        let raw = raw.unwrap_or_else(|| text.clone());

        Ok(FetchedPage {
            final_url,
            text,
            raw,
            content_type: "text/html".into(),
            used_browser: true,
        })
    }

    async fn close(&self) {
        let mut guard = self.page.lock().await;

        if let Some(page) = guard.take() {
            page.close().await.ok();
        }
    }
}

async fn wait_for_text(page: &Page, deadline: Instant, settle: Duration) -> Result<String, FetchError> {
    const CLEANED_TEXT: &str = r#"(() => {
        const body = document.body;
        if (!body) return '';
        const clone = body.cloneNode(true);
        for (const selector of ['script', 'style', 'noscript', 'template', 'svg', 'nav', 'header', 'footer', 'aside', 'head']) {
            clone.querySelectorAll(selector).forEach((element) => element.remove());
        }
        return clone.innerText || '';
    })()"#;

    let mut last = String::new();
    let mut stable_since = Instant::now();

    loop {
        let current = page
            .evaluate_expression(CLEANED_TEXT)
            .await
            .map_err(|error| FetchError::Request(error.to_string()))?
            .into_value::<String>()
            .unwrap_or_default();

        if current != last {
            last = current.clone();
            stable_since = Instant::now();
        }

        if text_is_stable(&last, &current, stable_since.elapsed(), settle) {
            return Ok(current);
        }

        if Instant::now() >= deadline {
            if last.trim().is_empty() {
                return Err(FetchError::RenderedTooLittle(last));
            }

            return Ok(last);
        }

        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

pub fn text_is_stable(previous: &str, current: &str, stable_for: Duration, settle: Duration) -> bool {
    current.chars().count() >= MIN_TEXT && current == previous && stable_for >= settle
}

async fn frame_fallback(
    handle: &BrowserHandle,
    page: &Page,
    base_url: &Url,
    deadline: Instant,
    settings: &BrowserSettings,
) -> Result<Option<(String, Url, String)>, FetchError> {
    let frames = page
        .frames()
        .await
        .map_err(|error| FetchError::Request(error.to_string()))?;

    let mut urls = Vec::new();

    for frame in frames {
        let Some(raw_url) = page.frame_url(frame).await.ok().flatten() else {
            continue;
        };
        let Ok(url) = Url::parse(&raw_url) else {
            continue;
        };

        if public_http_url(&url) && url != *base_url && !urls.contains(&url) {
            urls.push(url);
        }

        if urls.len() >= MAX_FRAMES {
            break;
        }
    }

    let mut best: Option<(String, Url, String)> = None;

    for url in urls {
        if remaining(deadline).is_zero() {
            break;
        }

        let Ok(frame_page) = handle.new_page(url.as_str()).await else {
            continue;
        };

        if let Some(user_agent) = &settings.user_agent {
            frame_page.set_user_agent(user_agent.as_str()).await.ok();
        }

        let result = async {
            tokio::time::timeout(remaining(deadline), frame_page.goto(url.as_str()))
                .await
                .map_err(|_| FetchError::Request("browser timed out".into()))?
                .map_err(|error| FetchError::Request(error.to_string()))?;

            let waited = match wait_for_text(&frame_page, deadline, settings.settle).await {
                Ok(text) => text,
                Err(FetchError::RenderedTooLittle(text)) => text,
                Err(_) => String::new(),
            };

            let html = match tokio::time::timeout(remaining(deadline), frame_page.content()).await {
                Ok(Ok(html)) if html.len() <= MAX_BYTES => Some(html),
                _ => None,
            };

            let mut text = waited;
            let mut raw = None;
            if let Some(html) = html {
                let rendered = html_to_text(&html);
                if rendered.chars().count() > text.chars().count() {
                    text = rendered;
                }
                raw = Some(html);
            }
            let raw = raw.unwrap_or_else(|| text.clone());

            let final_url = frame_page
                .url()
                .await
                .ok()
                .flatten()
                .and_then(|value| Url::parse(&value).ok())
                .unwrap_or_else(|| url.clone());

            if !public_http_url(&final_url) {
                return Err(FetchError::NonPublicUrl);
            }

            Ok::<_, FetchError>((text, final_url, raw))
        }
        .await;

        frame_page.close().await.ok();

        if let Ok((text, final_url, raw)) = result
            && best
                .as_ref()
                .is_none_or(|(best_text, ..)| text.chars().count() > best_text.chars().count())
        {
            best = Some((text, final_url, raw));
        }
    }

    Ok(best)
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}
