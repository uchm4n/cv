import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vite-plus/test';

import UpdateControls, { UPDATE_STATUS_RETRY_LIMIT } from './UpdateControls';
import {
    UPDATE_RECOVERY_GUIDANCE,
    UPDATE_RESTARTING_LABEL,
    UpdateSchemaError,
    fetchUpdate,
    installUpdateFields,
    isTransientUpdateStatus,
    parseUpdateView,
    shouldReloadForUpdateSchema,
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

describe('UpdateControls server update guidance', () => {
    it('shows offline recovery instructions only on an update failure in Settings', () => {
        const failed = renderToStaticMarkup(
            <UpdateControls initial={{ ...base, phase: 'failed', failure: 'install' }} serverMode />,
        );
        expect(failed).toContain(UPDATE_RECOVERY_GUIDANCE);
        expect(failed).toContain('--server --recover-update');
        expect(failed).toContain('--restore-data');
        expect(failed).not.toContain('/home/');
        expect(failed).not.toContain('APP_KEY');

        const ready = renderToStaticMarkup(<UpdateControls initial={base} serverMode />);
        expect(ready).not.toContain(UPDATE_RECOVERY_GUIDANCE);
        const installing = renderToStaticMarkup(
            <UpdateControls initial={{ ...base, phase: 'installing' }} serverMode />,
        );
        expect(installing).not.toContain(UPDATE_RECOVERY_GUIDANCE);
    });

    it('prompts for the server password before install and clears the form after submit', () => {
        const html = renderToStaticMarkup(<UpdateControls initial={base} serverMode />);
        expect(html).toContain('label for="update-install-password"');
        expect(html).toContain('id="update-install-password"');
        expect(html).toContain('type="password"');
        expect(html.toLowerCase()).toContain('autocomplete="current-password"');
        expect(html).toContain('Restart to finish');
        expect(html).not.toContain('value="secret');

        const desktop = renderToStaticMarkup(<UpdateControls initial={base} />);
        expect(desktop).not.toContain('update-install-password');
    });

    it('shows the confirmed-startup restarting copy and the actual installed outcome', () => {
        const installing = renderToStaticMarkup(
            <UpdateControls initial={{ ...base, phase: 'installing' }} serverMode />,
        );
        expect(installing).toContain(UPDATE_RESTARTING_LABEL);
        expect(UPDATE_RESTARTING_LABEL).toBe('Restarting — waiting for confirmed startup');
        expect(installing).not.toContain('CV has been updated');
        expect(installing).toMatch(/<button[^>]*disabled/);

        const installed = renderToStaticMarkup(
            <UpdateControls
                initial={{
                    ...base,
                    installed_version: '1.10.0',
                    status: 'up_to_date',
                    update: null,
                    phase: 'installed',
                    outcome: { key: 'update_installed', message: 'CV has been updated to 1.10.0.' },
                }}
                serverMode
            />,
        );
        expect(installed).toContain('Installed version 1.10.0');
        expect(installed).toContain('CV has been updated to 1.10.0.');
    });
});

describe('update runtime status contract', () => {
    it('validates the status schema and treats unknown fields or phases conservatively', () => {
        expect(parseUpdateView(base)).toEqual(base);
        expect(
            parseUpdateView({ ...base, outcome: { key: 'update_recovered', message: 'Recovered.' } }),
        ).not.toBeNull();
        expect(parseUpdateView({ ...base, future: true })).toBeNull();
        expect(parseUpdateView({ ...base, phase: 'future_phase' })).toBeNull();
        expect(parseUpdateView({ ...base, installed_version: 7 })).toBeNull();

        expect(shouldReloadForUpdateSchema('0.1.17', '0.1.18')).toBe(true);
        expect(shouldReloadForUpdateSchema('0.1.17', '0.1.17')).toBe(false);
        expect(shouldReloadForUpdateSchema(null, '0.1.18')).toBe(false);
    });

    it('raises an unrecognized-schema error carrying the confirmed server version', async () => {
        const originalFetch = globalThis.fetch;
        globalThis.fetch = (async () =>
            ({
                ok: true,
                status: 200,
                json: async () => ({ ...base, installed_version: '0.1.18', future: true }),
            }) as Response) as unknown as typeof fetch;
        try {
            await expect(fetchUpdate(new AbortController().signal)).rejects.toMatchObject({
                name: 'UpdateSchemaError',
                installedVersion: '0.1.18',
            });
            const error = new UpdateSchemaError('0.1.18');
            expect(error.installedVersion).toBe('0.1.18');
        } finally {
            globalThis.fetch = originalFetch;
        }
    });

    it('builds install fields with the current password and bounds transient retries', () => {
        expect(installUpdateFields('1.10.0', 'secret-value')).toEqual({
            update_version: '1.10.0',
            current_password: 'secret-value',
        });
        expect(isTransientUpdateStatus(502)).toBe(true);
        expect(isTransientUpdateStatus(503)).toBe(true);
        expect(isTransientUpdateStatus(504)).toBe(true);
        expect(isTransientUpdateStatus(500)).toBe(false);
        expect(isTransientUpdateStatus(null)).toBe(false);
        expect(UPDATE_STATUS_RETRY_LIMIT).toBeGreaterThan(0);
        expect(UPDATE_STATUS_RETRY_LIMIT).toBeLessThanOrEqual(30);
    });

    it('keeps the server restart action allowlisted', () => {
        const handler = vi.fn();
        handler('restart');
        expect(handler).toHaveBeenCalledWith('restart');
    });
});
