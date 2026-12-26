import { xsrfToken } from '@/lib/utils';

export interface AiDraft {
    provider: string;
    model: string;
    key: string;
    endpoint: string;
    effort: string;
    session_id: string;
    evaluation_timeout_minutes: string;
}

/** Switching provider discards every destination-bound draft field. */
export function clearDraftForProvider(draft: AiDraft, provider: string): AiDraft {
    if (draft.provider === provider) {
        return draft;
    }

    return {
        provider,
        model: '',
        key: '',
        endpoint: '',
        effort: '',
        session_id: '',
        evaluation_timeout_minutes: draft.evaluation_timeout_minutes,
    };
}

export interface CredentialView {
    has_key: boolean;
    storage: 'os' | 'session' | 'file' | 'none';
    unavailable: boolean;
    recovery?: string | null;
}

export function credentialStatusLabel(credential: CredentialView): string {
    if (credential.unavailable) {
        return credential.recovery || 'Credential store unavailable — retry before saving a key.';
    }
    if (!credential.has_key) {
        return 'No key saved.';
    }
    if (credential.storage === 'file') {
        return 'Saved on this server with owner-only file permissions';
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
        evaluation_timeout_seconds: number;
    } | null;
    browser: {
        mode: string;
        window: string;
        timeout_seconds: number;
        settle_ms: number;
        executable: string | null;
        detected_executable: string | null;
        state?: string | null;
        display?: string | null;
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
        evaluation_timeout_seconds: number;
        open_browser_on_launch: boolean;
        login_startup: boolean;
        notifications: boolean;
        scheduled_scans: boolean;
        update_checks_enabled: boolean;
    };
    update: UpdateView;
}

export type BrowserState = 'ready' | 'missing' | 'unavailable';

export interface BrowserCheckView {
    running: boolean;
    state: BrowserState;
    display: string | null;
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
    browser: BrowserCheckView;
}

/** Sanitized About/update surface: status plus at most one notice with
 * its locally built links. The supervisor owns every phase transition. */
export interface UpdateNoticeView {
    version: string;
    notes_url: string;
    download_url: string;
}

export type UpdatePhase = 'idle' | 'checking' | 'downloading' | 'ready' | 'installing' | 'installed' | 'failed';

export type UpdateFailure = 'check' | 'network' | 'integrity' | 'package' | 'location' | 'backup' | 'install';

export interface UpdateOutcomeView {
    key: string;
    message: string;
}

export interface UpdateView {
    installed_version: string;
    enabled: boolean;
    configured: boolean;
    status: 'disabled' | 'unavailable' | 'update_available' | 'up_to_date' | 'not_checked';
    last_checked_at: number | null;
    update: UpdateNoticeView | null;
    phase: UpdatePhase;
    received_bytes: number;
    total_bytes: number | null;
    failure: UpdateFailure | null;
    can_update: boolean;
    show_toast: boolean;
    outcome?: UpdateOutcomeView | null;
}

export const UPDATE_RESTARTING_LABEL = 'Restarting — waiting for confirmed startup';
export const UPDATE_RECOVERY_GUIDANCE =
    'Stop the CV Supervisor program as the service account, then run the preserved previous executable with `--server --recover-update` to inspect; add `--restore-data` only to recover old data.';

export class HttpError extends Error {
    readonly status: number;

    constructor(status: number, message: string) {
        super(message);
        this.status = status;
    }
}

/** A loaded old page treats an unrecognized status schema conservatively. */
export class UpdateSchemaError extends Error {
    readonly installedVersion: string | null;

    constructor(installedVersion: string | null) {
        super('Update status schema is unrecognized.');
        this.name = 'UpdateSchemaError';
        this.installedVersion = installedVersion;
    }
}

export function isTransientUpdateStatus(status: number | null): boolean {
    return status === 502 || status === 503 || status === 504;
}

export function shouldReloadForUpdateSchema(
    currentVersion: string | null | undefined,
    unrecognizedVersion: string | null,
): boolean {
    return Boolean(currentVersion && unrecognizedVersion && currentVersion !== unrecognizedVersion);
}

export function installUpdateFields(version: string, currentPassword: string): Record<string, string> {
    return { update_version: version, current_password: currentPassword };
}

export const UPDATE_RESTART_RETRY_LIMIT = 20;
export const UPDATE_RESTART_EXHAUSTED_MESSAGE =
    'CV has not confirmed startup yet. Check again after the update finishes.';
export const UPDATE_SCHEMA_UNKNOWN_MESSAGE =
    'The server returned an unrecognized update status. Reload the page before continuing.';

export function updateHttpStatus(reason: unknown): number | null {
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

export function updateActionErrorMessage(reason: unknown): string {
    const status = updateHttpStatus(reason);
    if (status === 503) {
        return 'The update service is not available. Try again.';
    }
    if (status === 409) {
        return 'The update status changed or another maintenance operation is running. Refresh and try again.';
    }
    if (status === 422 || status === 429) {
        const message = reason instanceof Error ? reason.message.trim() : '';
        return message || 'The update request was not accepted. Refresh and try again.';
    }
    const message = reason instanceof Error ? reason.message : '';
    return message || 'The update action could not be started.';
}

export function canStartPendingAction(pending: string | null, stopped: boolean): boolean {
    return pending === null && !stopped;
}

export function installAcceptanceUnknown(reason: unknown): boolean {
    const status = updateHttpStatus(reason);
    return isTransientUpdateStatus(status) || status === null;
}

export function consumeServerPassword(value: string): {
    password: string;
    nextValue: string;
    error: string | null;
} {
    if (!value) {
        return { password: '', nextValue: '', error: 'Enter your current server password.' };
    }
    return { password: value, nextValue: '', error: null };
}

export async function submitUpdateInstall(
    version: string,
    currentPassword: string | undefined,
    serverMode: boolean,
): Promise<ServiceActionResult> {
    if (serverMode) {
        if (!currentPassword) {
            throw new Error('Enter your current server password.');
        }
        return serviceAction('install-update', installUpdateFields(version, currentPassword));
    }
    return serviceAction('install-update', { update_version: version });
}

export async function submitServiceRestart(currentPassword: string): Promise<ServiceActionResult> {
    if (!currentPassword) {
        throw new Error('Enter your current server password.');
    }
    return serviceAction('restart', { current_password: currentPassword });
}

export interface RestartTracker {
    waiting: boolean;
    retries: number;
    unchanged: number;
    exhausted: boolean;
}

export function idleRestartTracker(): RestartTracker {
    return { waiting: false, retries: 0, unchanged: 0, exhausted: false };
}

export function startRestartTracker(): RestartTracker {
    return { waiting: true, retries: 0, unchanged: 0, exhausted: false };
}

export function restartTrackerForView(view: UpdateView | null): RestartTracker {
    return view?.phase === 'installing' ? startRestartTracker() : idleRestartTracker();
}

export function updateFastPolling(
    view: UpdateView | null,
    pending: string | null,
    restartWait: boolean,
    restartExhausted: boolean,
): boolean {
    return (
        !restartExhausted &&
        (pending !== null ||
            restartWait ||
            view?.phase === 'checking' ||
            view?.phase === 'downloading' ||
            view?.phase === 'installing')
    );
}

export function restartingActive(pending: string | null, tracker: RestartTracker, view: UpdateView | null): boolean {
    return pending === 'install-update' || tracker.waiting || (view?.phase === 'installing' && !tracker.exhausted);
}

export interface RestartViewObservation {
    tracker: RestartTracker;
    settled: boolean;
    confirmedVersion: string | null;
    outcome: UpdateOutcomeView | null;
    failure: UpdateFailure | null;
    exhausted: boolean;
    message: string | null;
}

export function observeRestartView(
    tracker: RestartTracker,
    previous: UpdateView | null,
    next: UpdateView,
): RestartViewObservation {
    if (!tracker.waiting) {
        return {
            tracker,
            settled: false,
            confirmedVersion: null,
            outcome: null,
            failure: null,
            exhausted: false,
            message: null,
        };
    }
    const versionChanged = Boolean(previous && next.installed_version !== previous.installed_version);
    const confirmed = next.phase === 'installed' || next.phase === 'failed' || versionChanged;
    if (confirmed) {
        return {
            tracker: idleRestartTracker(),
            settled: true,
            confirmedVersion: next.installed_version,
            outcome: next.outcome ?? null,
            failure: next.phase === 'failed' ? next.failure : null,
            exhausted: false,
            message: null,
        };
    }
    if (next.phase === 'installing') {
        return {
            tracker: { ...tracker, retries: 0, unchanged: 0 },
            settled: false,
            confirmedVersion: null,
            outcome: null,
            failure: null,
            exhausted: false,
            message: null,
        };
    }
    const unchanged = tracker.unchanged + 1;
    if (unchanged > UPDATE_RESTART_RETRY_LIMIT) {
        return {
            tracker: { ...tracker, waiting: false, retries: 0, unchanged, exhausted: true },
            settled: false,
            confirmedVersion: null,
            outcome: null,
            failure: null,
            exhausted: true,
            message: UPDATE_RESTART_EXHAUSTED_MESSAGE,
        };
    }
    return {
        tracker: { ...tracker, retries: 0, unchanged },
        settled: false,
        confirmedVersion: null,
        outcome: null,
        failure: null,
        exhausted: false,
        message: null,
    };
}

export interface RestartFailureObservation {
    tracker: RestartTracker;
    retry: boolean;
    exhausted: boolean;
    message: string | null;
}

export function observeRestartFailure(
    tracker: RestartTracker,
    status: number | null,
    failureMessage: string,
    installing = false,
): RestartFailureObservation {
    let active = tracker;
    if (!active.waiting) {
        if (!installing || active.exhausted) {
            return { tracker: active, retry: false, exhausted: active.exhausted, message: null };
        }
        active = startRestartTracker();
    }
    if (isTransientUpdateStatus(status) || status === null) {
        const retries = active.retries + 1;
        if (retries > UPDATE_RESTART_RETRY_LIMIT) {
            return {
                tracker: { ...active, waiting: false, retries, exhausted: true },
                retry: false,
                exhausted: true,
                message: UPDATE_RESTART_EXHAUSTED_MESSAGE,
            };
        }
        return {
            tracker: { ...active, retries },
            retry: true,
            exhausted: false,
            message: null,
        };
    }
    return {
        tracker: { ...active, waiting: false, exhausted: true },
        retry: false,
        exhausted: true,
        message: failureMessage,
    };
}

export function handleUpdateSchemaFailure(
    current: UpdateView | null,
    error: UpdateSchemaError,
    reload: () => void,
): { reloaded: boolean; error: string | null } {
    if (shouldReloadForUpdateSchema(current?.installed_version, error.installedVersion)) {
        reload();
        return { reloaded: true, error: null };
    }
    return { reloaded: false, error: UPDATE_SCHEMA_UNKNOWN_MESSAGE };
}

const UPDATE_STATUSES = ['disabled', 'unavailable', 'update_available', 'up_to_date', 'not_checked'] as const;
const UPDATE_PHASES = ['idle', 'checking', 'downloading', 'ready', 'installing', 'installed', 'failed'] as const;
const UPDATE_FAILURES = ['check', 'network', 'integrity', 'package', 'location', 'backup', 'install'] as const;
const UPDATE_VIEW_KEYS = new Set([
    'installed_version',
    'enabled',
    'configured',
    'status',
    'last_checked_at',
    'update',
    'phase',
    'received_bytes',
    'total_bytes',
    'failure',
    'can_update',
    'show_toast',
    'outcome',
]);

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isUpdateNotice(value: unknown): value is UpdateNoticeView {
    if (!isRecord(value)) {
        return false;
    }
    const keys = Object.keys(value);
    return (
        keys.every((key) => ['version', 'notes_url', 'download_url'].includes(key)) &&
        typeof value.version === 'string' &&
        typeof value.notes_url === 'string' &&
        typeof value.download_url === 'string'
    );
}

function isUpdateOutcome(value: unknown): value is UpdateOutcomeView {
    if (!isRecord(value)) {
        return false;
    }
    const keys = Object.keys(value);
    return (
        keys.every((key) => key === 'key' || key === 'message') &&
        typeof value.key === 'string' &&
        typeof value.message === 'string'
    );
}

/** Strict runtime validation of the sanitized `/admin/update` view. Unknown
 * fields or phases return null so an old page never guesses at a newer schema. */
export function parseUpdateView(payload: unknown): UpdateView | null {
    if (!isRecord(payload)) {
        return null;
    }
    if (Object.keys(payload).some((key) => !UPDATE_VIEW_KEYS.has(key))) {
        return null;
    }
    const valid =
        typeof payload.installed_version === 'string' &&
        typeof payload.enabled === 'boolean' &&
        typeof payload.configured === 'boolean' &&
        typeof payload.status === 'string' &&
        (UPDATE_STATUSES as readonly string[]).includes(payload.status) &&
        (payload.last_checked_at === null ||
            (typeof payload.last_checked_at === 'number' && Number.isFinite(payload.last_checked_at))) &&
        (payload.update === null || isUpdateNotice(payload.update)) &&
        typeof payload.phase === 'string' &&
        (UPDATE_PHASES as readonly string[]).includes(payload.phase) &&
        typeof payload.received_bytes === 'number' &&
        Number.isFinite(payload.received_bytes) &&
        (payload.total_bytes === null ||
            (typeof payload.total_bytes === 'number' && Number.isFinite(payload.total_bytes))) &&
        (payload.failure === null ||
            (typeof payload.failure === 'string' &&
                (UPDATE_FAILURES as readonly string[]).includes(payload.failure))) &&
        typeof payload.can_update === 'boolean' &&
        typeof payload.show_toast === 'boolean' &&
        (payload.outcome === undefined || payload.outcome === null || isUpdateOutcome(payload.outcome));
    if (!valid) {
        return null;
    }
    return {
        installed_version: payload.installed_version as string,
        enabled: payload.enabled as boolean,
        configured: payload.configured as boolean,
        status: payload.status as UpdateView['status'],
        last_checked_at: payload.last_checked_at as number | null,
        update: payload.update as UpdateNoticeView | null,
        phase: payload.phase as UpdatePhase,
        received_bytes: payload.received_bytes as number,
        total_bytes: payload.total_bytes as number | null,
        failure: payload.failure as UpdateFailure | null,
        can_update: payload.can_update as boolean,
        show_toast: payload.show_toast as boolean,
        ...(payload.outcome !== undefined ? { outcome: payload.outcome as UpdateOutcomeView | null } : {}),
    };
}

export async function fetchUpdate(signal: AbortSignal): Promise<UpdateView> {
    const response = await fetch('/admin/update', {
        headers: { Accept: 'application/json' },
        signal,
    });
    if (!response.ok) {
        throw new HttpError(response.status, `Update status failed (${response.status}).`);
    }

    const payload: unknown = await response.json().catch(() => null);
    const view = parseUpdateView(payload);
    if (!view) {
        const installedVersion =
            isRecord(payload) && typeof payload.installed_version === 'string' ? payload.installed_version : null;
        throw new UpdateSchemaError(installedVersion);
    }
    return view;
}

const failureLabels: Record<UpdateFailure, string> = {
    check: 'Could not check for updates.',
    network: 'Could not download the update. Check your connection and try again.',
    integrity: 'The downloaded update failed verification. Try again.',
    package: 'The update could not be prepared. Try again.',
    location: 'CV cannot update this installation in place. Download the update manually.',
    backup: 'CV could not save a recovery backup. Try again.',
    install: 'The update could not be installed. Download the update manually if needed.',
};

export function updateLabel(view: UpdateView): string {
    switch (view.phase) {
        case 'checking':
            return 'Checking for updates…';
        case 'downloading': {
            const total = view.total_bytes;
            if (total === null || total <= 0) {
                return 'Downloading update…';
            }
            const percent = Math.min(100, Math.max(0, Math.round((view.received_bytes / total) * 100)));
            return `Downloading update… ${percent}%`;
        }
        case 'ready':
            return 'Update ready!';
        case 'installing':
            return UPDATE_RESTARTING_LABEL;
        case 'installed':
            return `CV has been updated to ${view.installed_version}.`;
        case 'failed':
            return view.failure ? failureLabels[view.failure] : 'The update failed.';
        case 'idle':
            break;
    }

    if (view.status === 'disabled') {
        return 'Update checks are off.';
    }
    if (view.status === 'unavailable') {
        return 'Update checks are unavailable in this build.';
    }
    if (view.status === 'update_available' && view.update) {
        return `CV ${view.update.version} is available.`;
    }
    if (view.status === 'up_to_date') {
        return "You're up to date.";
    }
    return 'Updates have not been checked yet.';
}

export function updateAction(view: UpdateView): 'download-update' | 'install-update' | null {
    if (!view.enabled || !view.can_update || !view.update) {
        return null;
    }
    if (view.phase === 'ready') {
        return 'install-update';
    }
    if (view.phase === 'idle' && view.status === 'update_available') {
        return 'download-update';
    }
    return null;
}

export function updateRetryAction(view: UpdateView): 'check-updates' | 'download-update' | null {
    if (view.phase !== 'failed') {
        return null;
    }
    if (view.failure === 'check') {
        return view.enabled && view.configured ? 'check-updates' : null;
    }
    if (
        view.failure === 'network' ||
        view.failure === 'integrity' ||
        view.failure === 'package' ||
        view.failure === 'backup'
    ) {
        return view.enabled && view.can_update && view.update ? 'download-update' : null;
    }
    return null;
}

export function serverWebsocketEndpoint(origin: string): string {
    try {
        const url = new URL(origin);
        if (url.protocol === 'https:') {
            url.protocol = 'wss:';
        } else if (url.protocol === 'http:') {
            url.protocol = 'ws:';
        } else {
            return '';
        }

        return `${url.protocol}//${url.host}`;
    } catch {
        return '';
    }
}

/** Detection-only fallback label used when live supervisor health is absent. */
export function browserStateLabel(state?: string | null): string {
    switch (state) {
        case 'ready':
            return 'Detected';
        case 'missing':
            return 'Not detected';
        case 'unavailable':
            return 'Unavailable';
        default:
            return 'Not checked';
    }
}

/** Live supervisor browser health label: Running requires running=true/ready. */
export function browserHealthLabel(browser?: BrowserCheckView | null): string {
    if (!browser) {
        return 'Not checked';
    }
    switch (browser.state) {
        case 'ready':
            return browser.running ? 'Running' : 'Not running';
        case 'missing':
            return 'Chrome missing';
        case 'unavailable':
            return 'Unavailable';
        default:
            return 'Not checked';
    }
}

export function browserHealthDetail(browser?: BrowserCheckView | null): string | null {
    if (!browser) {
        return null;
    }
    if (browser.state === 'missing') {
        return 'Chrome or Chromium was not found on the server. Install it, then use Test browser.';
    }
    if (browser.state === 'unavailable') {
        return browser.display
            ? 'Chrome is not running or could not be verified on the server display. Check the display sign-in and use Test browser.'
            : 'No server display is configured; browser actions will report unavailable.';
    }
    if (browser.state === 'ready' && !browser.running) {
        return 'Chrome was detected but is not running yet. Use Test browser to start it.';
    }
    return null;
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
    const payload = (await response.json().catch(() => null)) as
        | (ServiceActionResult & { message?: string; errors?: Record<string, string[]> })
        | null;
    if (!response.ok || !payload) {
        const validation = payload?.errors ? Object.values(payload.errors).flat()[0] : undefined;
        throw new HttpError(
            response.status,
            payload?.message || validation || `Service action failed (${response.status}).`,
        );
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
export async function restorePreview(signal?: AbortSignal): Promise<RestorePreviewView | null> {
    const response = await fetch('/admin/service-actions/restore-preview', {
        headers: { Accept: 'application/json' },
        signal,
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
    transferId?: string,
): Record<string, string | number> {
    const payload: Record<string, string | number> = {
        preview_id: preview.id,
        digest: preview.digest,
        revision: preview.revision,
    };
    if (transferId) {
        payload.transfer_id = transferId;
    }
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
    transferId?: string,
): Promise<ServiceActionResult> {
    try {
        return await serviceAction('confirm-restore', confirmRestorePayload(preview, currentPassword, transferId));
    } catch (reason) {
        if (reason instanceof HttpError && reason.status === 409) {
            throw new HttpError(
                409,
                'This preview is no longer valid (the archive or settings changed). Choose the archive again.',
            );
        }
        if (reason instanceof Error && reason.message.includes('(409)')) {
            throw new HttpError(
                409,
                'This preview is no longer valid (the archive or settings changed). Choose the archive again.',
            );
        }
        throw reason;
    }
}

export type TransferKind = 'export' | 'import';

export type TransferState =
    | 'uploading'
    | 'preparing'
    | 'inspecting'
    | 'ready'
    | 'restoring'
    | 'failed'
    | 'cancelled'
    | 'committed';

/** Public, path-free workspace transfer view. */
export interface TransferView {
    id: string;
    kind: TransferKind;
    state: TransferState;
    offset: number;
    size: number;
    revision: number;
    error: string | null;
}

export interface MaintenanceResultView {
    key: string;
    message: string;
}

export interface ServerMaintenanceView {
    last_result: MaintenanceResultView | null;
    pending: string | null;
    credential_cleanup_pending?: boolean;
}

export type WorkspaceTransferBegin = { kind: 'export'; current_password: string } | { kind: 'import'; size: number };

export function workspaceTransferUrl(id: string): string {
    return `/admin/workspace-transfers/${encodeURIComponent(id)}`;
}

export function workspaceTransferDownloadUrl(id: string): string {
    return `${workspaceTransferUrl(id)}/download`;
}

async function parseTransferResponse(response: Response): Promise<TransferView> {
    const payload = (await response.json().catch(() => null)) as
        | (TransferView & { message?: string; errors?: Record<string, string[]> })
        | null;
    if (!response.ok || !payload) {
        const validation = payload?.errors ? Object.values(payload.errors).flat()[0] : undefined;
        throw new HttpError(
            response.status,
            payload?.message || validation || `Workspace transfer failed (${response.status}).`,
        );
    }

    return payload;
}

export async function currentWorkspaceTransfer(signal?: AbortSignal): Promise<TransferView | null> {
    const response = await fetch('/admin/workspace-transfers/current', {
        headers: { Accept: 'application/json' },
        signal,
    });
    if (response.status === 404) {
        return null;
    }
    return parseTransferResponse(response);
}

export async function showWorkspaceTransfer(id: string, signal?: AbortSignal): Promise<TransferView> {
    const response = await fetch(workspaceTransferUrl(id), {
        headers: { Accept: 'application/json' },
        signal,
    });
    return parseTransferResponse(response);
}

export async function beginWorkspaceTransfer(input: WorkspaceTransferBegin): Promise<TransferView> {
    const response = await fetch('/admin/workspace-transfers', {
        method: 'POST',
        headers: {
            'Content-Type': 'application/json',
            Accept: 'application/json',
            'X-XSRF-TOKEN': xsrfToken(),
        },
        body: JSON.stringify(input),
    });
    return parseTransferResponse(response);
}

export async function uploadWorkspaceChunk(
    id: string,
    offset: number,
    chunk: Blob,
    signal?: AbortSignal,
): Promise<TransferView> {
    const form = new FormData();
    form.append('offset', String(offset));
    form.append('chunk', chunk, 'workspace.zip');
    const response = await fetch(`${workspaceTransferUrl(id)}/chunks`, {
        method: 'POST',
        headers: {
            Accept: 'application/json',
            'X-XSRF-TOKEN': xsrfToken(),
        },
        body: form,
        signal,
    });
    return parseTransferResponse(response);
}

export async function cancelWorkspaceTransfer(id: string): Promise<void> {
    const response = await fetch(workspaceTransferUrl(id), {
        method: 'DELETE',
        headers: { Accept: 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
    });
    if (response.ok) {
        return;
    }
    const payload = (await response.json().catch(() => null)) as { message?: string } | null;
    throw new HttpError(
        response.status,
        payload?.message || `Cancelling the workspace transfer failed (${response.status}).`,
    );
}

export async function fetchServerMaintenance(signal?: AbortSignal): Promise<ServerMaintenanceView> {
    const response = await fetch('/admin/server-maintenance', {
        headers: { Accept: 'application/json' },
        signal,
    });
    const payload = (await response.json().catch(() => null)) as (ServerMaintenanceView & { message?: string }) | null;
    if (!response.ok || !payload) {
        throw new HttpError(
            response.status,
            payload?.message || `Server maintenance status failed (${response.status}).`,
        );
    }
    return {
        last_result: payload.last_result ?? null,
        pending: payload.pending ?? null,
        credential_cleanup_pending: payload.credential_cleanup_pending ?? false,
    };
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

export type ProbeStatusValue = 'ok' | 'unavailable' | 'failed' | 'skipped';

export interface ProbeDetailView {
    message?: string;
    http_status?: number;
    provider_code?: string;
    retry_after_seconds?: number;
}

export interface ProbeReportView {
    structured: ProbeStatusValue;
    tools: ProbeStatusValue;
    structured_reason?: string;
    tools_reason?: string;
    structured_detail?: ProbeDetailView;
    tools_detail?: ProbeDetailView;
}

export function probeStatusLabel(status: ProbeStatusValue): string {
    switch (status) {
        case 'ok':
            return 'Passed';
        case 'failed':
            return 'Failed';
        case 'unavailable':
            return 'Temporarily unavailable';
        case 'skipped':
            return 'Not tested';
    }
}

const probeReasonTitles: Record<string, string> = {
    unauthorized: 'Authentication failed',
    forbidden: 'Permission denied',
    quota_exceeded: 'Quota or spending limit reached',
    rate_limited: 'Rate limited',
    invalid_model: 'Model not found',
    invalid_request: 'Request rejected',
    unsupported: 'Not supported or not demonstrated',
    timeout: 'Timed out',
    transport: 'Connection failed',
    invalid_response: 'Invalid or incomplete response',
    service_unavailable: 'Provider unavailable',
    redirect: 'Redirect blocked',
};

const probeReasonHints: Record<string, string> = {
    unauthorized: 'Check the API key for this provider and endpoint.',
    forbidden: 'Check that this key can use the endpoint and model.',
    quota_exceeded: 'Check provider credits, billing, or spending limits.',
    rate_limited: 'Wait for the provider limit to reset, then try again.',
    invalid_model: 'Check the model ID and endpoint.',
    invalid_request: 'Check the model and reasoning effort for this provider.',
    unsupported: 'The model responded, but did not call the test tool.',
    timeout: 'The provider did not answer within 15 seconds.',
    transport: 'Check the endpoint URL and network connection.',
    invalid_response: 'The provider response did not match the expected format.',
    service_unavailable: 'The provider returned a server error; try again later.',
    redirect: 'Redirects are blocked to protect the key; use the final endpoint URL.',
};

export function probeReasonLabel(reason: string): string {
    return probeReasonTitles[reason] ?? 'Provider error';
}

export function probeReasonHint(reason: string): string {
    return probeReasonHints[reason] ?? 'Check the provider error details.';
}

export function probeDetailLine(detail?: ProbeDetailView): string | null {
    if (!detail) {
        return null;
    }
    const parts: string[] = [];
    if (detail.http_status !== undefined) {
        parts.push(`HTTP ${detail.http_status}`);
    }
    if (detail.provider_code) {
        parts.push(detail.provider_code);
    }
    if (detail.retry_after_seconds !== undefined) {
        parts.push(`retry after ${detail.retry_after_seconds}s`);
    }
    return parts.length > 0 ? parts.join(' · ') : null;
}
