# Compact Mobile Scan Map — Design

**Date:** 2026-12-28
**Status:** Approved

## Intent

On phones and tablets the Time-Based Scan Map should fit the screen without
horizontal scrolling. Exact hour positions are not important on a small screen;
what matters is when each job happened, which source it came from, and a quick
overview of which days in a week or month had activity.

## Goals

1. Below `lg` (1024px), replace the fixed-width timeline views with compact,
   phone-width views for Day, Week, and Month.
2. Keep the existing Day, Week, and Month maps unchanged at `lg+`.
3. Show every pipeline's time on mobile, including cards with no title/company
   metadata.
4. Week and Month share one compact day-cell pattern: day number, up to three
   colored dots, and an overflow count. Tapping a day opens that day's jobs.
5. Tapping a pipeline from a day sheet closes the day sheet and opens the
   existing pipeline detail sheet; two sheets never stack.
6. Reuse existing UI components and helpers; add no dependency.

## Non-Goals

- No change to the backend, `ScanMapData`, date ranges, or scan data.
- No change to desktop map layout, clusters, auto-scroll, or hour axis at `lg+`.
- No hour-by-hour timeline on mobile.
- No hover-only interaction (phones use tap).
- No new calendar library or general date-picker component.
- No change to the Scan Map header controls or tabs.

## Approaches Considered

### A — Fit the full maps by scaling (rejected)

Compress the 24-hour track into the phone width. A day is over 4,000px wide at a
readable card size; shrinking it makes cards unreadable and preserves the same
scroll problem.

### B — Full seven-day agenda for Week (rejected)

Show all seven days as vertical sections with every job inline. Straightforward,
but long for busy weeks and loses the at-a-glance week overview.

### C — Compact overview + day sheet (chosen)

Day shows a host-grouped list. Week and Month show a compact overview of day
cells; tapping a day opens a bottom sheet with that day's jobs. Covers all three
views with one consistent mobile pattern and fits without horizontal scroll.

## Design

### Breakpoint

`ScanMap` shows the existing views in a `hidden lg:block` wrapper and the new
compact component in a `lg:hidden` wrapper. The compact component is keyed by
view and date so changing the view or navigating dates resets the selected day.

### Day

- Vertical list grouped by `host`; groups are ordered by their earliest pipeline,
  matching the desktop lane ordering.
- Pipelines within a host are sorted by `display_at` ascending.
- Every pipeline appears individually; no time-gap clustering.
- Header per host: host name (truncated) and pipeline count.
- Rows use the existing `PipelineBlock` (non-compact) so title, status/score,
  applied dot, subtitle, and time are shown. The non-compact block always renders
  its time line, even when there is no subtitle.
- Tapping a row opens the existing pipeline detail sheet.
- Empty day keeps the existing “No scans on this day.” state with Today and
  This week actions.

### Week

- One row of seven equal day cells (`grid-cols-7`) built from `scanMap.from`,
  Monday through Sunday, matching the desktop week.
- Each cell is a button showing short weekday, date number, and up to three
  colored dots plus `+N` when there are more.
- Today is highlighted once mounted (client-only state, SSR-safe).
- Accessible label: full date plus total pipeline count, e.g.
  “Monday, December 28, 2026, 4 pipelines”. Dots are decorative/`aria-hidden`.
- Tapping a cell selects that day and opens the day sheet.

### Month

- A Monday–Sunday headline row and a 42-cell grid covering the month, using a
  shared `monthGridDays(date)` helper also used by the desktop month view.
- Each day cell uses the same button, dots, count, accessible label, and today
  highlight as Week; days outside the current month are muted.
- Tapping any day cell opens the same day sheet, including days with no scans.

### Day sheet

- Bottom `Sheet` with the full date as title and total pipeline count as
  description.
- Lists that day's pipelines sorted by `display_at` ascending using existing
  `PipelineBlock` rows, so times are visible.
- Empty day body says “No scans on this day.” instead of rendering a blank sheet.
- Selecting a pipeline closes the day sheet before invoking `onSelect` for the
  existing pipeline detail sheet.

### Dots and color

- Dot color follows the existing pipeline tone semantics:
  - failed → destructive
  - skipped / skip decision → muted
  - apply → emerald
  - consider → sky
  - research_first → amber
  - otherwise → muted
- The first three pipelines in a day produce dots; remaining pipelines produce a
  `+N` text indicator in the same row. Dot rows may wrap rather than force
  horizontal overflow in narrow cells.

### Reuse

- `MobileScanMap` is one new component file under
  `resources/js/components/admin/scan-map/`.
- Reuses `Sheet`, `Button`, `PipelineBlock`, `formatDateParam`,
  `parseDateParam`, `groupByHost`, `groupByDay`, and existing week/month date
  rules.
- Adds small shared helpers: `monthGridDays`, `pipelineCountLabel`,
  `pipelineDotTone`.

## Constraints

- Below `lg` = compact; `lg+` = existing maps. Tailwind default `lg` is 1024px.
- Desktop maps must keep their current output and behavior.
- No new frontend dependency.
- Components must render under SSR (`renderToStaticMarkup`); no `window` or
  `matchMedia` access during render.
- Day cells are real `<button>`s with keyboard focus styles and accessible
  labels.
- All pipelines in a day remain reachable by vertical scrolling only; no
  horizontal scrolling is introduced by compact views.

## What Is Left to the Builder

Exact component signatures, helper interfaces, test cases, wiring changes, and
verification commands are specified in the implementation plan.
