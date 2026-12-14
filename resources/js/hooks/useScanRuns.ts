import { useConnectionStatus, useEcho } from '@laravel/echo-react';
import { useEffect, useRef, useState } from 'react';

import type { ScanRunCard, ScanRunFrame } from '@/types';

import { hasActiveRun, shouldRefreshOnReconnect, upsertRun } from '@/components/admin/scan-map/scan-run-helpers';

export function useScanRuns(initialRuns: ScanRunCard[], userId: number, onFinished: () => void) {
    const [runs, setRuns] = useState(initialRuns);
    const finished = useRef(onFinished);
    finished.current = onFinished;
    const connection = useConnectionStatus();
    const previousConnection = useRef(connection);

    useEffect(() => {
        setRuns(initialRuns);
    }, [initialRuns]);

    useEffect(() => {
        if (shouldRefreshOnReconnect(previousConnection.current, connection)) {
            finished.current();
        }

        previousConnection.current = connection;
    }, [connection]);

    useEcho<ScanRunFrame>(`scan-runs.${userId}`, 'ScanRunStream', (frame) => {
        setRuns((current) => upsertRun(current, frame.run));

        if (frame.type === 'completed' || frame.type === 'failed') {
            finished.current();
        }
    });

    return { runs, hasActiveRun: hasActiveRun(runs) };
}
