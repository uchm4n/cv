import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import { ManualBrowserHelp, RemoteBrowserLink } from '@/components/admin/RemoteBrowserLink';
import { ApplyRunSection } from '@/components/admin/scan-map/PipelineDetailSheet';
import type { ApplyRunCard } from '@/types';

function applyRun(overrides: Partial<ApplyRunCard> = {}): ApplyRunCard {
    return {
        apply_run_id: 9,
        pipeline_id: 3,
        status: 'needs_human',
        message: null,
        error: null,
        current_url: 'https://example.com/jobs/1/apply',
        steps: [],
        created_at: '2026-12-24T10:00:00Z',
        finished_at: null,
        ...overrides,
    };
}

describe('RemoteBrowserLink', () => {
    it('remote_browser_link_appears_only_with_configured_https_origin', () => {
        const configured = renderToStaticMarkup(
            <RemoteBrowserLink serverMode remoteBrowserUrl="https://browser.example.com" />,
        );
        expect(configured).toContain('Open remote browser ↗');
        expect(configured).toMatch(
            /<a[^>]*href="https:\/\/browser\.example\.com"[^>]*target="_blank"[^>]*rel="noopener noreferrer"/,
        );

        for (const invalid of [
            null,
            '',
            'http://browser.example.com',
            'javascript:alert(1)',
            'https://browser.example.com/?token=secret',
            'https://browser.example.com/path',
            'https://user:pass@browser.example.com',
        ]) {
            const html = renderToStaticMarkup(<RemoteBrowserLink serverMode remoteBrowserUrl={invalid} />);
            expect(html).not.toContain('<a');
            expect(html).toContain('No remote browser URL was configured at server launch');
            expect(html).toContain('remote Chrome');
            expect(html).toContain('manually');
            expect(html).not.toContain('token=secret');
        }

        const desktop = renderToStaticMarkup(
            <RemoteBrowserLink serverMode={false} remoteBrowserUrl="https://browser.example.com" />,
        );
        expect(desktop).toBe('');
    });
});

describe('manual browser guidance', () => {
    it('tells the server owner to open the site manually in remote Chrome without promising an open scan tab', () => {
        const html = renderToStaticMarkup(
            <ManualBrowserHelp
                situation="sign_in"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                siteUrl="https://example.com/jobs/1"
            />,
        );
        const lower = html.toLowerCase();

        expect(lower).toContain('remote chrome');
        expect(lower).toContain('manually');
        expect(lower).toContain('sign in');
        expect(lower).toContain('retry');
        expect(lower).toContain('temporary tab');
        expect(lower).not.toContain('tab is still open');
        expect(lower).not.toContain('tab remains open');
        expect(lower).not.toContain('scan:login');
        expect(lower).not.toContain('laravel');
        expect(html).toMatch(
            /<a[^>]*href="https:\/\/browser\.example\.com"[^>]*target="_blank"[^>]*rel="noopener noreferrer"/,
        );
        expect(html).toContain('https://example.com/jobs/1');
    });

    it('shows instructions instead of a dead anchor when remote browser config is missing', () => {
        const html = renderToStaticMarkup(<ManualBrowserHelp situation="sign_in" serverMode remoteBrowserUrl={null} />);
        const lower = html.toLowerCase();

        expect(html).not.toContain('<a');
        expect(lower).toContain('no remote browser url was configured');
        expect(lower).toContain('remote chrome');
        expect(lower).toContain('manually');
        expect(lower).toContain('sign in');
    });

    it('links captcha and password prompts to the remote viewer and explains manual submission', () => {
        for (const [message, marker] of [
            ['The page has a CAPTCHA. Solve it manually, then click Resume.', 'CAPTCHA'],
            ['The page asks for a login. Sign in manually, then click Resume.', 'login'],
        ] as const) {
            const html = renderToStaticMarkup(
                <ApplyRunSection
                    run={applyRun({ status: 'needs_human', message })}
                    connection="connected"
                    serverMode
                    remoteBrowserUrl="https://browser.example.com"
                    siteUrl="https://example.com/jobs/1"
                />,
            );

            expect(html).toContain(marker);
            expect(html).toContain('Resume');
            expect(html).toContain('Cancel');
            expect(html).toContain('manually in remote Chrome');
            expect(html).toContain('Submitting the application is manual');
            expect(html).toMatch(
                /<a[^>]*href="https:\/\/browser\.example\.com"[^>]*target="_blank"[^>]*rel="noopener noreferrer"/,
            );
        }

        const missing = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({
                    status: 'needs_human',
                    message: 'The page has a CAPTCHA. Solve it manually, then click Resume.',
                })}
                connection="connected"
                serverMode
                remoteBrowserUrl={null}
            />,
        );
        expect(missing).not.toMatch(/href="https:\/\/browser/);
        expect(missing).toContain('No remote browser URL was configured at server launch');
        expect(missing).toContain('Submitting the application is manual');
    });

    it('keeps ready runs manual and hides resume and cancel for finished runs', () => {
        const ready = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'ready', message: 'Form filled.' })}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
            />,
        );
        expect(ready).toContain('Submitting the application is manual');
        expect(ready).toContain('submit');
        expect(ready).not.toContain('Resume');
        expect(ready).not.toContain('Cancel');
        expect(ready).toContain('https://browser.example.com');

        for (const status of ['cancelled', 'failed', 'ready'] as const) {
            const html = renderToStaticMarkup(
                <ApplyRunSection
                    run={applyRun({ status, message: 'Finished.' })}
                    connection="connected"
                    serverMode
                    remoteBrowserUrl="https://browser.example.com"
                />,
            );
            expect(html).not.toContain('>Resume<');
            expect(html).not.toContain('>Cancel<');
        }

        const desktop = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'ready', message: 'Form filled.' })}
                connection="connected"
                serverMode={false}
                remoteBrowserUrl="https://browser.example.com"
            />,
        );
        expect(desktop).toContain('Form filled — review and press submit in Chrome.');
        expect(desktop).not.toContain('https://browser.example.com');
        expect(desktop).not.toContain('remote Chrome');
    });
});
