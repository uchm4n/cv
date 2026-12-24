import { cn } from '@/lib/utils';

interface RemoteBrowserLinkProps {
    remoteBrowserUrl?: string | null;
    serverMode?: boolean;
    className?: string;
}

/** Accept only the validated HTTPS origin supplied by the server launch config. */
export function remoteBrowserOrigin(remoteBrowserUrl?: string | null): string | null {
    if (!remoteBrowserUrl) {
        return null;
    }

    try {
        const parsed = new URL(remoteBrowserUrl);

        if (parsed.protocol !== 'https:' || parsed.port !== '' || parsed.username || parsed.password) {
            return null;
        }
        if (parsed.search || parsed.hash || (parsed.pathname !== '/' && parsed.pathname !== '')) {
            return null;
        }

        const origin = parsed.origin;

        return remoteBrowserUrl === origin || remoteBrowserUrl === `${origin}/` ? origin : null;
    } catch {
        return null;
    }
}

export function safeSiteUrl(value?: string | null): string | null {
    if (!value) {
        return null;
    }

    try {
        const parsed = new URL(value);

        if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || parsed.username || parsed.password) {
            return null;
        }

        return parsed.toString();
    } catch {
        return null;
    }
}

export function hasManualAuthMarker(message?: string | null): boolean {
    if (!message) {
        return false;
    }

    const lower = message.trim().toLowerCase();

    return [
        'authentication required; open the site manually',
        'the page asks for a login. sign in manually',
        'the page has a captcha. solve it manually',
        'solve the captcha manually, then click resume',
        'sign in manually, then click resume',
    ].some((marker) => lower.includes(marker));
}

export function RemoteBrowserLink({ remoteBrowserUrl = null, serverMode = true, className }: RemoteBrowserLinkProps) {
    if (!serverMode) {
        return null;
    }

    const origin = remoteBrowserOrigin(remoteBrowserUrl);

    if (!origin) {
        return (
            <p className={cn('text-sm text-muted-foreground', className)}>
                No remote browser URL was configured at server launch. Open remote Chrome on the server display to sign
                in manually.
            </p>
        );
    }

    return (
        <p className={cn('text-sm', className)}>
            <a
                href={origin}
                target="_blank"
                rel="noopener noreferrer"
                className="font-medium underline underline-offset-4"
            >
                Open remote browser ↗
            </a>
        </p>
    );
}

export type ManualBrowserSituation = 'sign_in' | 'needs_human' | 'ready' | 'blocked' | 'tab_lost' | 'tab_unverified';

interface ManualBrowserHelpProps {
    situation: ManualBrowserSituation;
    serverMode?: boolean;
    remoteBrowserUrl?: string | null;
    siteUrl?: string | null;
    message?: string | null;
    className?: string;
}

function manualBrowserGuidance(situation: ManualBrowserSituation, message?: string | null): string {
    if (situation === 'sign_in') {
        return 'Open the site manually in remote Chrome, sign in, then retry. Completed scans close their temporary tab, so this scan does not keep the tab open for you.';
    }

    if (situation === 'ready') {
        return 'Open remote Chrome, review the form and submit the application manually. Submitting the application is manual.';
    }

    if (situation === 'tab_lost') {
        return 'The application tab is no longer available. Cancel this run and start Apply again for a fresh attempt. Submitting the application is manual.';
    }

    if (situation === 'tab_unverified') {
        return 'The application tab could not be verified. Close extra tabs or check the browser, then reload; Cancel remains available. Submitting the application is manual.';
    }

    const lower = (message ?? '').toLowerCase();
    const blocked = situation === 'blocked';

    if (lower.includes('captcha')) {
        return blocked
            ? 'Solve the CAPTCHA manually in remote Chrome. Submitting the application is manual.'
            : 'Solve the CAPTCHA manually in remote Chrome, then click Resume. Submitting the application is manual.';
    }

    if (['login', 'log in', 'password', 'sign in'].some((marker) => lower.includes(marker))) {
        return blocked
            ? 'Sign in manually in remote Chrome. Submitting the application is manual.'
            : 'Sign in manually in remote Chrome, then click Resume. Submitting the application is manual.';
    }

    return blocked
        ? 'Open remote Chrome to finish this step manually. Submitting the application is manual.'
        : 'Open remote Chrome and finish this step manually, then click Resume. Submitting the application is manual.';
}

export function ManualBrowserHelp({
    situation,
    serverMode = true,
    remoteBrowserUrl = null,
    siteUrl = null,
    message = null,
    className,
}: ManualBrowserHelpProps) {
    if (!serverMode) {
        return null;
    }

    const link = safeSiteUrl(siteUrl);
    const remoteOrigin = remoteBrowserOrigin(remoteBrowserUrl);

    return (
        <div
            role="note"
            className={cn(
                'space-y-1.5 rounded-md border border-amber-300/60 bg-amber-50 px-3 py-2 text-sm text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100',
                className,
            )}
        >
            <p>{manualBrowserGuidance(situation, message)}</p>
            {situation === 'sign_in' && link && remoteOrigin && (
                <p>
                    <a
                        href={link}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="font-medium underline underline-offset-4"
                    >
                        Open site ↗
                    </a>
                </p>
            )}
            <RemoteBrowserLink serverMode={serverMode} remoteBrowserUrl={remoteBrowserUrl} />
        </div>
    );
}
