use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("apply_runs", |table| {
            table.id();
            table.foreign_id("user_id").constrained().cascade_on_delete();
            table.foreign_id("pipeline_id").constrained().cascade_on_delete();
            table.uuid("workflow_run_id").nullable();
            table.string("status").default("queued").index();
            table.integer("phase").default(1);
            table.text("current_url").nullable();
            table.string("target_id").nullable();
            table.boolean("application_started").default(false);
            table.text("message").nullable();
            table.text("error").nullable();
            table.json("steps");
            table.timestamp("finished_at").nullable();
            table.timestamps();

            table.index(["user_id", "status"]);
            table.index(["pipeline_id", "id"]);
            table.index("workflow_run_id");
        })
        .await
}
