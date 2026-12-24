import { useEffect, useId, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
} from '@/components/ui/dialog';

import {
    beginWorkspaceTransfer,
    cancelWorkspaceTransfer,
    confirmRestore,
    formatBytes,
    restorePreview,
    workspaceTransferDownloadUrl,
    type RestorePreviewView,
    type ServerMaintenanceView,
    type TransferView,
} from './preferences';
import {
    applyTransferPanelStatusFailure,
    beginPasswordSubmit,
    canStartImport,
    chooseImportFile,
    finishPasswordSubmit,
    httpStatus,
    initialPasswordSubmit,
    initialTransferPanelUiState,
    isAbortError,
    isBlockingTransfer,
    loadMountedTransferPanelState,
    pendingMaintenanceNotice,
    refreshTransferPanelUiState,
    restoreStatusActionVisible,
    restoreSubmitAccepted,
    restoreSubmitRejected,
    statusRefreshIsCurrent,
    transferDownloadReady,
    transferErrorMessage,
    transferPercent,
    transferSettledNotice,
    transferStatusLabel,
    waitForTransfer,
    type PasswordSubmitState,
    type TransferPanelUiState,
} from './workspaceTransfer';

function formatArchiveDate(value: string): string {
    const date = new Date(value.replace(' ', 'T'));
    return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function passwordDialogError(reason: unknown, fallback: string): string {
    const status = httpStatus(reason);
    if (status === 409) {
        return 'Another maintenance operation is in progress. Wait for it to finish and try again.';
    }
    if (status === 422) {
        return reason instanceof Error && reason.message ? reason.message : fallback;
    }
    if (status === 429) {
        return 'Too many password attempts. Wait a minute, then try again.';
    }
    if (status === 401 || status === 403) {
        return 'Your session expired or is not authorized. Sign in again.';
    }
    return reason instanceof Error && reason.message ? reason.message : fallback;
}

export function RestoreConfirmationFields({
    preview,
    password,
    locked,
    error,
    onPasswordChange,
    onSubmit,
    onCancel,
    inputRef,
}: {
    preview: RestorePreviewView;
    password: string;
    locked: boolean;
    error: string | null;
    onPasswordChange: (value: string) => void;
    onSubmit: () => void;
    onCancel: () => void;
    inputRef?: React.Ref<HTMLInputElement>;
}) {
    return (
        <form
            onSubmit={(event) => {
                event.preventDefault();
                onSubmit();
            }}
            className="space-y-4"
        >
            <p className="text-sm text-muted-foreground">
                Replace the current workspace with the previewed archive ({preview.summary.profiles} profiles,{' '}
                {preview.summary.pipelines} pipelines, {preview.summary.documents} documents, archived{' '}
                {formatArchiveDate(preview.created_at)}). Content that exists only in the current workspace and is not
                in this archive will be gone — export a backup of the current workspace first if you need it.
            </p>
            <ul className="list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                <li>
                    Your sign-in password stays the same; sessions are cleared and you will sign in again with the same
                    password.
                </li>
                <li>Your AI key is cleared — you will set it up again after restoring.</li>
                <li>Scheduled sources are disabled until you enable them again.</li>
                <li>Work recorded in the archive remains interrupted history and never runs automatically.</li>
                <li>
                    Confirmation is bound to this exact archive and the current settings. If either changes, preview
                    again before anything proceeds.
                </li>
            </ul>
            <div className="space-y-2">
                <label htmlFor="workspace-restore-current-password" className="text-sm font-medium">
                    Current password
                </label>
                <Input
                    ref={inputRef}
                    id="workspace-restore-current-password"
                    type="password"
                    value={password}
                    onChange={(event) => onPasswordChange(event.target.value)}
                    autoComplete="current-password"
                    readOnly={locked}
                    aria-invalid={Boolean(error)}
                    aria-describedby={error ? 'workspace-restore-password-error' : 'workspace-restore-password-hint'}
                />
                <p id="workspace-restore-password-hint" className="text-xs text-muted-foreground">
                    Sent once in the JSON confirmation request and cleared after submit.
                </p>
                {error && (
                    <p id="workspace-restore-password-error" role="alert" className="text-xs text-destructive">
                        {error}
                    </p>
                )}
            </div>
            <DialogFooter>
                <Button type="button" variant="outline" onClick={onCancel} disabled={locked}>
                    Cancel
                </Button>
                <Button type="submit" variant="destructive" disabled={locked}>
                    {locked ? 'Restore accepted — reconnecting…' : 'Replace this workspace'}
                </Button>
            </DialogFooter>
        </form>
    );
}

function TransferStatus({ view }: { view: TransferView }) {
    const label = transferStatusLabel(view);
    const percent = transferPercent(view);
    const showProgress = view.state === 'uploading' || view.state === 'inspecting';
    return (
        <div role="status" aria-live="polite" className="space-y-2">
            <p className="text-sm font-medium">
                {view.state === 'uploading'
                    ? `${label} ${formatBytes(view.offset)} / ${formatBytes(view.size)} (${percent}%)`
                    : label}
            </p>
            {showProgress && view.size > 0 && (
                <progress
                    aria-label="Workspace transfer progress"
                    value={view.offset}
                    max={view.size}
                    className="h-2 w-full accent-primary"
                />
            )}
            {view.kind === 'export' && view.state === 'preparing' && (
                <progress aria-label="Workspace export progress" className="h-2 w-full accent-primary" />
            )}
        </div>
    );
}

export default function WorkspaceTransferPanel({
    initialTransfer = null,
    initialPreview = null,
    initialMaintenance = null,
}: {
    initialTransfer?: TransferView | null;
    initialPreview?: RestorePreviewView | null;
    initialMaintenance?: ServerMaintenanceView | null;
}) {
    const [transfer, setTransfer] = useState<TransferView | null>(initialTransfer);
    const [preview, setPreview] = useState<RestorePreviewView | null>(initialPreview);
    const [maintenance, setMaintenance] = useState<ServerMaintenanceView | null>(initialMaintenance);
    const [loading, setLoading] = useState(false);
    const [busy, setBusy] = useState<'export' | 'import' | 'cancel' | 'poll' | 'status' | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [notice, setNotice] = useState('');
    const [exportOpen, setExportOpen] = useState(false);
    const [exportState, setExportState] = useState<PasswordSubmitState>(initialPasswordSubmit());
    const [exportError, setExportError] = useState<string | null>(null);
    const [confirmOpen, setConfirmOpen] = useState(false);
    const [restoreState, setRestoreState] = useState<PasswordSubmitState>(initialPasswordSubmit());
    const [restoreError, setRestoreError] = useState<string | null>(null);
    const [confirming, setConfirming] = useState(false);
    const [reconnecting, setReconnecting] = useState(false);
    const [returnToLogin, setReturnToLogin] = useState(false);
    const mountedRef = useRef(true);
    const operationRef = useRef<AbortController | null>(null);
    const statusAbortRef = useRef<AbortController | null>(null);
    const previewAbortRef = useRef<AbortController | null>(null);
    const stateGenerationRef = useRef(0);
    const restorePasswordRef = useRef<HTMLInputElement>(null);
    const exportPasswordRef = useRef<HTMLInputElement>(null);
    const zipInputId = useId();

    function currentUi(): TransferPanelUiState {
        return {
            transfer,
            preview,
            maintenance,
            error,
            notice,
            confirmOpen,
            restorePassword: restoreState,
            restoreError,
            confirming,
            reconnecting,
            returnToLogin,
        };
    }

    function applyUi(next: TransferPanelUiState) {
        setTransfer(next.transfer);
        setPreview(next.preview);
        setMaintenance(next.maintenance);
        setError(next.error);
        setNotice(next.notice);
        setConfirmOpen(next.confirmOpen);
        setRestoreState(next.restorePassword);
        setRestoreError(next.restoreError);
        setConfirming(next.confirming);
        setReconnecting(next.reconnecting);
        setReturnToLogin(next.returnToLogin);
    }

    async function loadPreviewFor(view: TransferView, signal?: AbortSignal) {
        if (view.kind !== 'import' || view.state !== 'ready') {
            return;
        }
        const generation = stateGenerationRef.current;
        try {
            const found = await restorePreview(signal);
            if (
                !mountedRef.current ||
                signal?.aborted ||
                !statusRefreshIsCurrent(generation, stateGenerationRef.current)
            ) {
                return;
            }
            if (found) {
                setPreview(found);
            }
        } catch (reason) {
            if (
                !mountedRef.current ||
                signal?.aborted ||
                isAbortError(reason) ||
                !statusRefreshIsCurrent(generation, stateGenerationRef.current)
            ) {
                return;
            }
            setError(reason instanceof Error ? reason.message : 'The archive preview could not be loaded.');
        }
    }

    function loadArchivePreview(view: TransferView) {
        previewAbortRef.current?.abort();
        const controller = new AbortController();
        previewAbortRef.current = controller;
        void loadPreviewFor(view, controller.signal).finally(() => {
            if (previewAbortRef.current === controller) {
                previewAbortRef.current = null;
            }
        });
    }

    async function pollToReady(initial: TransferView, controller: AbortController) {
        setBusy('poll');
        try {
            const final = await waitForTransfer(initial.id, {
                signal: controller.signal,
                initial,
                onUpdate: (view) => {
                    if (mountedRef.current && !controller.signal.aborted) {
                        setTransfer(view);
                    }
                },
            });
            if (!mountedRef.current || controller.signal.aborted) {
                return;
            }
            setTransfer(final);
            const settledNotice = transferSettledNotice(final);
            if (settledNotice !== null) {
                setNotice(settledNotice);
            }
            if (final.kind === 'import' && final.state === 'ready') {
                await loadPreviewFor(final, controller.signal);
            } else if (final.state === 'failed' || final.state === 'cancelled') {
                setError(transferStatusLabel(final));
            }
        } catch (reason) {
            if (!mountedRef.current || controller.signal.aborted || isAbortError(reason)) {
                return;
            }
            setNotice('');
            setError(transferErrorMessage(reason, 'Could not refresh the workspace transfer status.'));
        } finally {
            if (mountedRef.current && operationRef.current === controller) {
                setBusy(null);
                operationRef.current = null;
            }
        }
    }

    useEffect(() => {
        mountedRef.current = true;
        const controller = new AbortController();
        operationRef.current = controller;
        setLoading(true);
        let polling = false;
        const base = initialTransferPanelUiState({
            transfer: initialTransfer,
            preview: initialPreview,
            maintenance: initialMaintenance,
        });
        const generation = stateGenerationRef.current;
        loadMountedTransferPanelState(undefined, controller.signal, base)
            .then(({ ui, shouldPoll }) => {
                if (
                    !mountedRef.current ||
                    controller.signal.aborted ||
                    !statusRefreshIsCurrent(generation, stateGenerationRef.current)
                ) {
                    return;
                }
                applyUi(ui);
                if (shouldPoll && ui.transfer) {
                    polling = true;
                    void pollToReady(ui.transfer, controller);
                }
            })
            .catch((reason) => {
                if (!mountedRef.current || controller.signal.aborted || isAbortError(reason)) {
                    return;
                }
                const status = httpStatus(reason);
                if (status === 401 || status === 403) {
                    setError(
                        'Your session expired or is not authorized. Sign in again; nothing was retried automatically.',
                    );
                } else {
                    setError(transferErrorMessage(reason, 'Could not load the workspace transfer status.'));
                }
            })
            .finally(() => {
                if (mountedRef.current && operationRef.current === controller) {
                    setLoading(false);
                    if (!polling) {
                        operationRef.current = null;
                    }
                }
            });
        return () => {
            mountedRef.current = false;
            controller.abort();
            statusAbortRef.current?.abort();
            previewAbortRef.current?.abort();
        };
        // Mount-only discovery: a reload shows the active slot and never resumes bytes.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    async function confirmReplacement() {
        if (!preview || !transfer || confirming || restoreState.locked || reconnecting) {
            return;
        }
        const base = currentUi();
        const begin = beginPasswordSubmit(restoreState);
        if (begin.password === null) {
            setRestoreError('Enter your current password to restore the workspace.');
            return;
        }
        stateGenerationRef.current += 1;
        setRestoreState(begin.next);
        setRestoreError(null);
        setConfirming(true);
        try {
            await confirmRestore(preview, begin.password, transfer.id);
            if (!mountedRef.current) {
                return;
            }
            applyUi(
                restoreSubmitAccepted({
                    ...base,
                    confirming: true,
                    restorePassword: begin.next,
                    restoreError: null,
                }),
            );
        } catch (reason) {
            if (!mountedRef.current) {
                return;
            }
            const next = restoreSubmitRejected(
                {
                    ...base,
                    confirming: true,
                    restorePassword: begin.next,
                    restoreError: null,
                },
                reason,
            );
            applyUi(next);
            if (next.confirmOpen) {
                window.setTimeout(() => restorePasswordRef.current?.focus(), 0);
            } else if (next.reconnecting) {
                void refreshStatus(next);
            }
        } finally {
            if (mountedRef.current) {
                setConfirming(false);
            }
        }
    }

    async function submitExport() {
        if (busy === 'export' || exportState.locked) {
            return;
        }
        const begin = beginPasswordSubmit(exportState);
        if (begin.password === null) {
            setExportError('Enter your current password to export the workspace.');
            return;
        }
        stateGenerationRef.current += 1;
        setExportState(begin.next);
        setExportError(null);
        setBusy('export');
        const controller = new AbortController();
        operationRef.current = controller;
        let polling = false;
        try {
            const view = await beginWorkspaceTransfer({ kind: 'export', current_password: begin.password });
            if (!mountedRef.current || controller.signal.aborted) {
                return;
            }
            setTransfer(view);
            setPreview(null);
            setError(null);
            setReturnToLogin(false);
            setNotice('Preparing the workspace export. This may take a few minutes.');
            setExportOpen(false);
            setExportState(finishPasswordSubmit(begin.next, false));
            polling = true;
            void pollToReady(view, controller);
        } catch (reason) {
            if (!mountedRef.current) {
                return;
            }
            setExportState(finishPasswordSubmit(begin.next, false));
            setExportError(passwordDialogError(reason, 'The export could not be started.'));
            window.setTimeout(() => exportPasswordRef.current?.focus(), 0);
        } finally {
            if (mountedRef.current && !polling) {
                if (operationRef.current === controller) {
                    operationRef.current = null;
                }
                setBusy(null);
            }
        }
    }

    async function handleFileSelected(event: React.ChangeEvent<HTMLInputElement>) {
        const input = event.currentTarget;
        const file = input.files?.[0] ?? null;
        input.value = '';
        if (!file) {
            return;
        }
        if (!canStartImport(transfer)) {
            setError(
                'Cancel the existing transfer before choosing a new ZIP file; this page never appends to a resumed upload.',
            );
            return;
        }
        stateGenerationRef.current += 1;
        setError(null);
        setNotice('');
        setPreview(null);
        setReturnToLogin(false);
        const controller = new AbortController();
        operationRef.current = controller;
        setBusy('import');
        try {
            const result = await chooseImportFile(file, transfer, {
                signal: controller.signal,
                onProgress: (view) => {
                    if (mountedRef.current && !controller.signal.aborted) {
                        setTransfer(view);
                    }
                },
            });
            if (!mountedRef.current || controller.signal.aborted) {
                return;
            }
            setTransfer(result.transfer);
            setPreview(result.preview);
        } catch (reason) {
            if (!mountedRef.current || controller.signal.aborted || isAbortError(reason)) {
                return;
            }
            setError(transferErrorMessage(reason, 'The upload could not be started.'));
        } finally {
            if (mountedRef.current && operationRef.current === controller) {
                operationRef.current = null;
                setBusy(null);
            }
        }
    }

    async function cancelCurrent() {
        const current = transfer;
        if (!current || current.state === 'restoring') {
            return;
        }
        stateGenerationRef.current += 1;
        setBusy('cancel');
        setError(null);
        operationRef.current?.abort();
        operationRef.current = null;
        statusAbortRef.current?.abort();
        statusAbortRef.current = null;
        previewAbortRef.current?.abort();
        previewAbortRef.current = null;
        try {
            await cancelWorkspaceTransfer(current.id);
            if (!mountedRef.current) {
                return;
            }
            setTransfer(null);
            setPreview(null);
            setNotice('Transfer cancelled.');
        } catch (reason) {
            if (!mountedRef.current) {
                return;
            }
            if (httpStatus(reason) === 404) {
                setTransfer(null);
                setPreview(null);
                setNotice('Transfer already expired or was removed.');
            } else {
                setError(transferErrorMessage(reason, 'The transfer could not be cancelled.'));
            }
        } finally {
            if (mountedRef.current) {
                setBusy(null);
            }
        }
    }

    async function refreshStatus(base: TransferPanelUiState) {
        if (!mountedRef.current) {
            return;
        }
        const generation = stateGenerationRef.current;
        setBusy('status');
        statusAbortRef.current?.abort();
        const controller = new AbortController();
        statusAbortRef.current = controller;
        try {
            const next = await refreshTransferPanelUiState(base, undefined, controller.signal);
            if (!mountedRef.current || controller.signal.aborted) {
                return;
            }
            if (!statusRefreshIsCurrent(generation, stateGenerationRef.current)) {
                return;
            }
            applyUi(next);
        } catch (reason) {
            if (!mountedRef.current || controller.signal.aborted || isAbortError(reason)) {
                return;
            }
            if (!statusRefreshIsCurrent(generation, stateGenerationRef.current)) {
                return;
            }
            applyUi(applyTransferPanelStatusFailure(base, reason));
        } finally {
            if (statusAbortRef.current === controller) {
                statusAbortRef.current = null;
                if (mountedRef.current) {
                    setBusy(null);
                }
            }
        }
    }

    async function checkStatus() {
        await refreshStatus(currentUi());
    }

    function setExportDialogOpen(open: boolean) {
        if (!open && exportState.locked) {
            return;
        }
        setExportOpen(open);
        if (!open) {
            setExportState(initialPasswordSubmit());
            setExportError(null);
        }
    }

    const canCancel = transfer !== null && transfer.state !== 'restoring';
    const cancelLabel =
        transfer && (transfer.state === 'ready' || transfer.state === 'failed' || transfer.state === 'cancelled')
            ? 'Delete'
            : 'Cancel';
    const showDownload = transferDownloadReady(transfer);
    const showPreview =
        preview !== null &&
        transfer !== null &&
        transfer.kind === 'import' &&
        (transfer.state === 'ready' || transfer.state === 'restoring');
    const pendingNotice = maintenance?.pending ? pendingMaintenanceNotice(maintenance.pending) : null;
    const showNotice = notice.length > 0 && !(pendingNotice && notice === pendingNotice);
    const checkStatusLabel =
        busy === 'status'
            ? 'Checking status…'
            : maintenance?.pending === 'update'
              ? 'Check update status'
              : 'Check restore status';
    const statusActionVisible = restoreStatusActionVisible({
        returnToLogin,
        reconnecting,
        maintenance,
        transfer,
    });

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>Workspace backup</CardTitle>
                    <CardDescription>
                        Native desktop backup dialogs are disabled in server mode. Prepare a portable workspace ZIP and
                        download it in this browser, or choose an existing ZIP to upload, preview and restore. Exports
                        use a consistent snapshot and never include installation secrets, AI key references, sessions or
                        runnable queued work; the archive is private and unencrypted.
                    </CardDescription>
                </CardHeader>
                <CardContent className="space-y-4">
                    {loading && (
                        <p role="status" className="text-sm text-muted-foreground">
                            Checking for an existing workspace transfer…
                        </p>
                    )}
                    {reconnecting && (
                        <p role="status" className="text-sm text-muted-foreground">
                            Restoring or reconnecting… sign in again with the same password to see the result. The
                            password is not sent again automatically.
                        </p>
                    )}
                    {showNotice && (
                        <p role="status" className="text-sm text-muted-foreground">
                            {notice}
                        </p>
                    )}
                    {returnToLogin && (
                        <p role="status" className="text-sm">
                            <a href="/admin/login" className="font-medium underline underline-offset-4">
                                Return to sign in
                            </a>{' '}
                            to see the restored workspace result.
                        </p>
                    )}
                    {error && (
                        <p role="alert" className="text-sm text-destructive">
                            {error}
                        </p>
                    )}

                    <p role="alert" className="text-sm font-medium text-destructive">
                        The archive is private and unencrypted, including free text such as your summaries and messages.
                        Anyone who can read the file can read everything in it — store it somewhere safe.
                    </p>

                    <div className="flex flex-wrap items-end gap-4">
                        <Dialog open={exportOpen} onOpenChange={setExportDialogOpen}>
                            <DialogTrigger asChild>
                                <Button
                                    type="button"
                                    disabled={loading || busy !== null || isBlockingTransfer(transfer)}
                                >
                                    Download workspace ZIP
                                </Button>
                            </DialogTrigger>
                            <DialogContent showCloseButton={!exportState.locked}>
                                <DialogHeader>
                                    <DialogTitle>Export workspace?</DialogTitle>
                                    <DialogDescription>
                                        Enter your current server password. CV prepares a consistent snapshot in the
                                        background and then offers the ZIP download on this page. The export is not
                                        available until preparation finishes.
                                    </DialogDescription>
                                </DialogHeader>
                                <form
                                    className="space-y-4"
                                    onSubmit={(event) => {
                                        event.preventDefault();
                                        void submitExport();
                                    }}
                                >
                                    <div className="space-y-2">
                                        <label
                                            htmlFor="workspace-export-current-password"
                                            className="text-sm font-medium"
                                        >
                                            Current password
                                        </label>
                                        <Input
                                            ref={exportPasswordRef}
                                            id="workspace-export-current-password"
                                            type="password"
                                            value={exportState.password}
                                            onChange={(event) => {
                                                if (!exportState.locked) {
                                                    setExportState((current) => ({
                                                        ...current,
                                                        password: event.target.value,
                                                    }));
                                                }
                                            }}
                                            autoComplete="current-password"
                                            readOnly={exportState.locked}
                                            aria-invalid={Boolean(exportError)}
                                            aria-describedby={
                                                exportError
                                                    ? 'workspace-export-password-error'
                                                    : 'workspace-export-password-hint'
                                            }
                                        />
                                        <p
                                            id="workspace-export-password-hint"
                                            className="text-xs text-muted-foreground"
                                        >
                                            Sent once in the JSON request and cleared after submit.
                                        </p>
                                        {exportError && (
                                            <p
                                                id="workspace-export-password-error"
                                                role="alert"
                                                className="text-xs text-destructive"
                                            >
                                                {exportError}
                                            </p>
                                        )}
                                    </div>
                                    <DialogFooter>
                                        <Button
                                            type="button"
                                            variant="outline"
                                            onClick={() => setExportDialogOpen(false)}
                                            disabled={exportState.locked}
                                        >
                                            Cancel
                                        </Button>
                                        <Button type="submit" disabled={exportState.locked}>
                                            {exportState.locked ? 'Preparing…' : 'Download workspace ZIP'}
                                        </Button>
                                    </DialogFooter>
                                </form>
                            </DialogContent>
                        </Dialog>

                        <div className="space-y-1">
                            <label htmlFor={zipInputId} className="text-sm font-medium">
                                Choose ZIP…
                            </label>
                            <input
                                id={zipInputId}
                                type="file"
                                accept=".zip,application/zip"
                                onChange={(event) => void handleFileSelected(event)}
                                disabled={loading || busy === 'import'}
                                aria-describedby={`${zipInputId}-help`}
                                className="block text-sm file:mr-3 file:rounded-md file:border file:border-input file:bg-background file:px-3 file:py-1.5 file:text-sm file:font-medium"
                            />
                            <p id={`${zipInputId}-help`} className="max-w-md text-xs text-muted-foreground">
                                The ZIP uploads sequentially in 8 MiB requests. Nothing in the current workspace changes
                                until you review the preview and confirm with your current password.
                            </p>
                        </div>
                    </div>

                    {transfer && (
                        <div className="space-y-3 rounded-md border p-3">
                            <TransferStatus view={transfer} />
                            <div className="flex flex-wrap gap-2">
                                {showDownload && (
                                    <Button asChild>
                                        <a href={workspaceTransferDownloadUrl(transfer.id)} download>
                                            Download workspace ZIP
                                        </a>
                                    </Button>
                                )}
                                {canCancel && (
                                    <Button
                                        type="button"
                                        variant="outline"
                                        onClick={() => void cancelCurrent()}
                                        disabled={busy === 'cancel'}
                                    >
                                        {cancelLabel}
                                    </Button>
                                )}
                            </div>
                            {transfer.kind === 'import' && transfer.state === 'ready' && !showPreview && (
                                <Button type="button" variant="outline" onClick={() => loadArchivePreview(transfer)}>
                                    Load archive preview
                                </Button>
                            )}
                        </div>
                    )}

                    {statusActionVisible && (
                        <div className="flex flex-wrap items-center gap-2">
                            <Button
                                type="button"
                                variant="outline"
                                onClick={() => void checkStatus()}
                                disabled={busy === 'status'}
                            >
                                {checkStatusLabel}
                            </Button>
                        </div>
                    )}

                    {showPreview && preview && transfer && (
                        <div className="space-y-3 rounded-md border p-3">
                            {preview.version < 2 ? (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v1 archive does not include any Knowledge Vault history. After restoring, index
                                    saved jobs locally to rebuild employer evidence; no AI generation is started
                                    automatically.
                                </p>
                            ) : preview.version < 3 ? (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v2 archive includes saved Knowledge Vault chapters and employer evidence, with
                                    its manual category choices merged into the current catalog.
                                </p>
                            ) : (
                                <p role="status" className="text-sm text-muted-foreground">
                                    This v3 archive includes the complete Knowledge Vault catalog, matching options,
                                    archived subjects and lessons, saved chapters and employer evidence.
                                </p>
                            )}
                            <dl className="grid gap-2 text-sm sm:grid-cols-2">
                                <div>
                                    <dt className="text-muted-foreground">Profiles</dt>
                                    <dd className="font-medium">{preview.summary.profiles}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Pipelines</dt>
                                    <dd className="font-medium">{preview.summary.pipelines}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Documents</dt>
                                    <dd className="font-medium">{preview.summary.documents}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Archive date</dt>
                                    <dd className="font-medium">{formatArchiveDate(preview.created_at)}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Archive size</dt>
                                    <dd className="font-medium">{formatBytes(preview.summary.bytes)}</dd>
                                </div>
                                <div>
                                    <dt className="text-muted-foreground">Contents size</dt>
                                    <dd className="font-medium">{formatBytes(preview.uncompressed_size)}</dd>
                                </div>
                            </dl>
                            {preview.warnings.length > 0 && (
                                <ul className="list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                                    {preview.warnings.map((warning) => (
                                        <li key={warning}>{warning}</li>
                                    ))}
                                </ul>
                            )}
                            <ul className="list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                                <li>
                                    Your sign-in password stays the same; sessions are cleared and you sign in again.
                                </li>
                                <li>Your AI key is cleared — you will set it up again after restoring.</li>
                                <li>Scheduled sources are disabled until you enable them again.</li>
                            </ul>
                            <Dialog
                                open={confirmOpen}
                                onOpenChange={(open) => {
                                    if (!open && (restoreState.locked || confirming)) {
                                        return;
                                    }
                                    setConfirmOpen(open);
                                    if (!open) {
                                        setRestoreState(initialPasswordSubmit());
                                        setRestoreError(null);
                                    }
                                }}
                            >
                                <DialogTrigger asChild>
                                    <Button
                                        type="button"
                                        variant="destructive"
                                        disabled={reconnecting || returnToLogin || transfer.state === 'restoring'}
                                    >
                                        Replace this workspace…
                                    </Button>
                                </DialogTrigger>
                                <DialogContent showCloseButton={!restoreState.locked && !confirming}>
                                    <DialogHeader>
                                        <DialogTitle>Replace this workspace?</DialogTitle>
                                        <DialogDescription>
                                            This replaces the current workspace with the previewed archive. Content that
                                            exists only in the current workspace and is not in this archive will be
                                            gone. Confirmation is sent once for this exact archive and settings.
                                        </DialogDescription>
                                    </DialogHeader>
                                    <RestoreConfirmationFields
                                        preview={preview}
                                        password={restoreState.password}
                                        locked={restoreState.locked || confirming}
                                        error={restoreError}
                                        inputRef={restorePasswordRef}
                                        onPasswordChange={(value) => {
                                            if (!restoreState.locked && !confirming && !reconnecting) {
                                                setRestoreState((current) => ({ ...current, password: value }));
                                            }
                                        }}
                                        onSubmit={() => void confirmReplacement()}
                                        onCancel={() => {
                                            if (!restoreState.locked && !confirming) {
                                                setConfirmOpen(false);
                                                setRestoreState(initialPasswordSubmit());
                                                setRestoreError(null);
                                            }
                                        }}
                                    />
                                </DialogContent>
                            </Dialog>
                        </div>
                    )}
                </CardContent>
            </Card>
        </div>
    );
}
