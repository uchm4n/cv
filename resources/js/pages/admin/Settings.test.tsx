import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import AiPanel from '@/components/admin/settings/AiPanel';
import BackupPanel from '@/components/admin/settings/BackupPanel';
import BrowserPanel, {
    BROWSER_STATUS_POLL_MS,
    browserStatusReloadOptions,
} from '@/components/admin/settings/BrowserPanel';
import SecurityPanel from '@/components/admin/settings/SecurityPanel';
import StoragePanel from '@/components/admin/settings/StoragePanel';
import type {
    CredentialView,
    ProviderView,
    RuntimeStatusView,
    SettingsView,
} from '@/components/admin/settings/preferences';

import { BrowserStepIntro } from './Onboarding';
import { GeneralPanel, NetworkPanel, RestartServicesForm } from './Settings';

const providers: ProviderView[] = [
    { slug: 'openrouter', label: 'OpenRouter', preset_url: 'https://openrouter.ai/api/v1', protocol: 'compatible' },
];

const credential: CredentialView = { has_key: false, storage: 'none', unavailable: false };

type SettingsOverrides = Partial<Omit<SettingsView, 'browser' | 'network' | 'general'>> & {
    browser?: Partial<SettingsView['browser']>;
    network?: Partial<SettingsView['network']>;
    general?: Partial<SettingsView['general']>;
};

function settingsView(overrides: SettingsOverrides = {}): SettingsView {
    const base: SettingsView = {
        revision: 4,
        ai_revision: 1,
        general: {
            contact_name: 'Server Owner',
            contact_email: 'owner@example.org',
            contact_phone: '+1 555 0100',
            open_browser_on_launch: true,
            login_startup: true,
            notifications: true,
            scheduled_scans: true,
            update_checks_enabled: true,
        },
        ai: null,
        browser: {
            mode: 'auto',
            window: 'visible',
            timeout_seconds: 30,
            settle_ms: 1200,
            executable: null,
            detected_executable: null,
            state: 'ready',
            display: ':1',
        },
        network: {
            http_port: 49737,
            reverb_port: 49738,
            chrome_port: 49739,
            port_fallback: false,
            worker_concurrency: 2,
        },
        defaults: {
            http_port: 49737,
            reverb_port: 49738,
            chrome_port: 49739,
            port_fallback: true,
            worker_concurrency: 2,
            browser_mode: 'auto',
            browser_window: 'minimized',
            browser_timeout_seconds: 30,
            browser_settle_ms: 1200,
            evaluation_timeout_seconds: 300,
            open_browser_on_launch: true,
            login_startup: false,
            notifications: true,
            scheduled_scans: true,
            update_checks_enabled: true,
        },
        update: {
            installed_version: '0.1.17',
            enabled: true,
            configured: true,
            status: 'up_to_date',
            last_checked_at: 1_700_000_000,
            update: null,
            phase: 'idle',
            received_bytes: 0,
            total_bytes: null,
            failure: null,
            can_update: true,
            show_toast: false,
        },
    };

    return {
        ...base,
        ...overrides,
        browser: { ...base.browser, ...overrides.browser },
        network: { ...base.network, ...overrides.network },
        general: { ...base.general, ...overrides.general },
    };
}

const runtimeStatus: RuntimeStatusView = {
    generation: 'server-generation',
    ports: { http: 49737, reverb: 49738, chrome: 49739 },
    services: [
        { name: 'http', running: true },
        { name: 'reverb', running: true },
        { name: 'queue', running: false },
        { name: 'scheduler', running: true },
    ],
    revision: 4,
    locked: false,
    busy: false,
    scheduled_scans: true,
    login_startup: false,
    browser: { running: true, state: 'ready', display: ':1' },
};

describe('server Settings surface', () => {
    it('hides desktop startup, notifications, auto-open and reset controls', () => {
        const html = renderToStaticMarkup(<GeneralPanel settings={settingsView()} serverMode />);

        expect(html).toContain('Scheduled scans');
        expect(html).toContain('Check for updates');
        expect(html).toContain('Save general settings');
        expect(html).not.toContain('Open browser on launch');
        expect(html).not.toContain('Start at login');
        expect(html).not.toContain('Notifications');
        expect(html).not.toContain('Reset preferences');
    });

    it('shows detection fallback as Detected without claiming live Running', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel settings={settingsView()} serverMode remoteBrowserUrl="https://browser.example.com" />,
        );

        expect(html).toContain('Chrome');
        expect(html).toContain('Detected');
        expect(html).not.toContain('Running');
        expect(html).toContain('Status reflects the supervisor browser health check when available');
        expect(html).toContain('Display :1');
        expect(html).toContain('Open remote browser ↗');
        expect(html).toMatch(/href="https:\/\/browser\.example\.com"[^>]*target="_blank"/);
        expect(html).toMatch(/rel="noopener noreferrer"/);
        expect(html).toContain('Open manual browser');
        expect(html).toContain('does not navigate to a URL');
        expect(html).toContain('Test browser');
        expect(html).not.toContain('id="browser-window"');
        expect(html).not.toContain('Open dedicated profile');
        expect(html).not.toContain('Configured executable');
    });

    it('refreshes browser status from partial Inertia reloads', () => {
        expect(browserStatusReloadOptions()).toEqual({
            only: ['runtimeStatus', 'settings'],
            preserveScroll: true,
            preserveState: true,
        });
        expect(BROWSER_STATUS_POLL_MS).toBeGreaterThan(0);
    });

    it('shows live Running only when RuntimeStatus.browser is running and ready', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView()}
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                runtimeStatus={{ ...runtimeStatus, browser: { running: true, state: 'ready', display: ':1' } }}
            />,
        );

        expect(html).toContain('Running');
        expect(html).not.toContain('Detected');
        expect(html).toContain('Display :1');
        expect(html).toContain('Open remote browser ↗');
        expect(html).not.toContain('secret-chrome-canary');
        expect(html).not.toContain('/secret/');
    });

    it('shows unavailable live health even when static detection looked ready', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView({ browser: { state: 'ready', display: ':1' } })}
                serverMode
                runtimeStatus={{ ...runtimeStatus, browser: { running: false, state: 'unavailable', display: ':1' } }}
            />,
        );

        expect(html).toContain('Unavailable');
        expect(html).toContain('not running or could not be verified');
        expect(html).not.toContain('Running');
        expect(html).not.toContain('Detected');
        expect(html).toContain('Display :1');
    });

    it('shows missing Chrome from live health without overstating detection', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView({ browser: { state: 'ready', display: ':1' } })}
                serverMode
                runtimeStatus={{ ...runtimeStatus, browser: { running: false, state: 'missing', display: ':1' } }}
            />,
        );

        expect(html).toContain('Chrome missing');
        expect(html).toContain('was not found on the server');
        expect(html).not.toContain('Running');
        expect(html).not.toContain('Detected');
    });

    it('never shows Running or a stale display when live health is unavailable without a display', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView({ browser: { state: 'unavailable', display: ':1' } })}
                serverMode
                runtimeStatus={{ ...runtimeStatus, browser: { running: false, state: 'unavailable', display: null } }}
            />,
        );

        expect(html).toContain('Unavailable');
        expect(html).toContain('No server display is configured');
        expect(html).not.toContain('Display :1');
        expect(html).not.toContain('Running');
        expect(html).not.toContain('Detected');
        expect(html).not.toContain('Open remote browser');
    });

    it('hides display and remote link without contradicting absent-display copy', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView({
                    browser: { state: 'unavailable', display: null },
                })}
                runtimeStatus={{ ...runtimeStatus, browser: { running: false, state: 'unavailable', display: null } }}
                serverMode
                remoteBrowserUrl={null}
            />,
        );

        expect(html).toContain('Unavailable');
        expect(html).not.toContain('Display :1');
        expect(html).not.toContain('Open remote browser');
        expect(html).not.toContain('Only the local display is configured');
        expect(html).toContain('No server display is configured');
        expect(html).toContain('No remote browser URL was provided');
    });

    it('explains local display only when a display is configured without a remote link', () => {
        const html = renderToStaticMarkup(
            <BrowserPanel
                settings={settingsView({
                    browser: { state: 'ready', display: ':1' },
                })}
                runtimeStatus={{ ...runtimeStatus, browser: { running: true, state: 'ready', display: ':1' } }}
                serverMode
                remoteBrowserUrl={null}
            />,
        );

        expect(html).toContain('Running');
        expect(html).toContain('Display :1');
        expect(html).toContain('Only the local display is configured');
        expect(html).not.toContain('No server display is configured');
        expect(html).not.toContain('Open remote browser');
    });

    it('shows canonical endpoints, role health and password-confirmed restart', () => {
        const html = renderToStaticMarkup(
            <NetworkPanel
                settings={settingsView()}
                runtimeStatus={runtimeStatus}
                serverMode
                serverOriginUrl="https://cv.example.com"
            />,
        );

        expect(html).toContain('https://cv.example.com');
        expect(html).toContain('wss://cv.example.com');
        expect(html).toContain('Role health');
        expect(html).toContain('http');
        expect(html).toContain('reverb');
        expect(html).toContain('queue');
        expect(html).toContain('scheduler');
        expect(html).toContain('Restart services…');
        expect(html).toContain('Worker concurrency');
        expect(html).not.toContain('Dashboard port');
        expect(html).not.toContain('Realtime port');
        expect(html).not.toContain('Browser debug port');
        expect(html).not.toContain('Fall back to a free managed port');

        const form = renderToStaticMarkup(
            <RestartServicesForm
                password=""
                pending={false}
                error={null}
                onPasswordChange={() => undefined}
                onSubmit={() => undefined}
                onCancel={() => undefined}
            />,
        );
        expect(form).toContain('Current server password');
        expect(form).toContain('type="password"');
        expect(form).toContain('Restart services');
    });

    it('keeps required password and change form without disable action', () => {
        const html = renderToStaticMarkup(<SecurityPanel passwordEnabled serverMode />);

        expect(html).toContain('Password protection is required on this server');
        expect(html).toContain('Current password');
        expect(html).toContain('New password');
        expect(html).toContain('At least 6 characters, up to 72 bytes.');
        expect(html).not.toContain('At least 15 characters');
        expect(html).toContain('Change password');
        expect(html).not.toContain('Turn off password protection');
    });

    it('hides native backup and storage filesystem actions on the server', () => {
        const backup = renderToStaticMarkup(<BackupPanel passwordEnabled serverMode />);
        expect(backup).not.toContain('Export workspace…');
        expect(backup).not.toContain('Choose archive to preview…');
        expect(backup).toMatch(/server mode/i);

        const storage = renderToStaticMarkup(<StoragePanel paths={[]} serverMode />);
        expect(storage).toContain('managed by the server');
        expect(storage).not.toContain('Open folder');
        expect(storage).not.toContain('Move…');
        expect(storage).not.toContain('Clear cache…');
    });

    it('hides AI session override controls on the server', () => {
        const html = renderToStaticMarkup(
            <AiPanel
                settings={settingsView({
                    ai: {
                        provider: 'openrouter',
                        model: 'openai/gpt-4o-mini',
                        endpoint: 'https://openrouter.ai/api/v1',
                        effort: null,
                        session_id: null,
                        evaluation_timeout_seconds: 300,
                    },
                })}
                providers={providers}
                credential={credential}
                serverMode
            />,
        );

        expect(html).not.toContain('Session ID (optional)');
        expect(html).not.toContain('keep the key in supervisor memory');
        expect(html).toContain('Current password');
        expect(html).toContain('Evaluation time limit (minutes)');
        expect(html).toContain('value="5"');
    });
});

describe('server onboarding browser step', () => {
    it('describes remote sign-in when a remote browser URL exists', () => {
        const html = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                browserDisplay=":1"
                browserState="ready"
            />,
        );

        expect(html).toContain('Chrome is configured for the server display');
        expect(html).toContain('Sign in');
        expect(html).toContain('remote browser');
        expect(html).toContain('https://browser.example.com');
        expect(html).toContain('rel="noopener noreferrer"');
    });

    it('explains local-display-only access when no remote URL exists', () => {
        const html = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected={false}
                serverMode
                remoteBrowserUrl={null}
                browserDisplay=":1"
                browserState="missing"
            />,
        );

        expect(html).toContain('No Chrome or Chromium was detected');
        expect(html).toContain('Only the server display is configured');
        expect(html).not.toContain('Open remote browser');
    });

    it('reports absent display instead of claiming Chrome runs on the server display', () => {
        const html = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected={false}
                serverMode
                remoteBrowserUrl={null}
                browserDisplay={null}
                browserState="unavailable"
            />,
        );

        expect(html).toContain('Chrome is installed on the server, but no server display is configured');
        expect(html).toContain('No remote browser URL was provided');
        expect(html).not.toContain('Chrome runs on the server display');
        expect(html).not.toContain('Chrome is configured for the server display');
        expect(html).not.toContain('Only the server display is configured');
        expect(html).not.toContain('Open remote browser');
    });

    it('distinguishes missing Chrome from missing display', () => {
        const html = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected={false}
                serverMode
                remoteBrowserUrl={null}
                browserDisplay={null}
                browserState="missing"
            />,
        );

        expect(html).toContain('No Chrome or Chromium was detected, and no server display is configured');
        expect(html).not.toContain('Chrome is installed on the server');
        expect(html).not.toContain('Chrome is configured for the server display');

        const live = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected={false}
                serverMode
                remoteBrowserUrl={null}
                browserHealth={{ running: false, state: 'missing', display: null }}
            />,
        );
        expect(live).toContain('No Chrome or Chromium was detected, and no server display is configured');
        expect(live).not.toContain('Chrome is installed on the server');
    });

    it('uses live browser health in onboarding copy', () => {
        const running = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                browserHealth={{ running: true, state: 'ready', display: ':1' }}
            />,
        );
        expect(running).toContain('Chrome is running on the server display');
        expect(running).not.toContain('Chrome is configured for the server display for scanning');

        const unavailable = renderToStaticMarkup(
            <BrowserStepIntro
                browserDetected
                serverMode
                remoteBrowserUrl={null}
                browserHealth={{ running: false, state: 'unavailable', display: ':1' }}
            />,
        );
        expect(unavailable).toContain('not running or could not be verified');
        expect(unavailable).toContain('Test browser');
        expect(unavailable).not.toContain('Chrome is running');
        expect(unavailable).not.toContain('Chrome is configured for the server display for scanning');
    });
});
