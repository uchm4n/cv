use std::time::Duration;

use ego_tree::NodeRef;
use laravel::http::client;
use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

use crate::services::job_scan::mapping::{TextMode, formatted_text_of};
use crate::services::job_scan::url::is_public_host;

const MAX_BYTES: usize = 2_000_000;
const MIN_TEXT: usize = 200;
pub(crate) const SKIPPED: [&str; 10] = [
    "script", "style", "noscript", "template", "svg", "nav", "header", "footer", "aside", "head",
];
const BLOCKS: [&str; 15] = [
    "main",
    "article",
    "section",
    "div",
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "li",
    "td",
    "th",
    "blockquote",
];

pub struct FetchedPage {
    pub final_url: Url,
    pub text: String,
    pub raw: String,
    pub content_type: String,
    pub used_browser: bool,
}

pub struct FetchedRaw {
    pub final_url: Url,
    pub body: String,
    pub content_type: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("request failed: {0}")]
    Request(String),
    #[error("page returned HTTP {0}")]
    Status(u16),
    #[error("page is larger than 2 MB")]
    TooLarge,
    #[error("unsupported content type: {0}")]
    UnsupportedContentType(String),
    #[error("page needs a browser; only {0} characters of visible text")]
    NeedsBrowser(usize),
    #[error("page is not on a public web address")]
    NonPublicUrl,
    #[error("page rendered too little usable text")]
    RenderedTooLittle(String),
}

async fn fetch_body(url: &Url, accept: &str) -> Result<(String, String, String), FetchError> {
    if !is_public_host(url) {
        return Err(FetchError::NonPublicUrl);
    }

    let response = client::get(url.as_str())
        .timeout(Duration::from_secs(20))
        .header("accept", accept)
        .await
        .map_err(|error| FetchError::Request(error.to_string()))?;

    if !response.successful() {
        return Err(FetchError::Status(response.status().as_u16()));
    }

    if let Some(length) = response
        .header("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        && length > MAX_BYTES
    {
        return Err(FetchError::TooLarge);
    }

    let content_type = response.header("content-type").unwrap_or("").to_ascii_lowercase();
    let body = response.text().into_owned();
    let final_url = response.url().to_owned();

    Ok((final_url, body, content_type))
}

fn public_final_url(raw: &str) -> Result<Url, FetchError> {
    let final_url = Url::parse(raw).map_err(|error| FetchError::Request(format!("invalid final URL: {error}")))?;
    if !is_public_host(&final_url) {
        return Err(FetchError::NonPublicUrl);
    }

    Ok(final_url)
}

pub async fn fetch_raw_page(url: &Url) -> Result<FetchedRaw, FetchError> {
    let (final_url, body, content_type) = fetch_body(url, "*/*").await?;

    if body.len() > MAX_BYTES {
        return Err(FetchError::TooLarge);
    }

    let final_url = public_final_url(&final_url)?;

    Ok(FetchedRaw {
        final_url,
        body,
        content_type,
    })
}

pub async fn fetch_page(url: &Url) -> Result<FetchedPage, FetchError> {
    let (final_url, body, content_type) = fetch_body(url, "text/html,application/xhtml+xml").await?;

    if !content_type.is_empty()
        && !content_type.starts_with("text/html")
        && !content_type.starts_with("application/xhtml+xml")
    {
        return Err(FetchError::UnsupportedContentType(content_type));
    }

    if body.len() > MAX_BYTES {
        return Err(FetchError::TooLarge);
    }

    let final_url = public_final_url(&final_url)?;

    let text = html_to_text(&body);
    let visible = text.chars().count();
    if visible < MIN_TEXT {
        return Err(FetchError::NeedsBrowser(visible));
    }

    Ok(FetchedPage {
        final_url,
        text,
        raw: body,
        content_type,
        used_browser: false,
    })
}

pub fn html_to_text(html: &str) -> String {
    let document = Html::parse_document(html);
    let mut text = String::new();
    collect_text(*content_root(&document), &mut text);

    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn structured_text(html: &str) -> String {
    let document = Html::parse_document(html);
    formatted_text_of(content_root(&document), TextMode::Structured)
}

// Rendering may add breaks, but must retain the existing text and line boundaries.
pub(super) fn preserves_text(
    mut original: impl Iterator<Item = char>,
    mut rendered: impl Iterator<Item = char>,
) -> bool {
    original.all(|ch| match ch {
        '\n' => rendered.next() == Some('\n'),
        c if c.is_whitespace() => true,
        _ => rendered.find(|c| !c.is_whitespace()) == Some(ch),
    }) && rendered.next().is_none()
}

fn content_root(document: &Html) -> ElementRef<'_> {
    ["main", "article", "body"]
        .iter()
        .find_map(|selector| {
            Selector::parse(selector)
                .ok()
                .and_then(|selector| document.select(&selector).next())
        })
        .unwrap_or_else(|| document.root_element())
}

fn collect_text(node: NodeRef<'_, Node>, text: &mut String) {
    match node.value() {
        Node::Text(value) => {
            text.push_str(value);
            text.push(' ');
        }
        Node::Element(element) => {
            if SKIPPED.contains(&element.name()) {
                return;
            }

            for child in node.children() {
                collect_text(child, text);
            }

            if BLOCKS.contains(&element.name()) {
                text.push(' ');
            }
        }
        _ => {
            for child in node.children() {
                collect_text(child, text);
            }
        }
    }
}
