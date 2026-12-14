use std::net::Ipv4Addr;

use url::{Host, Url};

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum UrlError {
    #[error("invalid URL: {0}")]
    Invalid(String),
    #[error("only http and https URLs are supported")]
    UnsupportedScheme,
}

pub fn normalize_url(raw: &str) -> Result<String, UrlError> {
    let mut url = Url::parse(raw.trim()).map_err(|error| UrlError::Invalid(error.to_string()))?;

    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(UrlError::UnsupportedScheme),
    }

    url.set_scheme("https").map_err(|_| UrlError::UnsupportedScheme)?;

    if let Some(Host::Domain(domain)) = url.host() {
        let domain = domain.trim_end_matches('.').to_ascii_lowercase();
        url.set_host(Some(&domain))
            .map_err(|_| UrlError::Invalid("invalid host".into()))?;
    }

    url.set_fragment(None);

    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| !is_tracking_param(name))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    pairs.sort();

    url.set_query(None);
    if !pairs.is_empty() {
        let mut query = url.query_pairs_mut();
        for (name, value) in pairs {
            query.append_pair(&name, &value);
        }
    }

    if url.path().len() > 1 && url.path().ends_with('/') {
        url.path_segments_mut()
            .map_err(|_| UrlError::Invalid("cannot modify URL path".into()))?
            .pop_if_empty();
    }

    Ok(url.to_string())
}

pub fn is_public_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain != "localhost" && !domain.ends_with(".localhost") && !domain.ends_with(".local")
        }
        Some(Host::Ipv4(address)) => is_public_ipv4(address),
        Some(Host::Ipv6(address)) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }

            !(address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local())
        }
        None => false,
    }
}

fn is_public_ipv4(address: Ipv4Addr) -> bool {
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_unspecified()
        || address.is_broadcast()
        || address.is_documentation())
}

fn is_tracking_param(name: &str) -> bool {
    let name = name.to_ascii_lowercase();

    name.starts_with("utm_")
        || matches!(
            name.as_str(),
            "fbclid"
                | "gclid"
                | "mc_cid"
                | "mc_eid"
                | "igshid"
                | "_hsenc"
                | "_hsmi"
                | "trk"
                | "trackingid"
                | "gh_src"
                | "lever-origin"
                | "lever-source"
                | "rltr"
        )
}
