use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("cvs", |table| {
            table.id();
            table.string("cv_type");
            table.string("full_name");
            table.string("role");
            table.string("location");
            table.string("linkedin_url");
            table.string("github_url");
            table.text("summary");
            table.json("work_history");
            table.json("skills");
            table.json("projects");
            table.json("education");
            table.json("certificates");
            table.timestamps();
        })
        .await
}
