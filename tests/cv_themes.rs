#![cfg(not(feature = "standalone"))]

use std::collections::BTreeMap;

use app::models::CvTheme;
use app::support::cv_themes;
use laravel::db::{self, values};
use laravel::testing::prelude::*;

#[laravel::test]
async fn seeded_themes_start_with_classic_active(_app: Application) -> laravel::Result<()> {
    let themes = CvTheme::query().order_by(CvTheme::id.asc()).get().await?;
    let keys: Vec<_> = themes.iter().map(|theme| theme.key.as_str()).collect();
    assert_eq!(keys, ["classic", "column", "editorial"]);
    assert_eq!(themes.iter().filter(|theme| theme.active).count(), 1);
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "classic");
    assert_eq!(themes[0].tokens.0["accent"], "#b85045");
    assert_eq!(themes[1].tokens.0["accent"], "#345d7d");
    assert_eq!(themes[2].tokens.0["accent"], "#386150");
    Ok(())
}

#[laravel::test]
async fn setting_active_theme_moves_the_single_flag(_app: Application) -> laravel::Result<()> {
    let switched = CvTheme::set_active("column").await?.expect("column theme");
    assert_eq!(switched.key, "column");
    assert_eq!(CvTheme::query().filter(CvTheme::active.eq(true)).count().await?, 1);
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "column");

    assert!(CvTheme::set_active("missing").await?.is_none());
    assert_eq!(CvTheme::current().await?.expect("active theme").key, "column");
    Ok(())
}

#[laravel::test]
async fn missing_active_row_falls_back_to_classic(_app: Application) -> laravel::Result<()> {
    db::table("cv_themes").update(values! { active: false }).await?;
    let active = cv_themes::active().await?;
    assert_eq!(active.key, "classic");
    assert!(active.tokens.is_empty());
    assert_eq!(cv_themes::palette_css(&active.tokens), "");

    let options = cv_themes::options().await?;
    assert_eq!(options.len(), 3);
    assert_eq!(options[0].key, "classic");
    assert_eq!(options[0].name, "Classic");
    Ok(())
}

#[laravel::test]
async fn palette_css_emits_custom_properties_and_skips_bad_names(_app: Application) -> laravel::Result<()> {
    let tokens = BTreeMap::from([
        ("accent".to_string(), "#345d7d".to_string()),
        ("bad name".to_string(), "#000".to_string()),
    ]);
    let css = cv_themes::palette_css(&tokens);
    assert!(css.contains("--accent: #345d7d;"));
    assert!(!css.contains("bad name"));
    Ok(())
}
