import { describe, expect, it } from 'vite-plus/test';

import {
    DEFAULT_SCAN_INTERVAL_SECONDS,
    SCAN_INTERVALS,
    describeScanInterval,
    formatScanInterval,
    nextScanRefreshSeconds,
    scanIntervalIndex,
    scanRefreshSeconds,
    type ScanRefreshSource,
} from './scan-intervals';

describe('scan intervals', () => {
    it('lists the supported preset values in order', () => {
        expect(SCAN_INTERVALS).toEqual([30, 60, 120, 300, 900, 1800, 3600, 7200, 18000, 43200, 86400]);
        expect(DEFAULT_SCAN_INTERVAL_SECONDS).toBe(300);
        expect(SCAN_INTERVALS[scanIntervalIndex(DEFAULT_SCAN_INTERVAL_SECONDS)]).toBe(300);
    });

    it('formats compact labels for group headers', () => {
        expect(formatScanInterval(30)).toBe('30s');
        expect(formatScanInterval(60)).toBe('1m');
        expect(formatScanInterval(300)).toBe('5m');
        expect(formatScanInterval(3600)).toBe('1h');
        expect(formatScanInterval(43200)).toBe('12h');
        expect(formatScanInterval(86400)).toBe('1d');
    });

    it('describes the interval for the settings slider', () => {
        expect(describeScanInterval(30)).toBe('Every 30 seconds');
        expect(describeScanInterval(300)).toBe('Every 5 minutes');
        expect(describeScanInterval(3600)).toBe('Every 1 hour');
        expect(describeScanInterval(86400)).toBe('Every 1 day');
    });

    it('finds each preset and falls back to the default for unknown values', () => {
        SCAN_INTERVALS.forEach((seconds, index) => {
            expect(scanIntervalIndex(seconds)).toBe(index);
        });
        expect(scanIntervalIndex(45)).toBe(scanIntervalIndex(300));
    });
});

describe('scan refresh timing', () => {
    const now = Date.parse('2026-12-29T12:00:00Z');

    function source(enabled: boolean, intervalSeconds: number, lastFetchedAt: string | null): ScanRefreshSource {
        return {
            enabled,
            last_fetched_at: lastFetchedAt,
            settings: { scan_interval_seconds: intervalSeconds },
        };
    }

    it('waits one interval plus 60 seconds after the last fetch', () => {
        expect(scanRefreshSeconds(30, '2026-12-29T11:59:00Z', now)).toBe(30);
        expect(scanRefreshSeconds(300, '2026-12-29T11:59:30Z', now)).toBe(330);
        expect(scanRefreshSeconds(3600, '2026-12-29T11:30:00Z', now)).toBe(1860);
    });

    it('retries after 60 seconds when a source has never fetched or is overdue', () => {
        expect(scanRefreshSeconds(300, null, now)).toBe(60);
        expect(scanRefreshSeconds(300, '2026-12-29T11:50:00Z', now)).toBe(60);
        expect(scanRefreshSeconds(300, 'not-a-date', now)).toBe(60);
    });

    it('caps intervals longer than an hour at a 60 minute wait for freshness', () => {
        expect(scanRefreshSeconds(7200, '2026-12-29T11:30:00Z', now)).toBe(1800);
        expect(scanRefreshSeconds(86400, '2026-12-29T11:30:00Z', now)).toBe(1800);
    });

    it('keeps polling hourly while waiting for a long-interval scan', () => {
        const lastFetched = '2026-12-29T09:00:00Z';

        expect(scanRefreshSeconds(86400, lastFetched, Date.parse('2026-12-29T12:30:00Z'))).toBe(1800);
        expect(scanRefreshSeconds(86400, lastFetched, Date.parse('2026-12-29T13:00:00Z'))).toBe(3600);
    });

    it('retries after 60 seconds once the long interval itself is overdue', () => {
        expect(scanRefreshSeconds(86400, '2026-12-28T12:00:00Z', Date.parse('2026-12-29T12:01:00Z'))).toBe(60);
    });

    it('picks the earliest refresh among enabled sources and skips disabled ones', () => {
        const dueSoon = source(true, 30, '2026-12-29T11:59:00Z');
        const dueLater = source(true, 3600, '2026-12-29T11:00:00Z');
        const disabled = source(false, 30, '2026-12-29T11:59:50Z');

        expect(nextScanRefreshSeconds([dueLater, disabled, dueSoon], now)).toBe(30);
        expect(nextScanRefreshSeconds([disabled], now)).toBeNull();
        expect(nextScanRefreshSeconds([], now)).toBeNull();
    });

    it('uses the 60 second retry when an enabled source has never fetched', () => {
        const neverFetched = source(true, 86400, null);
        const waiting = source(true, 300, '2026-12-29T11:59:30Z');

        expect(nextScanRefreshSeconds([waiting, neverFetched], now)).toBe(60);
    });
});
