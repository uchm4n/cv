use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("scans", |table| {
            table.id();
            table.foreign_id("pipeline_id").constrained().cascade_on_delete();
            table.unique(["pipeline_id"]);
            table.foreign_id("cv_id").constrained().cascade_on_delete();
            table.double("score");
            table.string("decision");
            table.string("archetype");
            table.string("confidence");
            table.text("summary");
            table.json("evaluation");
            table.string("model");
            table.timestamp("evaluated_at");
            table.timestamps();
        })
        .await
}
