import type { ScanRunCard } from '@/types';

export function upsertRun(current: ScanRunCard[], incoming: ScanRunCard, limit = 10): ScanRunCard[] {
    const next = [incoming, ...current.filter((run) => run.scan_run_id !== incoming.scan_run_id)];

    return next.sort((a, b) => b.scan_run_id - a.scan_run_id).slice(0, limit);
}

export function hasActiveRun(runs: ScanRunCard[]): boolean {
    return runs.some((run) => run.status === 'queued' || run.status === 'running');
}

export function shouldRefreshOnReconnect(previous: string, next: string): boolean {
    return previous !== 'connected' && next === 'connected';
}
