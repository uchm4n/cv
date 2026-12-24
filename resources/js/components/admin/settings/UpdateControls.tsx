import { useCallback, useEffect, useId, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';

import {
    UPDATE_RECOVERY_GUIDANCE,
    UPDATE_RESTARTING_LABEL,
    UPDATE_RESTART_RETRY_LIMIT,
    UpdateSchemaError,
    canStartPendingAction,
    consumeServerPassword,
    fetchUpdate,
    handleUpdateSchemaFailure,
    idleRestartTracker,
    installAcceptanceUnknown,
    observeRestartFailure,
    observeRestartView,
    restartTrackerForView,
    restartingActive,
    serviceAction,
    startRestartTracker,
    submitUpdateInstall,
    updateAction,
    updateActionErrorMessage,
    updateFastPolling,
    updateHttpStatus,
    updateLabel,
    updateRetryAction,
    type RestartTracker,
    type UpdateView,
} from './preferences';

type PendingAction = 'check-updates' | 'download-update' | 'install-update' | 'dismiss-update';

const SUCCESS_MARKER_PREFIX = 'cv.update.success.';
export const UPDATE_STATUS_RETRY_LIMIT = UPDATE_RESTART_RETRY_LIMIT;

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

function isAuthFailure(reason: unknown): boolean {
    const status = updateHttpStatus(reason);
    return status === 401 || status === 403;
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

export default function UpdateControls({
    initial,
    serverMode = false,
}: {
    initial?: UpdateView;
    serverMode?: boolean;
}) {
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
    const [serverPassword, setServerPassword] = useState('');
    const [passwordError, setPasswordError] = useState<string | null>(null);
    const initialRestart = initial !== undefined && initial.phase === 'installing';
    const [restartWait, setRestartWait] = useState(initialRestart);
    const [restartExhausted, setRestartExhausted] = useState(false);
    const [schemaUnknown, setSchemaUnknown] = useState(false);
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
    const restartTrackerRef = useRef<RestartTracker>(restartTrackerForView(initial ?? null));

    const applyRestartTracker = useCallback((tracker: RestartTracker) => {
        restartTrackerRef.current = tracker;
        setRestartWait(tracker.waiting);
        setRestartExhausted(tracker.exhausted);
    }, []);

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

            if (
                !restartTrackerRef.current.waiting &&
                !restartTrackerRef.current.exhausted &&
                next.phase === 'installing'
            ) {
                applyRestartTracker(startRestartTracker());
            }
            if (restartTrackerRef.current.waiting) {
                const observation = observeRestartView(restartTrackerRef.current, previous, next);
                applyRestartTracker(observation.tracker);
                if (observation.settled) {
                    setServerPassword('');
                    setPasswordError(null);
                    clearPending();
                    return;
                }
                if (observation.exhausted) {
                    clearPending();
                    setActionError(observation.message);
                    return;
                }
                return;
            }
            if (restartTrackerRef.current.exhausted) {
                const versionChanged = Boolean(previous && next.installed_version !== previous.installed_version);
                if (next.phase === 'installed' || next.phase === 'failed' || versionChanged) {
                    applyRestartTracker(idleRestartTracker());
                }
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
        [applyRestartTracker, clearPending],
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
                if (reason instanceof UpdateSchemaError) {
                    clearPending();
                    applyRestartTracker(idleRestartTracker());
                    setServerPassword('');
                    const reload = () => {
                        if (typeof window !== 'undefined' && typeof window.location?.reload === 'function') {
                            window.location.reload();
                        }
                    };
                    const schema = handleUpdateSchemaFailure(viewRef.current, reason, reload);
                    if (schema.reloaded) {
                        return;
                    }
                    setSchemaUnknown(true);
                    stoppedRef.current = true;
                    setStopped(true);
                    setActionError(schema.error);
                    return;
                }
                const status = updateHttpStatus(reason);
                if (isAuthFailure(reason) || status === 404) {
                    clearPending();
                    applyRestartTracker(idleRestartTracker());
                    stoppedRef.current = true;
                    setStopped(true);
                    return;
                }
                if (restartingActive(pendingRef.current, restartTrackerRef.current, viewRef.current)) {
                    const observation = observeRestartFailure(
                        restartTrackerRef.current,
                        status,
                        updateActionErrorMessage(reason),
                        viewRef.current?.phase === 'installing',
                    );
                    applyRestartTracker(observation.tracker);
                    if (observation.exhausted) {
                        clearPending();
                        setActionError(observation.message);
                    }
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
        [applyRestartTracker, applyView, clearPending],
    );

    const runAction = useCallback(
        async (action: PendingAction, installPassword?: string) => {
            if (!mountedRef.current || !canStartPendingAction(pendingRef.current, stoppedRef.current)) {
                return;
            }
            const current = viewRef.current;
            const version = current?.update?.version;
            if (action !== 'check-updates' && !version) {
                return;
            }
            if (serverMode && action === 'install-update' && !installPassword) {
                setPasswordError('Enter your current server password.');
                return;
            }
            const secret = installPassword ?? '';
            if (action === 'install-update') {
                setServerPassword('');
                setPasswordError(null);
                applyRestartTracker(idleRestartTracker());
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
                } else if (action === 'install-update') {
                    await submitUpdateInstall(version!, serverMode ? secret : undefined, serverMode);
                } else {
                    await serviceAction(action, { update_version: version! });
                }
            } catch (reason) {
                if (!mountedRef.current || pendingTokenRef.current !== token) {
                    return;
                }
                if (action === 'install-update' && installAcceptanceUnknown(reason)) {
                    // The connection broke after submission: acceptance is unknown,
                    // so keep waiting and verify through bounded GET polling only.
                    pendingAcceptedRef.current = true;
                    pendingSinceRef.current = Date.now();
                    applyRestartTracker(startRestartTracker());
                    await refresh(true);
                    return;
                }
                clearPending();
                if (isAuthFailure(reason)) {
                    stoppedRef.current = true;
                    setStopped(true);
                    return;
                }
                if (action === 'install-update') {
                    setServerPassword('');
                    applyRestartTracker(idleRestartTracker());
                }
                setActionError(updateActionErrorMessage(reason));
                return;
            }
            if (!mountedRef.current || pendingTokenRef.current !== token) {
                return;
            }
            pendingAcceptedRef.current = true;
            pendingSinceRef.current = Date.now();
            if (action === 'install-update') {
                applyRestartTracker(startRestartTracker());
            }
            await refresh(true);
        },
        [applyRestartTracker, clearPending, refresh, serverMode],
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

    const fastPolling = updateFastPolling(view, pending, restartWait, restartExhausted);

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

    const restarting = pending === 'install-update' || restartWait || view.phase === 'installing';
    const label = schemaUnknown
        ? 'Update status could not be verified.'
        : restartExhausted
          ? 'CV has not confirmed startup yet. Check again after the update finishes.'
          : restarting && view.phase !== 'failed' && view.phase !== 'installed'
            ? UPDATE_RESTARTING_LABEL
            : updateLabel(view);
    const notice = view.update;
    const failure = view.phase === 'failed' ? view.failure : null;
    const outcome = serverMode ? (view.outcome ?? null) : null;
    const showRecoveryGuidance = settings && serverMode && view.phase === 'failed';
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
            {primaryAction === 'install-update' && serverMode ? (
                <form
                    className="flex flex-wrap items-end gap-2"
                    onSubmit={(event) => {
                        event.preventDefault();
                        const submission = consumeServerPassword(serverPassword);
                        setServerPassword(submission.nextValue);
                        setPasswordError(submission.error);
                        if (submission.error) {
                            return;
                        }
                        void runAction('install-update', submission.password);
                    }}
                >
                    <div className="space-y-1">
                        <label htmlFor="update-install-password" className="text-sm font-medium">
                            Current server password
                        </label>
                        <Input
                            id="update-install-password"
                            type="password"
                            value={serverPassword}
                            onChange={(event) => {
                                setServerPassword(event.target.value);
                                setPasswordError(null);
                            }}
                            autoComplete="current-password"
                            disabled={busy}
                            aria-invalid={Boolean(passwordError)}
                            aria-describedby={passwordError ? 'update-install-password-error' : undefined}
                        />
                        {passwordError && (
                            <p id="update-install-password-error" role="alert" className="text-xs text-destructive">
                                {passwordError}
                            </p>
                        )}
                    </div>
                    <Button type="submit" disabled={busy || schemaUnknown}>
                        {pending === 'install-update' ? 'Restarting…' : 'Restart to finish'}
                    </Button>
                </form>
            ) : (
                primaryAction && (
                    <Button
                        type="button"
                        onClick={() => void runAction(primaryAction)}
                        disabled={busy || schemaUnknown}
                    >
                        {primaryAction === 'install-update' ? 'Restart to finish' : 'Update'}
                    </Button>
                )
            )}
            {retryAction && (
                <Button type="button" onClick={() => void runAction(retryAction)} disabled={busy || schemaUnknown}>
                    Retry
                </Button>
            )}
            {canLater && (
                <Button
                    type="button"
                    variant="ghost"
                    onClick={() => void runAction('dismiss-update')}
                    disabled={busy || schemaUnknown}
                >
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
                    {outcome && (
                        <p role="status" className="text-sm text-muted-foreground">
                            {outcome.message}
                        </p>
                    )}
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
                            disabled={checkDisabled || schemaUnknown}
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
                    {showRecoveryGuidance && (
                        <p className="text-xs text-muted-foreground">{UPDATE_RECOVERY_GUIDANCE}</p>
                    )}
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
                {outcome && (
                    <p role="status" className="text-sm text-muted-foreground">
                        {outcome.message}
                    </p>
                )}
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
