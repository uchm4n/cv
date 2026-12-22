use laravel::db;

use crate::services::knowledge::EXTRACTION_CONTRACT;
use crate::support::knowledge::RETENTION_SECONDS;

/// Remove expired Vault suggestion data: overdue undecided reviews on accepted
/// subjects, aged-out pending evidence, and orphaned pending subjects whose own
/// retention window has elapsed. SQLite-only; a failed attempt rolls back
/// completely and the next scheduled sweep retries.
pub async fn prune_expired() -> laravel::Result<()> {
    if !crate::services::knowledge::enabled()? {
        return Ok(());
    }
    db::transaction_with_attempts(3, async move |_| {
        let cutoff = laravel::now().timestamp().as_second() - RETENTION_SECONDS;

        remove_overdue_reviews(cutoff).await?;
        let doomed = doomed_pending_subjects(cutoff).await?;
        remove_expired_pending_links(cutoff).await?;

        let removed = db::table("knowledge_topics")
            .filter(db::col("id").is_in(&doomed))
            .delete()
            .await?;
        if removed > 0 {
            crate::actions::knowledge_catalog::advance_revision(None).await?;
        }
        Ok(())
    })
    .await
}

/// Delete overdue undecided review links on accepted subjects: each unresolved
/// match ages out at its own scan's deadline.
async fn remove_overdue_reviews(cutoff: i64) -> laravel::Result<()> {
    let contract = EXTRACTION_CONTRACT;
    db::query!(
        "DELETE FROM knowledge_topic_pipeline
         WHERE intent = 'review'
           AND decision IS NULL
           AND matched = 1
           AND EXISTS (
               SELECT 1
               FROM knowledge_topics t
               JOIN knowledge_extractions e ON e.id = knowledge_topic_pipeline.extraction_id
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = knowledge_topic_pipeline.pipeline_id
               WHERE t.id = knowledge_topic_pipeline.topic_id
                 AND t.status = 'accepted'
                 AND t.archived_at IS NULL
                 AND e.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
                 AND unixepoch(s.created_at, 'auto') <= {cutoff}
           )"
    )
    .delete()
    .await?;
    Ok(())
}

/// Select pending subjects to remove. A pending subject goes only when nothing
/// still keeps it alive: zero live qualifying sources and either an expired
/// source or an orphan past its own creation-time fallback. Protected
/// dependents (chapters, resources, relationships, manual decisions) and
/// archived rows are never cascaded through.
async fn doomed_pending_subjects(cutoff: i64) -> laravel::Result<Vec<i64>> {
    let contract = EXTRACTION_CONTRACT;
    let rows = db::query!(
        "SELECT t.id
         FROM knowledge_topics t
         WHERE t.status = 'pending'
           AND t.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM knowledge_chapters c WHERE c.topic_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM knowledge_resources r WHERE r.topic_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM knowledge_topic_relations tr WHERE tr.parent_id = t.id OR tr.child_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM knowledge_topic_pipeline d WHERE d.topic_id = t.id AND d.decision IS NOT NULL)
           AND NOT EXISTS (
               SELECT 1
               FROM knowledge_topic_pipeline l
               JOIN knowledge_extractions e ON e.id = l.extraction_id
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = l.pipeline_id
               WHERE l.topic_id = t.id
                 AND l.matched = 1
                 AND l.decision IS NULL
                 AND l.intent NOT IN ('excluded', 'mention')
                 AND e.pipeline_id = l.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = l.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
                 AND unixepoch(s.created_at, 'auto') > {cutoff}
           )
           AND (
               EXISTS (
                   SELECT 1
                   FROM knowledge_topic_pipeline l
                   JOIN knowledge_extractions e ON e.id = l.extraction_id
                   JOIN scans s ON s.id = e.scan_id
                   JOIN pipelines p ON p.id = l.pipeline_id
                   WHERE l.topic_id = t.id
                     AND l.matched = 1
                     AND l.decision IS NULL
                     AND l.intent NOT IN ('excluded', 'mention')
                     AND e.pipeline_id = l.pipeline_id
                     AND e.scan_id = s.id
                     AND s.pipeline_id = l.pipeline_id
                     AND e.contract = {contract}
                     AND p.status = 'evaluated'
                     AND unixepoch(s.created_at, 'auto') <= {cutoff}
               )
               OR (
                   NOT EXISTS (
                       SELECT 1
                       FROM knowledge_topic_pipeline l
                       JOIN knowledge_extractions e ON e.id = l.extraction_id
                       JOIN scans s ON s.id = e.scan_id
                       JOIN pipelines p ON p.id = l.pipeline_id
                       WHERE l.topic_id = t.id
                         AND l.matched = 1
                         AND l.decision IS NULL
                         AND l.intent NOT IN ('excluded', 'mention')
                         AND e.pipeline_id = l.pipeline_id
                         AND e.scan_id = s.id
                         AND s.pipeline_id = l.pipeline_id
                         AND e.contract = {contract}
                         AND p.status = 'evaluated'
                   )
                   AND unixepoch(t.created_at, 'auto') <= {cutoff}
               )
           )"
    )
    .select()
    .await?;
    rows.into_iter().map(|row| row.try_get("id")).collect()
}

/// Age out expired pending evidence on surviving subjects: each pending link
/// leaves the card when its own scan reaches the retention boundary, while a
/// later scan keeps the subject alive.
async fn remove_expired_pending_links(cutoff: i64) -> laravel::Result<()> {
    let contract = EXTRACTION_CONTRACT;
    db::query!(
        "DELETE FROM knowledge_topic_pipeline
         WHERE decision IS NULL
           AND matched = 1
           AND intent NOT IN ('excluded', 'mention')
           AND EXISTS (
               SELECT 1
               FROM knowledge_topics t
               JOIN knowledge_extractions e ON e.id = knowledge_topic_pipeline.extraction_id
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = knowledge_topic_pipeline.pipeline_id
               WHERE t.id = knowledge_topic_pipeline.topic_id
                 AND t.status = 'pending'
                 AND t.archived_at IS NULL
                 AND e.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
                 AND unixepoch(s.created_at, 'auto') <= {cutoff}
           )"
    )
    .delete()
    .await?;
    Ok(())
}

/// Whether a pending subject has expired for review purposes: it has no live
/// qualifying source and is not a still-recent orphan. Used to reject stale
/// accept/merge/dismiss decisions inside the review transaction.
pub(crate) async fn pending_subject_expired(topic_id: i64, cutoff: i64) -> laravel::Result<bool> {
    let contract = EXTRACTION_CONTRACT;
    let value: Option<i64> = db::query!(
        "SELECT CASE
           WHEN EXISTS (
               SELECT 1
               FROM knowledge_topic_pipeline l
               JOIN knowledge_extractions e ON e.id = l.extraction_id
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = l.pipeline_id
               WHERE l.topic_id = t.id
                 AND l.matched = 1
                 AND l.decision IS NULL
                 AND l.intent NOT IN ('excluded', 'mention')
                 AND e.pipeline_id = l.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = l.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
                 AND unixepoch(s.created_at, 'auto') > {cutoff}
           ) THEN 0
           WHEN NOT EXISTS (
               SELECT 1
               FROM knowledge_topic_pipeline l
               JOIN knowledge_extractions e ON e.id = l.extraction_id
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = l.pipeline_id
               WHERE l.topic_id = t.id
                 AND l.matched = 1
                 AND l.decision IS NULL
                 AND l.intent NOT IN ('excluded', 'mention')
                 AND e.pipeline_id = l.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = l.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
           ) AND unixepoch(t.created_at, 'auto') > {cutoff} THEN 0
           ELSE 1
         END
         FROM knowledge_topics t
         WHERE t.id = {topic_id}"
    )
    .scalar()
    .await?;
    Ok(value != Some(0))
}

/// Delete a pending subject's expired evidence links before it is accepted or
/// merged, so only recent evidence carries into the accepted subject.
pub(crate) async fn prune_pending_links(topic_id: i64, cutoff: i64) -> laravel::Result<()> {
    let contract = EXTRACTION_CONTRACT;
    db::query!(
        "DELETE FROM knowledge_topic_pipeline
         WHERE topic_id = {topic_id}
           AND decision IS NULL
           AND matched = 1
           AND intent NOT IN ('excluded', 'mention')
           AND EXISTS (
               SELECT 1
               FROM knowledge_extractions e
               JOIN scans s ON s.id = e.scan_id
               JOIN pipelines p ON p.id = e.pipeline_id
               WHERE e.id = knowledge_topic_pipeline.extraction_id
                 AND e.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.scan_id = s.id
                 AND s.pipeline_id = knowledge_topic_pipeline.pipeline_id
                 AND e.contract = {contract}
                 AND p.status = 'evaluated'
                 AND unixepoch(s.created_at, 'auto') <= {cutoff}
           )"
    )
    .delete()
    .await?;
    Ok(())
}
