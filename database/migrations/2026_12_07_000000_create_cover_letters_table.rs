use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("cover_letters", |table| {
            table.id();
            table.foreign_id("pipeline_id").constrained().cascade_on_delete();
            table.foreign_id("cv_id").constrained().cascade_on_delete();
            table.string("full_name");
            table.string("role");
            table.string("location");
            table.string("linkedin_url");
            table.string("github_url");
            table.json("content");
            table.timestamps();
            table.unique(["pipeline_id"]);
        })
        .await
}
