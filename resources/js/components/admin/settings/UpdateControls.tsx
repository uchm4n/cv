import { useCallback, useEffect, useId, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';

import {
    fetchUpdate,
    serviceAction,
    updateAction,
    updateLabel,
    updateRetryAction,
    type UpdateView,
} from './preferences';

type PendingAction = 'check-updates' | 'download-update' | 'install-update' | 'dismiss-update';

const SUCCESS_MARKER_PREFIX = 'cv.update.success.';

function hasSeenUpdateSuccess(version: string): boolean {
    try {
        return window.localStorage.getItem(`${SUCCESS_MARKER_PREFIX}${version}`) !== null;
    } catch {
        return false;
    }
}

function rememberUpdateSuccess(version: string): void {
    try {
        window.localStorage.setItem(`${SUCCESS_MARKER_PREFIX}${version}`, '1');
    } catch {
        // Storage unavailable: still show the confirmed status in this mount.
    }
}

function httpStatus(reason: unknown): number | null {
    if (!(reason instanceof Error)) {
        return null;
    }
    const status = (reason as Error & { status?: unknown }).status;
    if (typeof status === 'number') {
        return status;
    }
    const match = /\((\d{3})\)/.exec(reason.message);
    return match ? Number(match[1]) : null;
}

function isAuthFailure(reason: unknown): boolean {
    const status = httpStatus(reason);
    return status === 401 || status === 403;
}

function actionErrorMessage(reason: unknown): string {
    const status = httpStatus(reason);
    if (status === 503) {
        return 'The update service is not available. Try again.';
    }
    if (status === 409) {
        return 'The update status changed or another maintenance operation is running. Refresh and try again.';
    }
    if (status === 422) {
        return 'The update request was not accepted. Refresh and try again.';
    }
    const message = reason instanceof Error ? reason.message : '';
    return message || 'The update action could not be started.';
}

function stalledMessage(action: PendingAction): string {
    switch (action) {
        case 'install-update':
            return 'CV has not restarted yet. You can try again.';
        case 'dismiss-update':
            return 'The update notification did not hide yet. Try again.';
        case 'download-update':
            return 'The download did not start yet. Try again.';
        case 'check-updates':
            return 'The update check did not finish yet. Try again.';
    }
}

export default function UpdateControls({ initial }: { initial?: UpdateView }) {
    const settings = initial !== undefined;
    const [view, setView] = useState<UpdateView | null>(initial ?? null);
    const [pending, setPending] = useState<PendingAction | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);
    const [pollError, setPollError] = useState<string | null>(null);
    const [stopped, setStopped] = useState(false);
    const [visible, setVisible] = useState(
        () => typeof document === 'undefined' || document.visibilityState !== 'hidden',
    );
    const [successVersion, setSuccessVersion] = useState<string | null>(null);
    const labelId = useId();

    const viewRef = useRef<UpdateView | null>(initial ?? null);
    const pendingRef = useRef<PendingAction | null>(null);
    const pendingTokenRef = useRef(0);
    const pendingAcceptedRef = useRef(false);
    const pendingSinceRef = useRef(0);
    const pendingBaselineRef = useRef('');
    const stoppedRef = useRef(false);
    const mountedRef = useRef(true);
    const requestIdRef = useRef(0);
    const abortRef = useRef<AbortController | null>(null);
    const inFlightRef = useRef(false);

    const clearPending = useCallback(() => {
        pendingTokenRef.current += 1;
        pendingRef.current = null;
        pendingAcceptedRef.current = false;
        pendingSinceRef.current = 0;
        setPending(null);
        pendingBaselineRef.current = '';
    }, []);

    const applyView = useCallback(
        (next: UpdateView) => {
            const previous = viewRef.current;
            const nextKey = JSON.stringify(next);
            viewRef.current = next;
            setView(next);
            setPollError(null);
            if (previous && JSON.stringify(previous) !== nextKey) {
                setActionError(null);
            }

            if (next.phase === 'installed' && !hasSeenUpdateSuccess(next.installed_version)) {
                rememberUpdateSuccess(next.installed_version);
                setSuccessVersion(next.installed_version);
            }

            const waiting = pendingRef.current;
            if (!waiting) {
                return;
            }
            // Until the command POST is accepted, polls must not clear pending
            // or a duplicate click could start a second command.
            if (!pendingAcceptedRef.current) {
                return;
            }
            if (nextKey !== pendingBaselineRef.current) {
                clearPending();
            } else if (Date.now() - pendingSinceRef.current >= 10_000) {
                clearPending();
                setActionError(stalledMessage(waiting));
            }
        },
        [clearPending],
    );

    const isRestarting = useCallback(
        () => pendingRef.current === 'install-update' || viewRef.current?.phase === 'installing',
        [],
    );

    const refresh = useCallback(
        async (force = false) => {
            if (stoppedRef.current || !mountedRef.current) {
                return;
            }
            if (inFlightRef.current) {
                if (!force) {
                    return;
                }
                abortRef.current?.abort();
            }
            const id = ++requestIdRef.current;
            const controller = new AbortController();
            abortRef.current = controller;
            inFlightRef.current = true;
            try {
                const next = await fetchUpdate(controller.signal);
                if (controller.signal.aborted || id !== requestIdRef.current || !mountedRef.current) {
                    return;
                }
                applyView(next);
            } catch (reason) {
                if (controller.signal.aborted || id !== requestIdRef.current || !mountedRef.current) {
                    return;
                }
                if (isAuthFailure(reason) || httpStatus(reason) === 404) {
                    clearPending();
                    stoppedRef.current = true;
                    setStopped(true);
                    return;
                }
                if (isRestarting()) {
                    return;
                }
                setPollError('Could not refresh update status. Check your connection and try again.');
            } finally {
                if (id === requestIdRef.current) {
                    inFlightRef.current = false;
                    abortRef.current = null;
                }
            }
        },
        [applyView, clearPending, isRestarting],
    );

    const runAction = useCallback(
        async (action: PendingAction) => {
            if (pendingRef.current || stoppedRef.current || !mountedRef.current) {
                return;
            }
            const current = viewRef.current;
            const version = current?.update?.version;
            if (action !== 'check-updates' && !version) {
                return;
            }
            const token = ++pendingTokenRef.current;
            pendingRef.current = action;
            pendingAcceptedRef.current = false;
            pendingSinceRef.current = 0;
            pendingBaselineRef.current = current ? JSON.stringify(current) : '';
            setPending(action);
            setActionError(null);
            try {
                if (action === 'check-updates') {
                    await serviceAction(action);
                } else {
                    await serviceAction(action, { update_version: version! });
                }
            } catch (reason) {
                if (!mountedRef.current || pendingTokenRef.current !== token) {
                    return;
                }
                clearPending();
                if (isAuthFailure(reason)) {
                    stoppedRef.current = true;
                    setStopped(true);
                    return;
                }
                setActionError(actionErrorMessage(reason));
                return;
            }
            if (!mountedRef.current || pendingTokenRef.current !== token) {
                return;
            }
            pendingAcceptedRef.current = true;
            pendingSinceRef.current = Date.now();
            await refresh(true);
        },
        [clearPending, refresh],
    );

    useEffect(() => {
        void refresh();
        const onFocus = () => {
            void refresh();
        };
        const onVisibility = () => {
            const nowVisible = document.visibilityState === 'visible';
            setVisible(nowVisible);
            if (nowVisible) {
                void refresh();
            }
        };
        window.addEventListener('focus', onFocus);
        document.addEventListener('visibilitychange', onVisibility);
        return () => {
            window.removeEventListener('focus', onFocus);
            document.removeEventListener('visibilitychange', onVisibility);
        };
    }, [refresh]);

    const fastPolling =
        pending !== null || view?.phase === 'checking' || view?.phase === 'downloading' || view?.phase === 'installing';

    useEffect(() => {
        if (stopped || !visible) {
            return;
        }
        const timer = window.setInterval(
            () => {
                void refresh();
            },
            fastPolling ? 1000 : 30_000,
        );
        return () => window.clearInterval(timer);
    }, [stopped, visible, fastPolling, refresh]);

    useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            requestIdRef.current += 1;
            abortRef.current?.abort();
            inFlightRef.current = false;
        };
    }, []);

    if (!view) {
        return null;
    }

    const label =
        pending === 'install-update' && view.phase !== 'failed' && view.phase !== 'installed'
            ? 'Restarting CV to finish the update…'
            : updateLabel(view);
    const notice = view.update;
    const failure = view.phase === 'failed' ? view.failure : null;
    const primaryAction = updateAction(view);
    const retryAction = updateRetryAction(view);
    const canLater =
        notice !== null &&
        view.show_toast &&
        (view.phase === 'idle' || view.phase === 'ready' || view.phase === 'failed');
    const manualDownload = notice !== null && (!view.can_update || failure === 'location' || failure === 'install');
    const downloading = view.phase === 'downloading';
    const total = view.total_bytes;
    const progressKnown = downloading && total !== null && total > 0;
    const installedJustNow = view.phase === 'installed' && successVersion === view.installed_version;
    const showToast = view.show_toast && (view.phase !== 'installed' || installedJustNow);
    const error = actionError ?? pollError;
    const busy = pending !== null;
    const lastChecked = view.last_checked_at ? new Date(view.last_checked_at * 1000).toLocaleDateString() : null;
    const checkDisabled =
        busy ||
        !view.enabled ||
        !view.configured ||
        view.phase === 'checking' ||
        view.phase === 'downloading' ||
        view.phase === 'ready' ||
        view.phase === 'installing';
    const checkLabel = pending === 'check-updates' || view.phase === 'checking' ? 'Checking…' : 'Check now';

    if (!settings && !showToast) {
        return null;
    }

    const statusBlock = (
        <div role="status" aria-live="polite" className="space-y-2">
            <p id={labelId} className="text-sm font-medium">
                {label}
            </p>
            {downloading &&
                (progressKnown ? (
                    <progress
                        aria-labelledby={labelId}
                        value={Math.min(view.received_bytes, total)}
                        max={total}
                        className="h-2 w-full accent-primary"
                    />
                ) : (
                    <progress aria-labelledby={labelId} className="h-2 w-full accent-primary" />
                ))}
        </div>
    );

    const offerButtons = (
        <>
            {primaryAction && (
                <Button type="button" onClick={() => void runAction(primaryAction)} disabled={busy}>
                    {primaryAction === 'install-update' ? 'Restart to finish' : 'Update'}
                </Button>
            )}
            {retryAction && (
                <Button type="button" onClick={() => void runAction(retryAction)} disabled={busy}>
                    Retry
                </Button>
            )}
            {canLater && (
                <Button type="button" variant="ghost" onClick={() => void runAction('dismiss-update')} disabled={busy}>
                    Later
                </Button>
            )}
            {manualDownload && notice && (
                <Button asChild variant={primaryAction || retryAction ? 'outline' : 'default'}>
                    <a href={notice.download_url} target="_blank" rel="noreferrer">
                        Download for this device
                    </a>
                </Button>
            )}
        </>
    );

    if (settings) {
        return (
            <Card className="mb-6">
                <CardHeader>
                    <CardTitle>About &amp; updates</CardTitle>
                    <CardDescription>
                        Installed version {view.installed_version}.{lastChecked ? ` Last checked ${lastChecked}.` : ''}
                    </CardDescription>
                </CardHeader>
                <CardContent className="space-y-3">
                    {statusBlock}
                    {error && (
                        <p role="alert" className="text-sm text-destructive">
                            {error}
                        </p>
                    )}
                    <div className="flex flex-wrap gap-2">
                        {offerButtons}
                        <Button
                            type="button"
                            variant="outline"
                            onClick={() => void runAction('check-updates')}
                            disabled={checkDisabled}
                        >
                            {checkLabel}
                        </Button>
                        {notice && (
                            <Button asChild variant="outline">
                                <a href={notice.notes_url} target="_blank" rel="noreferrer">
                                    Release notes for {notice.version}
                                </a>
                            </Button>
                        )}
                    </div>
                    <p className="text-xs text-muted-foreground">
                        Updates download only when you choose Update and install only when you choose Restart to finish.
                    </p>
                </CardContent>
            </Card>
        );
    }

    return (
        <Card className="fixed right-4 bottom-4 z-50 w-80 max-w-[calc(100vw-2rem)] shadow-lg">
            <CardContent className="space-y-3 p-4 pt-4">
                {statusBlock}
                {error && (
                    <p role="alert" className="text-sm text-destructive">
                        {error}
                    </p>
                )}
                <div className="flex flex-wrap gap-2">
                    {offerButtons}
                    {installedJustNow && (
                        <Button type="button" variant="ghost" onClick={() => setSuccessVersion(null)} disabled={busy}>
                            Dismiss
                        </Button>
                    )}
                </div>
            </CardContent>
        </Card>
    );
}
