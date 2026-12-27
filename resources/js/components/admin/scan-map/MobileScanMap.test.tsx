import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { PipelineCard, ScanMapData } from '@/types';

import MobileScanMap, { DaySheetEntries, closeDaySheet, openDaySheet } from './MobileScanMap';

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
        const earlierTime = timeFormat.format(new Date(localIso(9)));
        expect(html).toContain(earlierTime);
        expect(html).toContain(`aria-label="Earlier Role, Acme · jobs.example.com, apply, score 4.2, ${earlierTime}"`);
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
        const failedTime = timeFormat.format(new Date(localIso(11, 5)));

        expect(html).toContain(failedTime);
        expect(html).toContain(`aria-label="jobs.example.com, failed, ${failedTime}"`);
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
        entries.push(card({ pipeline_id: 5, title: 'One Job', decision: null, display_at: localIso(10, 0, 29) }));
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

describe('day sheet state', () => {
    const day = new Date(2026, 11, 7);

    it('keeps the day content while closing so the sheet does not blank during exit', () => {
        const closed = closeDaySheet(openDaySheet(day));

        expect(closed.open).toBe(false);
        expect(closed.day).toBe(day);
        expect(closeDaySheet(closed)).toBe(closed);
    });

    it('replaces the retained day when another day opens', () => {
        const other = new Date(2026, 11, 8);

        expect(openDaySheet(other)).toEqual({ day: other, open: true });
    });
});
