use std::collections::BTreeMap;

use serde::Serialize;

use crate::models::CvTheme;

#[derive(Clone, Debug, Serialize)]
pub struct ActiveTheme {
    pub key: String,
    pub tokens: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ThemeOption {
    pub key: String,
    pub name: String,
    pub description: String,
    pub tokens: BTreeMap<String, String>,
}

pub async fn active() -> laravel::Result<ActiveTheme> {
    Ok(match CvTheme::current().await? {
        Some(theme) => ActiveTheme {
            key: theme.key,
            tokens: theme.tokens.0,
        },
        None => ActiveTheme {
            key: "classic".into(),
            tokens: BTreeMap::new(),
        },
    })
}

pub async fn options() -> laravel::Result<Vec<ThemeOption>> {
    Ok(CvTheme::query()
        .order_by(CvTheme::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|theme| ThemeOption {
            key: theme.key,
            name: theme.name,
            description: theme.description,
            tokens: theme.tokens.0,
        })
        .collect())
}

pub fn palette_css(tokens: &BTreeMap<String, String>) -> String {
    let declarations: Vec<String> = tokens
        .iter()
        .filter(|(name, _)| valid_token_name(name))
        .map(|(name, value)| format!("--{name}: {value};"))
        .collect();

    if declarations.is_empty() {
        String::new()
    } else {
        format!(":root {{ {} }}", declarations.join(" "))
    }
}

fn valid_token_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
