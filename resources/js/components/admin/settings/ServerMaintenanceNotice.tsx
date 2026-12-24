import { useEffect, useState } from 'react';

import type { ServerMaintenanceView } from './preferences';
import { pendingMaintenanceLabel, pendingMaintenanceNotice, refreshServerMaintenanceNotice } from './workspaceTransfer';

export default function ServerMaintenanceNotice({ initial = null }: { initial?: ServerMaintenanceView | null }) {
    const [view, setView] = useState<ServerMaintenanceView | null>(initial);

    useEffect(() => {
        let stopped = false;
        let controller: AbortController | null = null;
        const load = () => {
            controller?.abort();
            const next = new AbortController();
            controller = next;
            refreshServerMaintenanceNotice(next.signal)
                .then((value) => {
                    if (!stopped && !next.signal.aborted) {
                        setView(value);
                    }
                })
                .catch((reason: unknown) => {
                    if (stopped || (reason instanceof Error && reason.name === 'AbortError')) {
                        return;
                    }
                });
        };
        load();
        const onVisibility = () => {
            if (document.visibilityState === 'visible') {
                load();
            }
        };
        window.addEventListener('focus', load);
        document.addEventListener('visibilitychange', onVisibility);
        return () => {
            stopped = true;
            controller?.abort();
            window.removeEventListener('focus', load);
            document.removeEventListener('visibilitychange', onVisibility);
        };
    }, []);

    const cleanupPending = view?.credential_cleanup_pending === true;
    if (!view || (!view.last_result && !view.pending && !cleanupPending)) {
        return null;
    }

    return (
        <div role="status" aria-live="polite" className="mb-6 space-y-1 rounded-md border p-4 text-sm">
            <p className="font-medium">
                {view.pending
                    ? pendingMaintenanceLabel(view.pending)
                    : cleanupPending
                      ? 'Workspace credential cleanup pending'
                      : 'Last maintenance result'}
            </p>
            {view.pending && <p className="text-muted-foreground">{pendingMaintenanceNotice(view.pending)}</p>}
            {cleanupPending && (
                <p className="text-muted-foreground">
                    CV is still retrying removal of the previous workspace&apos;s saved AI credential. Workspace imports
                    stay blocked until cleanup finishes.
                </p>
            )}
            {!view.pending && view.last_result && <p className="text-muted-foreground">{view.last_result.message}</p>}
        </div>
    );
}
