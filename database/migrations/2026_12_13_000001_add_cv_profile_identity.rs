use std::collections::HashMap;

use laravel::db::{self, Driver, Transaction, col, values};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sqlite = tx.driver() == Driver::Sqlite;
    if sqlite {
        // The builder rebuilds SQLite tables for foreign keys, cascading deletes into scan history.
        db::query!("ALTER TABLE cvs ADD COLUMN base_cv_id INTEGER NULL REFERENCES cvs(id) ON DELETE RESTRICT")
            .statement()
            .await?;
    }
    tx.schema()
        .alter("cvs", |table| {
            table.string("profile_name").default("");
            if !sqlite {
                table
                    .foreign_id("base_cv_id")
                    .nullable()
                    .references("cvs")
                    .restrict_on_delete();
            }
            table.index(["base_cv_id"]);
        })
        .await?;

    let rows = db::table("cvs")
        .left_join("scans", col("scans.pipeline_id").eq(col("cvs.pipeline_id")))
        .select(["cvs.id", "cvs.cv_type", "cvs.pipeline_id", "scans.cv_id"])
        .get::<(u64, String, Option<i64>, Option<u64>)>()
        .await?;
    let mut bases = HashMap::<&str, Vec<u64>>::new();
    for (id, kind, pipeline, _) in &rows {
        if pipeline.is_none() {
            bases.entry(kind).or_default().push(*id);
        }
    }
    for (id, kind, pipeline, scanned) in &rows {
        let label = match kind.as_str() {
            "full_stack_developer" => "Full Stack Developer",
            "ai_developer" => "AI Developer",
            _ => return Err(invalid(*id)),
        };
        let candidates = bases.get(kind.as_str()).ok_or_else(|| invalid(*id))?;
        let parent = match (pipeline, candidates.as_slice()) {
            (None, _) => None,
            (Some(_), [only]) => Some(*only),
            (Some(_), _) if scanned.is_some_and(|id| candidates.contains(&id)) => *scanned,
            _ => return Err(invalid(*id)),
        };
        db::table("cvs")
            .filter(col("id").eq(*id))
            .update(values! { profile_name: label, base_cv_id: parent })
            .await?;
    }
    Ok(())
}

fn invalid(id: u64) -> laravel::Error {
    laravel::Error::new(
        500,
        std::io::Error::other(format!("Cannot resolve profile for CV {id}")),
    )
}
