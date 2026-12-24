import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import { ManualBrowserHelp, RemoteBrowserLink, hasManualAuthMarker } from '@/components/admin/RemoteBrowserLink';
import { withoutStaleResumeInstruction } from '@/components/admin/scan-map/ApplyRunSection';
import { ApplyRunSection } from '@/components/admin/scan-map/PipelineDetailSheet';
import { ScanRunStripView } from '@/components/admin/scan-map/ScanRunStrip';
import type { ApplyRunCard, ScanRunCard } from '@/types';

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
        const html = renderToStaticMarkup(
            <ManualBrowserHelp
                situation="sign_in"
                serverMode
                remoteBrowserUrl={null}
                siteUrl="https://example.com/jobs/1"
            />,
        );
        const lower = html.toLowerCase();

        expect(html).not.toContain('<a');
        expect(html).not.toContain('https://example.com/jobs/1');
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
                    tabState="live"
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
                tabState="live"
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

    it('tab_lost_apply_run_hides_resume_without_contradictory_guidance', () => {
        const html = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({
                    status: 'needs_human',
                    message: 'The application tab was closed. Start Apply again.',
                    current_url: 'https://example.com/jobs/1/apply',
                })}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                tabState="missing"
            />,
        );
        const lower = html.toLowerCase();

        expect(html).not.toContain('>Resume<');
        expect(html).toContain('>Cancel<');
        expect(lower).toContain('cancel this run and start apply again');
        expect(lower).not.toContain('click resume');
        expect(lower).not.toContain('finish this step manually');
        expect(html).toMatch(
            /<a[^>]*href="https:\/\/browser\.example\.com"[^>]*target="_blank"[^>]*rel="noopener noreferrer"/,
        );
    });

    it('rewrites a stale click Resume blocker when the tab is missing', () => {
        const html = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({
                    status: 'needs_human',
                    message: 'The page has a CAPTCHA. Solve it manually, then click Resume.',
                })}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                tabState="missing"
            />,
        );
        const lower = html.toLowerCase();

        expect(html).not.toContain('>Resume<');
        expect(html).toContain('>Cancel<');
        expect(html).toContain('CAPTCHA');
        expect(html).toContain('Solve it manually.');
        expect(lower).not.toContain('click resume');
        expect(lower).toContain('application tab is no longer available');
        expect(lower).toContain('cancel this run and start apply again');
        expect(lower).not.toContain('finish this step manually');
    });

    it('cleans stale Resume punctuation without leaving double periods or empty text', () => {
        expect(withoutStaleResumeInstruction('The page has a CAPTCHA. Solve it manually. Then click Resume.')).toBe(
            'The page has a CAPTCHA. Solve it manually.',
        );
        expect(withoutStaleResumeInstruction('Then click Resume.')).toBeNull();
        expect(withoutStaleResumeInstruction('The page asks for a login. Sign in manually, then click Resume.')).toBe(
            'The page asks for a login. Sign in manually.',
        );
        expect(
            withoutStaleResumeInstruction(
                'More than one page looks like your application. Close the extra tabs in Chrome, then click Resume.',
            ),
        ).toBe('More than one page looks like your application. Close the extra tabs in Chrome.');
    });

    it('rewrites stale click Resume guidance for ambiguous and unavailable tabs', () => {
        for (const state of ['ambiguous', 'unavailable'] as const) {
            const html = renderToStaticMarkup(
                <ApplyRunSection
                    run={applyRun({
                        status: 'needs_human',
                        message: 'The page asks for a login. Sign in manually, then click Resume.',
                    })}
                    connection="connected"
                    serverMode
                    remoteBrowserUrl="https://browser.example.com"
                    tabState={state}
                />,
            );
            const lower = html.toLowerCase();

            expect(html).not.toContain('>Resume<');
            expect(html).toContain('>Cancel<');
            expect(html).toContain('login');
            expect(html).toContain('Sign in manually.');
            expect(lower).not.toContain('click resume');
        }
    });

    it('uses server or desktop wording for unavailable application tabs', () => {
        const server = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'needs_human', message: 'Needs a human answer.' })}
                connection="connected"
                serverMode
                tabState="unavailable"
            />,
        );
        expect(server).toContain('Check the server display');

        const desktop = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'needs_human', message: 'Needs a human answer.' })}
                connection="connected"
                serverMode={false}
                tabState="unavailable"
            />,
        );
        expect(desktop).toContain('Check the browser window');
        expect(desktop).not.toContain('server display');
    });

    it('surfaces verified live tab state truthfully and withholds resume when unverified', () => {
        const live = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'needs_human', message: 'Needs a human answer.' })}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
                tabState="live"
            />,
        );
        expect(live).toContain('>Resume<');
        expect(live).toContain('>Cancel<');
        expect(live).not.toContain('no longer available');

        for (const state of ['missing', 'ambiguous', 'unavailable'] as const) {
            const html = renderToStaticMarkup(
                <ApplyRunSection
                    run={applyRun({ status: 'needs_human', message: 'Needs a human answer.' })}
                    connection="connected"
                    serverMode
                    remoteBrowserUrl="https://browser.example.com"
                    tabState={state}
                />,
            );
            expect(html).not.toContain('>Resume<');
            expect(html).toContain('>Cancel<');
            expect(html.toLowerCase()).not.toContain('click resume');
        }
    });

    it('matches only neutral stored auth messages and ignores unrelated errors', () => {
        for (const message of [
            'authentication required; open the site manually, sign in, then retry',
            'The page asks for a login. Sign in manually, then click Resume.',
            'The page has a CAPTCHA. Solve it manually, then click Resume.',
            'Solve the CAPTCHA manually, then click Resume.',
        ]) {
            expect(hasManualAuthMarker(message), message).toBe(true);
        }

        for (const message of [
            'Login failed',
            'Access denied',
            'Invalid password',
            'The browser password store is locked',
            'Could not connect to Chrome',
            'page returned HTTP 403',
            'The application tab was closed. Start Apply again.',
        ]) {
            expect(hasManualAuthMarker(message), message).toBe(false);
        }

        const html = renderToStaticMarkup(
            <ApplyRunSection
                run={applyRun({ status: 'failed', message: 'Login failed', error: 'Login failed' })}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
            />,
        );
        expect(html).toContain('Login failed');
        expect(html).not.toContain('Open remote browser');
        expect(html).not.toContain('remote Chrome');
    });

    it('surfaces manual sign-in guidance for a skipped auth-wall scan run error', () => {
        const run: ScanRunCard = {
            scan_run_id: 5,
            cv_id: 1,
            status: 'completed',
            input: ['https://example.com/jobs/1'],
            force: false,
            max_jobs: 20,
            counts: { evaluated: 0, skipped: 1, failed: 0, duplicates: 0 },
            error: 'authentication required; open the site manually, sign in, then retry',
            created_at: '2026-12-24T10:00:00Z',
            started_at: null,
            finished_at: null,
        };

        const html = renderToStaticMarkup(
            <ScanRunStripView
                runs={[run]}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
            />,
        );
        expect(html).toContain('authentication required; open the site manually, sign in, then retry');
        expect(html).toContain('Open remote browser');
        expect(html).toContain('remote Chrome');
        expect(html).toContain('bg-amber-50');
        expect(html).not.toContain('bg-destructive/10');

        const unrelated = renderToStaticMarkup(
            <ScanRunStripView
                runs={[{ ...run, error: 'page returned HTTP 403' }]}
                connection="connected"
                serverMode
                remoteBrowserUrl="https://browser.example.com"
            />,
        );
        expect(unrelated).toContain('page returned HTTP 403');
        expect(unrelated).toContain('bg-destructive/10');
        expect(unrelated).not.toContain('Open remote browser');
    });
});
