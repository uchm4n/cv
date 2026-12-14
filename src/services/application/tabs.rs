use ::url::Url;

use crate::services::browser::public_http_url;

const MAX_OPENER_DEPTH: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct TabInfo {
    pub target_id: String,
    pub opener_id: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TabResolution {
    Saved,
    Continuation(String),
    Ambiguous,
    Missing,
}

/// Picks the page a resume continues: the saved target, else a page opened by it (even when the
/// saved tab itself is gone), else — with no saved id — a page on the last URL. Never the posting
/// or an unrelated tab.
pub fn resolve(saved: Option<&str>, last_url: Option<&str>, posting_url: &str, tabs: &[TabInfo]) -> TabResolution {
    if let Some(saved) = saved
        && tabs.iter().any(|tab| tab.target_id == saved)
    {
        return TabResolution::Saved;
    }

    let candidates: Vec<&TabInfo> = tabs
        .iter()
        .filter(|tab| public_url(tab.url.as_deref()))
        .filter(|tab| !tab.url.as_deref().is_some_and(|url| same_page_url(url, posting_url)))
        .filter(|tab| match saved {
            Some(owner) => opener_chain_reaches(tab, owner, tabs),
            None => same_page(tab.url.as_deref(), last_url),
        })
        .collect();

    match candidates.as_slice() {
        [] => TabResolution::Missing,
        [tab] => TabResolution::Continuation(tab.target_id.clone()),
        _ => TabResolution::Ambiguous,
    }
}

/// New pages whose opener chain (depth <= 5) reaches `owner`.
pub fn owned_new_targets(before: &[TabInfo], after: &[TabInfo], owner: &str) -> Vec<String> {
    after
        .iter()
        .filter(|tab| !before.iter().any(|known| known.target_id == tab.target_id))
        .filter(|tab| opener_chain_reaches(tab, owner, after))
        .map(|tab| tab.target_id.clone())
        .collect()
}

/// Same scheme, host, port, and path; query, fragment, and trailing slashes are ignored.
pub fn same_page_url(left: &str, right: &str) -> bool {
    let (Ok(left), Ok(right)) = (Url::parse(left), Url::parse(right)) else {
        return false;
    };

    same_origin(&left, &right) && normalize_path(left.path()) == normalize_path(right.path())
}

fn opener_chain_reaches(tab: &TabInfo, owner: &str, tabs: &[TabInfo]) -> bool {
    let mut opener = tab.opener_id.as_deref();

    for _ in 0..MAX_OPENER_DEPTH {
        let Some(id) = opener else {
            return false;
        };

        if id == owner {
            return true;
        }

        opener = tabs
            .iter()
            .find(|tab| tab.target_id == id)
            .and_then(|tab| tab.opener_id.as_deref());
    }

    false
}

fn public_url(url: Option<&str>) -> bool {
    url.and_then(|value| Url::parse(value).ok())
        .is_some_and(|url| public_http_url(&url))
}

fn same_page(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };

    let (Ok(left), Ok(right)) = (Url::parse(left), Url::parse(right)) else {
        return false;
    };

    same_origin(&left, &right) && path_matches(left.path(), right.path())
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

fn path_matches(left: &str, right: &str) -> bool {
    let (left, right) = (normalize_path(left), normalize_path(right));

    left == right
        || left.strip_prefix(right).is_some_and(|rest| rest.starts_with('/'))
        || right.strip_prefix(left).is_some_and(|rest| rest.starts_with('/'))
}

fn normalize_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');

    // Keep the site root distinct so it is not a prefix of every path.
    if trimmed.is_empty() { "/" } else { trimmed }
}
