use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("scan_runs", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.foreign_id("cv_id").constrained().cascade_on_delete();
            table.string("status").default("queued").index();
            table.json("input");
            table.boolean("force").default(false);
            table.integer("max_jobs").default(20);
            table.integer("evaluated").default(0);
            table.integer("skipped").default(0);
            table.integer("failed").default(0);
            table.integer("duplicates").default(0);
            table.text("error").nullable();
            table.timestamp("started_at").nullable();
            table.timestamp("finished_at").nullable();
            table.timestamps();

            table.index(["user_id", "status"]);
        })
        .await
}
