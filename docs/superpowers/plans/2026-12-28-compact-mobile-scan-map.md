# Compact Mobile Scan Map Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the horizontally scrolling scan map on phones/tablets with compact Day, Week, and Month views and a shared day sheet.

**Architecture:** A new `MobileScanMap` component renders below `lg`: Day is a host-grouped vertical list; Week is seven day cells; Month is a 42-cell calendar; tapping a day cell opens a bottom sheet with that day's pipelines. Existing desktop views stay unchanged in a `hidden lg:block` wrapper. Shared helpers own month-grid generation, count labels, and dot colors.

**Tech Stack:** React + TypeScript, Tailwind CSS, existing shadcn/Radix `Sheet`, Vite Plus test runner.

**Spec:** `docs/superpowers/specs/2026-12-28-compact-mobile-scan-map-design.md`

## Global Constraints

- Compact views render below `lg` (1024px); existing maps render unchanged at `lg+`.
- No new dependency, backend change, or `ScanMapData` change.
- Day lists group by source (earliest source first), sort each source by time, and show every pipeline individually.
- Day cells are real buttons with an aria-label containing the full date and total pipeline count; dots are `aria-hidden`.
- At most 3 dots per day, with `+N` when more pipelines exist; the aria-label uses the total count.
- Day sheet closes before the pipeline detail sheet opens; sheets never stack.
- Components must render under SSR; today highlighting is set in `useEffect`, never via `window`/`matchMedia` during render.
- Reuse `PipelineBlock`, `Sheet`, `Button`, `groupByHost`, `groupByDay`, `formatDateParam`, `parseDateParam`, and `monthGridDays`.

## Review Focus

- A day with 4+ pipelines: only 3 dots render, `+{total - 3}` appears, and the day button's aria-label still reports the total.
- Tapping an empty day: the sheet body shows “No scans on this day.” instead of an empty panel.
- Multiple pipelines for one source arrive out of order: Day groups sources by earliest pipeline, sorts each source by time, and shows all pipelines with no clustering.
- Month starts on a Monday or crosses a year boundary: the 42-cell grid still starts on Monday and includes adjacent-month days.
- Failed/skipped cards or cards with no title/company: dot color is always defined, and the non-compact row still shows its time.

---

### Task 1: Add shared month-grid, count, and dot helpers

**Files:**
- Modify: `resources/js/components/admin/scan-map/helpers.ts`
- Modify: `resources/js/components/admin/scan-map/MonthView.tsx:19-26`
- Modify: `resources/js/components/admin/scan-map/PipelineBlock.tsx` (add `pipelineDotTone` next to `pipelineTone`)
- Test: `resources/js/components/admin/scan-map/helpers.test.ts`

**Interfaces:**
- Consumes: existing `PipelineCard`, `formatDateParam`.
- Produces:
  - `monthGridDays(date: Date): Date[]` — 42 Monday-first local dates covering the month containing `date`.
  - `pipelineCountLabel(count: number): string` — `"0 pipelines"`, `"1 pipeline"`, `"4 pipelines"`.
  - `pipelineDotTone(card: PipelineCard): string` — Tailwind background class for a day-overview dot.

- [ ] **Step 1: Write the failing tests**

In `resources/js/components/admin/scan-map/helpers.test.ts`, extend the imports:

```ts
import { pipelineDotTone } from './PipelineBlock';

import {
    canTailor,
    clusterByGap,
    formatDateParam,
    groupByDay,
    groupByHost,
    initialCalendarDate,
    monthGridDays,
    parseDateParam,
    pipelineCardText,
    pipelineCountLabel,
    shiftDate,
    viewRange,
} from './helpers';
```

Add these tests at the end of the file:

```ts
describe('monthGridDays', () => {
    it('returns a Monday-first 42-day grid around the month', () => {
        const days = monthGridDays(new Date(2026, 11, 28));

        expect(days).toHaveLength(42);
        expect(formatDateParam(days[0])).toBe('2026-11-30');
        expect(formatDateParam(days[41])).toBe('2027-01-10');
    });

    it('starts on the first when the month starts on Monday', () => {
        const days = monthGridDays(new Date(2026, 5, 15));

        expect(formatDateParam(days[0])).toBe('2026-06-01');
    });
});

describe('pipelineCountLabel', () => {
    it('pluralizes only counts other than one', () => {
        expect(pipelineCountLabel(0)).toBe('0 pipelines');
        expect(pipelineCountLabel(1)).toBe('1 pipeline');
        expect(pipelineCountLabel(4)).toBe('4 pipelines');
    });
});

describe('pipelineDotTone', () => {
    it('maps statuses and decisions to dot colors with status precedence', () => {
        const base = card(1, '2026-12-28T10:00:00Z');

        expect(pipelineDotTone({ ...base, status: 'failed', decision: null })).toBe('bg-destructive');
        expect(pipelineDotTone({ ...base, status: 'skipped', decision: 'apply' })).toBe('bg-muted-foreground/40');
        expect(pipelineDotTone({ ...base, status: 'evaluated', decision: 'apply' })).toBe('bg-emerald-500');
        expect(pipelineDotTone({ ...base, status: 'evaluated', decision: 'consider' })).toBe('bg-sky-500');
        expect(pipelineDotTone({ ...base, status: 'evaluated', decision: 'research_first' })).toBe('bg-amber-500');
        expect(pipelineDotTone({ ...base, status: 'evaluated', decision: 'skip' })).toBe('bg-muted-foreground/50');
        expect(pipelineDotTone({ ...base, status: 'evaluated', decision: null })).toBe('bg-muted-foreground/40');
    });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `npm test -- --run resources/js/components/admin/scan-map/helpers.test.ts`

Expected: FAIL/compile errors because `monthGridDays`, `pipelineCountLabel`, and `pipelineDotTone` are not exported.

- [ ] **Step 3: Implement the helpers and reuse the month grid**

In `helpers.ts`:

```ts
export function monthGridDays(date: Date): Date[] {
    const first = new Date(date.getFullYear(), date.getMonth(), 1);
    const offset = (first.getDay() + 6) % 7;

    return Array.from(
        { length: 42 },
        (_, index) => new Date(first.getFullYear(), first.getMonth(), 1 - offset + index),
    );
}

export function pipelineCountLabel(count: number): string {
    return `${count} pipeline${count === 1 ? '' : 's'}`;
}
```

In `MonthView.tsx`, replace the inline `first`/`offset`/`days` construction with `const days = monthGridDays(month);` and import `monthGridDays` from `./helpers`.

In `PipelineBlock.tsx`, add next to `pipelineTone`:

```ts
export function pipelineDotTone(card: PipelineCard): string {
    if (card.status === 'failed') {
        return 'bg-destructive';
    }

    if (card.status === 'skipped') {
        return 'bg-muted-foreground/40';
    }

    switch (card.decision) {
        case 'apply':
            return 'bg-emerald-500';
        case 'consider':
            return 'bg-sky-500';
        case 'research_first':
            return 'bg-amber-500';
        case 'skip':
            return 'bg-muted-foreground/50';
        default:
            return 'bg-muted-foreground/40';
    }
}
```

- [ ] **Step 4: Run tests and typecheck**

Run: `npm test -- --run resources/js/components/admin/scan-map/helpers.test.ts && npm run types:check`

Expected: both PASS.

- [ ] **Step 5: Commit**

```bash
git add resources/js/components/admin/scan-map/helpers.ts resources/js/components/admin/scan-map/helpers.test.ts resources/js/components/admin/scan-map/MonthView.tsx resources/js/components/admin/scan-map/PipelineBlock.tsx
git commit -m "refactor: share scan map calendar and dot helpers"
```

---

### Task 2: Build compact mobile views, day sheet, and responsive switch

**Files:**
- Create: `resources/js/components/admin/scan-map/MobileScanMap.tsx`
- Create: `resources/js/components/admin/scan-map/MobileScanMap.test.tsx`
- Modify: `resources/js/components/admin/scan-map/PipelineBlock.tsx:88-93`
- Modify: `resources/js/components/admin/scan-map/ScanMap.tsx` (import and `CardContent` block around lines 202-213)

**Interfaces:**
- Consumes: `monthGridDays`, `pipelineCountLabel`, `pipelineDotTone`, `PipelineBlock`, `Sheet` components, `Button`, `groupByHost`, `groupByDay`, `formatDateParam`, `parseDateParam`.
- Produces:
  - Default export `MobileScanMap(props: MobileScanMapProps)` where:

```ts
export interface MobileScanMapProps {
    view: ScanView;
    scanMap: ScanMapData;
    onSelect: (pipelineId: number) => void;
    onToday: () => void;
    onWeek: () => void;
}
```

  - Named export `DaySheetEntries({ entries, onSelect }: { entries: PipelineCard[]; onSelect: (pipelineId: number) => void })` for the sheet's list/empty content.

- [ ] **Step 1: Write the failing component tests**

Create `resources/js/components/admin/scan-map/MobileScanMap.test.tsx`:

```tsx
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { PipelineCard, ScanMapData } from '@/types';

import MobileScanMap, { DaySheetEntries } from './MobileScanMap';

const longDayFormat = new Intl.DateTimeFormat(undefined, {
    weekday: 'long',
    month: 'long',
    day: 'numeric',
    year: 'numeric',
});
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });

function localIso(hour: number, minute = 0, day = 28): string {
    return new Date(2026, 11, day, hour, minute).toISOString();
}

function card(overrides: Partial<PipelineCard> & Pick<PipelineCard, 'pipeline_id' | 'display_at'>): PipelineCard {
    return {
        url: 'https://example.com/job',
        original_url: 'https://example.com/job',
        source_url: null,
        host: 'jobs.example.com',
        status: 'evaluated',
        company: 'Acme',
        title: 'Rust Engineer',
        location: null,
        salary: null,
        apply_url: null,
        score: 4.2,
        decision: 'apply',
        confidence: null,
        summary: null,
        created_at: overrides.display_at,
        applied_at: null,
        fetched_at: null,
        evaluated_at: null,
        ...overrides,
    };
}

function scanMap(view: ScanMapData['view'], entries: PipelineCard[]): ScanMapData {
    return {
        view,
        date: '2026-12-28',
        date_provided: true,
        from: new Date(2026, 11, 28).toISOString(),
        to: new Date(2027, 0, 4).toISOString(),
        entries,
    };
}

function renderMobile(view: ScanMapData['view'], entries: PipelineCard[]): string {
    return renderToStaticMarkup(
        <MobileScanMap
            view={view}
            scanMap={scanMap(view, entries)}
            onSelect={() => {}}
            onToday={() => {}}
            onWeek={() => {}}
        />,
    );
}

describe('MobileScanMap', () => {
    it('shows every pipeline on Day grouped by source and sorted by time', () => {
        const entries = [
            card({ pipeline_id: 1, host: 'jobs.example.com', title: 'Later Role', display_at: localIso(14) }),
            card({ pipeline_id: 2, host: 'jobs.example.com', title: 'Earlier Role', display_at: localIso(9) }),
            card({ pipeline_id: 3, host: 'other.example.com', title: 'First Role', display_at: localIso(8) }),
            card({ pipeline_id: 4, host: 'jobs.example.com', title: 'Another Role', display_at: localIso(16) }),
        ];
        const html = renderMobile('day', entries);

        expect(html.indexOf('other.example.com')).toBeLessThan(html.indexOf('jobs.example.com'));

        const titles = ['First Role', 'Earlier Role', 'Later Role', 'Another Role'];
        const positions = titles.map((title) => html.indexOf(title));
        expect(positions.every((position) => position >= 0)).toBe(true);
        expect([...positions].sort((a, b) => a - b)).toEqual(positions);
        expect(html).toContain(timeFormat.format(new Date(localIso(9))));
        expect(html).toContain('3 pipelines');
    });

    it('shows the time for a failed pipeline with no title or company', () => {
        const failed = card({
            pipeline_id: 1,
            title: null,
            company: null,
            status: 'failed',
            decision: null,
            score: null,
            display_at: localIso(11, 5),
        });
        const html = renderMobile('day', [failed]);

        expect(html).toContain(timeFormat.format(new Date(localIso(11, 5))));
    });

    it('keeps the empty Day state with Today and This week actions', () => {
        const html = renderMobile('day', []);

        expect(html).toContain('No scans on this day.');
        expect(html).toContain('Today');
        expect(html).toContain('This week');
    });

    it('renders seven week day buttons with counts, capped dots, and overflow', () => {
        const entries = [0, 1, 2, 3].map((index) =>
            card({ pipeline_id: index + 1, title: `Job ${index + 1}`, display_at: localIso(9 + index) }),
        );
        entries.push(card({ pipeline_id: 5, title: 'One Job', display_at: localIso(10, 0, 29) }));
        const html = renderMobile('week', entries);

        expect(html.match(/aria-label="/g)).toHaveLength(7);
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2026, 11, 28))}, 4 pipelines"`);
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2026, 11, 29))}, 1 pipeline"`);
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2026, 11, 30))}, 0 pipelines"`);
        expect(html.match(/bg-emerald-500/g)).toHaveLength(3);
        expect(html).toContain('+1');
    });

    it('renders a 42-day Monday-first month grid with day counts', () => {
        const entries = [card({ pipeline_id: 1, title: 'Month Job', display_at: localIso(10, 0, 5) })];
        const html = renderMobile('month', entries);

        expect(html.match(/aria-label="/g)).toHaveLength(42);
        expect(html).toContain('>Mon</div>');
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2026, 10, 30))}, 0 pipelines"`);
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2026, 11, 5))}, 1 pipeline"`);
        expect(html).toContain(`aria-label="${longDayFormat.format(new Date(2027, 0, 10))}, 0 pipelines"`);
        expect(html.match(/bg-emerald-500/g)).toHaveLength(1);
    });

    it('sorts day-sheet entries by time and shows an empty message', () => {
        const entries = [
            card({ pipeline_id: 2, title: 'Later Sheet Job', display_at: localIso(15) }),
            card({ pipeline_id: 1, title: 'Earlier Sheet Job', display_at: localIso(10) }),
        ];
        const html = renderToStaticMarkup(<DaySheetEntries entries={entries} onSelect={() => {}} />);

        expect(html.indexOf('Earlier Sheet Job')).toBeLessThan(html.indexOf('Later Sheet Job'));

        const empty = renderToStaticMarkup(<DaySheetEntries entries={[]} onSelect={() => {}} />);
        expect(empty).toContain('No scans on this day.');
    });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `npm test -- --run resources/js/components/admin/scan-map/MobileScanMap.test.tsx`

Expected: FAIL because `./MobileScanMap` does not exist.

- [ ] **Step 3: Implement the mobile views, day sheet, and wiring**

In `PipelineBlock.tsx`, change the non-compact footer condition from `!compact && text.subtitle` to just `!compact` so the time line always renders (subtitle may be empty).

Create `MobileScanMap.tsx` with these behaviors:

- Imports: `useEffect`, `useState` from React; `Button`; `Sheet`, `SheetContent`, `SheetDescription`, `SheetHeader`, `SheetTitle`; `cn`; types; `PipelineBlock`, `pipelineDotTone`; helpers including `monthGridDays`, `pipelineCountLabel`, `groupByHost`, `groupByDay`, `formatDateParam`, `parseDateParam`.
- Module-level formatters: short weekday (`weekday: 'short'`) and full day (`weekday: 'long', month: 'long', day: 'numeric', year: 'numeric'`); `MAX_DAY_DOTS = 3`; Monday-first `weekdays = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun']`.
- `MobileScanMap` holds `selectedDay: Date | null` and `today: string | null`. Set `today` in `useEffect(() => setToday(formatDateParam(new Date())), [scanMap.date])`. Build `byDay = groupByDay(scanMap.entries)`.
- `view === 'day'` returns the day list directly. Otherwise render `WeekOverview` or `MonthOverview` plus a `DaySheet`.
- Day list:
  - Empty (`scanMap.entries.length === 0`): same bordered empty box as desktop: “No scans on this day.” with `Button` link actions “Today” (`onToday`) and “This week” (`onWeek`).
  - Lanes from `[...groupByHost(scanMap.entries)]`, sorted by earliest `display_at` ascending.
  - `space-y-4` list of `<section>`s; each header shows truncated host name plus `pipelineCountLabel(entries.length)`.
  - Entries within a host sorted by `display_at` ascending and rendered individually with `<PipelineBlock card={entry} onSelect={onSelect} />` (non-compact, full width). Do not cluster.
- `DayDots({ entries })`: a `span` with `aria-hidden="true"`, `className="flex min-h-2 max-w-full flex-wrap items-center justify-center gap-0.5"`; first 3 entries render `<span key={entry.pipeline_id} className={cn('size-1.5 shrink-0 rounded-full', pipelineDotTone(entry))} />`; if `entries.length > 3`, render `<span className="text-[9px] leading-none text-muted-foreground">+{entries.length - 3}</span>`.
- Shared day button aria-label: `${fullDayFormat.format(day)}, ${pipelineCountLabel(entries.length)}`.
- `WeekOverview`: days are `scanMap.from` plus 0..6 days in local time. Render `grid grid-cols-7 gap-1` of `<button type="button">` cells (`min-w-0`, `min-h-16`, flex column, centered). Each cell shows short weekday, date number in a circle, and `<DayDots entries={...} />`. Today gets accent styling; cells have focus-visible ring styles. Tapping sets `selectedDay` to that day.
- `MonthOverview`: use `monthGridDays(parseDateParam(scanMap.date))`. Render weekday header row (`grid grid-cols-7`, `text-center text-[11px] font-medium text-muted-foreground`) and `grid grid-cols-7 gap-1` of 42 `<button type="button">` cells (`min-w-0`, `min-h-12`). Each cell shows the date number in a circle and `<DayDots entries={...} />`; days outside `month.getMonth()` use muted text (`text-muted-foreground/50`); today gets accent styling; tapping sets `selectedDay`.
- `DaySheet`: `<Sheet open={day !== null} onOpenChange={...}>` with `<SheetContent side="bottom" className="max-h-[80vh] gap-0 overflow-y-auto">`. When `day !== null`, render `SheetHeader` containing `SheetTitle` = full date and `SheetDescription` = `pipelineCountLabel(entries.length)`, followed by `<DaySheetEntries entries={entries} onSelect={onSelect} />`.
- `DaySheetEntries` (named export): sort a copy of `entries` by `display_at` ascending. Empty returns `<p className="px-4 pb-4 text-sm text-muted-foreground">No scans on this day.</p>`. Otherwise return `<div className="space-y-1.5 px-4 pb-4">` of `<PipelineBlock card={entry} onSelect={onSelect} />` rows.
- Selecting a pipeline from the day sheet sets `selectedDay` to `null` and then calls `onSelect(pipelineId)`.
- Keep tabs/today header untouched.

Wire the compact view in `ScanMap.tsx`:

```tsx
import MobileScanMap from './MobileScanMap';
```

Replace the `CardContent` body with:

```tsx
<CardContent>
    <div className="hidden lg:block">
        {view === 'month' && <MonthView scanMap={scanMap} onSelect={selectPipeline} onMore={showDay} />}
        {view === 'week' && <WeekView scanMap={scanMap} onSelect={selectPipeline} />}
        {view === 'day' && (
            <DayView
                scanMap={scanMap}
                onSelect={selectPipeline}
                onToday={() => showDay(new Date())}
                onWeek={() => setView('week')}
            />
        )}
    </div>
    <div className="lg:hidden">
        <MobileScanMap
            key={`${view}:${scanMap.date}`}
            view={view}
            scanMap={scanMap}
            onSelect={selectPipeline}
            onToday={() => showDay(new Date())}
            onWeek={() => setView('week')}
        />
    </div>
</CardContent>
```

- [ ] **Step 4: Run focused tests and typecheck**

Run: `npm test -- --run resources/js/components/admin/scan-map && npm run types:check`

Expected: all scan-map tests PASS; typecheck PASS.

- [ ] **Step 5: Run formatting/lint checks and production build**

Run: `npm run check && npm run build`

Expected: both PASS. If formatting fails, run `npm run check:fix` and re-run `npm run check`.

- [ ] **Step 6: Verify the responsive behavior manually**

Run the app (for example `npm run dev`). At a ~390px viewport:
- Day, Week, and Month show no horizontal scrollbar inside the card.
- Tapping a Week or Month day opens the bottom sheet for that day.
- Tapping a pipeline in the day sheet closes it and opens that pipeline's detail sheet (only one sheet remains open).
- At 1280px the original desktop maps still render with their lanes, timeline, and month grid.

- [ ] **Step 7: Commit**

```bash
git add resources/js/components/admin/scan-map/MobileScanMap.tsx resources/js/components/admin/scan-map/MobileScanMap.test.tsx resources/js/components/admin/scan-map/PipelineBlock.tsx resources/js/components/admin/scan-map/ScanMap.tsx
git commit -m "feat: add compact mobile scan map views"
```
