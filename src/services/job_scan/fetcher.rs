use std::path::Path;

use ::url::Url;

use crate::config::services::Scan as ScanConfig;
use crate::services::job_scan::browser::{BrowserFetcher, BrowserSettings};
use crate::services::job_scan::fetch::{FetchError, FetchedPage, fetch_page};

#[allow(async_fn_in_trait)]
pub trait PageFetcher {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError>;

    async fn close(&self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchMode {
    Auto,
    Http,
    Browser,
}

impl FetchMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "http" => Ok(Self::Http),
            "browser" => Ok(Self::Browser),
            _ => Err(format!("unknown SCAN_FETCHER `{value}`; use auto, http, or browser")),
        }
    }
}

pub fn should_fallback(error: &FetchError) -> bool {
    matches!(
        error,
        FetchError::NeedsBrowser(_) | FetchError::Request(_) | FetchError::Status(403)
    )
}

pub struct HttpFetcher;

impl PageFetcher for HttpFetcher {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        fetch_page(url).await
    }
}

pub struct AutoFetcher<H: PageFetcher, B: PageFetcher> {
    pub http: H,
    pub browser: B,
}

impl<H: PageFetcher, B: PageFetcher> PageFetcher for AutoFetcher<H, B> {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        match self.http.fetch(url).await {
            Ok(page) => Ok(page),
            Err(error) if should_fallback(&error) => self.browser.fetch(url).await,
            Err(error) => Err(error),
        }
    }

    async fn close(&self) {
        self.http.close().await;
        self.browser.close().await;
    }
}

impl<T: PageFetcher + ?Sized> PageFetcher for &T {
    async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        (**self).fetch(url).await
    }

    async fn close(&self) {
        (**self).close().await;
    }
}

pub enum Fetcher {
    Http(HttpFetcher),
    Browser(BrowserFetcher),
    Auto(AutoFetcher<HttpFetcher, BrowserFetcher>),
}

impl Fetcher {
    pub fn from_config(config: &ScanConfig, base_path: &Path) -> Result<Self, String> {
        match FetchMode::parse(&config.fetcher)? {
            FetchMode::Http => Ok(Self::Http(HttpFetcher)),
            FetchMode::Browser => {
                let settings = BrowserSettings::from_config(config, base_path)?;
                Ok(Self::Browser(BrowserFetcher::new(settings)))
            }
            FetchMode::Auto => {
                let settings = BrowserSettings::from_config(config, base_path)?;
                Ok(Self::Auto(AutoFetcher {
                    http: HttpFetcher,
                    browser: BrowserFetcher::new(settings),
                }))
            }
        }
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, FetchError> {
        match self {
            Self::Http(http) => http.fetch(url).await,
            Self::Browser(browser) => browser.fetch(url).await,
            Self::Auto(auto) => auto.fetch(url).await,
        }
    }

    pub async fn close(&self) {
        match self {
            Self::Http(http) => http.close().await,
            Self::Browser(browser) => browser.close().await,
            Self::Auto(auto) => auto.close().await,
        }
    }
}
