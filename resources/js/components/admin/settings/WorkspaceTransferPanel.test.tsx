import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vite-plus/test';

import BackupPanel from './BackupPanel';
import {
    cancelWorkspaceTransfer,
    confirmRestore,
    confirmRestorePayload,
    HttpError,
    workspaceTransferDownloadUrl,
    type RestorePreviewView,
    type TransferView,
} from './preferences';
import {
    applyTransferPanelStatus,
    applyTransferPanelStatusFailure,
    beginPasswordSubmit,
    canStartImport,
    chooseImportFile,
    finishPasswordSubmit,
    initialPasswordSubmit,
    initialTransferPanelUiState,
    isAmbiguousRestoreConfirmation,
    loadMountedTransferPanelState,
    loadTransferPanelState,
    refreshServerMaintenanceNotice,
    refreshTransferPanelUiState,
    RESELECT_GUIDANCE,
    RESTORE_AMBIGUOUS_NOTICE,
    restoreConfirmationErrorMessage,
    restoreStatusActionVisible,
    restoreSubmitAccepted,
    restoreSubmitRejected,
    startExportTransfer,
    statusRefreshIsCurrent,
    transferDownloadReady,
    transferSettledNotice,
    TRANSFER_POLL_MS,
    UPLOAD_CHUNK_BYTES,
    uploadImportFile,
    waitForTransfer,
} from './workspaceTransfer';
import ServerMaintenanceNotice from './ServerMaintenanceNotice';
import WorkspaceTransferPanel, { RestoreConfirmationFields } from './WorkspaceTransferPanel';

function installXsrfDocument() {
    const previous = Object.getOwnPropertyDescriptor(globalThis, 'document');
    Object.defineProperty(globalThis, 'document', {
        value: { cookie: 'XSRF-TOKEN=xsrf-test-token' },
        configurable: true,
    });
    return () => {
        if (previous) {
            Object.defineProperty(globalThis, 'document', previous);
        } else {
            delete (globalThis as { document?: unknown }).document;
        }
    };
}

function jsonResponse(payload: unknown, status = 200): Response {
    return new Response(JSON.stringify(payload), {
        status,
        headers: { 'content-type': 'application/json' },
    });
}

function requestUrl(input: RequestInfo | URL): string {
    if (typeof input === 'string') {
        return input;
    }
    if (input instanceof URL) {
        return input.href;
    }
    return input.url;
}

function stringBody(body: BodyInit | null | undefined): string {
    return typeof body === 'string' ? body : body instanceof URLSearchParams ? body.toString() : '';
}

function transfer(overrides: Partial<TransferView> = {}): TransferView {
    return {
        id: 'a'.repeat(32),
        kind: 'import',
        state: 'uploading',
        offset: 0,
        size: 100,
        revision: 4,
        error: null,
        ...overrides,
    };
}

const preview: RestorePreviewView = {
    id: 'preview-1',
    digest: 'b'.repeat(64),
    version: 3,
    created_at: '2026-12-24 10:00:00',
    uncompressed_size: 8192,
    revision: 4,
    summary: { profiles: 2, pipelines: 1, documents: 3, bytes: 2048 },
    warnings: ['Old AI references will be cleared.'],
};

afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
});

describe('server workspace transfers', () => {
    it('uploads in order and resumes from authoritative offset', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = 'c'.repeat(32);
        const size = UPLOAD_CHUNK_BYTES * 2 + 17;
        const file = new Blob([new Uint8Array(size)]);
        const chunkOffsets: number[] = [];
        const chunkSizes: number[] = [];
        const calls: string[] = [];
        let serverOffset = 0;
        let failedFirst = false;
        let finalChunkSent = false;

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            calls.push(`${method} ${url}`);
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                const body = JSON.parse(stringBody(init?.body)) as { kind: string; size: number };
                expect(body).toEqual({ kind: 'import', size });
                return jsonResponse(transfer({ id, kind: 'import', state: 'uploading', offset: 0, size }), 202);
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${id}/chunks`) {
                const headers = init?.headers as Record<string, string>;
                expect(headers['X-XSRF-TOKEN']).toBe('xsrf-test-token');
                expect(headers['Content-Type']).toBeUndefined();
                const form = init?.body as FormData;
                const offset = Number(form.get('offset'));
                const chunk = form.get('chunk') as Blob;
                chunkOffsets.push(offset);
                chunkSizes.push(chunk.size);
                expect(offset).toBe(serverOffset);
                serverOffset += chunk.size;
                if (!failedFirst) {
                    failedFirst = true;
                    throw new TypeError('connection lost after bytes reached server');
                }
                const state = serverOffset === size ? 'inspecting' : 'uploading';
                finalChunkSent = serverOffset === size;
                return jsonResponse(transfer({ id, offset: serverOffset, size, state }), finalChunkSent ? 202 : 200);
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${id}`) {
                return jsonResponse(
                    transfer({
                        id,
                        offset: serverOffset,
                        size,
                        state: finalChunkSent || serverOffset === size ? 'ready' : 'uploading',
                    }),
                );
            }
            if (method === 'GET' && url === '/admin/service-actions/restore-preview') {
                return jsonResponse(preview);
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;

        const progress: TransferView[] = [];
        try {
            const result = await uploadImportFile(file, {
                onProgress: (view) => progress.push(view),
                sleep: async () => undefined,
            });
            expect(result.transfer.state).toBe('ready');
            expect(result.preview).toEqual(preview);
            expect(chunkOffsets).toEqual([0, UPLOAD_CHUNK_BYTES, UPLOAD_CHUNK_BYTES * 2]);
            expect(chunkSizes).toEqual([UPLOAD_CHUNK_BYTES, UPLOAD_CHUNK_BYTES, 17]);
            const failedChunkIndex = calls.indexOf(`POST /admin/workspace-transfers/${id}/chunks`);
            const refreshIndex = calls.indexOf(`GET /admin/workspace-transfers/${id}`);
            const secondChunkIndex = calls.lastIndexOf(`POST /admin/workspace-transfers/${id}/chunks`);
            expect(failedChunkIndex).toBeGreaterThanOrEqual(0);
            expect(refreshIndex).toBeGreaterThan(failedChunkIndex);
            expect(secondChunkIndex).toBeGreaterThan(refreshIndex);
            expect(calls.some((call) => call.includes('service-actions') && !call.includes('restore-preview'))).toBe(
                false,
            );
            expect(progress.some((view) => view.offset === UPLOAD_CHUNK_BYTES)).toBe(true);
            expect(progress.at(-1)?.state).toBe('ready');
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('stops before appending when the refreshed offset is off by one', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = 'd'.repeat(32);
        const file = new Blob([new Uint8Array(100)]);
        let chunkRequests = 0;

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                return jsonResponse(transfer({ id, size: 100 }), 202);
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${id}/chunks`) {
                chunkRequests += 1;
                throw new TypeError('connection dropped');
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${id}`) {
                return jsonResponse(transfer({ id, size: 100, state: 'uploading', offset: 1 }));
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;

        try {
            await expect(uploadImportFile(file, { sleep: async () => undefined })).rejects.toMatchObject({
                reselect: true,
                message: RESELECT_GUIDANCE,
            });
            expect(chunkRequests).toBe(1);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('wrong file or session shows reselect rather than append', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = 'e'.repeat(32);
        const file = new Blob([new Uint8Array(100)]);
        let chunkRequests = 0;

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                return jsonResponse(transfer({ id, size: 50 }), 202);
            }
            if (method === 'POST' && url.includes('/chunks')) {
                chunkRequests += 1;
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;
        try {
            await expect(uploadImportFile(file, { sleep: async () => undefined })).rejects.toMatchObject({
                reselect: true,
                message: RESELECT_GUIDANCE,
            });
            expect(chunkRequests).toBe(0);
        } finally {
            globalThis.fetch = originalFetch;
        }

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                return jsonResponse(transfer({ id, size: 100 }), 202);
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${id}/chunks`) {
                chunkRequests += 1;
                return jsonResponse({ message: 'not found' }, 404);
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${id}`) {
                return jsonResponse({ message: 'not found' }, 404);
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;
        try {
            await expect(uploadImportFile(file, { sleep: async () => undefined })).rejects.toMatchObject({
                reselect: true,
                message: RESELECT_GUIDANCE,
            });
            expect(chunkRequests).toBe(1);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('reloaded page cancels stale upload instead of appending', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const oldId = 'f'.repeat(32);
        const newId = '1'.repeat(32);
        const oldView = transfer({
            id: oldId,
            state: 'uploading',
            offset: UPLOAD_CHUNK_BYTES,
            size: UPLOAD_CHUNK_BYTES * 2,
        });
        const calls: string[] = [];
        let phase: 'stale' | 'fresh' = 'stale';
        let serverOffset = 0;
        let ready = false;

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            calls.push(`${method} ${url}`);
            if (method === 'GET' && url === '/admin/workspace-transfers/current') {
                return jsonResponse(oldView);
            }
            if (method === 'GET' && url === '/admin/server-maintenance') {
                return jsonResponse({ last_result: null, pending: null });
            }
            if (method === 'DELETE' && url === `/admin/workspace-transfers/${oldId}`) {
                return new Response(null, { status: 204 });
            }
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                phase = 'fresh';
                return jsonResponse(transfer({ id: newId, size: 100 }), 202);
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${oldId}/chunks`) {
                throw new Error('must never append to stale upload');
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${newId}/chunks`) {
                const form = init?.body as FormData;
                const chunk = form.get('chunk') as Blob;
                serverOffset += chunk.size;
                ready = true;
                return jsonResponse(transfer({ id: newId, offset: serverOffset, size: 100, state: 'inspecting' }), 202);
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${newId}`) {
                return jsonResponse(transfer({ id: newId, offset: 100, size: 100, state: 'ready' }));
            }
            if (method === 'GET' && url === '/admin/service-actions/restore-preview') {
                return jsonResponse(preview);
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;

        try {
            const mounted = await loadTransferPanelState();
            expect(mounted.transfer).toEqual(oldView);
            expect(mounted.maintenance).toEqual({
                last_result: null,
                pending: null,
                credential_cleanup_pending: false,
            });
            expect(phase).toBe('stale');
            expect(calls.some((call) => call.includes('/chunks'))).toBe(false);

            await expect(
                chooseImportFile(new Blob([new Uint8Array(100)]), mounted.transfer, {
                    sleep: async () => undefined,
                }),
            ).rejects.toThrow(/Cancel the existing transfer/);
            expect(calls.some((call) => call.includes('/chunks'))).toBe(false);

            const staleHtml = renderToStaticMarkup(<WorkspaceTransferPanel initialTransfer={oldView} />);
            expect(staleHtml).toContain('Uploading');
            expect(staleHtml).toContain('Cancel');

            await cancelWorkspaceTransfer(oldId);
            expect(calls).toContain(`DELETE /admin/workspace-transfers/${oldId}`);

            const fresh = await chooseImportFile(new Blob([new Uint8Array(100)]), null, {
                sleep: async () => undefined,
            });
            expect(fresh.transfer.id).toBe(newId);
            expect(phase).toBe('fresh');
            expect(ready).toBe(true);
            expect(calls.some((call) => call.includes(`/admin/workspace-transfers/${oldId}/chunks`))).toBe(false);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('restore confirmation keeps password input accessible and clears it after submit', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const storage = { setItem: vi.fn(), getItem: vi.fn(), removeItem: vi.fn() };
        const previousStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
        Object.defineProperty(globalThis, 'localStorage', { value: storage, configurable: true });

        const initial = { ...initialPasswordSubmit(), password: 'restore-secret' };
        const first = beginPasswordSubmit(initial);
        expect(first.password).toBe('restore-secret');
        expect(first.next).toEqual({ password: '', locked: true });
        expect(beginPasswordSubmit(first.next).password).toBeNull();
        expect(finishPasswordSubmit(first.next, false)).toEqual({ password: '', locked: false });

        const fields = renderToStaticMarkup(
            <RestoreConfirmationFields
                preview={preview}
                password=""
                locked={false}
                error={null}
                onPasswordChange={() => undefined}
                onSubmit={() => undefined}
                onCancel={() => undefined}
            />,
        );
        expect(fields).toContain('for="workspace-restore-current-password"');
        expect(fields).toContain('id="workspace-restore-current-password"');
        expect(fields).toContain('type="password"');
        expect(fields.toLowerCase()).toContain('autocomplete="current-password"');
        expect(fields).not.toMatch(/<input[^>]*\sdisabled=/);
        expect(fields.toLowerCase()).toContain('password stays the same');
        expect(fields.toLowerCase()).toContain('ai key is cleared');
        expect(fields.toLowerCase()).toContain('scheduled sources are disabled');
        const lockedFields = renderToStaticMarkup(
            <RestoreConfirmationFields
                preview={preview}
                password=""
                locked
                error={null}
                onPasswordChange={() => undefined}
                onSubmit={() => undefined}
                onCancel={() => undefined}
            />,
        );
        expect(lockedFields).toContain('id="workspace-restore-current-password"');
        expect(lockedFields).not.toMatch(/<input[^>]*\sdisabled=/);
        expect(lockedFields).toMatch(/readonly/i);

        let sentInit: RequestInit | undefined;
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            expect(requestUrl(input)).toBe('/admin/service-actions');
            sentInit = init;
            return jsonResponse({ id: 'accepted', action: 'confirm-restore', status: 'accepted' });
        }) as typeof fetch;
        try {
            expect(confirmRestorePayload(preview, 'restore-secret', 'transfer-id-1')).toEqual({
                preview_id: preview.id,
                digest: preview.digest,
                revision: preview.revision,
                transfer_id: 'transfer-id-1',
                current_password: 'restore-secret',
            });
            const result = await confirmRestore(preview, first.password ?? undefined, 'transfer-id-1');
            expect(result.status).toBe('accepted');
            expect(stringBody(sentInit?.body)).toContain('"current_password":"restore-secret"');
            expect(stringBody(sentInit?.body)).toContain('"transfer_id":"transfer-id-1"');
            expect(stringBody(sentInit?.body)).not.toContain('storage');
            expect(stringBody(sentInit?.body)).toContain('preview_id');
            expect(sentInit?.headers).toMatchObject({
                'X-XSRF-TOKEN': 'xsrf-test-token',
                'Content-Type': 'application/json',
            });
            expect(storage.setItem).not.toHaveBeenCalled();
            expect(storage.getItem).not.toHaveBeenCalled();
            expect(JSON.stringify(sentInit?.headers)).not.toContain('restore-secret');
            expect(httpStatusOf(() => new HttpError(409, 'conflict'))).toBe(409);
            expect(restoreConfirmationErrorMessage(new HttpError(409, 'conflict'))).toContain(
                'choose the archive again',
            );
            expect(restoreConfirmationErrorMessage(new HttpError(422, 'password wrong'))).toContain('password');
            expect(restoreConfirmationErrorMessage(new HttpError(429, 'slow down'))).toContain(
                'Too many password attempts',
            );
            expect(restoreConfirmationErrorMessage(new HttpError(403, 'denied'))).not.toContain(
                'retried automatically with',
            );
        } finally {
            globalThis.fetch = originalFetch;
            if (previousStorage) {
                Object.defineProperty(globalThis, 'localStorage', previousStorage);
            } else {
                delete (globalThis as { localStorage?: unknown }).localStorage;
            }
            restoreDocument();
        }
    });

    it('server mode never calls native export/inspect dialogs', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = '2'.repeat(32);
        const calls: Array<{ url: string; body: string }> = [];

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            calls.push({ url, body: stringBody(init?.body) });
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                return jsonResponse(transfer({ id, kind: 'export', state: 'preparing', size: 0 }), 202);
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${id}`) {
                return jsonResponse(transfer({ id, kind: 'export', state: 'ready', size: 4096 }));
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;

        try {
            const html = renderToStaticMarkup(<BackupPanel passwordEnabled serverMode />);
            expect(html).toMatch(/server mode/i);
            expect(html).toContain('Download workspace ZIP');
            expect(html).toContain('Choose ZIP');
            expect(html).not.toContain('Export workspace…');
            expect(html).not.toContain('Choose archive to preview…');
            expect(html).not.toContain('desktop app will ask');

            const result = await startExportTransfer('export-secret', { sleep: async () => undefined });
            expect(result.state).toBe('ready');
            expect(calls.every((call) => call.url.startsWith('/admin/workspace-transfers'))).toBe(true);
            expect(calls.some((call) => call.url.includes('/admin/service-actions'))).toBe(false);
            expect(calls.some((call) => /export-workspace|inspect-workspace/.test(call.body))).toBe(false);
            expect(calls.some((call) => call.body.includes('export-secret'))).toBe(true);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('download link uses actual ready state and shows preview consequences', () => {
        const ready = transfer({ id: '3'.repeat(32), kind: 'export', state: 'ready', size: 4096 });
        const readyHtml = renderToStaticMarkup(<WorkspaceTransferPanel initialTransfer={ready} />);
        expect(readyHtml).toContain('Download workspace ZIP');
        expect(readyHtml).toContain(`href="/admin/workspace-transfers/${ready.id}/download"`);
        const preparingHtml = renderToStaticMarkup(
            <WorkspaceTransferPanel initialTransfer={{ ...ready, state: 'preparing' }} />,
        );
        expect(preparingHtml).not.toContain(`/admin/workspace-transfers/${ready.id}/download`);

        const uploading = transfer({ state: 'uploading', offset: 48 * 1024 * 1024, size: 132 * 1024 * 1024 });
        const progressHtml = renderToStaticMarkup(<WorkspaceTransferPanel initialTransfer={uploading} />);
        expect(progressHtml).toContain('48.0 MB');
        expect(progressHtml).toContain('132 MB');
        expect(progressHtml).toMatch(/36%/);

        const importHtml = renderToStaticMarkup(
            <WorkspaceTransferPanel initialTransfer={transfer({ state: 'ready' })} initialPreview={preview} />,
        );
        expect(importHtml).toContain('Profiles');
        expect(importHtml).toContain('Pipelines');
        expect(importHtml).toContain('Documents');
        expect(importHtml).toContain('Old AI references will be cleared.');
        expect(importHtml.toLowerCase()).toContain('password stays the same');
        expect(importHtml.toLowerCase()).toContain('ai key is cleared');
        expect(importHtml.toLowerCase()).toContain('scheduled sources are disabled');
        expect(importHtml).not.toContain('/secret/');

        const maintenanceHtml = renderToStaticMarkup(
            <ServerMaintenanceNotice
                initial={{
                    last_result: {
                        key: 'restore_committed',
                        message: 'Workspace restored. Sign in again with the same password.',
                    },
                    pending: null,
                }}
            />,
        );
        expect(maintenanceHtml).toContain('Last maintenance result');
        expect(maintenanceHtml).toContain('Workspace restored');
        expect(maintenanceHtml).not.toContain('/secret/');
    });

    it('treats a dropped final response as ready and passes AbortSignal to preview fetches', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = '5'.repeat(32);
        const file = new Blob([new Uint8Array(5)]);
        const controller = new AbortController();
        let chunkRequests = 0;
        let previewSignal: AbortSignal | null | undefined;

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            const method = init?.method ?? 'GET';
            if (!(method === 'POST' && url === '/admin/workspace-transfers')) {
                expect(init?.signal).toBe(controller.signal);
            }
            if (method === 'POST' && url === '/admin/workspace-transfers') {
                return jsonResponse(transfer({ id, size: 5 }), 202);
            }
            if (method === 'POST' && url === `/admin/workspace-transfers/${id}/chunks`) {
                chunkRequests += 1;
                // The final bytes were accepted and inspection already finished,
                // but the response was lost before reaching the browser.
                throw new TypeError('response dropped after final chunk');
            }
            if (method === 'GET' && url === `/admin/workspace-transfers/${id}`) {
                return jsonResponse(transfer({ id, offset: 5, size: 5, state: 'ready' }));
            }
            if (method === 'GET' && url === '/admin/service-actions/restore-preview') {
                previewSignal = init?.signal;
                return jsonResponse(preview);
            }
            throw new Error(`unexpected fetch ${method} ${url}`);
        }) as typeof fetch;

        try {
            const result = await uploadImportFile(file, {
                signal: controller.signal,
                sleep: async () => undefined,
            });
            expect(chunkRequests).toBe(1);
            expect(result.transfer.state).toBe('ready');
            expect(result.transfer.offset).toBe(5);
            expect(result.preview).toEqual(preview);
            expect(previewSignal).toBe(controller.signal);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('mount state loads current and maintenance with signals and preview refresh', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const id = '6'.repeat(32);
        const controller = new AbortController();
        const readyView = transfer({ id, state: 'ready', offset: 100, size: 100 });
        const calls: Array<{ url: string; signal?: AbortSignal | null }> = [];

        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            calls.push({ url, signal: init?.signal });
            expect(init?.signal).toBe(controller.signal);
            if (url === '/admin/workspace-transfers/current') {
                return jsonResponse(readyView);
            }
            if (url === '/admin/server-maintenance') {
                return jsonResponse({ last_result: null, pending: null });
            }
            if (url === '/admin/service-actions/restore-preview') {
                return jsonResponse(preview);
            }
            throw new Error(`unexpected fetch ${url}`);
        }) as typeof fetch;

        try {
            const { ui, shouldPoll } = await loadMountedTransferPanelState(undefined, controller.signal);
            expect(ui.transfer).toEqual(readyView);
            expect(ui.preview).toEqual(preview);
            expect(ui.confirmOpen).toBe(false);
            expect(shouldPoll).toBe(false);
            expect(calls.map((call) => call.url).sort()).toEqual([
                '/admin/server-maintenance',
                '/admin/service-actions/restore-preview',
                '/admin/workspace-transfers/current',
            ]);
            expect(calls.every((call) => call.signal === controller.signal)).toBe(true);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('restore submit/status transitions close the modal and settle committed, failed and null states', () => {
        const opened = initialTransferPanelUiState({
            transfer: transfer({ state: 'ready' }),
            preview,
            confirmOpen: true,
            restorePassword: { password: '', locked: true },
            confirming: true,
        });
        const accepted = restoreSubmitAccepted(opened);
        expect(accepted.confirmOpen).toBe(false);
        expect(accepted.restorePassword).toEqual({ password: '', locked: false });
        expect(accepted.reconnecting).toBe(true);
        expect(accepted.transfer?.state).toBe('restoring');
        expect(accepted.notice).toContain('Replacement accepted');

        const rejected = restoreSubmitRejected(opened, new HttpError(422, 'The password is incorrect.'));
        expect(rejected.confirmOpen).toBe(true);
        expect(rejected.restorePassword).toEqual({ password: '', locked: false });
        expect(rejected.restoreError).toContain('password');
        expect(rejected.confirming).toBe(false);

        const pending = applyTransferPanelStatus(accepted, {
            transfer: null,
            preview: null,
            maintenance: { last_result: null, pending: 'restore' },
        });
        expect(pending.transfer).toBeNull();
        expect(pending.confirmOpen).toBe(false);
        expect(pending.restorePassword.locked).toBe(false);
        expect(pending.reconnecting).toBe(true);
        expect(pending.notice).toContain('still in progress');

        const committed = applyTransferPanelStatus(pending, {
            transfer: null,
            preview: null,
            maintenance: {
                last_result: { key: 'restore_committed', message: 'Workspace restored.' },
                pending: null,
            },
        });
        expect(committed.transfer).toBeNull();
        expect(committed.preview).toBeNull();
        expect(committed.confirmOpen).toBe(false);
        expect(committed.reconnecting).toBe(false);
        expect(committed.returnToLogin).toBe(true);
        expect(committed.notice).toContain('Return to the sign-in page');
        expect(committed.restorePassword.locked).toBe(false);

        const failed = applyTransferPanelStatus(accepted, {
            transfer: transfer({ state: 'restoring' }),
            preview,
            maintenance: {
                last_result: {
                    key: 'restore_failed',
                    message: 'The workspace restore failed. Your original workspace was kept.',
                },
                pending: null,
            },
        });
        expect(failed.transfer).toBeNull();
        expect(failed.confirmOpen).toBe(false);
        expect(failed.reconnecting).toBe(false);
        expect(failed.error).toContain('restore failed');
        expect(failed.restorePassword.locked).toBe(false);
        expect(failed.returnToLogin).toBe(false);

        const settledNull = applyTransferPanelStatus(
            { ...accepted, returnToLogin: false, notice: 'accepted' },
            { transfer: null, preview: null, maintenance: { last_result: null, pending: null } },
        );
        expect(settledNull.transfer).toBeNull();
        expect(settledNull.confirmOpen).toBe(false);
        expect(settledNull.reconnecting).toBe(false);
        expect(settledNull.restorePassword.locked).toBe(false);
        expect(settledNull.notice).toBe('');

        const authFailure = applyTransferPanelStatusFailure(pending, new HttpError(403, 'denied'));
        expect(authFailure.notice).toContain('password was not sent again');
        expect(authFailure.restorePassword.password).toBe('');
        expect(authFailure.reconnecting).toBe(true);
        expect(authFailure.error).toBeNull();
    });

    it('ambiguous restore confirmation closes the modal, locks the password and exposes status refresh', () => {
        const opened = initialTransferPanelUiState({
            transfer: transfer({ state: 'ready' }),
            preview,
            confirmOpen: true,
            restorePassword: { password: 'restore-secret', locked: true },
            confirming: true,
        });
        for (const reason of [
            new TypeError('connection dropped after confirmation'),
            new HttpError(502, 'bad gateway'),
            new HttpError(503, 'unavailable'),
            new HttpError(504, 'gateway timeout'),
            new HttpError(409, 'duplicate confirmation race'),
        ]) {
            expect(isAmbiguousRestoreConfirmation(reason)).toBe(true);
            const next = restoreSubmitRejected(opened, reason);
            expect(next.confirmOpen).toBe(false);
            expect(next.reconnecting).toBe(true);
            expect(next.returnToLogin).toBe(false);
            expect(next.restorePassword).toEqual({ password: '', locked: true });
            expect(next.restoreError).toBeNull();
            expect(next.notice).toBe(RESTORE_AMBIGUOUS_NOTICE);
            expect(next.notice).toContain('Do not submit it again');
            expect(
                restoreStatusActionVisible({
                    returnToLogin: next.returnToLogin,
                    reconnecting: next.reconnecting,
                    maintenance: next.maintenance,
                    transfer: next.transfer,
                }),
            ).toBe(true);
        }

        for (const reason of [
            new HttpError(422, 'The password is incorrect.'),
            new HttpError(429, 'slow down'),
            new HttpError(401, 'unauthenticated'),
        ]) {
            expect(isAmbiguousRestoreConfirmation(reason)).toBe(false);
            const next = restoreSubmitRejected(opened, reason);
            expect(next.confirmOpen).toBe(true);
            expect(next.reconnecting).toBe(false);
            expect(next.restorePassword).toEqual({ password: '', locked: false });
            expect(next.restoreError).toBe(restoreConfirmationErrorMessage(reason));
            expect(
                restoreStatusActionVisible({
                    returnToLogin: next.returnToLogin,
                    reconnecting: next.reconnecting,
                    maintenance: next.maintenance,
                    transfer: next.transfer,
                }),
            ).toBe(false);
        }

        expect(statusRefreshIsCurrent(2, 2)).toBe(true);
        expect(statusRefreshIsCurrent(2, 3)).toBe(false);
    });

    it('pending restore or update overrides stale last_result and reloaded restoring stays checkable', () => {
        const restoring = transfer({ id: '9'.repeat(32), state: 'restoring' });
        const staleCommitted = {
            last_result: { key: 'restore_committed', message: 'Older restore completed.' },
            pending: 'restore',
        };
        const onPendingRestore = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: restoring,
            preview,
            maintenance: staleCommitted,
        });
        expect(onPendingRestore.transfer).toEqual(restoring);
        expect(onPendingRestore.preview).toEqual(preview);
        expect(onPendingRestore.confirmOpen).toBe(false);
        expect(onPendingRestore.restorePassword).toEqual({ password: '', locked: false });
        expect(onPendingRestore.reconnecting).toBe(true);
        expect(onPendingRestore.returnToLogin).toBe(false);
        expect(onPendingRestore.error).toBeNull();
        expect(onPendingRestore.notice).toContain('workspace restore is still in progress');

        const onPendingFailed = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: restoring,
            preview: null,
            maintenance: {
                last_result: { key: 'restore_failed', message: 'Older restore failed.' },
                pending: 'restore',
            },
        });
        expect(onPendingFailed.transfer).toEqual(restoring);
        expect(onPendingFailed.reconnecting).toBe(true);
        expect(onPendingFailed.error).toBeNull();
        expect(onPendingFailed.returnToLogin).toBe(false);
        expect(onPendingFailed.notice).toContain('workspace restore is still in progress');

        const readyExport = transfer({ id: '8'.repeat(32), kind: 'export', state: 'ready', size: 10 });
        const onPendingUpdate = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: readyExport,
            preview: null,
            maintenance: {
                last_result: { key: 'restore_committed', message: 'Older restore completed.' },
                pending: 'update',
            },
        });
        expect(onPendingUpdate.transfer).toEqual(readyExport);
        expect(onPendingUpdate.reconnecting).toBe(true);
        expect(onPendingUpdate.returnToLogin).toBe(false);
        expect(onPendingUpdate.error).toBeNull();
        expect(onPendingUpdate.notice).toContain('server update is still in progress');

        const reloadedRestoring = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: restoring,
            preview: null,
            maintenance: { last_result: null, pending: null },
        });
        expect(reloadedRestoring.transfer).toEqual(restoring);
        expect(reloadedRestoring.reconnecting).toBe(true);
        expect(reloadedRestoring.returnToLogin).toBe(false);
        expect(reloadedRestoring.error).toBeNull();
        expect(canStartImport(reloadedRestoring.transfer)).toBe(false);

        const reloadedPendingStaleFailed = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: restoring,
            preview: null,
            maintenance: {
                last_result: { key: 'restore_failed', message: 'Older restore failed.' },
                pending: 'restore',
            },
        });
        expect(reloadedPendingStaleFailed.transfer).toEqual(restoring);
        expect(reloadedPendingStaleFailed.reconnecting).toBe(true);
        expect(reloadedPendingStaleFailed.error).toBeNull();

        const updateNotice = renderToStaticMarkup(
            <ServerMaintenanceNotice initial={{ last_result: null, pending: 'update' }} />,
        );
        expect(updateNotice).toContain('Server update in progress');
        expect(updateNotice).toContain('server update is still in progress');

        const pendingWithOldResult = renderToStaticMarkup(
            <ServerMaintenanceNotice
                initial={{
                    last_result: {
                        key: 'restore_committed',
                        message: 'Older restore message must stay hidden.',
                    },
                    pending: 'restore',
                }}
            />,
        );
        expect(pendingWithOldResult).toContain('Workspace restore in progress');
        expect(pendingWithOldResult).not.toContain('Older restore message');
        expect(pendingWithOldResult).not.toContain('Last maintenance result');

        const cleanupNotice = renderToStaticMarkup(
            <ServerMaintenanceNotice
                initial={{ last_result: null, pending: null, credential_cleanup_pending: true }}
            />,
        );
        expect(cleanupNotice).toContain('Workspace credential cleanup pending');
        expect(cleanupNotice).toContain('imports stay blocked');

        const updateStatusButton = renderToStaticMarkup(
            <WorkspaceTransferPanel initialMaintenance={{ last_result: null, pending: 'update' }} />,
        );
        expect(updateStatusButton).toContain('Check update status');
        const restoreStatusButton = renderToStaticMarkup(
            <WorkspaceTransferPanel initialMaintenance={{ last_result: null, pending: 'restore' }} />,
        );
        expect(restoreStatusButton).toContain('Check restore status');
    });

    it('reloading a restoring current slot with stale outcome stays restoring and checkable', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const restoring = transfer({ id: 'a'.repeat(32), state: 'restoring', offset: 0, size: 100 });
        globalThis.fetch = (async (input: RequestInfo | URL) => {
            const url = requestUrl(input);
            if (url === '/admin/workspace-transfers/current') {
                return jsonResponse(restoring);
            }
            if (url === '/admin/server-maintenance') {
                return jsonResponse({
                    last_result: { key: 'restore_committed', message: 'Older restore completed.' },
                    pending: 'restore',
                });
            }
            throw new Error(`unexpected fetch ${url}`);
        }) as typeof fetch;
        try {
            const { ui, shouldPoll } = await loadMountedTransferPanelState();
            expect(shouldPoll).toBe(false);
            expect(ui.transfer).toEqual(restoring);
            expect(ui.reconnecting).toBe(true);
            expect(ui.returnToLogin).toBe(false);
            expect(ui.error).toBeNull();
            expect(ui.confirmOpen).toBe(false);
            expect(ui.restorePassword.locked).toBe(false);
            expect(ui.notice).toContain('workspace restore is still in progress');
            expect(canStartImport(ui.transfer)).toBe(false);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('check restore status fetches current and maintenance and settles failed outcomes', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const controller = new AbortController();
        let outcome: unknown = {
            last_result: {
                key: 'restore_failed',
                message: 'The workspace restore failed. Your original workspace was kept.',
            },
            pending: null,
        };
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            expect(init?.signal).toBe(controller.signal);
            if (url === '/admin/workspace-transfers/current') {
                return new Response(null, { status: 404 });
            }
            if (url === '/admin/server-maintenance') {
                return jsonResponse(outcome);
            }
            throw new Error(`unexpected fetch ${url}`);
        }) as typeof fetch;
        try {
            const accepted = restoreSubmitAccepted(
                initialTransferPanelUiState({
                    transfer: transfer({ state: 'restoring' }),
                    preview,
                    confirmOpen: true,
                }),
            );
            const failed = await refreshTransferPanelUiState(accepted, undefined, controller.signal);
            expect(failed.transfer).toBeNull();
            expect(failed.confirmOpen).toBe(false);
            expect(failed.reconnecting).toBe(false);
            expect(failed.error).toContain('restore failed');
            expect(failed.restorePassword).toEqual({ password: '', locked: false });
            expect(canStartImport(failed.transfer)).toBe(true);

            outcome = {
                last_result: { key: 'restore_committed', message: 'Workspace restored.' },
                pending: null,
            };
            const committed = await refreshTransferPanelUiState(accepted, undefined, controller.signal);
            expect(committed.returnToLogin).toBe(true);
            expect(committed.notice).toContain('Return to the sign-in page');
            expect(committed.transfer).toBeNull();
            expect(committed.reconnecting).toBe(false);

            outcome = { last_result: null, pending: null };
            const cleared = await refreshTransferPanelUiState(accepted, undefined, controller.signal);
            expect(cleared.transfer).toBeNull();
            expect(cleared.confirmOpen).toBe(false);
            expect(cleared.reconnecting).toBe(false);
            expect(cleared.restorePassword.locked).toBe(false);
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('maintenance notice refresh queries the safe endpoint with AbortSignal', async () => {
        const originalFetch = globalThis.fetch;
        const controller = new AbortController();
        const calls: Array<{ url: string; signal?: AbortSignal | null }> = [];
        let phase = 0;
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            calls.push({ url: requestUrl(input), signal: init?.signal });
            phase += 1;
            return jsonResponse(
                phase === 1
                    ? { last_result: null, pending: 'restore' }
                    : {
                          last_result: { key: 'restore_committed', message: 'Workspace restored.' },
                          pending: null,
                      },
            );
        }) as typeof fetch;
        try {
            const first = await refreshServerMaintenanceNotice(controller.signal);
            expect(first.pending).toBe('restore');
            expect(first.credential_cleanup_pending).toBe(false);
            const second = await refreshServerMaintenanceNotice(controller.signal);
            expect(second.last_result?.key).toBe('restore_committed');
            expect(calls.every((call) => call.url === '/admin/server-maintenance')).toBe(true);
            expect(calls.every((call) => call.signal === controller.signal)).toBe(true);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });

    it('download ready state follows the latest returned export transfer', () => {
        const oldView = transfer({ id: '7'.repeat(32), kind: 'export', state: 'preparing', size: 0 });
        const latest = transfer({ id: '8'.repeat(32), kind: 'export', state: 'ready', size: 4096 });
        const next = applyTransferPanelStatus(initialTransferPanelUiState({ transfer: oldView }), {
            transfer: latest,
            preview: null,
            maintenance: null,
        });
        expect(next.transfer).toEqual(latest);
        expect(transferDownloadReady(next.transfer)).toBe(true);
        expect(transferSettledNotice(latest)).toBe('Workspace ZIP is ready to download.');
        expect(transferSettledNotice(oldView)).toBeNull();
        expect(transferSettledNotice(transfer({ state: 'failed', error: 'export_failed' }))).toBe('');
        expect(workspaceTransferDownloadUrl(next.transfer!.id)).toBe(
            `/admin/workspace-transfers/${latest.id}/download`,
        );
        const html = renderToStaticMarkup(<WorkspaceTransferPanel initialTransfer={latest} />);
        expect(html).toContain(`href="/admin/workspace-transfers/${latest.id}/download"`);
        expect(html).not.toContain(oldView.id);

        const withStaleOutcome = applyTransferPanelStatus(initialTransferPanelUiState(), {
            transfer: latest,
            preview: null,
            maintenance: {
                last_result: { key: 'restore_committed', message: 'An older restore completed.' },
                pending: null,
            },
        });
        expect(withStaleOutcome.transfer).toEqual(latest);
        expect(withStaleOutcome.returnToLogin).toBe(false);
    });

    it('polls with abortable timers and stops without retrying credentials', async () => {
        vi.useFakeTimers();
        const calls: Array<{ url: string; signal?: AbortSignal | null }> = [];
        const originalFetch = globalThis.fetch;
        const id = '4'.repeat(32);
        let shows = 0;
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = requestUrl(input);
            calls.push({ url, signal: init?.signal });
            if (url === `/admin/workspace-transfers/${id}`) {
                shows += 1;
                return jsonResponse(
                    transfer({
                        id,
                        kind: 'export',
                        state: shows >= 2 ? 'ready' : 'preparing',
                        size: 10,
                    }),
                );
            }
            throw new Error(`unexpected fetch ${url}`);
        }) as typeof fetch;

        try {
            const waiting = waitForTransfer(
                id,
                { initial: transfer({ id, kind: 'export', state: 'preparing', size: 0 }) },
                {
                    sleep: (ms, signal) =>
                        new Promise((resolve, reject) => {
                            const timer = setTimeout(resolve, ms);
                            signal?.addEventListener('abort', () => {
                                clearTimeout(timer);
                                reject(new DOMException('Aborted', 'AbortError'));
                            });
                        }),
                },
            );
            await vi.advanceTimersByTimeAsync(TRANSFER_POLL_MS);
            await vi.advanceTimersByTimeAsync(TRANSFER_POLL_MS);
            await expect(waiting).resolves.toMatchObject({ state: 'ready' });
            expect(calls.filter((call) => call.url === `/admin/workspace-transfers/${id}`).length).toBe(2);

            let unauthorizedCalls = 0;
            globalThis.fetch = (async () => {
                unauthorizedCalls += 1;
                return jsonResponse({ message: 'unauthenticated' }, 401);
            }) as typeof fetch;
            const rejected = waitForTransfer(
                id,
                { initial: transfer({ id, state: 'preparing' }) },
                { sleep: async () => undefined },
            );
            await expect(rejected).rejects.toMatchObject({ status: 401 });
            expect(unauthorizedCalls).toBe(1);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });
});

function httpStatusOf(factory: () => Error): number | undefined {
    const error = factory();
    return (error as Error & { status?: number }).status;
}
