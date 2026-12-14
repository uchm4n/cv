import { describe, expect, it } from 'vite-plus/test';

import type { ScanRunCard, ScanRunStatus } from '@/types';

import { hasActiveRun, shouldRefreshOnReconnect, upsertRun } from './scan-run-helpers';

function run(id: number, status: ScanRunStatus = 'queued'): ScanRunCard {
    return {
        scan_run_id: id,
        cv_id: 1,
        status,
        input: [],
        force: false,
        max_jobs: 20,
        counts: { evaluated: 0, skipped: 0, failed: 0, duplicates: 0 },
        error: null,
        created_at: '2026-12-06T10:00:00Z',
        started_at: null,
        finished_at: null,
    };
}

describe('upsertRun', () => {
    it('replaces an existing run by id', () => {
        const runs = upsertRun([run(2), run(1)], run(2, 'completed'));
        expect(runs).toHaveLength(2);
        expect(runs[0].status).toBe('completed');
    });

    it('prepends a new run and keeps newest first', () => {
        const runs = upsertRun([run(2)], run(3));
        expect(runs.map((item) => item.scan_run_id)).toEqual([3, 2]);
    });

    it('caps the list at ten', () => {
        const runs = upsertRun([], run(11));
        const filled = Array.from({ length: 10 }, (_, index) => run(10 - index));
        const result = upsertRun([...filled, run(0)], run(11));
        expect(result).toHaveLength(10);
        expect(result[0].scan_run_id).toBe(11);
        expect(runs).toHaveLength(1);
    });
});

describe('hasActiveRun', () => {
    it('is true only for queued or running runs', () => {
        expect(hasActiveRun([run(1, 'queued')])).toBe(true);
        expect(hasActiveRun([run(1, 'running')])).toBe(true);
        expect(hasActiveRun([run(1, 'completed'), run(2, 'failed')])).toBe(false);
    });
});

describe('shouldRefreshOnReconnect', () => {
    it('refreshes only when reconnecting to connected', () => {
        expect(shouldRefreshOnReconnect('reconnecting', 'connected')).toBe(true);
        expect(shouldRefreshOnReconnect('connecting', 'connected')).toBe(true);
        expect(shouldRefreshOnReconnect('connected', 'connected')).toBe(false);
        expect(shouldRefreshOnReconnect('connected', 'reconnecting')).toBe(false);
    });
});
