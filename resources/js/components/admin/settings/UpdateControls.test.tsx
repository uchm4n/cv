import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vite-plus/test';

import UpdateControls, { UPDATE_STATUS_RETRY_LIMIT } from './UpdateControls';
import {
    HttpError,
    UPDATE_RECOVERY_GUIDANCE,
    UPDATE_RESTARTING_LABEL,
    UPDATE_RESTART_EXHAUSTED_MESSAGE,
    UpdateSchemaError,
    canStartPendingAction,
    consumeServerPassword,
    fetchUpdate,
    handleUpdateSchemaFailure,
    idleRestartTracker,
    installAcceptanceUnknown,
    installUpdateFields,
    isTransientUpdateStatus,
    observeRestartFailure,
    observeRestartView,
    parseUpdateView,
    restartTrackerForView,
    shouldReloadForUpdateSchema,
    startRestartTracker,
    submitServiceRestart,
    submitUpdateInstall,
    updateActionErrorMessage,
    updateFastPolling,
    updateHttpStatus,
    updateLabel,
    type UpdateView,
} from './preferences';

const base: UpdateView = {
    installed_version: '0.1.17',
    enabled: true,
    configured: true,
    status: 'update_available',
    last_checked_at: 1_700_000_000,
    update: {
        version: '1.10.0',
        notes_url: 'https://github.com/owner/cv/releases/tag/v1.10.0',
        download_url: 'https://github.com/owner/cv/releases/download/v1.10.0/cv-linux-x64',
    },
    phase: 'ready',
    received_bytes: 0,
    total_bytes: null,
    failure: null,
    can_update: true,
    show_toast: false,
    outcome: null,
};

function jsonResponse(payload: unknown, status = 200): Response {
    return new Response(JSON.stringify(payload), {
        status,
        headers: { 'content-type': 'application/json' },
    });
}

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

function stringBody(body: BodyInit | null | undefined): string {
    return typeof body === 'string' ? body : '';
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

afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
});

describe('UpdateControls server-only recovery copy and outcome', () => {
    it('shows recovery guidance and outcome only in server Settings on update failure', () => {
        const failed = {
            ...base,
            phase: 'failed' as const,
            failure: 'install' as const,
            outcome: { key: 'update_recovered', message: 'CV was restored to the previous version.' },
        };
        const server = renderToStaticMarkup(<UpdateControls initial={failed} serverMode />);
        expect(server).toContain(UPDATE_RECOVERY_GUIDANCE);
        expect(server).toContain('CV was restored to the previous version.');
        expect(server).toContain('--server --recover-update');
        expect(server).toContain('--restore-data');
        expect(server).not.toContain('/home/');
        expect(server).not.toContain('APP_KEY');

        const desktop = renderToStaticMarkup(<UpdateControls initial={failed} />);
        expect(desktop).not.toContain(UPDATE_RECOVERY_GUIDANCE);
        expect(desktop).not.toContain('CV was restored to the previous version.');
        expect(desktop).toContain('The update could not be installed.');

        const ready = renderToStaticMarkup(<UpdateControls initial={base} serverMode />);
        expect(ready).not.toContain(UPDATE_RECOVERY_GUIDANCE);
        const installing = renderToStaticMarkup(
            <UpdateControls initial={{ ...base, phase: 'installing' }} serverMode />,
        );
        expect(installing).not.toContain(UPDATE_RECOVERY_GUIDANCE);
        expect(installing).toContain(UPDATE_RESTARTING_LABEL);
        expect(UPDATE_RESTARTING_LABEL).toBe('Restarting — waiting for confirmed startup');

        const installedOutcome = {
            ...base,
            installed_version: '1.10.0',
            status: 'up_to_date' as const,
            update: null,
            phase: 'installed' as const,
            outcome: { key: 'update_installed', message: 'Server outcome only.' },
        };
        const serverInstalled = renderToStaticMarkup(<UpdateControls initial={installedOutcome} serverMode />);
        expect(serverInstalled).toContain('Installed version 1.10.0');
        expect(serverInstalled).toContain('Server outcome only.');
        const desktopInstalled = renderToStaticMarkup(<UpdateControls initial={installedOutcome} />);
        expect(desktopInstalled).toContain('Installed version 1.10.0');
        expect(desktopInstalled).not.toContain('Server outcome only.');
    });
});

describe('install password submission and duplicate protection', () => {
    it('prompts for the server password, consumes/clears it, and posts the real payload', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const storage = { setItem: vi.fn(), getItem: vi.fn(), removeItem: vi.fn() };
        const previousStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
        Object.defineProperty(globalThis, 'localStorage', { value: storage, configurable: true });
        const calls: Array<{ url: string; init?: RequestInit }> = [];
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            calls.push({ url: requestUrl(input), init });
            return jsonResponse({ id: 'accepted', action: 'install-update', status: 'accepted' });
        }) as typeof fetch;
        try {
            const html = renderToStaticMarkup(<UpdateControls initial={base} serverMode />);
            expect(html).toContain('label for="update-install-password"');
            expect(html).toContain('id="update-install-password"');
            expect(html).toContain('type="password"');
            expect(html.toLowerCase()).toContain('autocomplete="current-password"');

            const taken = consumeServerPassword('secret server password');
            expect(taken).toEqual({ password: 'secret server password', nextValue: '', error: null });
            expect(consumeServerPassword('')).toEqual({
                password: '',
                nextValue: '',
                error: 'Enter your current server password.',
            });

            const result = await submitUpdateInstall('1.10.0', taken.password, true);
            expect(result.status).toBe('accepted');
            expect(calls).toHaveLength(1);
            expect(calls[0].url).toBe('/admin/service-actions');
            expect(stringBody(calls[0].init?.body)).toBe(
                JSON.stringify({
                    action: 'install-update',
                    ...installUpdateFields('1.10.0', 'secret server password'),
                }),
            );
            expect(calls[0].init?.headers).toMatchObject({
                'X-XSRF-TOKEN': 'xsrf-test-token',
                'Content-Type': 'application/json',
            });
            expect(JSON.stringify(calls[0].init?.headers)).not.toContain('secret server password');
            expect(storage.setItem).not.toHaveBeenCalled();
            expect(storage.getItem).not.toHaveBeenCalled();

            // Desktop install stays one-click and never sends current_password.
            await submitUpdateInstall('1.10.0', undefined, false);
            expect(stringBody(calls[1].init?.body)).toBe(
                JSON.stringify({ action: 'install-update', update_version: '1.10.0' }),
            );

            // Wrong password quota/validation surfaces the server error, never success.
            const wrong = new HttpError(422, 'The password is incorrect.');
            expect(updateActionErrorMessage(wrong)).toBe('The password is incorrect.');
            expect(updateActionErrorMessage(new HttpError(429, 'Too many password attempts.'))).toContain(
                'Too many password attempts',
            );
            expect(updateHttpStatus(wrong)).toBe(422);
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

    it('disables duplicate clicks while an action is pending or stopped', () => {
        expect(canStartPendingAction(null, false)).toBe(true);
        expect(canStartPendingAction(null, true)).toBe(false);
        expect(canStartPendingAction('install-update', false)).toBe(false);
        expect(canStartPendingAction('check-updates', false)).toBe(false);
        const installing = renderToStaticMarkup(
            <UpdateControls initial={{ ...base, phase: 'installing' }} serverMode />,
        );
        expect(installing).toMatch(/<button[^>]*disabled/);
    });
});

describe('bounded restart status polling and reconnect outcome', () => {
    it('retries 502/503/504 a bounded number of times with fake timers and never reports success', async () => {
        vi.useFakeTimers();
        const originalFetch = globalThis.fetch;
        const errors = [502, 503, 504];
        let attempts = 0;
        globalThis.fetch = (async () => {
            const status = errors[attempts % errors.length];
            attempts += 1;
            return jsonResponse({ message: `status ${status}` }, status);
        }) as typeof fetch;
        try {
            const polling = (async () => {
                let tracker = startRestartTracker();
                let settled = false;
                let outcome: unknown = null;
                while (tracker.waiting) {
                    await new Promise((resolve) => setTimeout(resolve, 1000));
                    try {
                        const next = await fetchUpdate(new AbortController().signal);
                        const observed = observeRestartView(tracker, base, next);
                        tracker = observed.tracker;
                        settled = settled || observed.settled;
                        outcome = outcome ?? observed.outcome;
                    } catch (reason) {
                        const observed = observeRestartFailure(
                            tracker,
                            updateHttpStatus(reason),
                            updateActionErrorMessage(reason),
                        );
                        tracker = observed.tracker;
                        expect(observed.retry).toBe(observed.tracker.waiting);
                    }
                }
                return { tracker, settled, outcome, attempts };
            })();
            await vi.advanceTimersByTimeAsync(1000 * (UPDATE_STATUS_RETRY_LIMIT + 1));
            const result = await polling;
            expect(result.attempts).toBe(UPDATE_STATUS_RETRY_LIMIT + 1);
            expect(result.tracker.exhausted).toBe(true);
            expect(result.tracker.waiting).toBe(false);
            expect(result.settled).toBe(false);
            expect(result.outcome).toBeNull();
            expect(attempts).toBe(UPDATE_STATUS_RETRY_LIMIT + 1);
            expect(isTransientUpdateStatus(502)).toBe(true);
            expect(isTransientUpdateStatus(503)).toBe(true);
            expect(isTransientUpdateStatus(504)).toBe(true);
            expect(UPDATE_STATUS_RETRY_LIMIT).toBeGreaterThan(0);
            expect(UPDATE_STATUS_RETRY_LIMIT).toBeLessThanOrEqual(30);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });

    it('treats a broken install connection as ambiguous, bounds verification, and never claims success', async () => {
        const restoreDocument = installXsrfDocument();
        vi.useFakeTimers();
        const originalFetch = globalThis.fetch;
        const networkError = new TypeError('connection lost');
        globalThis.fetch = (async () => {
            throw networkError;
        }) as typeof fetch;
        try {
            await expect(submitUpdateInstall('1.10.0', 'secret', true)).rejects.toThrow('connection lost');
            expect(updateHttpStatus(networkError)).toBeNull();
            expect(installAcceptanceUnknown(networkError)).toBe(true);
            expect(installAcceptanceUnknown(new HttpError(502, 'bad gateway'))).toBe(true);
            expect(installAcceptanceUnknown(new HttpError(409, 'conflict'))).toBe(false);

            let attempts = 0;
            const polling = (async () => {
                let tracker = startRestartTracker();
                while (tracker.waiting) {
                    await new Promise((resolve) => setTimeout(resolve, 1000));
                    attempts += 1;
                    try {
                        await fetchUpdate(new AbortController().signal);
                    } catch (reason) {
                        tracker = observeRestartFailure(
                            tracker,
                            updateHttpStatus(reason),
                            updateActionErrorMessage(reason),
                        ).tracker;
                    }
                }
                return tracker;
            })();
            await vi.advanceTimersByTimeAsync(1000 * (UPDATE_STATUS_RETRY_LIMIT + 1));
            const tracker = await polling;
            expect(attempts).toBe(UPDATE_STATUS_RETRY_LIMIT + 1);
            expect(tracker.exhausted).toBe(true);
            expect(tracker.waiting).toBe(false);
            expect(UPDATE_RESTART_EXHAUSTED_MESSAGE).toContain('has not confirmed startup');
            expect(updateLabel(base)).not.toContain('updated');
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });

    it('bounds a page initially loaded in installing phase and stops fast polling on exhaustion', async () => {
        vi.useFakeTimers();
        const originalFetch = globalThis.fetch;
        const installingView: UpdateView = { ...base, phase: 'installing' };
        let attempts = 0;
        globalThis.fetch = (async () => {
            attempts += 1;
            return jsonResponse({ message: 'busy' }, attempts % 2 === 0 ? 503 : 502);
        }) as typeof fetch;
        try {
            const initialTracker = restartTrackerForView(installingView);
            expect(initialTracker.waiting).toBe(true);
            expect(restartTrackerForView(base).waiting).toBe(false);
            expect(updateFastPolling(installingView, null, false, false)).toBe(true);
            expect(updateFastPolling(installingView, null, true, false)).toBe(true);
            expect(updateFastPolling(installingView, null, true, true)).toBe(false);

            const polling = (async () => {
                let tracker = initialTracker;
                while (tracker.waiting) {
                    await new Promise((resolve) => setTimeout(resolve, 1000));
                    try {
                        await fetchUpdate(new AbortController().signal);
                    } catch (reason) {
                        tracker = observeRestartFailure(
                            tracker,
                            updateHttpStatus(reason),
                            updateActionErrorMessage(reason),
                            true,
                        ).tracker;
                    }
                }
                return tracker;
            })();
            await vi.advanceTimersByTimeAsync(1000 * (UPDATE_STATUS_RETRY_LIMIT + 1));
            const tracker = await polling;
            expect(attempts).toBe(UPDATE_STATUS_RETRY_LIMIT + 1);
            expect(tracker.exhausted).toBe(true);
            expect(tracker.waiting).toBe(false);
            expect(updateFastPolling(installingView, null, false, tracker.exhausted)).toBe(false);
            expect(UPDATE_RESTART_EXHAUSTED_MESSAGE).toContain('has not confirmed startup');

            // An idle tracker also arms safely when the loaded view is installing.
            const armed = observeRestartFailure(idleRestartTracker(), 503, 'busy', true);
            expect(armed.retry).toBe(true);
            expect(armed.tracker.waiting).toBe(true);
            expect(armed.tracker.retries).toBe(1);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });

    it('does not silently swallow non-transient errors on an initially installing page', () => {
        const installingView: UpdateView = { ...base, phase: 'installing' };
        for (const status of [500, 409, 429]) {
            const reason = new HttpError(status, `Update status failed (${status}).`);
            const observation = observeRestartFailure(
                restartTrackerForView(installingView),
                status,
                updateActionErrorMessage(reason),
                true,
            );
            expect(observation.retry).toBe(false);
            expect(observation.exhausted).toBe(true);
            expect(observation.message).toBeTruthy();
            expect(observation.tracker.waiting).toBe(false);
            expect(updateFastPolling(installingView, null, false, observation.exhausted)).toBe(false);
        }
        const idleObservation = observeRestartFailure(idleRestartTracker(), 500, 'Update status failed (500).', true);
        expect(idleObservation.exhausted).toBe(true);
        expect(idleObservation.message).toBe('Update status failed (500).');
    });

    it('stops immediately and shows an error for non-transient restart status errors', () => {
        for (const status of [500, 409, 429]) {
            const reason = new HttpError(status, `Update status failed (${status}).`);
            const observed = observeRestartFailure(startRestartTracker(), status, updateActionErrorMessage(reason));
            expect(observed.retry).toBe(false);
            expect(observed.exhausted).toBe(true);
            expect(observed.tracker.waiting).toBe(false);
            expect(observed.tracker.exhausted).toBe(true);
            expect(observed.message).toBeTruthy();
        }
        expect(observeRestartFailure(idleRestartTracker(), 503, 'ignored').retry).toBe(false);
    });

    it('settles only on a confirmed version/outcome from GET /admin/update after reconnect', async () => {
        const originalFetch = globalThis.fetch;
        const installed: UpdateView = {
            ...base,
            installed_version: '1.10.0',
            status: 'up_to_date',
            update: null,
            phase: 'installed',
            outcome: { key: 'update_installed', message: 'CV has been updated to 1.10.0.' },
        };
        globalThis.fetch = (async () => jsonResponse(installed)) as typeof fetch;
        try {
            const next = await fetchUpdate(new AbortController().signal);
            const observed = observeRestartView(startRestartTracker(), base, next);
            expect(observed.settled).toBe(true);
            expect(observed.confirmedVersion).toBe('1.10.0');
            expect(observed.outcome).toEqual(installed.outcome);
            expect(observed.tracker).toEqual(idleRestartTracker());
            expect(updateLabel(next)).toBe('CV has been updated to 1.10.0.');
            expect(observeRestartView(startRestartTracker(), base, base).settled).toBe(false);
            expect(observeRestartView(startRestartTracker(), base, { ...base, phase: 'installing' }).settled).toBe(
                false,
            );
            const fromInstalling = observeRestartView(
                restartTrackerForView({ ...base, phase: 'installing' }),
                { ...base, phase: 'installing' },
                next,
            );
            expect(fromInstalling.settled).toBe(true);
            expect(fromInstalling.confirmedVersion).toBe('1.10.0');
            expect(fromInstalling.outcome).toEqual(installed.outcome);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });
});

describe('unrecognized update schema handling', () => {
    it('reloads only after a confirmed version change and stays conservative otherwise', async () => {
        const originalFetch = globalThis.fetch;
        try {
            globalThis.fetch = (async () =>
                jsonResponse({ ...base, installed_version: '0.1.18', future: true })) as typeof fetch;
            let error: unknown;
            try {
                await fetchUpdate(new AbortController().signal);
            } catch (reason) {
                error = reason;
            }
            expect(error).toBeInstanceOf(UpdateSchemaError);
            expect((error as UpdateSchemaError).installedVersion).toBe('0.1.18');
            const reloadNew = vi.fn();
            expect(handleUpdateSchemaFailure(base, error as UpdateSchemaError, reloadNew)).toEqual({
                reloaded: true,
                error: null,
            });
            expect(reloadNew).toHaveBeenCalledTimes(1);
            expect(shouldReloadForUpdateSchema('0.1.17', '0.1.18')).toBe(true);

            const sameVersion = new UpdateSchemaError('0.1.17');
            const reloadSame = vi.fn();
            const conservative = handleUpdateSchemaFailure(base, sameVersion, reloadSame);
            expect(conservative.reloaded).toBe(false);
            expect(conservative.error).toContain('Reload the page');
            expect(reloadSame).not.toHaveBeenCalled();
            expect(shouldReloadForUpdateSchema('0.1.17', '0.1.17')).toBe(false);
            expect(parseUpdateView({ ...base, future: true })).toBeNull();
            expect(parseUpdateView({ ...base, phase: 'future_phase' })).toBeNull();
            expect(parseUpdateView(base)).toEqual(base);
        } finally {
            globalThis.fetch = originalFetch;
        }
    });
});

describe('server restart service action is real and password-confirmed', () => {
    it('posts only the allowlisted restart action with a password and no storage', async () => {
        const restoreDocument = installXsrfDocument();
        const originalFetch = globalThis.fetch;
        const calls: Array<{ url: string; init?: RequestInit }> = [];
        globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
            calls.push({ url: requestUrl(input), init });
            return jsonResponse({ id: 'accepted', action: 'restart', status: 'accepted' });
        }) as typeof fetch;
        try {
            await expect(submitServiceRestart('')).rejects.toThrow('Enter your current server password.');
            expect(calls).toHaveLength(0);
            const result = await submitServiceRestart('restart secret');
            expect(result).toMatchObject({ action: 'restart', status: 'accepted' });
            expect(calls).toHaveLength(1);
            expect(calls[0].url).toBe('/admin/service-actions');
            expect(calls[0].init?.method).toBe('POST');
            expect(stringBody(calls[0].init?.body)).toBe(
                JSON.stringify({ action: 'restart', current_password: 'restart secret' }),
            );
            expect(calls[0].init?.headers).toMatchObject({ 'X-XSRF-TOKEN': 'xsrf-test-token' });
        } finally {
            globalThis.fetch = originalFetch;
            restoreDocument();
        }
    });
});
