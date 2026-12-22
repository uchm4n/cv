use laravel::db::{self, values};

use crate::actions::knowledge_catalog::invalid;
use crate::services::knowledge::EXTRACTION_CONTRACT;
use crate::support::knowledge::{RETENTION_SECONDS, cleanup_snapshot_hash, review_identities};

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
        remove_overdue_markers(cutoff).await?;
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

/// Delete early-clear references once their scan's original retention deadline
/// has elapsed, so a cleared scan stops suppressing suggestions exactly when
/// its own 72 hours would have run out anyway.
async fn remove_overdue_markers(cutoff: i64) -> laravel::Result<()> {
    db::query!(
        "DELETE FROM knowledge_cleared_scans
         WHERE EXISTS (
             SELECT 1 FROM scans s
             WHERE s.id = knowledge_cleared_scans.scan_id
               AND unixepoch(s.created_at, 'auto') <= {cutoff}
         )"
    )
    .delete()
    .await?;
    Ok(())
}

/// Clear every current review item across both lists in one transaction,
/// guarded by the page's change detector. On a matching snapshot it records
/// one reference per contributing scan (so local replay cannot recreate the
/// cleared items before their original deadline) and removes the captured
/// identities. A changed or empty set rolls the whole operation back.
pub async fn clear_all(snapshot: &str) -> laravel::Result<()> {
    if !crate::services::knowledge::enabled()? {
        return Ok(());
    }
    db::transaction_with_attempts(3, async move |_| {
        let now = laravel::now().timestamp().as_second();

        // Capture the current identities and recompute the change detector
        // before mutating anything: pagination, search and the clock stay out.
        let identities = review_identities(now).await?;
        if identities.is_empty() {
            return Err(invalid("snapshot", "Suggestions changed. Refresh and confirm again."));
        }
        let current = cleanup_snapshot_hash(identities.iter().map(|row| {
            (
                row.status.clone(),
                row.topic_id,
                row.pipeline_id,
                row.extraction_id,
                row.scan_id,
                row.scan_created_at + RETENTION_SECONDS,
            )
        }));
        if current != snapshot {
            return Err(invalid("snapshot", "Suggestions changed. Refresh and confirm again."));
        }

        let pending_ids: Vec<i64> = identities
            .iter()
            .filter(|row| row.status == "pending")
            .map(|row| row.topic_id)
            .collect();
        let accepted_keys: Vec<(i64, i64, i64)> = identities
            .iter()
            .filter(|row| row.status == "accepted")
            .map(|row| (row.topic_id, row.pipeline_id, row.extraction_id))
            .collect();

        // One reference per contributing scan, before removal, so the markers
        // immediately exclude these scans from the review queue.
        let mut scan_ids: Vec<i64> = identities.iter().map(|row| row.scan_id).collect();
        scan_ids.sort_unstable();
        scan_ids.dedup();
        for id in scan_ids {
            db::table("knowledge_cleared_scans")
                .insert_or_ignore(values! { scan_id: id })
                .await?;
        }

        // Delete by the captured keys: the new markers already hide these
        // scans from active_review_links. Status, decision and ownership are
        // rechecked on write.
        clear_accepted_reviews(&accepted_keys).await?;
        let removed = clear_pending_subjects(&pending_ids).await?;
        if removed > 0 {
            crate::actions::knowledge_catalog::advance_revision(None).await?;
        }
        Ok(())
    })
    .await
}

/// Delete captured undecided review links on accepted subjects, rechecking
/// that each is still an unresolved `review` link before removing it.
async fn clear_accepted_reviews(keys: &[(i64, i64, i64)]) -> laravel::Result<()> {
    for &(topic_id, pipeline_id, extraction_id) in keys {
        db::query!(
            "DELETE FROM knowledge_topic_pipeline
             WHERE topic_id = {topic_id}
               AND pipeline_id = {pipeline_id}
               AND extraction_id = {extraction_id}
               AND intent = 'review'
               AND decision IS NULL
               AND matched = 1
               AND EXISTS (
                   SELECT 1 FROM knowledge_topics t
                   WHERE t.id = knowledge_topic_pipeline.topic_id
                     AND t.status = 'accepted'
                     AND t.archived_at IS NULL
               )"
        )
        .delete()
        .await?;
    }
    Ok(())
}

/// Delete captured pending subjects and their cascading links and aliases.
/// Protected dependents (chapters, resources, relations, manual decisions)
/// keep a subject in place; a surviving captured subject aborts the clear.
async fn clear_pending_subjects(ids: &[i64]) -> laravel::Result<u64> {
    let mut removed = 0u64;
    for &topic_id in ids {
        removed += db::query!(
            "DELETE FROM knowledge_topics
             WHERE id = {topic_id}
               AND status = 'pending'
               AND archived_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM knowledge_chapters c WHERE c.topic_id = knowledge_topics.id)
               AND NOT EXISTS (SELECT 1 FROM knowledge_resources r WHERE r.topic_id = knowledge_topics.id)
               AND NOT EXISTS (
                   SELECT 1 FROM knowledge_topic_relations tr
                   WHERE tr.parent_id = knowledge_topics.id OR tr.child_id = knowledge_topics.id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM knowledge_topic_pipeline d
                   WHERE d.topic_id = knowledge_topics.id AND d.decision IS NOT NULL
               )"
        )
        .delete()
        .await?;

        let still_pending: Option<i64> =
            db::query!("SELECT 1 FROM knowledge_topics WHERE id = {topic_id} AND status = 'pending'")
                .scalar()
                .await?;
        if still_pending.is_some() {
            return Err(invalid("snapshot", "Suggestions changed. Refresh and confirm again."));
        }
    }
    Ok(removed)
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
