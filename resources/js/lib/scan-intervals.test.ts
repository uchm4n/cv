import { describe, expect, it } from 'vite-plus/test';

import {
    DEFAULT_SCAN_INTERVAL_SECONDS,
    SCAN_INTERVALS,
    describeScanInterval,
    formatScanInterval,
    scanIntervalIndex,
    scanPollSeconds,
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

    it('clamps polling to between 10 seconds and 5 minutes', () => {
        expect(scanPollSeconds(30)).toBe(30);
        expect(scanPollSeconds(5)).toBe(10);
        expect(scanPollSeconds(86400)).toBe(300);
    });
});
