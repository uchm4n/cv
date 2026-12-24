import {
    beginWorkspaceTransfer,
    cancelWorkspaceTransfer,
    currentWorkspaceTransfer,
    fetchServerMaintenance,
    HttpError,
    restorePreview,
    showWorkspaceTransfer,
    uploadWorkspaceChunk,
    type RestorePreviewView,
    type ServerMaintenanceView,
    type TransferState,
    type TransferView,
} from './preferences';

export const UPLOAD_CHUNK_BYTES = 8 * 1024 * 1024;
export const MAX_ARCHIVE_BYTES = 2 * 1024 * 1024 * 1024 + 16 * 1024 * 1024;
export const TRANSFER_POLL_MS = 1000;
export const RESELECT_GUIDANCE =
    'The upload could not resume from the saved position. Cancel this transfer, then reselect the ZIP file to start a fresh upload.';

export class WorkspaceTransferError extends Error {
    readonly status: number | null;
    readonly reselect: boolean;

    constructor(message: string, options: { status?: number | null; reselect?: boolean } = {}) {
        super(message);
        this.name = 'WorkspaceTransferError';
        this.status = options.status ?? null;
        this.reselect = options.reselect ?? false;
    }
}

export interface WorkspaceTransferApi {
    beginImport(size: number): Promise<TransferView>;
    beginExport(password: string): Promise<TransferView>;
    current(signal?: AbortSignal): Promise<TransferView | null>;
    show(id: string, signal?: AbortSignal): Promise<TransferView>;
    uploadChunk(id: string, offset: number, chunk: Blob, signal?: AbortSignal): Promise<TransferView>;
    cancel(id: string): Promise<void>;
    restorePreview(): Promise<RestorePreviewView | null>;
    maintenance(signal?: AbortSignal): Promise<ServerMaintenanceView>;
}

export const defaultWorkspaceTransferApi: WorkspaceTransferApi = {
    beginImport: (size) => beginWorkspaceTransfer({ kind: 'import', size }),
    beginExport: (password) => beginWorkspaceTransfer({ kind: 'export', current_password: password }),
    current: (signal) => currentWorkspaceTransfer(signal),
    show: (id, signal) => showWorkspaceTransfer(id, signal),
    uploadChunk: (id, offset, chunk, signal) => uploadWorkspaceChunk(id, offset, chunk, signal),
    cancel: (id) => cancelWorkspaceTransfer(id),
    restorePreview: () => restorePreview(),
    maintenance: (signal) => fetchServerMaintenance(signal),
};

export type TransferSleep = (milliseconds: number, signal?: AbortSignal) => Promise<void>;

function abortError(): Error {
    const error = new Error('The operation was aborted.');
    error.name = 'AbortError';
    return error;
}

export function isAbortError(reason: unknown): boolean {
    return (
        (reason instanceof Error && reason.name === 'AbortError') ||
        (typeof DOMException !== 'undefined' && reason instanceof DOMException && reason.name === 'AbortError')
    );
}

function throwIfAborted(signal?: AbortSignal): void {
    if (signal?.aborted) {
        throw abortError();
    }
}

function abortableSleep(milliseconds: number, signal?: AbortSignal): Promise<void> {
    return new Promise((resolve, reject) => {
        if (signal?.aborted) {
            reject(abortError());
            return;
        }
        const timer = setTimeout(() => {
            signal?.removeEventListener('abort', onAbort);
            resolve();
        }, milliseconds);
        function onAbort() {
            clearTimeout(timer);
            reject(abortError());
        }
        signal?.addEventListener('abort', onAbort, { once: true });
    });
}

export function httpStatus(reason: unknown): number | null {
    if (!(reason instanceof Error)) {
        return null;
    }
    if (reason instanceof HttpError) {
        return reason.status;
    }
    const status = (reason as Error & { status?: unknown }).status;
    if (typeof status === 'number') {
        return status;
    }
    const match = /\((\d{3})\)/.exec(reason.message);
    return match ? Number(match[1]) : null;
}

function reselectError(): WorkspaceTransferError {
    return new WorkspaceTransferError(RESELECT_GUIDANCE, { reselect: true });
}

function authError(status: number | null): WorkspaceTransferError {
    return new WorkspaceTransferError(
        'Your session expired or is not authorized. Sign in again; nothing was retried automatically.',
        { status },
    );
}

export type RejectedChunkDecision = 'resend' | 'advance' | 'complete' | 'reselect';

/** Reconcile a failed chunk against the server's authoritative view. Only
 * the exact pre-send offset or the exact sent end offset may continue;
 * any other position (including an off-by-one) is refused for reselect. */
export function reconcileRejectedChunk(
    view: TransferView,
    sentOffset: number,
    sentLength: number,
    fileSize: number,
): RejectedChunkDecision {
    if (view.kind !== 'import' || view.size !== fileSize) {
        return 'reselect';
    }
    if (view.state === 'inspecting') {
        return sentOffset + sentLength === fileSize && view.offset === fileSize ? 'complete' : 'reselect';
    }
    if (view.state !== 'uploading') {
        return 'reselect';
    }
    if (view.offset === sentOffset) {
        return 'resend';
    }
    if (view.offset === sentOffset + sentLength) {
        return 'advance';
    }
    return 'reselect';
}

export function isPendingTransferState(state: TransferState): boolean {
    return state === 'uploading' || state === 'preparing' || state === 'inspecting';
}

export function isBlockingTransfer(transfer: TransferView | null): boolean {
    return (
        transfer !== null &&
        (isPendingTransferState(transfer.state) || transfer.state === 'ready' || transfer.state === 'restoring')
    );
}

export function canStartImport(transfer: TransferView | null): boolean {
    return !isBlockingTransfer(transfer);
}

export function transferPercent(view: TransferView): number {
    if (view.size <= 0) {
        return 0;
    }
    return Math.min(100, Math.max(0, Math.floor((view.offset / view.size) * 100)));
}

export function transferDownloadReady(view: TransferView | null): boolean {
    return view !== null && view.kind === 'export' && view.state === 'ready';
}

export function transferFailureMessage(error: string | null): string {
    switch (error) {
        case 'session_invalid':
            return 'Your session changed. Sign in again and choose the ZIP file again.';
        case 'revision_conflict':
            return 'Settings changed during the transfer. Cancel it and reselect the ZIP file.';
        case 'insufficient_space':
            return 'There is not enough free disk space on the server for this archive.';
        case 'restore_failed':
            return 'The workspace restore failed. Your original workspace was kept.';
        case 'archive_invalid':
            return 'The server rejected this archive. Reselect a valid workspace ZIP.';
        default:
            return 'The workspace transfer failed. Cancel or delete it and try again.';
    }
}

export function transferStatusLabel(view: TransferView): string {
    switch (view.state) {
        case 'uploading':
            return 'Uploading';
        case 'preparing':
            return view.kind === 'export' ? 'Preparing export…' : 'Preparing archive…';
        case 'inspecting':
            return 'Inspecting archive…';
        case 'ready':
            return view.kind === 'export' ? 'Workspace ZIP is ready.' : 'Workspace ZIP inspected and ready.';
        case 'restoring':
            return 'Restoring workspace…';
        case 'failed':
            return transferFailureMessage(view.error);
        case 'cancelled':
            return 'Transfer cancelled.';
        case 'committed':
            return 'Workspace restored.';
    }
}

export function transferErrorMessage(reason: unknown, fallback = 'The workspace transfer failed.'): string {
    if (reason instanceof WorkspaceTransferError) {
        return reason.message;
    }
    const status = httpStatus(reason);
    if (status === 409) {
        return 'Settings or the transfer changed, or another maintenance operation is running. Refresh and try again.';
    }
    if (status === 413) {
        return 'This ZIP is larger than the server accepts (limit 2 GiB + 16 MiB).';
    }
    if (status === 422) {
        return reason instanceof Error && reason.message ? reason.message : 'The transfer request was not accepted.';
    }
    if (status === 429) {
        return 'Too many password attempts. Wait a minute, then try again.';
    }
    if (status === 401 || status === 403) {
        return 'Your session expired or is not authorized. Sign in again; nothing was retried automatically.';
    }
    if (status === 507) {
        return 'There is not enough free disk space on the server for this archive.';
    }
    if (status === 503) {
        return 'The transfer service is temporarily unavailable. Try again shortly.';
    }
    if (reason instanceof Error && reason.message) {
        return reason.message;
    }
    return fallback;
}

export function restoreConfirmationErrorMessage(reason: unknown): string {
    const status = httpStatus(reason);
    if (status === 409) {
        return 'This preview is no longer valid, settings changed, or another maintenance operation is running. Refresh and choose the archive again.';
    }
    if (status === 422) {
        return reason instanceof Error && reason.message
            ? reason.message
            : 'The restore request was not accepted. Check the password and preview, then try again.';
    }
    if (status === 429) {
        return 'Too many password attempts. Wait a minute, then try again.';
    }
    if (status === 401 || status === 403) {
        return 'Your session expired or is not authorized. Sign in again; the password was not retried automatically.';
    }
    if (status === 502 || status === 503 || status === 504) {
        return 'CV could not accept the restore confirmation right now. Sign in again and check the result; do not submit again.';
    }
    return reason instanceof Error && reason.message
        ? reason.message
        : 'The replacement could not be confirmed. Check the result after reconnecting.';
}

export interface PasswordSubmitState {
    password: string;
    locked: boolean;
}

export function initialPasswordSubmit(): PasswordSubmitState {
    return { password: '', locked: false };
}

/** Take the typed password for exactly one submit attempt, clear it from
 * state and lock the button while the request is in flight. */
export function beginPasswordSubmit(state: PasswordSubmitState): {
    next: PasswordSubmitState;
    password: string | null;
} {
    if (state.locked || state.password.length === 0) {
        return { next: state, password: null };
    }
    return { next: { password: '', locked: true }, password: state.password };
}

export function finishPasswordSubmit(state: PasswordSubmitState, success = false): PasswordSubmitState {
    return { password: '', locked: success ? true : state.locked ? false : state.locked };
}

export interface TransferFlowOptions {
    signal?: AbortSignal;
    onProgress?: (view: TransferView) => void;
    api?: WorkspaceTransferApi;
    sleep?: TransferSleep;
    pollIntervalMs?: number;
}

export async function waitForTransfer(
    id: string,
    options: {
        signal?: AbortSignal;
        initial?: TransferView;
        onUpdate?: (view: TransferView) => void;
        intervalMs?: number;
    } = {},
    dependencies: { api?: WorkspaceTransferApi; sleep?: TransferSleep } = {},
): Promise<TransferView> {
    const api = dependencies.api ?? defaultWorkspaceTransferApi;
    const sleep = dependencies.sleep ?? abortableSleep;
    const interval = options.intervalMs ?? TRANSFER_POLL_MS;
    let current = options.initial ?? (await api.show(id, options.signal));
    while (true) {
        throwIfAborted(options.signal);
        options.onUpdate?.(current);
        if (!isPendingTransferState(current.state)) {
            return current;
        }
        await sleep(interval, options.signal);
        throwIfAborted(options.signal);
        try {
            current = await api.show(id, options.signal);
        } catch (reason) {
            if (options.signal?.aborted || isAbortError(reason)) {
                throw abortError();
            }
            const status = httpStatus(reason);
            if (status === 401 || status === 403) {
                throw authError(status);
            }
            throw reason;
        }
    }
}

export interface ImportUploadResult {
    transfer: TransferView;
    preview: RestorePreviewView;
}

export async function uploadImportFile(file: Blob, options: TransferFlowOptions = {}): Promise<ImportUploadResult> {
    const api = options.api ?? defaultWorkspaceTransferApi;
    const sleep = options.sleep ?? abortableSleep;
    const signal = options.signal;
    if (file.size <= 0) {
        throw new WorkspaceTransferError('Choose a non-empty workspace ZIP file.', { reselect: true });
    }
    if (file.size > MAX_ARCHIVE_BYTES) {
        throw new WorkspaceTransferError(
            'This ZIP is larger than the server accepts (limit 2 GiB + 16 MiB). Reselect a smaller workspace ZIP.',
            { reselect: true },
        );
    }
    throwIfAborted(signal);
    let view = await api.beginImport(file.size);
    if (view.kind !== 'import' || view.size !== file.size || view.offset !== 0 || view.state !== 'uploading') {
        throw reselectError();
    }
    options.onProgress?.(view);
    let offset = 0;
    let attemptsAtOffset = 0;

    while (offset < file.size) {
        throwIfAborted(signal);
        const end = Math.min(offset + UPLOAD_CHUNK_BYTES, file.size);
        const chunkLength = end - offset;
        const chunk = file.slice(offset, end);
        let next: TransferView;
        try {
            next = await api.uploadChunk(view.id, offset, chunk, signal);
        } catch (reason) {
            if (signal?.aborted || isAbortError(reason)) {
                throw abortError();
            }
            const status = httpStatus(reason);
            if (status === 401 || status === 403) {
                throw authError(status);
            }
            if (status === 413) {
                throw new WorkspaceTransferError('This ZIP is larger than the server accepts (limit 2 GiB + 16 MiB).', {
                    status,
                });
            }
            let fresh: TransferView;
            try {
                fresh = await api.show(view.id, signal);
            } catch (refreshReason) {
                if (signal?.aborted || isAbortError(refreshReason)) {
                    throw abortError();
                }
                const refreshStatus = httpStatus(refreshReason);
                if (refreshStatus === 401 || refreshStatus === 403) {
                    throw authError(refreshStatus);
                }
                throw reselectError();
            }
            throwIfAborted(signal);
            const decision = reconcileRejectedChunk(fresh, offset, chunkLength, file.size);
            if (decision === 'reselect') {
                throw reselectError();
            }
            if (decision === 'resend') {
                attemptsAtOffset += 1;
                if (attemptsAtOffset > 2) {
                    throw reselectError();
                }
                view = fresh;
                options.onProgress?.(view);
                continue;
            }
            if (decision === 'complete') {
                offset = fresh.offset;
                view = fresh;
                attemptsAtOffset = 0;
                options.onProgress?.(view);
                break;
            }
            offset = fresh.offset;
            view = fresh;
            attemptsAtOffset = 0;
            options.onProgress?.(view);
            continue;
        }
        throwIfAborted(signal);
        if (next.kind !== 'import' || next.size !== file.size || next.offset !== end) {
            throw reselectError();
        }
        const finalChunk = end === file.size;
        if (finalChunk ? next.state !== 'inspecting' : next.state !== 'uploading') {
            throw reselectError();
        }
        offset = next.offset;
        view = next;
        attemptsAtOffset = 0;
        options.onProgress?.(view);
    }

    if (view.state !== 'inspecting' || view.offset !== file.size) {
        throw reselectError();
    }
    const ready = await waitForTransfer(
        view.id,
        {
            signal,
            initial: view,
            onUpdate: options.onProgress,
            intervalMs: options.pollIntervalMs,
        },
        { api, sleep },
    );
    if (ready.state !== 'ready') {
        throw new WorkspaceTransferError(transferStatusLabel(ready));
    }
    const preview = await api.restorePreview();
    if (!preview) {
        throw new WorkspaceTransferError(
            'The archive preview is not ready yet. Cancel the transfer and choose the ZIP file again.',
            { reselect: true },
        );
    }
    return { transfer: ready, preview };
}

export async function chooseImportFile(
    file: Blob,
    currentTransfer: TransferView | null,
    options: TransferFlowOptions = {},
): Promise<ImportUploadResult> {
    if (!canStartImport(currentTransfer)) {
        throw new WorkspaceTransferError(
            'Cancel the existing transfer before choosing a new ZIP file; this page never appends to a resumed upload.',
        );
    }
    return uploadImportFile(file, options);
}

export async function startExportTransfer(password: string, options: TransferFlowOptions = {}): Promise<TransferView> {
    const api = options.api ?? defaultWorkspaceTransferApi;
    const sleep = options.sleep ?? abortableSleep;
    if (!password) {
        throw new WorkspaceTransferError('Enter your current password to export the workspace.');
    }
    throwIfAborted(options.signal);
    const view = await api.beginExport(password);
    if (view.kind !== 'export') {
        throw new WorkspaceTransferError('The server did not start a workspace export.');
    }
    options.onProgress?.(view);
    return waitForTransfer(
        view.id,
        {
            signal: options.signal,
            initial: view,
            onUpdate: options.onProgress,
            intervalMs: options.pollIntervalMs,
        },
        { api, sleep },
    );
}

export interface TransferPanelState {
    transfer: TransferView | null;
    preview: RestorePreviewView | null;
    maintenance: ServerMaintenanceView | null;
}

export async function loadTransferPanelState(
    api: WorkspaceTransferApi = defaultWorkspaceTransferApi,
    signal?: AbortSignal,
): Promise<TransferPanelState> {
    const [currentResult, maintenanceResult] = await Promise.allSettled([api.current(signal), api.maintenance(signal)]);
    throwIfAborted(signal);
    if (currentResult.status === 'rejected') {
        throw currentResult.reason;
    }
    const transfer = currentResult.value;
    const maintenance = maintenanceResult.status === 'fulfilled' ? maintenanceResult.value : null;
    let preview: RestorePreviewView | null = null;
    if (transfer && transfer.kind === 'import' && transfer.state === 'ready') {
        try {
            preview = await api.restorePreview();
        } catch (reason) {
            if (signal?.aborted || isAbortError(reason)) {
                throw abortError();
            }
            preview = null;
        }
    }
    return { transfer, preview, maintenance };
}

export async function checkTransferStatus(
    api: WorkspaceTransferApi = defaultWorkspaceTransferApi,
    signal?: AbortSignal,
): Promise<TransferPanelState> {
    return loadTransferPanelState(api, signal);
}

export type { ServerMaintenanceView, TransferView };
