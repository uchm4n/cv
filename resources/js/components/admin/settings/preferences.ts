import { xsrfToken } from '@/lib/utils';

export interface AiDraft {
    provider: string;
    model: string;
    key: string;
    endpoint: string;
    effort: string;
    session_id: string;
}

/** Switching provider discards every destination-bound draft field. */
export function clearDraftForProvider(draft: AiDraft, provider: string): AiDraft {
    if (draft.provider === provider) {
        return draft;
    }

    return { provider, model: '', key: '', endpoint: '', effort: '', session_id: '' };
}

export interface CredentialView {
    has_key: boolean;
    storage: 'os' | 'session' | 'none';
    unavailable: boolean;
}

export function credentialStatusLabel(credential: CredentialView): string {
    if (credential.unavailable) {
        return 'Credential store unavailable — retry before saving a key.';
    }
    if (!credential.has_key) {
        return 'No key saved.';
    }
    return credential.storage === 'session'
        ? 'Key saved for this session only.'
        : 'Key saved in the OS credential store.';
}

export interface SettingsView {
    revision: number;
    ai_revision: number;
    general: {
        contact_name: string | null;
        contact_email: string | null;
        contact_phone: string | null;
        open_browser_on_launch: boolean;
        login_startup: boolean;
        notifications: boolean;
        scheduled_scans: boolean;
        update_checks_enabled: boolean;
    };
    ai: {
        provider: string;
        model: string;
        endpoint: string | null;
        effort: string | null;
        session_id: string | null;
    } | null;
    browser: {
        mode: string;
        window: string;
        timeout_seconds: number;
        settle_ms: number;
        executable: string | null;
        detected_executable: string | null;
    };
    network: {
        http_port: number;
        reverb_port: number;
        chrome_port: number;
        port_fallback: boolean;
        worker_concurrency: number;
    };
    defaults: {
        http_port: number;
        reverb_port: number;
        chrome_port: number;
        port_fallback: boolean;
        worker_concurrency: number;
        browser_mode: string;
        browser_window: string;
        browser_timeout_seconds: number;
        browser_settle_ms: number;
        open_browser_on_launch: boolean;
        login_startup: boolean;
        notifications: boolean;
        scheduled_scans: boolean;
        update_checks_enabled: boolean;
    };
    update: UpdateView;
}

export interface RuntimeStatusView {
    generation: string;
    ports: { http: number; reverb: number; chrome: number };
    services: { name: string; running: boolean }[];
    revision: number;
    locked: boolean;
    busy: boolean;
    scheduled_scans: boolean;
    login_startup: boolean;
    update_version?: string | null;
}

/** Sanitized About/update surface: status plus at most one visible
 * notice with its locally built links. Replacement is always manual. */
export interface UpdateNoticeView {
    version: string;
    notes_url: string;
    download_url: string;
}

export interface UpdateView {
    installed_version: string;
    enabled: boolean;
    configured: boolean;
    status: 'disabled' | 'unavailable' | 'update_available' | 'up_to_date' | 'not_checked';
    last_checked_at: number | null;
    update: UpdateNoticeView | null;
}

export interface PathView {
    kind: string;
    label: string;
    path: string;
    exists: boolean;
    byte_size: number;
}

export interface ProviderView {
    slug: string;
    label: string;
    preset_url: string | null;
    protocol: string;
}

export interface ServiceActionResult {
    id: string;
    action: string;
    status: string;
    message?: string;
    executable?: string;
    detected_executable?: string;
    browser_running?: boolean;
}

export async function serviceAction(
    action: string,
    fields?: Record<string, string | number>,
): Promise<ServiceActionResult> {
    const response = await fetch('/admin/service-actions', {
        method: 'POST',
        headers: {
            'Content-Type': 'application/json',
            Accept: 'application/json',
            'X-XSRF-TOKEN': xsrfToken(),
        },
        body: JSON.stringify({ action, ...fields }),
    });
    const payload = (await response.json().catch(() => null)) as (ServiceActionResult & { message?: string }) | null;
    if (!response.ok || !payload) {
        throw new Error(payload?.message ?? `Service action failed (${response.status}).`);
    }

    return payload;
}

/** Public-safe restore preview: counts, archive date, warnings, and
 * the server-issued binding echoed back on confirmation. No server
 * path is ever part of this shape. */
export interface RestorePreviewView {
    id: string;
    digest: string;
    version: number;
    created_at: string;
    uncompressed_size: number;
    revision: number;
    summary: { profiles: number; pipelines: number; documents: number; bytes: number };
    warnings: string[];
}

/** The current pending preview, or null while the native selection
 * is still in progress (404). A settings change since the preview
 * fails with 409 and is surfaced, never silently accepted. */
export async function restorePreview(): Promise<RestorePreviewView | null> {
    const response = await fetch('/admin/service-actions/restore-preview', {
        headers: { Accept: 'application/json' },
    });
    if (response.status === 404) {
        return null;
    }
    if (response.status === 409) {
        throw new Error(
            'Settings changed since this archive was previewed. Choose it again to preview with the current settings.',
        );
    }
    if (!response.ok) {
        throw new Error(`Restore preview failed (${response.status}).`);
    }
    return (await response.json()) as RestorePreviewView;
}

export function confirmRestorePayload(
    preview: RestorePreviewView,
    currentPassword?: string,
): Record<string, string | number> {
    const payload: Record<string, string | number> = {
        preview_id: preview.id,
        digest: preview.digest,
        revision: preview.revision,
    };
    if (currentPassword) {
        payload.current_password = currentPassword;
    }
    return payload;
}

/** Confirm replacement of the exact previewed archive. The server
 * re-checks id + digest + revision against its stored preview (and
 * the current password while protection is on); the supervisor
 * re-verifies and stages the replacement behind a full drain. */
export async function confirmRestore(
    preview: RestorePreviewView,
    currentPassword?: string,
): Promise<ServiceActionResult> {
    try {
        return await serviceAction('confirm-restore', confirmRestorePayload(preview, currentPassword));
    } catch (reason) {
        if (reason instanceof Error && reason.message.includes('(409)')) {
            throw new Error(
                'This preview is no longer valid (the archive or settings changed). Choose the archive again.',
            );
        }
        throw reason;
    }
}

export function formatBytes(bytes: number): string {
    if (bytes < 1024) {
        return `${bytes} B`;
    }
    const units = ['KB', 'MB', 'GB', 'TB'];
    let value = bytes;
    let unit = 'B';
    for (const next of units) {
        if (value < 1024) {
            break;
        }
        value /= 1024;
        unit = next;
    }

    return `${value.toFixed(value >= 100 ? 0 : 1)} ${unit}`;
}
