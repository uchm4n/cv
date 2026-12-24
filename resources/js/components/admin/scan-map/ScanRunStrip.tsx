import { useConnectionStatus } from '@laravel/echo-react';

import { ManualBrowserHelp, hasManualAuthMarker } from '@/components/admin/RemoteBrowserLink';
import { Badge } from '@/components/ui/badge';
import { cn } from '@/lib/utils';
import type { ScanRunCard } from '@/types';

interface ScanRunStripProps {
    runs: ScanRunCard[];
    serverMode?: boolean;
    remoteBrowserUrl?: string | null;
}

const statusLabel: Record<string, string> = {
    queued: 'Queued',
    running: 'Running',
    completed: 'Completed',
    failed: 'Failed',
};

function statusClass(status: string): string {
    switch (status) {
        case 'running':
            return 'border-sky-300/60 bg-sky-50 text-sky-950 dark:border-sky-700/50 dark:bg-sky-950/30 dark:text-sky-100';
        case 'completed':
            return 'border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100';
        case 'failed':
            return 'border-destructive/30 bg-destructive/10 text-destructive';
        default:
            return 'border-border bg-muted/60 text-muted-foreground';
    }
}

export function ScanRunStripView({
    runs,
    connection = 'connected',
    serverMode = false,
    remoteBrowserUrl = null,
}: ScanRunStripProps & { connection?: string }) {
    const active = runs.filter((run) => run.status === 'queued' || run.status === 'running');
    const visible = active.length > 0 ? active : runs.slice(0, 1);

    return (
        <div className="rounded-md border border-border/70" aria-live="polite">
            <div className="flex items-center justify-between gap-2 border-b border-border/70 px-3 py-1.5 text-xs">
                <span className="font-medium">Scan runs</span>
                <Badge variant="outline" className="text-[10px] font-normal">
                    {connection === 'connected' ? 'Live' : 'Reconnecting…'}
                </Badge>
            </div>

            {visible.length === 0 && <p className="px-3 py-2 text-xs text-muted-foreground">No scans yet.</p>}

            {visible.map((run) => (
                <div
                    key={run.scan_run_id}
                    className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-border/50 px-3 py-2 text-xs last:border-b-0"
                >
                    <span
                        className={cn(
                            'inline-flex items-center rounded border px-1.5 py-0.5 text-[10px] font-semibold',
                            statusClass(run.status),
                        )}
                    >
                        {statusLabel[run.status] ?? run.status}
                    </span>
                    <span className="text-muted-foreground">
                        {run.input.length} URL{run.input.length === 1 ? '' : 's'}
                    </span>
                    <span>
                        {run.counts.evaluated} evaluated · {run.counts.skipped} skipped · {run.counts.failed} failed
                        {run.counts.duplicates > 0 ? ` · ${run.counts.duplicates} duplicate` : ''}
                    </span>
                    <span className="ml-auto text-muted-foreground">
                        {new Date(run.created_at).toLocaleTimeString()}
                    </span>
                    {run.error && (
                        <p
                            className={cn(
                                'w-full rounded px-2 py-1',
                                run.status === 'completed' && hasManualAuthMarker(run.error)
                                    ? 'bg-amber-50 text-amber-950 dark:bg-amber-950/30 dark:text-amber-100'
                                    : 'bg-destructive/10 text-destructive',
                            )}
                        >
                            {run.error}
                        </p>
                    )}
                    {serverMode && run.error && hasManualAuthMarker(run.error) && (
                        <ManualBrowserHelp
                            situation="sign_in"
                            serverMode={serverMode}
                            remoteBrowserUrl={remoteBrowserUrl}
                            siteUrl={run.input.length === 1 ? run.input[0] : null}
                            className="w-full"
                        />
                    )}
                </div>
            ))}
        </div>
    );
}

export default function ScanRunStrip(props: ScanRunStripProps) {
    const connection = useConnectionStatus();

    return <ScanRunStripView {...props} connection={connection} />;
}
