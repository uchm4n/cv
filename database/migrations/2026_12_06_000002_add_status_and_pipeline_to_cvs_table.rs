use laravel::db::{self, Transaction, col, values};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("cvs", |table| {
            table.small_integer("status").default(0);
            table.foreign_id("pipeline_id").nullable().references("pipelines").cascade_on_delete();
            table.unique(["pipeline_id"]);
        })
        .await?;

    let cv_type = laravel::config().section::<crate::config::services::Cv>().cv_type;
    db::table("cvs")
        .filter(col("cv_type").eq(cv_type.slug()))
        .update(values! { status: 1i16 })
        .await?;

    Ok(())
}
