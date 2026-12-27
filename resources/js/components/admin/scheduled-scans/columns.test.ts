import { describe, expect, it } from 'vite-plus/test';

import type { ScheduledItemCard } from '@/types';

import {
    evaluationState,
    formatFetchedAt,
    formatTimeAgo,
    isFresh,
    matchDotClass,
    scoreTone,
    sourceColumns,
    splitMatches,
} from './columns';

describe('isFresh', () => {
    it('is fresh within the last hour', () => {
        expect(isFresh(new Date(Date.now() - 30 * 60 * 1000).toISOString())).toBe(true);
    });

    it('is not fresh after an hour', () => {
        expect(isFresh(new Date(Date.now() - 2 * 60 * 60 * 1000).toISOString())).toBe(false);
    });

    it('is not fresh without a fetched_at', () => {
        expect(isFresh(null)).toBe(false);
    });
});

describe('evaluationState', () => {
    const item: ScheduledItemCard = {
        id: 1,
        url: 'https://example.com/job',
        title: 'Rust Dev',
        company: null,
        location: null,
        description: null,
        salary: null,
        score: null,
        metadata: {},
        metadata_truncated: false,
        posted_at: null,
        status: 'fetched',
        error: null,
        evaluated_at: null,
        evaluation_started_at: new Date(Date.now() - 4 * 60 * 1000).toISOString(),
        fetched_at: null,
        matched_tags: [],
    };

    it('compares elapsed time against the supplied timeout', () => {
        expect(evaluationState(item, 5 * 60 * 1000)).toBe('evaluating');
        expect(evaluationState(item, 3 * 60 * 1000)).toBe('stalled');
    });
});

describe('formatFetchedAt', () => {
    it('formats as YYYY-MM-DD HH:mm in 24-hour local time', () => {
        const local = new Date(2026, 11, 11, 2, 22);

        expect(formatFetchedAt(local.toISOString())).toBe('2026-12-11 02:22');
    });

    it('shows an em dash for an invalid date', () => {
        expect(formatFetchedAt('not-a-date')).toBe('—');
    });
});

describe('formatTimeAgo', () => {
    const now = new Date(2026, 11, 11, 12, 0, 0).getTime();
    const ago = (ms: number) => new Date(now - ms).toISOString();

    it('formats seconds, minutes, hours, and days', () => {
        expect(formatTimeAgo(ago(30 * 1000), now)).toBe('30s ago');
        expect(formatTimeAgo(ago(5 * 60 * 1000), now)).toBe('5m ago');
        expect(formatTimeAgo(ago(2 * 60 * 60 * 1000), now)).toBe('2h ago');
        expect(formatTimeAgo(ago(24 * 60 * 60 * 1000), now)).toBe('1d ago');
    });

    it('formats months and years', () => {
        expect(formatTimeAgo(ago(45 * 24 * 60 * 60 * 1000), now)).toBe('1mo ago');
        expect(formatTimeAgo(ago(400 * 24 * 60 * 60 * 1000), now)).toBe('1y ago');
    });

    it('clamps future dates to 0s ago', () => {
        expect(formatTimeAgo(ago(-5 * 60 * 1000), now)).toBe('0s ago');
    });

    it('shows an em dash for an invalid date', () => {
        expect(formatTimeAgo('not-a-date', now)).toBe('—');
    });
});

describe('matchDotClass', () => {
    it('starts at sky-500 for one match and darkens per additional match', () => {
        expect(matchDotClass(1)).toBe('bg-sky-500');
        expect(matchDotClass(2)).toBe('bg-sky-600');
        expect(matchDotClass(3)).toBe('bg-blue-800');
    });

    it('caps at the darkest step', () => {
        expect(matchDotClass(99)).toBe('bg-red-900');
    });
});

describe('splitMatches', () => {
    it('returns one non-match segment without tags', () => {
        expect(splitMatches('Rust Dev', [])).toEqual([{ text: 'Rust Dev', match: false }]);
    });

    it('marks every occurrence case-insensitively', () => {
        expect(splitMatches('Rust dev, rust remote', ['rust'])).toEqual([
            { text: 'Rust', match: true },
            { text: ' dev, ', match: false },
            { text: 'rust', match: true },
            { text: ' remote', match: false },
        ]);
    });

    it('prefers the longest overlapping tag', () => {
        expect(splitMatches('Rust Dev', ['rust', 'rust dev'])).toEqual([{ text: 'Rust Dev', match: true }]);
    });

    it('treats regex characters literally', () => {
        expect(splitMatches('C++ and C#', ['C++'])).toEqual([
            { text: 'C++', match: true },
            { text: ' and C#', match: false },
        ]);
    });

    it('returns no segments for empty text', () => {
        expect(splitMatches('', ['rust'])).toEqual([]);
    });
});

describe('scoreTone', () => {
    it('matches the decision palette thresholds', () => {
        expect(scoreTone(5)).toContain('emerald');
        expect(scoreTone(4)).toContain('emerald');
        expect(scoreTone(3.9)).toContain('sky');
        expect(scoreTone(3.5)).toContain('sky');
        expect(scoreTone(3.4)).toContain('amber');
        expect(scoreTone(3)).toContain('amber');
        expect(scoreTone(2.9)).toContain('muted');
    });
});

describe('sourceColumns score column', () => {
    const handlers = { onEvaluate: () => {}, onView: () => {} };

    function keys(includeScore: boolean) {
        return sourceColumns(handlers, null, 300_000, includeScore).map(
            (column) => column.id ?? (column as { accessorKey?: string }).accessorKey,
        );
    }

    it('omits score from the new table', () => {
        expect(keys(false)).not.toContain('score');
    });

    it('places score directly after description in the evaluated table', () => {
        const order = keys(true);
        expect(order.indexOf('score')).toBe(order.indexOf('description') + 1);
    });
});
