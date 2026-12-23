use std::ffi::OsString;

use url::{Host, Url};

use super::StandaloneError;

const USAGE: &str = "usage: cv [--login-startup | --server [--set-password]]";

/// Validated external launcher invocation. Marked child and updater
/// entry points are dispatched before this parser ever runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    Desktop { login_startup: bool },
    Server,
    SetPassword,
}

/// CLI grammar for the unmarked standalone binary. Server invocations
/// are Linux-only; every other exact argument list is desktop or invalid.
pub fn parse(args: &[OsString]) -> Result<Launch, StandaloneError> {
    parse_on(args, cfg!(target_os = "linux"))
}

fn parse_on(args: &[OsString], server_supported: bool) -> Result<Launch, StandaloneError> {
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        values.push(arg.to_str().ok_or(StandaloneError::InvalidLaunch)?);
    }
    match values.as_slice() {
        [] => Ok(Launch::Desktop { login_startup: false }),
        ["--login-startup"] => Ok(Launch::Desktop { login_startup: true }),
        ["--server"] if server_supported => Ok(Launch::Server),
        ["--server", "--set-password"] if server_supported => Ok(Launch::SetPassword),
        _ => Err(StandaloneError::InvalidLaunch),
    }
}

pub fn usage() -> &'static str {
    USAGE
}

/// Where server-mode AI provider credentials come from. The choice is
/// explicit at startup; there is no silent fallback between backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Os,
    File,
}

/// Validated server launch configuration. Origins are canonical HTTPS
/// DNS origins on default port 443 with no path, query, fragment or
/// userinfo; the canonical string comes from `origin().ascii_serialization()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    pub origin: Url,
    pub remote_browser: Option<Url>,
    pub credentials: Backend,
}

impl ServerConfig {
    pub fn parse(public: &str, browser: Option<&str>, credentials: Option<&str>) -> Result<Self, StandaloneError> {
        let origin = parse_origin(public)?;
        let remote_browser = match browser {
            Some(raw) => {
                let url = parse_origin(raw)?;
                if url.host_str() == origin.host_str() {
                    return Err(StandaloneError::InvalidServerConfig);
                }
                Some(url)
            }
            None => None,
        };
        let credentials = match credentials {
            None | Some("os") => Backend::Os,
            Some("file") => Backend::File,
            Some(_) => return Err(StandaloneError::InvalidServerConfig),
        };
        Ok(Self {
            origin,
            remote_browser,
            credentials,
        })
    }
}

fn parse_origin(raw: &str) -> Result<Url, StandaloneError> {
    let host = validate_origin_raw(raw)?;
    let url = Url::parse(raw).map_err(|_| StandaloneError::InvalidServerConfig)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let Some(Host::Domain(domain)) = url.host() else {
        return Err(StandaloneError::InvalidServerConfig);
    };
    if domain != host {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let canonical = url.origin().ascii_serialization();
    if canonical != format!("https://{host}") {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Url::parse(&canonical).map_err(|_| StandaloneError::InvalidServerConfig)
}

/// Reject raw authority/path delimiters before URL normalization can
/// erase them (e.g. `/a/..`, backslash paths, percent-escaped hosts).
fn validate_origin_raw(raw: &str) -> Result<String, StandaloneError> {
    if raw.is_empty() || !raw.is_ascii() {
        return Err(StandaloneError::InvalidServerConfig);
    }
    if raw.bytes().any(|byte| !(0x21..=0x7e).contains(&byte)) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    if raw.bytes().any(|byte| b"?#@\\%[]".contains(&byte)) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(StandaloneError::InvalidServerConfig);
    };
    if !scheme.eq_ignore_ascii_case("https") || rest.is_empty() {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains('/') {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err(StandaloneError::InvalidServerConfig),
        None => authority,
    };
    if host.is_empty() || host.contains(':') {
        return Err(StandaloneError::InvalidServerConfig);
    }
    let host = host.to_ascii_lowercase();
    if host.len() > 253 || !valid_dns_host(&host) {
        return Err(StandaloneError::InvalidServerConfig);
    }
    Ok(host)
}

fn valid_dns_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return false;
        }
    }
    labels
        .last()
        .is_some_and(|tld| !tld.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os_args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[cfg(any(unix, windows))]
    fn non_utf8_arg() -> OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            OsString::from_vec(vec![0xff])
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt as _;
            OsString::from_wide(&[0xd800])
        }
    }

    #[test]
    fn server_launch_matrix() {
        assert_eq!(parse(&[]).unwrap(), Launch::Desktop { login_startup: false });
        assert_eq!(
            parse(&["--login-startup".into()]).unwrap(),
            Launch::Desktop { login_startup: true }
        );
        assert_eq!(parse(&os_args(&["--server"])).is_ok(), cfg!(target_os = "linux"));
        assert_eq!(
            parse(&os_args(&["--server", "--set-password"])).is_ok(),
            cfg!(target_os = "linux")
        );

        // The Linux-only grammar exercised independently of the host OS.
        assert_eq!(parse_on(&os_args(&["--server"]), true).unwrap(), Launch::Server);
        assert_eq!(
            parse_on(&os_args(&["--server", "--set-password"]), true).unwrap(),
            Launch::SetPassword
        );
        assert!(parse_on(&os_args(&["--server"]), false).is_err());
        assert!(parse_on(&os_args(&["--server", "--set-password"]), false).is_err());

        #[cfg(target_os = "linux")]
        {
            assert_eq!(parse(&["--server".into()]).unwrap(), Launch::Server);
            assert_eq!(
                parse(&["--server".into(), "--set-password".into()]).unwrap(),
                Launch::SetPassword
            );
            assert!(parse(&["--server".into(), "--login-startup".into()]).is_err());
        }

        for bad in [
            &["--set-password"][..],
            &["--set-password", "--server"][..],
            &["--server", "--server"][..],
            &["--server", "--set-password", "--set-password"][..],
            &["--server", "--set-password", "--server"][..],
            &["--server", "--server", "--set-password"][..],
            &["--login-startup", "--login-startup"][..],
            &["--set-password", "--set-password"][..],
            &["--server", "--login-startup"][..],
            &["--login-startup", "--server"][..],
            &["--login-startup", "--server", "--set-password"][..],
            &["serve"][..],
            &["migrate"][..],
            &["--login-startup", "serve"][..],
            &["--server", "serve"][..],
            &["--server", "--set-password", "serve"][..],
            &["--server=1"][..],
            &["--login-startup=true"][..],
            &[""][..],
        ] {
            let args = os_args(bad);
            assert!(parse_on(&args, true).is_err(), "Linux rejects {bad:?}");
            assert!(parse_on(&args, false).is_err(), "unsupported OS rejects {bad:?}");
            assert!(parse(&args).is_err(), "host rejects {bad:?}");
        }

        #[cfg(any(unix, windows))]
        {
            let bad = non_utf8_arg();
            assert!(parse(std::slice::from_ref(&bad)).is_err());
            assert!(parse(&[OsString::from("--server"), bad.clone()]).is_err());
            assert!(parse(&[OsString::from("--login-startup"), bad]).is_err());
        }
    }

    #[test]
    fn server_origin_is_exact() {
        let cfg = ServerConfig::parse("https://CV.example.com:443/", None, None).unwrap();
        assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
        assert_eq!(cfg.credentials, Backend::Os);
        assert_eq!(cfg.origin.as_str(), "https://cv.example.com/");
        assert!(cfg.remote_browser.is_none());

        for good in [
            "https://cv.example.com",
            "https://cv.example.com/",
            "https://cv.example.com:443",
        ] {
            let cfg = ServerConfig::parse(good, None, None).unwrap();
            assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
            assert_eq!(cfg.origin.as_str(), "https://cv.example.com/");
        }

        for bad in [
            "http://cv.example.com",
            "https://cv.example.com/a/..",
            "https://a@b.example",
            "https://cv.example.com:8443",
            "https://*.example.com",
            "https://127.0.0.1",
            "https://cv.example.com?x",
            "https://cv.example.com#x",
            "https://cv.example.com\\x",
            "",
            "cv.example.com",
            "ftp://cv.example.com",
            "//cv.example.com",
            "https://",
            "https:///cv.example.com",
            "https://cv.example.com//",
            "https://cv.example.com/.",
            "https://cv.example.com:443/a",
            "https://cv.example.com:443//",
            "https://cv.example.com:443?",
            "https://cv.example.com:443#",
            "https://cv.example.com:0443",
            "https://cv.example.com:",
            "https://cv.example.com:0",
            "https://user:pass@cv.example.com",
            "https://cv.example.com/%2e",
            "https://cv.example.com%2e",
            "https://cv.example.com\n",
            "https://cv.example.com ",
            " https://cv.example.com",
            "https://cv..example.com",
            "https://.cv.example.com",
            "https://cv.example.com.",
            "https://-cv.example.com",
            "https://cv-.example.com",
            "https://cv_example.com",
            "https://localhost",
            "https://0.0.0.0",
            "https://[::1]",
            "https://éxample.com",
        ] {
            assert!(
                ServerConfig::parse(bad, None, None).is_err(),
                "origin must be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn server_remote_browser_and_credentials() {
        let cfg = ServerConfig::parse(
            "https://cv.example.com",
            Some("https://Browser.Example.com:443/"),
            Some("file"),
        )
        .unwrap();
        assert_eq!(cfg.origin.origin().ascii_serialization(), "https://cv.example.com");
        assert_eq!(
            cfg.remote_browser.as_ref().unwrap().origin().ascii_serialization(),
            "https://browser.example.com"
        );
        assert_eq!(cfg.credentials, Backend::File);

        assert_eq!(
            ServerConfig::parse("https://cv.example.com", None, Some("os"))
                .unwrap()
                .credentials,
            Backend::Os
        );
        assert_eq!(
            ServerConfig::parse("https://cv.example.com", None, Some("file"))
                .unwrap()
                .credentials,
            Backend::File
        );
        for bad in ["", "OS", "File", "session", " keyring", "os "] {
            assert!(
                ServerConfig::parse("https://cv.example.com", None, Some(bad)).is_err(),
                "credentials value must be rejected: {bad:?}"
            );
        }

        for same in [
            "https://cv.example.com",
            "https://CV.EXAMPLE.COM/",
            "https://cv.example.com:443/",
        ] {
            assert!(
                ServerConfig::parse("https://cv.example.com", Some(same), None).is_err(),
                "remote browser must be a distinct DNS origin: {same}"
            );
        }
        for bad_browser in [
            "http://browser.example.com",
            "https://browser.example.com/path",
            "https://127.0.0.1",
            "https://*.example.com",
            "https://browser.example.com:8443",
        ] {
            assert!(
                ServerConfig::parse("https://cv.example.com", Some(bad_browser), None).is_err(),
                "remote browser origin must be rejected: {bad_browser}"
            );
        }
        let sub = ServerConfig::parse("https://cv.example.com", Some("https://browser.cv.example.com"), None).unwrap();
        assert_eq!(
            sub.remote_browser.unwrap().origin().ascii_serialization(),
            "https://browser.cv.example.com"
        );
    }
}
