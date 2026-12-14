import { describe, expect, it } from 'vite-plus/test';

import type { PipelineCard } from '@/types';

import {
    canTailor,
    clusterByGap,
    formatDateParam,
    groupByDay,
    groupByHost,
    initialCalendarDate,
    parseDateParam,
    pipelineCardText,
    shiftDate,
    viewRange,
} from './helpers';

function card(id: number, displayAt: string, host = 'example.com'): PipelineCard {
    return { pipeline_id: id, display_at: displayAt, host } as PipelineCard;
}

describe('viewRange', () => {
    it('returns local midnight for a day', () => {
        const { from, to } = viewRange('day', new Date(2026, 11, 6, 15, 30));
        expect([from.getFullYear(), from.getMonth(), from.getDate(), from.getHours()]).toEqual([2026, 11, 6, 0]);
        expect(to.getTime() - from.getTime()).toBe(24 * 60 * 60 * 1000);
    });

    it('starts weeks on Monday', () => {
        const { from, to } = viewRange('week', new Date(2026, 11, 6, 15, 30));
        expect([from.getDay(), from.getDate()]).toEqual([1, 30]);
        expect(to.getDate()).toBe(7);
    });

    it('starts months on the first', () => {
        const { from, to } = viewRange('month', new Date(2026, 11, 6, 15, 30));
        expect(from.getDate()).toBe(1);
        expect(to.getMonth()).toBe(0);
        expect(to.getFullYear()).toBe(2027);
    });
});

describe('formatDateParam', () => {
    it('uses local components and pads', () => {
        expect(formatDateParam(new Date(2026, 0, 2, 23, 0))).toBe('2026-01-02');
    });
});

describe('parseDateParam', () => {
    it('parses the local calendar date', () => {
        const date = parseDateParam('2026-12-06');
        expect([date.getFullYear(), date.getMonth(), date.getDate()]).toEqual([2026, 11, 6]);
        expect(date.getHours()).toBe(0);
    });
});

describe('shiftDate', () => {
    it('moves by one day, one week, or one month', () => {
        const date = new Date(2026, 11, 6, 15, 0);
        expect(formatDateParam(shiftDate('day', date, 1))).toBe('2026-12-07');
        expect(formatDateParam(shiftDate('week', date, 1))).toBe('2026-12-13');
        expect(formatDateParam(shiftDate('month', date, 1))).toBe('2027-01-01');
        expect(formatDateParam(shiftDate('month', date, -1))).toBe('2026-11-01');
    });

    it('does not skip short months at month end', () => {
        expect(formatDateParam(shiftDate('month', new Date(2026, 0, 31), 1))).toBe('2026-02-01');
        expect(formatDateParam(shiftDate('month', new Date(2026, 2, 31), 1))).toBe('2026-04-01');
        expect(formatDateParam(shiftDate('month', new Date(2026, 11, 31), 1))).toBe('2027-01-01');
    });
});

describe('initialCalendarDate', () => {
    it('uses the browser date when no date was provided', () => {
        const date = initialCalendarDate(false, '2020-01-01');
        expect(formatDateParam(date)).toBe(formatDateParam(new Date()));
    });

    it('uses the provided date when present', () => {
        expect(formatDateParam(initialCalendarDate(true, '2020-01-01'))).toBe('2020-01-01');
    });
});

describe('pipelineCardText', () => {
    it('shows the host and status when a failed card has no payload', () => {
        const text = pipelineCardText({
            ...card(1, '2026-12-06T10:00:00Z'),
            title: null,
            company: null,
            status: 'failed',
        });

        expect(text.title).toBe('example.com');
        expect(text.subtitle).toBe('');
        expect(text.status).toBe('failed');
    });

    it('shows company, host, and no status for a scored card', () => {
        const text = pipelineCardText({
            ...card(1, '2026-12-06T10:00:00Z'),
            title: 'Rust Engineer',
            company: 'Acme',
            status: 'evaluated',
        });

        expect(text.title).toBe('Rust Engineer');
        expect(text.subtitle).toBe('Acme · example.com');
        expect(text.status).toBeNull();
    });
});

describe('groupByDay', () => {
    it('groups entries by local date', () => {
        const groups = groupByDay([card(1, new Date(2026, 11, 6, 10, 0).toISOString())]);
        expect([...groups.keys()]).toEqual(['2026-12-06']);
    });
});

describe('groupByHost', () => {
    it('groups entries by host', () => {
        const groups = groupByHost([card(1, '2026-12-06T10:00:00Z'), card(2, '2026-12-06T11:00:00Z', 'jobs.lever.co')]);
        expect([...groups.keys()]).toEqual(['example.com', 'jobs.lever.co']);
    });
});

describe('canTailor', () => {
    it('requires an evaluated pipeline with a scan', () => {
        expect(canTailor('evaluated', true)).toBe(true);
        expect(canTailor('evaluated', false)).toBe(false);
        expect(canTailor('fetched', true)).toBe(false);
        expect(canTailor('skipped', true)).toBe(false);
    });
});

describe('clusterByGap', () => {
    it('keeps close entries together and separates distant ones', () => {
        const clusters = clusterByGap(
            [card(1, '2026-12-06T10:00:00Z'), card(2, '2026-12-06T10:05:00Z'), card(3, '2026-12-06T10:40:00Z')],
            20,
        );

        expect(clusters).toHaveLength(2);
        expect(clusters[0].items.map((item) => item.pipeline_id)).toEqual([1, 2]);
        expect(clusters[1].items.map((item) => item.pipeline_id)).toEqual([3]);
    });
});
