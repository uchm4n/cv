use laravel::config;
use laravel::console::{Console, command};
use url::Url;

use crate::config::services::Scan as ScanConfig;
use crate::services::job_scan::browser::{BrowserFetcher, BrowserSettings, BrowserWindow};
use crate::services::job_scan::fetcher::PageFetcher;
use crate::services::job_scan::url::{is_public_host, normalize_url};

/// Open a visible Chrome window to log in and store the session in the scan profile.
#[command("scan:login")]
pub async fn scan_login(
    /// URL to open for login.
    url: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    let app_config = config();
    let mut scan_config = app_config.section::<ScanConfig>().clone();
    let base_path = app_config.app.base_path.clone();

    if scan_config.ws_url.is_some() {
        console.error("scan:login needs a local visible browser; the remote browser owns its profile.");
        return Ok(1);
    }

    let normalized = match normalize_url(&url) {
        Ok(url) => url,
        Err(error) => {
            console.error(error.to_string());
            return Ok(1);
        }
    };

    let url = match Url::parse(&normalized) {
        Ok(url) => url,
        Err(error) => {
            console.error(format!("invalid URL: {error}"));
            return Ok(1);
        }
    };

    if !is_public_host(&url) {
        console.error("only public web addresses are supported");
        return Ok(1);
    }

    scan_config.window = "visible".into();
    scan_config.ws_url = None;

    let settings = match BrowserSettings::from_config(&scan_config, &base_path) {
        Ok(settings) => settings,
        Err(error) => {
            console.error(error);
            return Ok(1);
        }
    };

    let profile_dir = settings.profile_dir.clone();
    let settings = BrowserSettings {
        window: BrowserWindow::Visible,
        ..settings
    };
    let fetcher = BrowserFetcher::new(settings);

    let result = run_login(&fetcher, &url, console).await;
    PageFetcher::close(&fetcher).await;

    let success = matches!(&result, Ok(0));
    if success {
        console.info(format!("Profile saved at {}", profile_dir.display()));
    }

    result
}

async fn run_login(fetcher: &BrowserFetcher, url: &Url, console: &mut Console) -> laravel::Result<u8> {
    let (handle, page) = match fetcher.open_for_login(url).await {
        Ok(opened) => opened,
        Err(error) => {
            console.error(error.to_string());
            return Ok(1);
        }
    };

    if let Err(error) = handle.show(&page).await {
        tracing::warn!("could not show Chrome window: {error}");
    }

    console.info(
        "Log in in the Chrome window. 2FA and CAPTCHA are yours to complete. \
         Press Enter here when finished.",
    );

    if !console.confirm("Finished logging in?").default(true).await? {
        console.info("Login cancelled.");
        return Ok(1);
    }

    Ok(0)
}
