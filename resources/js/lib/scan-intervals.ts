export const SCAN_INTERVALS = [30, 60, 120, 300, 900, 1800, 3600, 7200, 18000, 43200, 86400] as const;
export const DEFAULT_SCAN_INTERVAL_SECONDS = 300;

const SCAN_REFRESH_BUFFER_SECONDS = 60;
const MAX_SCAN_REFRESH_SECONDS = 3600;

export interface ScanRefreshSource {
    enabled: boolean;
    last_fetched_at: string | null;
    settings: { scan_interval_seconds: number };
}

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

export function scanRefreshSeconds(intervalSeconds: number, lastFetchedAt: string | null, now: number): number {
    if (!lastFetchedAt) {
        return SCAN_REFRESH_BUFFER_SECONDS;
    }

    const lastFetched = Date.parse(lastFetchedAt);
    if (!Number.isFinite(lastFetched)) {
        return SCAN_REFRESH_BUFFER_SECONDS;
    }

    const scanDueAt = lastFetched + (intervalSeconds + SCAN_REFRESH_BUFFER_SECONDS) * 1000;
    if (scanDueAt <= now) {
        return SCAN_REFRESH_BUFFER_SECONDS;
    }

    if (intervalSeconds <= MAX_SCAN_REFRESH_SECONDS) {
        return Math.ceil((scanDueAt - now) / 1000);
    }

    const hourMs = MAX_SCAN_REFRESH_SECONDS * 1000;
    const freshnessAt = lastFetched + hourMs;
    if (freshnessAt > now) {
        return Math.ceil((freshnessAt - now) / 1000);
    }

    const intoHour = (now - freshnessAt) % hourMs;

    return Math.ceil((intoHour === 0 ? hourMs : hourMs - intoHour) / 1000);
}

export function nextScanRefreshSeconds(sources: readonly ScanRefreshSource[], now = Date.now()): number | null {
    const delays = sources
        .filter((source) => source.enabled)
        .map((source) => scanRefreshSeconds(source.settings.scan_interval_seconds, source.last_fetched_at, now));

    return delays.length === 0 ? null : Math.min(...delays);
}
