use std::collections::BTreeMap;

use laravel::db::{self, Driver, Json, Transaction, values};

type Palette = [(&'static str, &'static str); 11];
type ThemeSeed = (&'static str, &'static str, &'static str, Palette, bool);

const THEMES: [ThemeSeed; 3] = [
    (
        "classic",
        "Classic",
        "Brick red on warm cream. The original single-column CV.",
        [
            ("accent", "#b85045"),
            ("accent-deep", "#8f362e"),
            ("accent-soft", "#fffcfb"),
            ("accent-line", "#fffbfa"),
            ("accent-rail", "#c98f88"),
            ("charcoal", "#26262a"),
            ("charcoal-2", "#333338"),
            ("ink", "#1f1f22"),
            ("muted", "#6b6b70"),
            ("paper", "#ffffff"),
            ("screen", "#ededed"),
        ],
        true,
    ),
    (
        "column",
        "Column",
        "Ink-blue two-column layout with a right-hand skills rail.",
        [
            ("accent", "#345d7d"),
            ("accent-deep", "#26445c"),
            ("accent-soft", "#f5f8fb"),
            ("accent-line", "#e8eef4"),
            ("accent-rail", "#a9bccf"),
            ("charcoal", "#1f2933"),
            ("charcoal-2", "#2b3642"),
            ("ink", "#1c2430"),
            ("muted", "#5f6b78"),
            ("paper", "#ffffff"),
            ("screen", "#e9edf1"),
        ],
        false,
    ),
    (
        "editorial",
        "Editorial",
        "Forest-green serif layout with dates in the margin.",
        [
            ("accent", "#386150"),
            ("accent-deep", "#27463a"),
            ("accent-soft", "#faf9f5"),
            ("accent-line", "#ecebe4"),
            ("accent-rail", "#b3c7bc"),
            ("charcoal", "#242824"),
            ("charcoal-2", "#30352f"),
            ("ink", "#20241f"),
            ("muted", "#646b62"),
            ("paper", "#ffffff"),
            ("screen", "#ecebe5"),
        ],
        false,
    ),
];

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("cv_themes", |table| {
            table.id();
            table.string("key").unique();
            table.string("name");
            table.text("description");
            table.json("tokens");
            table.boolean("active").default(false);
            table.timestamps();
        })
        .await?;

    let now = laravel::now().timestamp();
    for (key, name, description, palette, active) in THEMES {
        db::table("cv_themes")
            .insert(values! {
                key: key,
                name: name,
                description: description,
                tokens: Json(tokens(palette)),
                active: active,
                created_at: now,
                updated_at: now,
            })
            .await?;
    }

    match tx.driver() {
        Driver::Postgres | Driver::Sqlite => {
            tx.query("CREATE UNIQUE INDEX cv_themes_one_active ON cv_themes(active) WHERE active")
                .statement()
                .await?;
        }
        _ => {
            return Err(laravel::Error::new(
                500,
                std::io::Error::other("The one-active-theme index requires SQLite or PostgreSQL."),
            ));
        }
    }
    Ok(())
}

fn tokens(palette: [(&str, &str); 11]) -> BTreeMap<String, String> {
    palette
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}
