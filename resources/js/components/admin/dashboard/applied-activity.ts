import { formatDateParam, viewRange } from '@/components/admin/scan-map/helpers';
import type { ScanView } from '@/types';

export type ActivityKey = 'ArrowLeft' | 'ArrowRight' | 'Home' | 'End';

export interface AppliedBucket {
    key: string;
    count: number;
    shortLabel: string;
    tooltip: string;
}

export interface AppliedActivity {
    buckets: AppliedBucket[];
    total: number;
    caption: string;
    summary: string;
}

interface RawBucket {
    key: string;
    count: number;
    shortLabel: string;
    tooltipLabel: string;
    peakLabel: string;
}

const shortWeekday = new Intl.DateTimeFormat(undefined, { weekday: 'short' });
const longWeekday = new Intl.DateTimeFormat(undefined, { weekday: 'long' });

function pad(value: number): string {
    return String(value).padStart(2, '0');
}

function formatShortDate(date: Date, now: Date): string {
    const options: Intl.DateTimeFormatOptions = { month: 'short', day: 'numeric' };
    if (date.getFullYear() !== now.getFullYear()) {
        options.year = 'numeric';
    }

    return new Intl.DateTimeFormat(undefined, options).format(date);
}

function formatLongMonth(date: Date, now: Date): string {
    const options: Intl.DateTimeFormatOptions = { month: 'long' };
    if (date.getFullYear() !== now.getFullYear()) {
        options.year = 'numeric';
    }

    return new Intl.DateTimeFormat(undefined, options).format(date);
}

function applicationCount(count: number): string {
    return `${count} application${count === 1 ? '' : 's'}`;
}

function parseTimestamps(values: string[]): Date[] {
    return values.flatMap((value) => {
        const parsed = new Date(value);

        return Number.isNaN(parsed.getTime()) ? [] : [parsed];
    });
}

function incrementBuckets(buckets: RawBucket[], timestamps: Date[]): void {
    const byKey = new Map(buckets.map((bucket) => [bucket.key, bucket]));

    for (const timestamp of timestamps) {
        const bucket = byKey.get(formatDateParam(timestamp));

        if (bucket) {
            bucket.count += 1;
        }
    }
}

function buildDayBuckets(date: Date, timestamps: Date[]): RawBucket[] {
    const buckets = Array.from({ length: 24 }, (_, hour) => ({
        key: pad(hour),
        count: 0,
        shortLabel: hour % 6 === 0 ? pad(hour) : '',
        tooltipLabel: `${pad(hour)}:00–${pad((hour + 1) % 24)}:00`,
        peakLabel: `${pad(hour)}:00`,
    }));
    const selectedDay = formatDateParam(date);

    for (const timestamp of timestamps) {
        if (formatDateParam(timestamp) === selectedDay) {
            buckets[timestamp.getHours()].count += 1;
        }
    }

    return buckets;
}

function buildWeekBuckets(date: Date, timestamps: Date[], now: Date): RawBucket[] {
    const start = viewRange('week', date).from;
    const buckets = Array.from({ length: 7 }, (_, offset) => {
        const day = new Date(start.getFullYear(), start.getMonth(), start.getDate() + offset);

        return {
            key: formatDateParam(day),
            count: 0,
            shortLabel: shortWeekday.format(day),
            tooltipLabel: `${shortWeekday.format(day)}, ${formatShortDate(day, now)}`,
            peakLabel: longWeekday.format(day),
        };
    });

    incrementBuckets(buckets, timestamps);

    return buckets;
}

function buildMonthBuckets(date: Date, timestamps: Date[], now: Date): RawBucket[] {
    const year = date.getFullYear();
    const month = date.getMonth();
    const daysInMonth = new Date(year, month + 1, 0).getDate();
    const buckets = Array.from({ length: daysInMonth }, (_, index) => {
        const dayNumber = index + 1;
        const day = new Date(year, month, dayNumber);
        const label = formatShortDate(day, now);

        return {
            key: formatDateParam(day),
            count: 0,
            shortLabel: dayNumber === 1 || (dayNumber - 1) % 7 === 0 ? String(dayNumber) : '',
            tooltipLabel: label,
            peakLabel: label,
        };
    });

    incrementBuckets(buckets, timestamps);

    return buckets;
}

function periodPhrase(view: ScanView, date: Date, now: Date): string {
    if (view === 'day') {
        return formatDateParam(date) === formatDateParam(now) ? 'today' : `on ${formatShortDate(date, now)}`;
    }

    if (view === 'week') {
        const { from, to } = viewRange('week', date);

        return now >= from && now < to ? 'this week' : `in the week of ${formatShortDate(from, now)}`;
    }

    const sameMonth = date.getFullYear() === now.getFullYear() && date.getMonth() === now.getMonth();

    return sameMonth ? 'this month' : `in ${formatLongMonth(date, now)}`;
}

export function buildAppliedActivity(
    view: ScanView,
    date: Date,
    appliedInRange: string[],
    now: Date = new Date(),
): AppliedActivity {
    const timestamps = parseTimestamps(appliedInRange);
    const raw =
        view === 'day'
            ? buildDayBuckets(date, timestamps)
            : view === 'week'
              ? buildWeekBuckets(date, timestamps, now)
              : buildMonthBuckets(date, timestamps, now);
    const total = raw.reduce((sum, bucket) => sum + bucket.count, 0);
    const phrase = periodPhrase(view, date, now);
    const caption = total === 0 ? `No applications ${phrase}` : `${total} ${phrase}`;

    let summary = caption;

    if (total > 0) {
        const peak = raw.reduce((best, bucket) => (bucket.count > best.count ? bucket : best));
        summary = `${applicationCount(total)} ${phrase}, highest ${peak.count} ${view === 'day' ? 'at' : 'on'} ${peak.peakLabel}`;
    }

    return {
        buckets: raw.map((bucket) => ({
            key: bucket.key,
            count: bucket.count,
            shortLabel: bucket.shortLabel,
            tooltip: `${bucket.tooltipLabel} · ${applicationCount(bucket.count)}`,
        })),
        total,
        caption,
        summary,
    };
}

export function nextActiveBucket(current: number | null, key: ActivityKey, count: number): number | null {
    if (count <= 0) {
        return null;
    }

    if (current === null) {
        return key === 'ArrowRight' || key === 'Home' ? 0 : count - 1;
    }

    switch (key) {
        case 'ArrowLeft':
            return Math.max(0, current - 1);
        case 'ArrowRight':
            return Math.min(count - 1, current + 1);
        case 'Home':
            return 0;
        case 'End':
            return count - 1;
    }
}

export function validActiveIndex(index: number | null, count: number): number | null {
    if (index === null || index < 0 || index >= count) {
        return null;
    }

    return index;
}

export function bucketIndexAt(clientX: number, left: number, width: number, count: number): number {
    if (count <= 0 || width <= 0) {
        return 0;
    }

    return Math.min(count - 1, Math.max(0, Math.floor(((clientX - left) / width) * count)));
}
