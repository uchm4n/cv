# Applied Jobs Activity Chart Design

## Intent

The **Applied Jobs** dashboard summary should answer both “how many in total?” and “when did I apply?” at a glance, while the other four stats stay compact. Replace the five separate KPI cards with two cards at every breakpoint: a dedicated **Applied Jobs** card with a tiny brick-red activity chart, and one **Overview** card holding the other four stats.

## Goals

- Keep the large Applied Jobs number as the lifetime total of applied jobs.
- Show a caption for the selected period: `3 this week`, `2 on Dec 15`, or `No applications in December`.
- Show a fixed-height, fixed-slot bar chart for the period selected in the Scan Map.
- Update with the Scan Map's mode, date navigation, and Today button.
- Stay timezone-correct by bucketing in the browser's local time.
- Group the other stats into one Overview card everywhere, not only on mobile.
- Make the chart comfortable to inspect on both desktop and touch screens.

## Non-goals and anti-goals

- No separate five-card KPI row on any screen size.
- No extra mode/date controls inside the Applied Jobs card.
- Bars are not clickable filters and do not navigate.
- Weekly and monthly views show the selected period's days, not multiple weeks or months.
- The chart must never show a different period from the one the Scan Map is viewing.

## Layout

Two cards, same grouping on desktop and mobile:

- **Applied Jobs** — label, lifetime total, icon, selected-period caption, and full-width activity chart.
- **Overview** — label and the remaining four stats: Base CV profiles, Tracked Sites, Average Score, Scans This Week. Each stat is a small muted label above a prominent value; no individual card boxes or icon tiles.

Responsive behavior:

- `lg+`: side by side, Applied Jobs about 3/5 of the width and Overview 2/5.
- Below `lg`: stacked full width, Applied Jobs first then Overview.
- Overview stats: 2×2 on mobile, 4 across when stacked on tablet widths (`sm` to `lg`), and 2×2 again when beside Applied Jobs at `lg+`.
- The Applied Jobs card's chart spans the card's full inner width at every size.

```text
Desktop (lg+)
┌ Applied Jobs ──────────────── [icon] ┐  ┌ Overview ────────────────────┐
│ 42                                   │  │ Base CV profiles  Tracked    │
│ 3 this week                          │  │ 2                 14         │
│ ▁▃▅▂▁█▃▁▁▂▄▁▁▁▂▅▃▁▁▁▂▁▁▁          │  │ Average Score     Scans      │
│ 00      06      12      18           │  │ 8.4               This Week  │
└──────────────────────────────────────┘  │                   12         │
                                          └──────────────────────────────┘

Mobile
┌ Applied Jobs ───────────── [icon] ┐
│ 42                                │
│ 3 this week                       │
│ ▁▃▅▂▁█▃▁▁▂▄▁▁▁▂▅▃▁▁▁▂▁▁▁       │
│ 00      06      12      18       │
└───────────────────────────────────┘
┌ Overview ─────────────────────────┐
│ Base CV profiles   Tracked Sites  │
│ 2                  14             │
│ Average Score      Scans This Week│
│ 8.4                12             │
└───────────────────────────────────┘
```

## Chart behavior

- **Day** → 24 hourly bars for the selected local day.
- **Week** → 7 daily bars, Monday through Sunday.
- **Month** → one bar per calendar day of the selected month (28–31 bars).
- Zero buckets render as short muted stubs so the chart never collapses.
- Non-zero bars use the existing brick-red `primary` color and scale against the busiest bucket in the current period.
- Sparse tick labels sit below the bars: `00 06 12 18` for Day, short weekday names for Week, and day numbers `1 8 15 22 29` for Month. No y-axis, gridlines, or legend.
- The caption reports the selected-period count. When that count is zero it reads `No applications …` for the period.

## Hover, touch, and keyboard

- Moving the pointer over the chart shows a tooltip for the nearest bucket: `14:00–15:00 · 2 applications`, `Wed, Dec 17 · 1 application`, or `Dec 17 · 0 applications`.
- On touch, pressing and sliding across the bar strip selects the nearest bucket (horizontal scrub), so narrow bars do not need a precise tap. Vertical page scrolling remains available; the tooltip stays visible after lifting.
- Tooltip alignment stays within the chart width: left-aligned near the start, centred in the middle, right-aligned near the end.
- The chart is one keyboard tab stop. Left/right arrows move between bars, Home/End jump to the ends, and the active bucket is announced.
- The chart exposes a summary label such as “3 applications this week, highest 2 on Wednesday”.
- Dates include a year when the viewed period is not in the current year.

## Data and constraints

- `DashboardStats` gains the `applied_at` timestamps inside the currently selected `[from, to)` range, matching the Scan Map's range semantics.
- The frontend buckets those timestamps locally using the same `view` and local `date` shown by the Scan Map.
- Pointer x-position maps to a bucket index over the bar strip's width; outside positions clamp to the first or last bucket.
- The payload travels with `stats`, which the existing Scan Map reload path and scan-finished reload already refresh. No new endpoint or extra Inertia reload key.
- No chart dependency. The chart is plain HTML/CSS bars around 32px tall, using existing theme tokens.
- Week starts Monday, matching the Scan Map.
- Invalid or out-of-period timestamps are ignored by the bucketing helper.

## Approaches considered

- **A (chosen):** send range timestamps with `stats` and bucket in the browser. Keeps local time and DST correct without extra timezone plumbing.
- **B (rejected):** server returns pre-bucketed counts. The server would work in UTC or need bucket boundaries/timezone from the browser — more machinery and edge cases for a tiny strip.
- A charting library was rejected; inline bars cover one minimal strip without a new dependency.
- Two cards everywhere was chosen over mobile-only grouping: it keeps one DOM structure and gives the chart enough width on desktop too. A three-card split added vertical space without a clear benefit.
