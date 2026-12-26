import { describe, expect, it } from 'vite-plus/test';

import {
    browserHealthDetail,
    browserHealthLabel,
    browserStateLabel,
    clearDraftForProvider,
    confirmRestorePayload,
    credentialStatusLabel,
    fetchUpdate,
    serverWebsocketEndpoint,
    updateAction,
    updateLabel,
    updateRetryAction,
    probeDetailLine,
    probeReasonHint,
    probeReasonLabel,
    probeStatusLabel,
    type AiDraft,
    type RestorePreviewView,
    type UpdateFailure,
    type UpdateView,
} from './preferences';

const preview: RestorePreviewView = {
    id: 'preview-id-1',
    digest: 'a'.repeat(64),
    version: 1,
    created_at: '2026-12-14T00:00:00Z',
    uncompressed_size: 4096,
    revision: 7,
    summary: { profiles: 2, pipelines: 1, documents: 2, bytes: 999 },
    warnings: ['watch out'],
};

describe('confirmRestorePayload', () => {
    it('echoes exactly the server-issued binding and no path', () => {
        expect(confirmRestorePayload(preview)).toEqual({
            preview_id: 'preview-id-1',
            digest: 'a'.repeat(64),
            revision: 7,
        });
    });

    it('adds the current password only when one was entered', () => {
        expect(confirmRestorePayload(preview, 'entered-secret')).toEqual({
            preview_id: 'preview-id-1',
            digest: 'a'.repeat(64),
            revision: 7,
            current_password: 'entered-secret',
        });
        expect(confirmRestorePayload(preview, '')).not.toHaveProperty('current_password');
    });
});

const draft: AiDraft = {
    provider: 'openrouter',
    model: 'openai/gpt-4o-mini',
    key: 'secret-canary',
    endpoint: 'https://openrouter.ai/api/v1',
    effort: 'low',
    session_id: 'session-1',
    evaluation_timeout_minutes: '5',
};

describe('provider_change_clears_draft', () => {
    it('clears model, key, endpoint, effort and session when the provider changes', () => {
        const next = clearDraftForProvider(draft, 'anthropic');

        expect(next).toMatchObject({
            provider: 'anthropic',
            model: '',
            key: '',
            endpoint: '',
            effort: '',
            session_id: '',
        });
        expect(next.evaluation_timeout_minutes).toBe('5');
    });

    it('keeps the draft when the provider is unchanged', () => {
        expect(clearDraftForProvider(draft, 'openrouter')).toEqual(draft);
    });
});

describe('server diagnostics labels', () => {
    it('derives the canonical secure WebSocket origin from the validated HTTPS origin', () => {
        expect(serverWebsocketEndpoint('https://cv.example.com')).toBe('wss://cv.example.com');
        expect(serverWebsocketEndpoint('not a url')).toBe('');
    });

    it('labels detection fallback without claiming live Running', () => {
        expect(browserStateLabel('ready')).toBe('Detected');
        expect(browserStateLabel('missing')).toBe('Not detected');
        expect(browserStateLabel('unavailable')).toBe('Unavailable');
        expect(browserStateLabel(null)).toBe('Not checked');
    });

    it('labels live browser health truthfully', () => {
        expect(browserHealthLabel({ running: true, state: 'ready', display: ':1' })).toBe('Running');
        expect(browserHealthLabel({ running: false, state: 'ready', display: ':1' })).toBe('Not running');
        expect(browserHealthLabel({ running: false, state: 'missing', display: ':1' })).toBe('Chrome missing');
        expect(browserHealthLabel({ running: false, state: 'unavailable', display: ':1' })).toBe('Unavailable');
        expect(browserHealthLabel(null)).toBe('Not checked');
    });

    it('explains missing, unavailable and ready-but-stopped live states clearly', () => {
        expect(browserHealthDetail({ running: false, state: 'missing', display: ':1' })).toContain('not found');
        expect(browserHealthDetail({ running: false, state: 'unavailable', display: ':1' })).toContain(
            'not running or could not be verified',
        );
        expect(browserHealthDetail({ running: false, state: 'unavailable', display: null })).toContain(
            'No server display is configured',
        );
        expect(browserHealthDetail({ running: false, state: 'ready', display: ':1' })).toContain('not running yet');
        expect(browserHealthDetail({ running: true, state: 'ready', display: ':1' })).toBeNull();
        expect(browserHealthDetail(null)).toBeNull();
    });
});

describe('credentialStatusLabel', () => {
    it('surfaces an unavailable store as retryable, never as no key', () => {
        expect(credentialStatusLabel({ has_key: false, storage: 'none', unavailable: true })).toContain('unavailable');
        expect(credentialStatusLabel({ has_key: true, storage: 'os', unavailable: false })).toContain('saved');
        expect(credentialStatusLabel({ has_key: false, storage: 'none', unavailable: false })).toContain('No key');
    });

    it('uses the owner-only file copy on the server without exposing a path', () => {
        const label = credentialStatusLabel({ has_key: true, storage: 'file', unavailable: false });
        expect(label).toContain('Saved on this server with owner-only file permissions');
        expect(label).not.toContain('/');
        expect(label).not.toContain('credential');
        expect(credentialStatusLabel({ has_key: true, storage: 'session', unavailable: false })).toContain(
            'session only',
        );
    });

    it('shows the backend recovery instruction when credentials are unavailable', () => {
        const recovery = 'Restore the original backend selection and remove the old saved key before switching.';
        expect(credentialStatusLabel({ has_key: false, storage: 'none', unavailable: true, recovery })).toContain(
            recovery,
        );
    });
});

const notice = {
    version: '0.1.4',
    notes_url: 'https://github.com/owner/cv/releases/tag/v0.1.4',
    download_url: 'https://github.com/owner/cv/releases/download/v0.1.4/cv-macos-arm64.zip',
};

const available: UpdateView = {
    installed_version: '0.1.3',
    enabled: true,
    configured: true,
    status: 'update_available',
    last_checked_at: 1_700_000_000,
    update: notice,
    phase: 'idle',
    received_bytes: 0,
    total_bytes: null,
    failure: null,
    can_update: true,
    show_toast: true,
};

const downloading: UpdateView = {
    ...available,
    phase: 'downloading',
    received_bytes: 68,
    total_bytes: 100,
};

const ready: UpdateView = { ...available, phase: 'ready' };
const installing: UpdateView = { ...available, phase: 'installing' };
const installed: UpdateView = {
    ...available,
    installed_version: '0.1.4',
    status: 'up_to_date',
    update: null,
    phase: 'installed',
};
const disabled: UpdateView = {
    ...available,
    enabled: false,
    status: 'disabled',
    update: null,
    can_update: false,
    show_toast: false,
};

describe('download, later and restart use the verified phase', () => {
    it('offers download only for an available release on a self-updating build', () => {
        expect(updateAction(available)).toBe('download-update');
        expect(updateAction({ ...available, can_update: false })).toBeNull();
        expect(updateAction({ ...available, enabled: false })).toBeNull();
        expect(updateAction({ ...available, status: 'up_to_date', update: null })).toBeNull();
        expect(updateLabel(available)).toBe('CV 0.1.4 is available.');
    });

    it('keeps Ready plus Later actionable in Settings and labels each verified phase', () => {
        expect(updateLabel(ready)).toBe('Update ready!');
        expect(updateAction(ready)).toBe('install-update');
        expect(updateAction({ ...ready, show_toast: false })).toBe('install-update');
        expect(updateLabel({ ...ready, show_toast: false })).toBe('Update ready!');
        expect(updateLabel(downloading)).toBe('Downloading update… 68%');
        expect(updateAction(downloading)).toBeNull();
        expect(updateLabel(disabled)).toBe('Update checks are off.');
        expect(updateAction(disabled)).toBeNull();
    });
});

describe('unknown length and accepted actions never imply completion', () => {
    it('never invents a percentage or completion from bytes alone', () => {
        expect(updateLabel(downloading)).toBe('Downloading update… 68%');
        expect(updateLabel({ ...downloading, total_bytes: null })).toBe('Downloading update…');
        expect(updateLabel({ ...downloading, total_bytes: 0 })).toBe('Downloading update…');
        expect(updateAction(downloading)).toBeNull();
        expect(updateAction({ ...downloading, received_bytes: downloading.total_bytes! })).toBeNull();
        expect(updateLabel({ ...downloading, received_bytes: downloading.total_bytes! })).toBe(
            'Downloading update… 100%',
        );
    });

    it('waits for the installed phase before showing success or accepting actions', () => {
        expect(updateAction(installing)).toBeNull();
        expect(updateLabel(installing)).not.toContain('updated');
        expect(updateAction({ ...available, phase: 'checking' })).toBeNull();
        expect(updateLabel({ ...available, phase: 'checking' })).toBe('Checking for updates…');
        expect(updateAction(installed)).toBeNull();
        expect(updateLabel(installed)).toBe('CV has been updated to 0.1.4.');
    });

    it('shows each failure reason and retries only recoverable failures', () => {
        const cases: Array<[UpdateFailure, string, 'check-updates' | 'download-update' | null]> = [
            ['check', 'Could not check for updates.', 'check-updates'],
            ['network', 'Could not download the update. Check your connection and try again.', 'download-update'],
            ['integrity', 'The downloaded update failed verification. Try again.', 'download-update'],
            ['package', 'The update could not be prepared. Try again.', 'download-update'],
            ['location', 'CV cannot update this installation in place. Download the update manually.', null],
            ['backup', 'CV could not save a recovery backup. Try again.', 'download-update'],
            ['install', 'The update could not be installed. Download the update manually if needed.', null],
        ];

        for (const [failure, label, retry] of cases) {
            const view: UpdateView = { ...available, phase: 'failed', failure };
            expect(updateLabel(view)).toBe(label);
            expect(updateAction(view)).toBeNull();
            expect(updateRetryAction(view)).toBe(retry);
        }
        expect(updateRetryAction({ ...available, phase: 'failed', failure: 'network', can_update: false })).toBeNull();
        expect(updateRetryAction({ ...available, phase: 'failed', failure: 'backup', update: null })).toBeNull();
        expect(updateRetryAction({ ...available, phase: 'failed', failure: 'check', configured: false })).toBeNull();
        expect(updateRetryAction(available)).toBeNull();
    });
});

describe('fetchUpdate', () => {
    it('reads the owner update view with the abort signal', async () => {
        const original = globalThis.fetch;
        const calls: Array<{ input: RequestInfo | URL; init?: RequestInit }> = [];
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            calls.push({ input, init });
            return { ok: true, status: 200, json: async () => available } as Response;
        }) as unknown as typeof fetch;
        try {
            const controller = new AbortController();
            await expect(fetchUpdate(controller.signal)).resolves.toEqual(available);
            expect(calls).toHaveLength(1);
            expect(calls[0].input).toBe('/admin/update');
            expect(calls[0].init?.headers).toEqual({ Accept: 'application/json' });
            expect(calls[0].init?.signal).toBe(controller.signal);
        } finally {
            globalThis.fetch = original;
        }
    });

    it('rejects non-ok responses instead of treating them as a view', async () => {
        const original = globalThis.fetch;
        globalThis.fetch = (async () =>
            ({ ok: false, status: 503, json: async () => ({}) }) as Response) as unknown as typeof fetch;
        try {
            await expect(fetchUpdate(new AbortController().signal)).rejects.toThrow('(503)');
        } finally {
            globalThis.fetch = original;
        }
    });
});

describe('probe diagnostics', () => {
    it('labels every capability status', () => {
        expect(probeStatusLabel('ok')).toBe('Passed');
        expect(probeStatusLabel('failed')).toBe('Failed');
        expect(probeStatusLabel('unavailable')).toBe('Temporarily unavailable');
        expect(probeStatusLabel('skipped')).toBe('Not tested');
    });

    it('explains provider limit and request failures with actionable hints', () => {
        expect(probeReasonLabel('quota_exceeded')).toBe('Quota or spending limit reached');
        expect(probeReasonHint('quota_exceeded')).toBe('Check provider credits, billing, or spending limits.');
        expect(probeReasonLabel('rate_limited')).toBe('Rate limited');
        expect(probeReasonHint('rate_limited')).toContain('try again');
        expect(probeReasonLabel('invalid_request')).toBe('Request rejected');
        expect(probeReasonHint('invalid_request')).toContain('reasoning effort');
        expect(probeReasonHint('redirect')).toContain('protect the key');
    });

    it('falls back cleanly for unknown reasons', () => {
        expect(probeReasonLabel('future_reason')).toBe('Provider error');
        expect(probeReasonHint('future_reason')).toBe('Check the provider error details.');
    });

    it('formats status, provider code, and retry delay into one line', () => {
        expect(probeDetailLine(undefined)).toBeNull();
        expect(probeDetailLine({ message: 'x' })).toBeNull();
        expect(
            probeDetailLine({ http_status: 429, provider_code: 'insufficient_quota', retry_after_seconds: 20 }),
        ).toBe('HTTP 429 · insufficient_quota · retry after 20s');
        expect(probeDetailLine({ http_status: 402 })).toBe('HTTP 402');
    });
});
