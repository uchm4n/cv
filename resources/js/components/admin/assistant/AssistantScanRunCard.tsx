import { router, usePage } from '@inertiajs/react';
import { useConnectionStatus, useEcho } from '@laravel/echo-react';
import { useEffect, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { formatDateParam } from '@/components/admin/scan-map/helpers';
import { shouldRefreshOnReconnect } from '@/components/admin/scan-map/scan-run-helpers';
import { realtimeChannel } from '@/lib/realtime';
import type { ScanRunCard, ScanRunFrame, SharedData } from '@/types';

interface AssistantScanRunCardProps {
    run: ScanRunCard;
    userId: number;
}

const statusLabel: Record<string, string> = {
    queued: 'Queued',
    running: 'Running',
    completed: 'Completed',
    failed: 'Failed',
};

export default function AssistantScanRunCard({ run: initial, userId }: AssistantScanRunCardProps) {
    const [run, setRun] = useState(initial);
    const connection = useConnectionStatus();
    const previousConnection = useRef('connected');
    const { serverMode, realtime_audience } = usePage<SharedData>().props;

    useEcho<ScanRunFrame>(
        realtimeChannel('scan-runs', userId, serverMode, realtime_audience),
        'ScanRunStream',
        (frame) => {
            if (frame.run.scan_run_id === run.scan_run_id) {
                setRun(frame.run);
            }
        },
    );

    function load() {
        fetch(`/admin/scan-runs/${run.scan_run_id}`, { headers: { Accept: 'application/json' } })
            .then((response) => (response.ok ? response.json() : null))
            .then((next: ScanRunCard | null) => {
                if (next) {
                    setRun(next);
                }
            })
            .catch(() => undefined);
    }

    useEffect(() => {
        if (run.status === 'queued' || run.status === 'running') {
            load();
        }
    }, [run.scan_run_id, run.status]);

    useEffect(() => {
        if (shouldRefreshOnReconnect(previousConnection.current, connection)) {
            load();
        }

        previousConnection.current = connection;
    }, [connection]);

    return (
        <div className="rounded-md border border-border bg-card px-3 py-2 text-xs">
            <div className="flex items-center justify-between gap-2">
                <span className="font-medium">Scan run #{run.scan_run_id}</span>
                <Badge variant="outline">{statusLabel[run.status] ?? run.status}</Badge>
            </div>
            <p className="mt-1 text-muted-foreground">
                {run.input.length} URL{run.input.length === 1 ? '' : 's'} · {run.counts.evaluated} evaluated ·{' '}
                {run.counts.skipped} skipped · {run.counts.failed} failed
            </p>
            {run.error && <p className="mt-1 text-destructive">{run.error}</p>}
            <Button
                variant="link"
                size="sm"
                className="mt-1 h-auto p-0"
                onClick={() =>
                    router.get(
                        '/admin',
                        { view: 'day', date: formatDateParam(new Date(run.created_at)) },
                        { preserveScroll: true, preserveState: true },
                    )
                }
            >
                View on map
            </Button>
        </div>
    );
}
