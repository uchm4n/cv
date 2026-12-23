import { useConnectionStatus, useEcho } from '@laravel/echo-react';
import { usePage } from '@inertiajs/react';
import { useEffect, useRef, useState } from 'react';

import { realtimeChannel } from '@/lib/realtime';
import type { ScanRunCard, ScanRunFrame, SharedData } from '@/types';

import { hasActiveRun, shouldRefreshOnReconnect, upsertRun } from '@/components/admin/scan-map/scan-run-helpers';

export function useScanRuns(initialRuns: ScanRunCard[], userId: number, onFinished: () => void) {
    const [runs, setRuns] = useState(initialRuns);
    const finished = useRef(onFinished);
    finished.current = onFinished;
    const connection = useConnectionStatus();
    const previousConnection = useRef(connection);
    const { serverMode, realtime_audience } = usePage<SharedData>().props;

    useEffect(() => {
        setRuns(initialRuns);
    }, [initialRuns]);

    useEffect(() => {
        if (shouldRefreshOnReconnect(previousConnection.current, connection)) {
            finished.current();
        }

        previousConnection.current = connection;
    }, [connection]);

    useEcho<ScanRunFrame>(
        realtimeChannel('scan-runs', userId, serverMode, realtime_audience),
        'ScanRunStream',
        (frame) => {
            setRuns((current) => upsertRun(current, frame.run));

            if (frame.type === 'completed' || frame.type === 'failed') {
                finished.current();
            }
        },
    );

    return { runs, hasActiveRun: hasActiveRun(runs) };
}
