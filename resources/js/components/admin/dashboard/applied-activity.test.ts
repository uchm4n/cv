import { describe, expect, it } from 'vite-plus/test';

import { bucketIndexAt, buildAppliedActivity, nextActiveBucket, validActiveIndex } from './applied-activity';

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
        expect(activity.buckets[16].tooltip).toBe(`${shortDate.format(new Date(2026, 11, 17))} · 2 applications`);
        expect(
            activity.buckets.filter((bucket) => bucket.shortLabel !== '').map((bucket) => bucket.shortLabel),
        ).toEqual(['1', '8', '15', '22', '29']);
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

describe('validActiveIndex', () => {
    it('rejects an index that no longer exists in the current bucket list', () => {
        expect(validActiveIndex(30, 7)).toBeNull();
        expect(validActiveIndex(-1, 7)).toBeNull();
        expect(validActiveIndex(null, 7)).toBeNull();
    });

    it('keeps an index inside the current bucket list', () => {
        expect(validActiveIndex(0, 7)).toBe(0);
        expect(validActiveIndex(6, 7)).toBe(6);
    });
});
