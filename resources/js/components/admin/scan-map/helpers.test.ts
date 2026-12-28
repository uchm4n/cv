import { describe, expect, it } from 'vite-plus/test';

import type { PipelineCard } from '@/types';

import { pipelineDotTone } from './PipelineBlock';

import {
    canTailor,
    clusterByGap,
    formatDateParam,
    groupByDay,
    groupByHost,
    initialCalendarDate,
    markPipelineApplied,
    monthGridDays,
    parseDateParam,
    pipelineCardText,
    pipelineCountLabel,
    shiftDate,
    viewRange,
} from './helpers';

function card(id: number, displayAt: string, host = 'example.com'): PipelineCard {
    return { pipeline_id: id, display_at: displayAt, host } as PipelineCard;
}

function requestUrl(input: RequestInfo | URL): string {
    if (typeof input === 'string') {
        return input;
    }

    return input instanceof URL ? input.href : input.url;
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

describe('markPipelineApplied', () => {
    it('PUTs the applied state with the XSRF token and returns the timestamp', async () => {
        const originalFetch = globalThis.fetch;
        const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
        Object.defineProperty(globalThis, 'document', {
            value: { cookie: 'XSRF-TOKEN=xsrf-test-token' },
            configurable: true,
        });
        const calls: Array<{ url: string; init?: RequestInit }> = [];
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            calls.push({ url: requestUrl(input), init });
            return new Response(JSON.stringify({ applied_at: '2026-12-29T10:00:00Z' }), {
                status: 200,
                headers: { 'content-type': 'application/json' },
            });
        }) as typeof fetch;

        try {
            await expect(markPipelineApplied(42)).resolves.toBe('2026-12-29T10:00:00Z');
        } finally {
            globalThis.fetch = originalFetch;
            if (previousDocument) {
                Object.defineProperty(globalThis, 'document', previousDocument);
            } else {
                delete (globalThis as { document?: unknown }).document;
            }
        }

        expect(calls).toHaveLength(1);
        expect(calls[0].url).toBe('/admin/pipelines/42/applied');
        expect(calls[0].init?.method).toBe('PUT');
        expect(calls[0].init?.headers).toMatchObject({
            Accept: 'application/json',
            'X-XSRF-TOKEN': 'xsrf-test-token',
        });
    });

    it('surfaces the server message when the PUT fails', async () => {
        const originalFetch = globalThis.fetch;
        const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
        Object.defineProperty(globalThis, 'document', { value: { cookie: '' }, configurable: true });
        globalThis.fetch = (async () =>
            new Response(JSON.stringify({ message: 'Only evaluated jobs can be marked as applied.' }), {
                status: 422,
                headers: { 'content-type': 'application/json' },
            })) as typeof fetch;

        try {
            await expect(markPipelineApplied(42)).rejects.toThrow('Only evaluated jobs can be marked as applied.');
        } finally {
            globalThis.fetch = originalFetch;
            if (previousDocument) {
                Object.defineProperty(globalThis, 'document', previousDocument);
            } else {
                delete (globalThis as { document?: unknown }).document;
            }
        }
    });
});
