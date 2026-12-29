# Applied Jobs Activity Chart Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the five dashboard KPI cards with two cards — a dedicated Applied Jobs card with a local-time activity chart, and one Overview card for the other four stats — so the chart is readable on every screen size.

**Architecture:** The dashboard payload includes applied timestamps inside the same `[from, to)` range as the Scan Map. `stats` is already reloaded by the Scan Map, so no new reload key is needed. A pure frontend helper buckets those timestamps in browser local time into 24 hourly, 7 daily, or calendar-month daily buckets, produces captions, tooltips, an accessible summary, and maps pointer positions to buckets; a small component renders and handles the strip. The dashboard renders Applied Jobs (3/5 width) beside Overview (2/5 width) at `lg+`, stacked below `lg` with Applied Jobs first.

**Tech Stack:** Rust (Laravel for Rust handler + feature test), React + TypeScript, Tailwind CSS, Vite Plus test runner.

**Spec:** `docs/superpowers/specs/2026-12-29-applied-jobs-activity-chart-design.md`

## Global Constraints

- Two cards at every breakpoint; no separate five-KPI-card row. Applied Jobs is first in DOM order. Grid: `grid gap-4 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]`.
- Overview holds Base CV profiles, Tracked Sites, Average Score, and Scans This Week as label-above-value stats, with no per-stat card boxes or icon tiles. Grid classes: `grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-4 lg:grid-cols-2`.
- The chart follows the Scan Map's `view`, local `date`, and `[from, to)` range; weeks start Monday.
- Lifetime `stats.applied_jobs` and the large card number stay unchanged.
- Bucket timestamps in browser local time, not UTC. Ignore invalid or out-of-period timestamps.
- No new dependency. Inline HTML/CSS bars only.
- Fixed 32px bar area; 24 / 7 / 28–31 buckets; zero buckets are 2px muted stubs; brick bars use the existing `primary` token.
- Sparse tick labels only: `00 06 12 18`, short weekdays, `1 8 15 22 29`. No y-axis, gridlines, or legend.
- Chart is one keyboard tab stop; ArrowLeft/ArrowRight/Home/End move the active bucket. Pointer hover and touch press-and-slide select the nearest bucket by x-position; tooltip stays within chart width and remains after a touch lift.
- Do not modify the Scan Map or its existing `only` reload keys.
- The workspace has unrelated uncommitted changes. Stage only the explicit paths in each commit.
- Run Cargo through mise: `mise exec -- cargo ... --locked`.

## Review Focus

- Application at the range boundary: `applied_at == to` and times before `from` are excluded from the chart, while the lifetime total still includes them. (Task 1 test.)
- Timezone edge: a timestamp whose UTC day/hour differs from the browser's local day/hour lands in the local bucket. (Task 2 helper tests run under `TZ=America/New_York`.)
- Past or prior-year period: captions, tooltips, and summaries name the selected date/week/month and include the year when it differs from the current year. (Task 2 tests.)
- Pointer scrubbing on a wide/narrow range: x-position maps to the nearest bucket and clamps outside the strip, so 31 monthly bars on a phone remain inspectable. (Task 2 `bucketIndexAt` tests; Task 3 pointer handlers; manual scrub check.)
- Keyboard and empty data: one tab stop, arrows clamp at the ends, Home/End jump, summary text is exposed, and the all-zero chart still renders every slot with zero copy. (Task 2 `nextActiveBucket` tests and Task 3 render tests.)

---

### Task 1: Include range-scoped applied timestamps in dashboard stats

**Files:**
- Modify: `src/http/handlers/admin/dashboard.rs`
- Modify: `resources/js/types.ts:293-301`
- Test: `tests/scan_map.rs`

**Interfaces:**
- Consumes: `from`, `to` already computed in `dashboard::index`.
- Produces: `DashboardStats.applied_in_range: Vec<Timestamp>` in Rust and `DashboardStats.applied_in_range: string[]` in TypeScript — ISO-8601 `applied_at` values where `from <= applied_at < to`. `stats.applied_jobs` remains the lifetime count.

- [ ] **Step 1: Write the failing dashboard test**

Add this test to `tests/scan_map.rs` after `dashboard_applied_count_is_all_time`:

```rust
#[laravel::test]
async fn dashboard_lists_applied_timestamps_inside_the_requested_range(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    pipeline_with_payload("https://example.com/jobs/applied-inside").await?;

    for (slug, applied_at) in [
        ("applied-before", "2026-12-06T08:59:59Z"),
        ("applied-at-end", "2026-12-06T11:00:00Z"),
        ("applied-outside", "2026-11-01T10:00:00Z"),
    ] {
        create!(Pipeline {
            url: format!("https://example.com/jobs/{slug}"),
            original_url: format!("https://example.com/jobs/{slug}"),
            source_url: None::<String>,
            status: PipelineStatus::Evaluated,
            payload: None::<serde_json::Value>,
            error: None::<String>,
            applied_at: Some(ts(applied_at)),
            fetched_at: None::<Timestamp>,
            created_at: ts(applied_at),
            updated_at: ts(applied_at),
        })
        .await?;
    }

    app.get(dashboard_url("2026-12-06T09:00:00Z", "2026-12-06T11:00:00Z"))
        .acting_as(&user)
        .await
        .assert_inertia()
        .equals("stats.applied_jobs", 4)
        .satisfies("stats.applied_in_range", |values: Vec<String>| {
            values.len() == 1 && values[0].starts_with("2026-12-06T10:30:00")
        });

    Ok(())
}
```

`pipeline_with_payload` sets `applied_at` to `2026-12-06T10:30:00Z`, which is inside the requested range. The three extra rows test before-range, exact-end, and outside-range exclusion.

- [ ] **Step 2: Run the test to verify it fails**

Run: `mise exec -- cargo test --locked dashboard_lists_applied_timestamps_inside_the_requested_range`

Expected: FAIL — `stats.applied_in_range` is missing.

- [ ] **Step 3: Add the field and query**

In `src/http/handlers/admin/dashboard.rs`:

- Import `Timestamp` from `laravel::time`.
- Add `pub applied_in_range: Vec<Timestamp>,` to `DashboardStats`.
- Populate it in `stats` with a `Pipeline` query filtered by `Pipeline::applied_at.ge(from) & Pipeline::applied_at.lt(to)`, plucked with `Pipeline::applied_at`, then flattening the nullable values into `Vec<Timestamp>`.

In `resources/js/types.ts`, add `applied_in_range: string[];` to `DashboardStats`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `mise exec -- cargo test --locked dashboard_lists_applied_timestamps_inside_the_requested_range`

Expected: PASS.

Also run the existing dashboard stat tests:

Run: `mise exec -- cargo test --locked dashboard_`

Expected: all matching tests PASS, including `dashboard_applied_count_is_all_time`.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/specs/2026-12-29-applied-jobs-activity-chart-design.md docs/superpowers/plans/2026-12-29-applied-jobs-activity-chart.md src/http/handlers/admin/dashboard.rs resources/js/types.ts tests/scan_map.rs
git commit -m "feat: include in-range applied timestamps in dashboard stats"
```

---

### Task 2: Build local-time applied activity buckets and labels

**Files:**
- Create: `resources/js/components/admin/dashboard/applied-activity.ts`
- Test: `resources/js/components/admin/dashboard/applied-activity.test.ts`

**Interfaces:**
- Consumes: `ScanView` from `@/types`; `viewRange` and `formatDateParam` from `@/components/admin/scan-map/helpers`.
- Produces:
  - `type ActivityKey = 'ArrowLeft' | 'ArrowRight' | 'Home' | 'End'`
  - `interface AppliedBucket { key: string; count: number; shortLabel: string; tooltip: string }`
  - `interface AppliedActivity { buckets: AppliedBucket[]; total: number; caption: string; summary: string }`
  - `buildAppliedActivity(view: ScanView, date: Date, appliedInRange: string[], now?: Date): AppliedActivity` — `now` defaults to `new Date()`.
  - `nextActiveBucket(current: number | null, key: ActivityKey, count: number): number | null`
  - `bucketIndexAt(clientX: number, left: number, width: number, count: number): number`

- [ ] **Step 1: Write the failing helper tests**

Create `resources/js/components/admin/dashboard/applied-activity.test.ts`:

```ts
import { describe, expect, it } from 'vite-plus/test';

import { bucketIndexAt, buildAppliedActivity, nextActiveBucket } from './applied-activity';

function at(year: number, month: number, day: number, hour = 12, minute = 0): string {
    return new Date(year, month, day, hour, minute).toISOString();
}

const now = new Date(2026, 11, 17, 15, 0);
const shortDate = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const shortDateWithYear = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
const shortWeekday = new Intl.DateTimeFormat(undefined, { weekday: 'short' });
const longWeekday = new Intl.DateTimeFormat(undefined, { weekday: 'long' });
const longMonth = new Intl.DateTimeFormat(undefined, { month: 'long' });
const longMonthWithYear = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' });

describe('buildAppliedActivity day view', () => {
    it('buckets local hours, labels sparsely, and ignores other local days', () => {
        const activity = buildAppliedActivity(
            'day',
            new Date(2026, 11, 17),
            [at(2026, 11, 17, 9, 15), at(2026, 11, 17, 9, 45), at(2026, 11, 17, 14, 5), at(2026, 11, 18, 10)],
            now,
        );

        expect(activity.buckets).toHaveLength(24);
        expect(activity.total).toBe(3);
        expect(activity.buckets[9].count).toBe(2);
        expect(activity.buckets[14].count).toBe(1);
        expect(activity.buckets[14].tooltip).toBe('14:00–15:00 · 1 application');
        expect(activity.buckets[0].shortLabel).toBe('00');
        expect(activity.buckets[6].shortLabel).toBe('06');
        expect(activity.buckets[12].shortLabel).toBe('12');
        expect(activity.buckets[18].shortLabel).toBe('18');
        expect(activity.buckets[1].shortLabel).toBe('');
        expect(activity.caption).toBe('3 today');
        expect(activity.summary).toBe('3 applications today, highest 2 at 09:00');
    });
});

describe('buildAppliedActivity week view', () => {
    it('builds Monday-first buckets and ignores the adjacent week', () => {
        const activity = buildAppliedActivity(
            'week',
            new Date(2026, 11, 17),
            [at(2026, 11, 13, 23), at(2026, 11, 14, 9), at(2026, 11, 16, 10), at(2026, 11, 16, 11)],
            now,
        );

        expect(activity.buckets).toHaveLength(7);
        expect(activity.buckets.map((bucket) => bucket.count)).toEqual([1, 0, 2, 0, 0, 0, 0]);
        expect(activity.buckets.map((bucket) => bucket.shortLabel)).toEqual(
            Array.from({ length: 7 }, (_, offset) => shortWeekday.format(new Date(2026, 11, 14 + offset))),
        );
        expect(activity.buckets[2].tooltip).toBe(
            `${shortWeekday.format(new Date(2026, 11, 16))}, ${shortDate.format(new Date(2026, 11, 16))} · 2 applications`,
        );
        expect(activity.caption).toBe('3 this week');
        expect(activity.summary).toBe(
            `3 applications this week, highest 2 on ${longWeekday.format(new Date(2026, 11, 16))}`,
        );
    });
});

describe('buildAppliedActivity month view', () => {
    it('builds one bucket per day and labels days 1, 8, 15, 22, 29', () => {
        const activity = buildAppliedActivity(
            'month',
            new Date(2026, 11, 17),
            [at(2026, 11, 1, 9), at(2026, 11, 17, 10), at(2026, 11, 17, 11), at(2027, 0, 1, 0)],
            now,
        );

        expect(activity.buckets).toHaveLength(31);
        expect(activity.total).toBe(3);
        expect(activity.buckets[16].count).toBe(2);
        expect(activity.buckets[16].tooltip).toBe(
            `${shortDate.format(new Date(2026, 11, 17))} · 2 applications`,
        );
        expect(activity.buckets.filter((bucket) => bucket.shortLabel !== '').map((bucket) => bucket.shortLabel)).toEqual([
            '1',
            '8',
            '15',
            '22',
            '29',
        ]);
        expect(activity.caption).toBe('3 this month');
        expect(activity.summary).toBe(
            `3 applications this month, highest 2 on ${shortDate.format(new Date(2026, 11, 17))}`,
        );
    });

    it('uses the actual month length', () => {
        expect(buildAppliedActivity('month', new Date(2024, 1, 10), [], now).buckets).toHaveLength(29);
        expect(buildAppliedActivity('month', new Date(2026, 1, 10), [], now).buckets).toHaveLength(28);
    });
});

describe('buildAppliedActivity copy', () => {
    it('uses zero copy for an empty past week', () => {
        const activity = buildAppliedActivity('week', new Date(2026, 11, 3), [], now);
        const start = new Date(2026, 10, 30);

        expect(activity.total).toBe(0);
        expect(activity.caption).toBe(`No applications in the week of ${shortDate.format(start)}`);
        expect(activity.summary).toBe(activity.caption);
        expect(activity.buckets[0].tooltip).toBe(
            `${shortWeekday.format(start)}, ${shortDate.format(start)} · 0 applications`,
        );
    });

    it('uses the past-day wording', () => {
        const activity = buildAppliedActivity('day', new Date(2026, 11, 15), [], now);

        expect(activity.caption).toBe(`No applications on ${shortDate.format(new Date(2026, 11, 15))}`);
    });

    it('names past months and includes the year when it differs', () => {
        const pastMonth = buildAppliedActivity('month', new Date(2026, 10, 10), [at(2026, 10, 10, 9)], now);
        const pastYear = buildAppliedActivity('month', new Date(2025, 11, 17), [at(2025, 11, 17, 9)], now);

        expect(pastMonth.caption).toBe(`1 in ${longMonth.format(new Date(2026, 10, 10))}`);
        expect(pastMonth.summary).toBe(
            `1 application in ${longMonth.format(new Date(2026, 10, 10))}, highest 1 on ${shortDate.format(new Date(2026, 10, 10))}`,
        );
        expect(pastYear.caption).toBe(`1 in ${longMonthWithYear.format(new Date(2025, 11, 17))}`);
        expect(pastYear.buckets[16].tooltip).toBe(
            `${shortDateWithYear.format(new Date(2025, 11, 17))} · 1 application`,
        );
    });
});

describe('nextActiveBucket', () => {
    it('starts at the nearest end when no bar is active', () => {
        expect(nextActiveBucket(null, 'ArrowRight', 24)).toBe(0);
        expect(nextActiveBucket(null, 'ArrowLeft', 24)).toBe(23);
        expect(nextActiveBucket(null, 'End', 24)).toBe(23);
    });

    it('moves within bounds and clamps at the ends', () => {
        expect(nextActiveBucket(5, 'ArrowRight', 24)).toBe(6);
        expect(nextActiveBucket(5, 'ArrowLeft', 24)).toBe(4);
        expect(nextActiveBucket(23, 'ArrowRight', 24)).toBe(23);
        expect(nextActiveBucket(0, 'ArrowLeft', 24)).toBe(0);
        expect(nextActiveBucket(5, 'Home', 24)).toBe(0);
        expect(nextActiveBucket(5, 'End', 24)).toBe(23);
    });
});

describe('bucketIndexAt', () => {
    it('maps horizontal pointer positions across the strip to a bucket', () => {
        expect(bucketIndexAt(100, 100, 310, 31)).toBe(0);
        expect(bucketIndexAt(409, 100, 310, 31)).toBe(30);
        expect(bucketIndexAt(255, 100, 310, 24)).toBe(12);
    });

    it('clamps positions outside the strip', () => {
        expect(bucketIndexAt(50, 100, 310, 24)).toBe(0);
        expect(bucketIndexAt(500, 100, 310, 24)).toBe(23);
    });
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `npm test -- --run resources/js/components/admin/dashboard/applied-activity.test.ts`

Expected: FAIL — `./applied-activity` does not exist.

- [ ] **Step 3: Implement `applied-activity.ts`**

Implementation requirements pinned by the tests and spec:

- **Day buckets:** 24 buckets with hour keys `00`–`23`. A timestamp counts only when its local calendar date matches `date`; increment by local `getHours()`. Tick labels appear only at hours 0, 6, 12, 18 as `00`, `06`, `12`, `18`. Tooltip range is `HH:00–HH:00`, wrapping hour 23 to `00:00`.
- **Week buckets:** use `viewRange('week', date).from` for the Monday start; seven local dates, labels from `Intl.DateTimeFormat(undefined, { weekday: 'short' })`. Bucket by `formatDateParam(localDate)` and ignore timestamps outside those seven keys.
- **Month buckets:** days `1..new Date(year, month + 1, 0).getDate()`; bucket by `formatDateParam(localDate)` and ignore timestamps outside the month. Labels only for day 1 and every seventh day after (`(day - 1) % 7 === 0`).
- **Tooltip:** `${bucketLabel} · ${count} application${count === 1 ? '' : 's'}`. Day label is the hour range; week label is `{weekday: 'short', month: 'short', day: 'numeric'}`; month label is `{month: 'short', day: 'numeric'}`. Add `year: 'numeric'` to the date formatter when the bucket year differs from `now.getFullYear()`.
- **Period phrase:** Day is `today` for today's local date, otherwise `on <short date>`. Week is `this week` when `now` falls in that week, otherwise `in the week of <week start short date>`. Month is `this month` for the same year/month, otherwise `in <long month>`; use `{ month: 'long', year: 'numeric' }` for the month label when the year differs from `now`.
- **Caption:** `No applications ${periodPhrase}` when total is 0, otherwise `${total} ${periodPhrase}`.
- **Summary:** equal to caption when total is 0. Otherwise `${total} application${total === 1 ? '' : 's'} ${periodPhrase}, highest ${peak.count} ${day ? 'at' : 'on'} ${peakLabel}`, where peak is the first bucket with the highest count. Peak label is `HH:00` for Day, `{weekday: 'long'}` for Week, and the bucket's short date for Month.
- **`nextActiveBucket`:** return `null` when `count <= 0`. From `null`, ArrowRight/Home → 0, ArrowLeft/End → `count - 1`. Otherwise ArrowRight/ArrowLeft move ±1 clamped to `0..count - 1`; Home → 0; End → `count - 1`.
- **`bucketIndexAt`:** return 0 when `count <= 0` or `width <= 0`; otherwise `floor(((clientX - left) / width) * count)` clamped to `0..count - 1`.
- Invalid date strings and timestamps outside the selected view's local buckets are ignored. `key` values must be unique strings (`HH` for day, `YYYY-MM-DD` for week/month).

- [ ] **Step 4: Run the tests to verify they pass**

Run: `npm test -- --run resources/js/components/admin/dashboard/applied-activity.test.ts`

Then run the same file with a non-UTC timezone to catch any accidental UTC bucketing:

Run: `TZ=America/New_York npm test -- --run resources/js/components/admin/dashboard/applied-activity.test.ts`

Expected: both runs PASS. Then run `npm run types:check` — Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add resources/js/components/admin/dashboard/applied-activity.ts resources/js/components/admin/dashboard/applied-activity.test.ts
git commit -m "feat: add applied jobs activity bucketing helpers"
```

---

### Task 3: Render the activity strip and replace the KPI row with Applied Jobs + Overview

**Files:**
- Create: `resources/js/components/admin/dashboard/AppliedJobsActivity.tsx`
- Create: `resources/js/components/admin/dashboard/AppliedJobsActivity.test.tsx`
- Modify: `resources/js/pages/admin/Dashboard.tsx:45-82`

**Interfaces:**
- Consumes: `buildAppliedActivity`, `nextActiveBucket`, `bucketIndexAt`, `ActivityKey` from `./applied-activity`; `parseDateParam` from `@/components/admin/scan-map/helpers`; `ScanView` from `@/types`.
- Produces: default export `AppliedJobsActivity({ view, date, appliedInRange }: { view: ScanView; date: string; appliedInRange: string[] })`; Dashboard renders a two-card grid: Applied Jobs (with this component) and Overview (four remaining stats).

- [ ] **Step 1: Write the failing component render tests**

Create `resources/js/components/admin/dashboard/AppliedJobsActivity.test.tsx`:

```tsx
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import { formatDateParam } from '@/components/admin/scan-map/helpers';

import AppliedJobsActivity from './AppliedJobsActivity';

describe('AppliedJobsActivity', () => {
    it('renders a focusable 24-bar strip with the current-day caption', () => {
        const now = new Date();
        const appliedAt = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0).toISOString();
        const html = renderToStaticMarkup(
            <AppliedJobsActivity view="day" date={formatDateParam(now)} appliedInRange={[appliedAt]} />,
        );

        expect(html.match(/data-bucket=/g)).toHaveLength(24);
        expect(html).toContain('1 today');
        expect(html).toContain('role="img"');
        expect(html).toContain('tabindex="0"');
    });

    it('renders every day of the selected month and zero copy for empty data', () => {
        const html = renderToStaticMarkup(
            <AppliedJobsActivity view="month" date="2026-12-17" appliedInRange={[]} />,
        );

        expect(html.match(/data-bucket=/g)).toHaveLength(31);
        expect(html).toContain('No applications');
    });
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `npm test -- --run resources/js/components/admin/dashboard/AppliedJobsActivity.test.tsx`

Expected: FAIL — `AppliedJobsActivity.tsx` does not exist.

- [ ] **Step 3: Implement `AppliedJobsActivity.tsx`**

Component behavior and structure:

- Compute `activity = buildAppliedActivity(view, parseDateParam(date), appliedInRange)`. State: `activeIndex: number | null`, initially `null`; reset to `null` in a `useEffect` when `view` or `date` changes.
- Render a wrapper with `mt-3`: a `text-xs text-muted-foreground` caption paragraph showing `activity.caption`, then the chart.
- Chart root: `relative rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring`, `role="img"`, `tabIndex={0}`, `aria-label` equal to `activity.summary` plus an instruction to use left/right arrows to inspect bars. `data-bucket` belongs on each bar slot.
- **Bar area:** `flex h-8 items-end gap-[2px]`. Each bucket is a `flex-1 min-w-0 h-full flex items-end` slot with a child bar `w-full rounded-t-sm`. Bar height in px: zero count → `2`; otherwise `Math.max(4, Math.round((count / maxCount) * 32))` where `maxCount` is the highest count (minimum 1). Non-zero bars use `bg-primary`; zero bars use `bg-muted-foreground/25`; when a bucket is active, dim the other bars (`opacity-50`) so the active one stands out.
- **Tick labels:** second flex row with the same gap, each bucket a `flex-1 min-w-0 whitespace-nowrap text-center text-[10px] leading-none text-muted-foreground` span showing `shortLabel` or a non-breaking space. This row is `aria-hidden`.
- **Tooltip:** render only when a bucket is active. It sits in a full-width `pointer-events-none absolute inset-x-0 bottom-full z-20 mb-1 flex` row; justify left when `index < count / 3`, right when `index >= (count * 2) / 3`, otherwise center. The pill is `whitespace-nowrap rounded-md bg-foreground px-2 py-1 text-[10px] leading-tight text-background shadow-sm` with the active bucket's `tooltip`. This keeps it inside the chart width. Beside the chart root (outside the `role="img"` element), render an `sr-only` `aria-live="polite"` element with the active tooltip text (empty when nothing is active).
- **Keyboard:** the root clears the active index on `onBlur` and sets it to the current index or `0` on `onFocus`. On `onKeyDown`, handle only `ArrowLeft`, `ArrowRight`, `Home`, `End`: `preventDefault()` and call `nextActiveBucket(current, key, activity.buckets.length)`.
- **Pointer hover and touch scrub:** attach a ref to the bar area (`flex h-8 ...`) and add `touch-pan-y select-none` to it. The bar slots have no individual pointer handlers. On the bar area:
  - Helper `indexAt(clientX)` reads the bar area's `getBoundingClientRect()` and returns `bucketIndexAt(clientX, rect.left, rect.width, activity.buckets.length)`.
  - `onPointerDown`: capture the pointer with `event.currentTarget.setPointerCapture(event.pointerId)` and set the active index from `event.clientX`.
  - `onPointerMove`: update the active index from `event.clientX` when `event.pointerType === 'mouse'` or the element holds capture for that pointer. This covers mouse hover and touch drag.
  - `onPointerUp`: release capture if held; keep the active index so the tooltip stays visible after a tap.
  - `onPointerCancel`: release capture if held and clear the active index.
  - `onPointerLeave`: only when `event.pointerType === 'mouse'`, clear the active index.
  - `touch-pan-y` allows vertical page scrolling while horizontal finger movement updates the bucket.

- [ ] **Step 4: Replace the five KPI cards with the Applied Jobs and Overview cards**

In `resources/js/pages/admin/Dashboard.tsx`:

- Import `AppliedJobsActivity` from `@/components/admin/dashboard/AppliedJobsActivity`.
- Remove `Activity`, `CalendarRange`, `FileText`, and `Gauge` from the `lucide-react` import; keep `ExternalLink` and `Send`.
- Replace the `kpis` array and the five-card grid with an `overviewStats` array (same values as before, no icon field) and this two-card grid:

```tsx
const overviewStats = [
    { label: 'Base CV profiles', value: String(stats.cv_profiles) },
    { label: 'Tracked Sites', value: String(stats.tracked_sites) },
    { label: 'Average Score', value: stats.average_score > 0 ? stats.average_score.toFixed(1) : '—' },
    { label: 'Scans This Week', value: String(stats.scans_this_week) },
];

<div className="grid gap-4 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
    <Card>
        <CardContent className="p-5">
            <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                    <p className="text-sm text-muted-foreground">Applied Jobs</p>
                    <p className="mt-1 text-3xl font-semibold tracking-tight">{stats.applied_jobs}</p>
                </div>
                <div className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                    <Send className="size-5" />
                </div>
            </div>
            <AppliedJobsActivity
                view={scan_map.view}
                date={scan_map.date}
                appliedInRange={stats.applied_in_range}
            />
        </CardContent>
    </Card>
    <Card>
        <CardContent className="p-5">
            <p className="text-sm text-muted-foreground">Overview</p>
            <dl className="mt-4 grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-4 lg:grid-cols-2">
                {overviewStats.map(({ label, value }) => (
                    <div key={label} className="min-w-0">
                        <dt className="text-xs text-muted-foreground">{label}</dt>
                        <dd className="mt-0.5 text-2xl font-semibold tracking-tight">{value}</dd>
                    </div>
                ))}
            </dl>
        </CardContent>
    </Card>
</div>
```

Keep Applied Jobs first in DOM order so mobile stacks Applied Jobs above Overview. No KPI grid or separate stat cards remain at any breakpoint. Do not add anything to the Scan Map's `only` key list: `stats` is already reloaded there and on `onScanFinished`, and now carries `applied_in_range`.

- [ ] **Step 5: Run focused tests, typecheck, and lint/format**

Run: `npm test -- --run resources/js/components/admin/dashboard && npm run types:check`

Expected: PASS.

Run: `npm run check`

Expected: PASS. If formatting fails, run `npm run check:fix` and re-run `npm run check`.

- [ ] **Step 6: Verify backend and production build**

Run: `mise exec -- cargo test --locked scan_map && mise exec -- cargo clippy --all-targets --locked`

Expected: PASS.

Run: `npm run build`

Expected: PASS.

- [ ] **Step 7: Verify the interaction manually**

Run the app (`npm run dev`), open `/admin`, and check:

1. Only two cards appear above the Scan Map at every size: Applied Jobs first, Overview second. At `lg+` they sit side by side (~3/5 and ~2/5 width); below `lg` they stack full width. Overview shows the four remaining stats in 2×2 on mobile and beside Applied Jobs, and 4 across when stacked on tablet widths.
2. Default Day view shows 24 brick bars spanning the Applied Jobs card's inner width with the selected-period caption; the chart is no longer squeezed into a five-column card.
3. Switch Scan Map to Week → 7 bars with weekday labels; Month → one bar per day with sparse day labels.
4. Step backwards/forwards and press Today → caption, labels, and bars all follow the same period as the Scan Map.
5. At a phone width, press on a monthly bar and slide horizontally across the strip → the active bucket follows the finger, the tooltip stays inside the card, vertical page scrolling still works, and the tooltip remains after lifting.
6. Hover with a mouse and Tab to the chart then use Left/Right/Home/End → tooltip and active bucket update; tooltip reports the bucket and count.
7. A period with no applications shows muted stubs and `No applications …` copy.

- [ ] **Step 8: Commit**

```bash
git add resources/js/components/admin/dashboard/AppliedJobsActivity.tsx resources/js/components/admin/dashboard/AppliedJobsActivity.test.tsx resources/js/pages/admin/Dashboard.tsx
git commit -m "feat: add applied jobs activity chart to dashboard"
```
