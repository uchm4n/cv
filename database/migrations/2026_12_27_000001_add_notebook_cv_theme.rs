use std::collections::BTreeMap;

use laravel::db::{self, Json, Transaction, values};

pub async fn migrate(_tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let tokens: BTreeMap<String, String> = [
        ("accent", "#1f4e8c"),
        ("accent-deep", "#163a6d"),
        ("accent-soft", "#f3f8ff"),
        ("accent-line", "#dce9f8"),
        ("accent-rail", "#8fb2d9"),
        ("charcoal", "#1c2b3f"),
        ("charcoal-2", "#253850"),
        ("ink", "#17243a"),
        ("muted", "#58708f"),
        ("paper", "#ffffff"),
        ("screen", "#e8eef5"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    let now = laravel::now().timestamp();

    db::table("cv_themes")
        .insert(values! {
            key: "notebook",
            name: "Notebook",
            description: "Blue-ink hand-lettering with doodle accents.",
            tokens: Json(tokens),
            active: false,
            created_at: now,
            updated_at: now,
        })
        .await?;

    Ok(())
}
