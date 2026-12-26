use std::collections::BTreeMap;

use laravel::db::{self, values};
use laravel::model::model;
use laravel::time::Timestamp;

#[model]
pub struct CvTheme {
    pub id: u64,
    pub key: String,
    pub name: String,
    pub description: String,
    pub tokens: db::Json<BTreeMap<String, String>>,
    pub active: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl CvTheme {
    pub async fn current() -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::active.eq(true)).first().await
    }

    pub async fn set_active(key: &str) -> laravel::Result<Option<Self>> {
        let Some(theme) = Self::query().filter(Self::key.eq(key)).first().await? else {
            return Ok(None);
        };
        let id = theme.id;

        db::transaction(async move |_| {
            db::table("cv_themes").update(values! { active: false }).await?;
            db::table("cv_themes")
                .filter(db::col("id").eq(id))
                .update(values! { active: true })
                .await?;
            Ok(())
        })
        .await?;

        Ok(Some(Self::find_or_fail(id).await?))
    }
}
