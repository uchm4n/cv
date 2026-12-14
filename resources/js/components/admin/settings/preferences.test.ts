import { describe, expect, it } from 'vite-plus/test';

import {
    clearDraftForProvider,
    confirmRestorePayload,
    credentialStatusLabel,
    type AiDraft,
    type RestorePreviewView,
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
    });

    it('keeps the draft when the provider is unchanged', () => {
        expect(clearDraftForProvider(draft, 'openrouter')).toEqual(draft);
    });
});

describe('credentialStatusLabel', () => {
    it('surfaces an unavailable store as retryable, never as no key', () => {
        expect(credentialStatusLabel({ has_key: false, storage: 'none', unavailable: true })).toContain('unavailable');
        expect(credentialStatusLabel({ has_key: true, storage: 'os', unavailable: false })).toContain('saved');
        expect(credentialStatusLabel({ has_key: false, storage: 'none', unavailable: false })).toContain('No key');
    });
});
