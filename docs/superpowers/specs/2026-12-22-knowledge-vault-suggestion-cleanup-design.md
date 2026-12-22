# Knowledge Vault: suggestion cleanup

2026-12-22 · Product decisions agreed in conversation · [Implementation plan](../plans/2026-12-22-knowledge-vault-suggestion-cleanup.md)

## Purpose

Opening **Suggestions** should tell you which skills and ambiguous job matches deserve attention now. A busy week of scans should leave a useful review list. An ignored skill should have another chance when a new job asks for it.

An administrator can let suggestions expire, clear both lists at once, or keep using **Accept**, **Merge**, **Dismiss** and the individual match decisions. Cleanup removes temporary review data from SQLite. SQLite can reuse the freed space; the database file can stay the same size, and saved jobs and handbook content will continue to grow.

## Global constraints

- Work on `feat/knowledge-vault-suggestion-cleanup` in the existing checkout. No additional worktree, push, version bump or release.
- Use Rust 1.99 (edition 2024), laravel-rust 0.4.0, SQLite, Inertia v3, React, TypeScript and Tailwind v4. No new dependencies. Leave PostgreSQL behavior unchanged.
- Retention is fixed at 72 elapsed hours (259,200 seconds). Run cleanup every five minutes. No settings, grace period, cooldown or scheduled `VACUUM`.
- Keep mutations private to workspace administrators. Preserve standalone owner, session, origin and lock checks.
- Preserve jobs, scans, extractions, CV scores, applications, accepted and archived subjects, handbook content, manual decisions and explicit dismissals.
- Cleanup is local. No fetching, AI calls, rescoring or automatic historical reindexing. Test with disposable data only.

## Approaches and decisions

| Question | Options considered | Decision |
| --- | --- | --- |
| What does ignoring a suggestion mean? | Permanent dismissal blocks useful future demand. A cooldown delays it. | Delete temporary data and allow immediate rediscovery in a new job. Explicit **Dismiss** still reserves the spelling until reclaimed. |
| When does the clock start? | First discovery gives every subject a fixed lifetime. Latest discovery keeps recurring skills visible. | Use the latest qualifying job for a pending subject. Each ambiguous match belongs to one job and has its own clock. |
| What gets cleaned? | Pending subjects alone leave the second list growing. | Include **Pending subjects** and **Matches to review**, across all pages. Apply the same age rule to the existing backlog on the first scheduled run. |
| How does manual cleanup work? | One-click deletion is faster but easy to trigger by mistake. | One global **Clean All** button with counts and explicit confirmation. |

## 1. What expires

The unit of discovery is a saved scan for an evaluated job. Use the scan's original creation time in UTC. `save_scan` updates `evaluated_at` during rescoring, and `write_replacement` rebuilds extractions and links during reindexing. Those operations must never give the same scan a fresh 72 hours. Viewing a page, restarting, changing a category or restoring a backup also leaves the deadline unchanged.

- **Pending subject:** keep one card per pending subject with current, qualifying job evidence. A later qualifying scan adds evidence and moves the deadline to 72 hours after the latest discovery. Count each job once. An incidental mention, title-only hit, exclusion or stale extraction cannot extend the deadline.
- **Matches to review:** each unresolved `review` link for a live, accepted subject expires separately. A second job mentioning the same subject creates its own review opportunity. Expiry makes no classification decision and contributes no employer demand.
- **Boundary:** at `now >= deadline` the item disappears from the list, pagination totals and pending counters, even between cleanup runs. Use the same server clock for the entire response. The next scheduled run removes expired data. After downtime, the first due run catches up using the current time.
- **Old tabs:** treat an expired or cleared item as stale inside the same transaction as any individual accept, merge, dismiss or resolution. Return the existing refresh prompt and make no change. A still-live subject can be reviewed; only its unexpired evidence moves with it. Keep existing idempotent retries of completed decisions.

**Example:** Kafka appears Monday at 09:00 and Wednesday at 14:00. The card expires Saturday at 14:00. Reindexing Friday changes nothing. A new job Sunday can suggest Kafka again. Two unresolved Go matches discovered at those same times expire Thursday at 09:00 and Saturday at 14:00 independently.

**Storage choice:** age out individual pending evidence links as their scans reach 72 hours. In the example, Monday's excerpt leaves the pending card on Thursday while Wednesday's keeps the card alive. This bounds temporary evidence for recurring subjects. Once accepted, ordinary employer evidence has no such limit. Explicit reindexing can recover historical employer evidence for accepted subjects.

## 2. Automatic and manual removal

Use the existing scheduler, independent of scheduled job fetching. Run a short SQLite action inside the scheduler process. No separate worker, new command or standalone command permission is necessary. The first sweep after upgrade removes overdue records without asking the user. Migrations themselves only prepare storage.

Use one transactional removal policy for both operations:

1. Select only eligible pending subjects and undecided review links. Respect current scan ownership, evaluated status, extraction contract, matching state and archive status. Apply the age boundary for the scheduled sweep; manual confirmation covers all current review items.
2. Delete expired pending evidence, then remove a pending subject and its aliases when no qualifying evidence remains. Give an already orphaned pending subject its original creation time as a fallback for automatic cleanup. A hidden or stale link cannot keep an orphan indefinitely. Never cascade through a manual decision, chapter, resource or relationship.
3. On accepted subjects, delete only the applicable unresolved review link. Keep ordinary evidence, title-only matches, archived data and any explicit decision, including inactive decisions. Preserve extraction records and their observations for local reuse.
4. Recheck eligibility inside the write transaction. A concurrent acceptance, merge, dismissal, resolution or fresh discovery must survive. Repeated sweeps are safe. Advance the existing catalog revision once when removing subject identities; a running reindex must follow its existing stale-revision behavior. A failed operation rolls back completely.

**Preventing replay:** the saved job still contains the text and observations that produced a suggestion. Filter old queue candidates before creating pending subjects and when publishing unresolved review links, including local indexing, reindexing and rescoring. Keep normal classification and applicable manual decisions for accepted subjects.

For early **Clean All**, remember only which still-recent scans contributed cleared items. A temporary reference per affected scan prevents that scan from repopulating either list until its original 72 hours elapse. Remove the reference then, or when its scan is deleted. Leave unrelated scans eligible. A new scan for another job can rediscover the same spelling immediately, even with identical cached observations. This implementation choice avoids keeping a permanent history of ignored terms. Preserve these references across restarts and workspace export/restore, respecting remapped scan IDs and legacy imports.

## 3. Suggestions page

```text
Suggestions                                               [ Clean All ]
124 pending items need review.

Pending subjects
Apache Kafka     12 jobs · 8 companies           [ Expires in 6 hours ]
RabbitMQ          3 jobs · 2 companies           [ Expires in 04:32   ]

Matches to review
Go   Languages   Review                          [ Expires in 00:45   ]
Acme · Backend Engineer
```

Place one badge in each card header. Allow wrapping on narrow screens. Show the exact local expiration date and time on hover and keyboard focus, with an accessible text equivalent. Keep contrast in light and dark themes. Do not announce every tick to screen readers.

| Time remaining | Display |
| --- | --- |
| More than 5 minutes | Neutral: `Expires in 2 days`, `Expires in 6 hours`, `Expires in 35 minutes`. Use whole days from 48 hours, whole hours from 1 hour, otherwise minutes rounded up. |
| 5:00 through 1:01 | Amber: `Expires in 05:00`, updating once per second. |
| 1:00 through 0:01 | Red: `Expires in 01:00` through `Expires in 00:01`. |
| Zero | Refresh the affected list and counts automatically. Never show a negative timer. |

Use one page clock and absolute deadlines. Reconcile with the server at expiry and on return to a backgrounded tab. A newer job may have extended the deadline while the page was open. Include deadlines outside the visible pages when deciding when to refresh totals. Preserve scroll, unrelated form input, focus and both independent page numbers where valid. If the last row on a page expires, show the nearest remaining page. No per-second network requests.

### Clean All

Place **Clean All** at the top right, disabled when both lists are empty. Use the existing accessible dialog pattern. Example with workspace-wide counts:

> **Clean all suggestions?**
>
> This will remove 98 pending subjects and 26 unresolved matches across all pages.
>
> Your saved jobs, accepted subjects and handbook chapters will remain untouched. Future scans can rediscover these suggestions.
>
> **Cancel** · **Clean All**

Use correct singular and plural labels. Cancel, Escape and closing the dialog leave data untouched. Disable duplicate submission. On confirmation, validate the current set against what was shown, including a change that preserves both counts. If the set changed, keep the data, explain that suggestions changed and require a fresh confirmation. Never submit automatically after refreshing. On success show the updated lists and counter, normally zero. Keep failures visible and retryable.

## 4. Acceptance

- With a frozen clock, verify both sides of 72 hours, renewal, separate matches, pending excerpt aging, first-run cleanup of existing data, downtime and a second no-op run.
- Clear two independently paginated lists from page two. Verify cancellation, stale confirmation, retries, access controls, rollback, races with review and complete preservation of protected data.
- Replay old jobs through both saved observation and local requirement paths. Confirm no revival after expiry or manual clearing, successful rediscovery from a new scan and uninterrupted accepted-subject matching. Repeat after reopening and restoring a workspace.
- Check live countdown transitions, a hidden tab, simultaneous expirations, empty lists, renewed rows, focus, mobile layout and both themes. Confirm the scheduler works with job fetching off.

The accompanying plan specifies files, interfaces and test cases. The implementer chooses local SQL and component details within these constraints. No additional Vault redesign or changes to scoring, fetching or handbook authoring are in scope.
