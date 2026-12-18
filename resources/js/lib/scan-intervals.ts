export const SCAN_INTERVALS = [30, 60, 120, 300, 900, 1800, 3600, 7200, 18000, 43200, 86400] as const;
export const DEFAULT_SCAN_INTERVAL_SECONDS = 300;
export const MAX_SCAN_POLL_SECONDS = 300;

const LABELS: Record<number, { compact: string; description: string }> = {
    30: { compact: '30s', description: '30 seconds' },
    60: { compact: '1m', description: '1 minute' },
    120: { compact: '2m', description: '2 minutes' },
    300: { compact: '5m', description: '5 minutes' },
    900: { compact: '15m', description: '15 minutes' },
    1800: { compact: '30m', description: '30 minutes' },
    3600: { compact: '1h', description: '1 hour' },
    7200: { compact: '2h', description: '2 hours' },
    18000: { compact: '5h', description: '5 hours' },
    43200: { compact: '12h', description: '12 hours' },
    86400: { compact: '1d', description: '1 day' },
};

export function formatScanInterval(seconds: number): string {
    return LABELS[seconds]?.compact ?? `${seconds}s`;
}

export function describeScanInterval(seconds: number): string {
    return `Every ${LABELS[seconds]?.description ?? `${seconds} seconds`}`;
}

export function scanIntervalIndex(seconds: number): number {
    const index = SCAN_INTERVALS.indexOf(seconds as (typeof SCAN_INTERVALS)[number]);

    return index === -1 ? SCAN_INTERVALS.indexOf(DEFAULT_SCAN_INTERVAL_SECONDS) : index;
}

export function scanPollSeconds(intervalSeconds: number): number {
    return Math.min(MAX_SCAN_POLL_SECONDS, Math.max(10, intervalSeconds));
}
