import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import type { ApplyRunCard, ApplyTabState } from '@/types';

import { ManualBrowserHelp, hasManualAuthMarker } from '../RemoteBrowserLink';

const statusLabel: Record<string, string> = {
    queued: 'Queued',
    running: 'Working',
    needs_human: 'Needs you',
    ready: 'Ready',
    failed: 'Failed',
    cancelled: 'Cancelled',
};

function statusClass(status: string): string {
    switch (status) {
        case 'running':
            return 'border-sky-300/60 bg-sky-50 text-sky-950 dark:border-sky-700/50 dark:bg-sky-950/30 dark:text-sky-100';
        case 'needs_human':
            return 'border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100';
        case 'ready':
            return 'border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100';
        case 'failed':
            return 'border-destructive/30 bg-destructive/10 text-destructive';
        default:
            return 'border-border bg-muted/60 text-muted-foreground';
    }
}

export function withoutStaleResumeInstruction(message: string | null): string | null {
    if (!message) {
        return null;
    }

    const cleaned = message
        .replace(/\s*(?:,|;)?\s*then\s+click\s+Resume\b\.?/gi, '.')
        .replace(/\s*\bclick\s+Resume\b\.?/gi, '')
        .replace(/\s+([.!?])/g, '$1')
        .replace(/\.{2,}/g, '.')
        .replace(/\s{2,}/g, ' ')
        .trim();

    return cleaned.length > 0 && !/^[.!?]+$/.test(cleaned) ? cleaned : null;
}

export interface ApplyRunSectionProps {
    run: ApplyRunCard;
    connection: string;
    serverMode?: boolean;
    remoteBrowserUrl?: string | null;
    siteUrl?: string | null;
    tabState?: ApplyTabState | null;
    onResume?: () => void;
    onCancel?: () => void;
}

export default function ApplyRunSection({
    run,
    connection,
    serverMode = false,
    remoteBrowserUrl = null,
    siteUrl = null,
    tabState = null,
    onResume,
    onCancel,
}: ApplyRunSectionProps) {
    const active = ['queued', 'running', 'needs_human'].includes(run.status);
    const needsHuman = run.status === 'needs_human';
    const ready = run.status === 'ready';
    const rawTabLost = needsHuman && /application tab was closed|tab was closed/i.test(run.message ?? '');
    const tabLost = needsHuman && (tabState === 'missing' || rawTabLost);
    const tabUnverified = needsHuman && !tabLost && tabState !== 'live';
    const resumeAvailable = needsHuman && !tabLost && !tabUnverified;
    const displayedMessage = resumeAvailable ? run.message : withoutStaleResumeInstruction(run.message);
    const showManualHelp =
        serverMode && (needsHuman || ready || hasManualAuthMarker(run.error) || hasManualAuthMarker(run.message));
    const manualSituation = ready
        ? 'ready'
        : !needsHuman
          ? 'blocked'
          : tabLost
            ? 'tab_lost'
            : tabUnverified
              ? 'tab_unverified'
              : 'needs_human';

    return (
        <section role="status" aria-live="polite" className="space-y-3 border-t border-border/60 pt-5">
            <div className="flex flex-wrap items-center gap-2">
                <span
                    className={cn(
                        'inline-flex items-center rounded border px-1.5 py-0.5 text-[10px] font-semibold',
                        statusClass(run.status),
                    )}
                >
                    {statusLabel[run.status] ?? run.status}
                </span>
                {active && <Badge variant="secondary">{connection === 'connected' ? 'Live' : 'Reconnecting…'}</Badge>}
            </div>

            {run.status === 'failed' && (run.message || run.error) && (
                <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
                    {run.error ?? run.message}
                </p>
            )}

            {run.status === 'cancelled' && run.message && (
                <p className="rounded-md border border-border bg-muted/60 px-3 py-2 text-sm text-muted-foreground">
                    {run.message}
                </p>
            )}

            {ready && (
                <section className="rounded-md border border-emerald-300/60 bg-emerald-50 px-3 py-2 text-sm text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100">
                    <h3 className="mb-1 font-semibold">
                        {serverMode
                            ? 'Form filled — review and submit manually in remote Chrome.'
                            : 'Form filled — review and press submit in Chrome.'}
                    </h3>
                    {run.message && <p>{run.message}</p>}
                </section>
            )}

            {needsHuman && (
                <section className="rounded-md border border-amber-300/60 bg-amber-50 px-3 py-2 text-sm text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100">
                    <h3 className="mb-1 font-semibold">Needs you:</h3>
                    {displayedMessage && <p>{displayedMessage}</p>}
                    {tabLost && (
                        <p className="mt-1">
                            The application tab is no longer available. Cancel this run and start Apply again for a
                            fresh attempt.
                        </p>
                    )}
                    {tabState === 'ambiguous' && (
                        <p className="mt-1">
                            More than one page looks like your application. Close the extra tabs in Chrome, then reload
                            to verify the application tab.
                        </p>
                    )}
                    {tabState === 'unavailable' && (
                        <p className="mt-1">
                            Chrome is not running or could not be verified.{' '}
                            {serverMode
                                ? 'Check the server display, then reload this page.'
                                : 'Check the browser window, then reload this page.'}
                        </p>
                    )}
                    {tabUnverified && tabState !== 'ambiguous' && tabState !== 'unavailable' && (
                        <p className="mt-1">
                            The application tab could not be verified. Reload this page to check again.
                        </p>
                    )}
                </section>
            )}

            {showManualHelp && (
                <ManualBrowserHelp
                    situation={manualSituation}
                    serverMode={serverMode}
                    remoteBrowserUrl={remoteBrowserUrl}
                    siteUrl={siteUrl ?? run.current_url}
                    message={run.message ?? run.error}
                />
            )}

            {run.current_url && (
                <p className="text-sm">
                    <a
                        href={run.current_url}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="text-foreground underline underline-offset-2 hover:text-primary"
                    >
                        {run.current_url}
                    </a>
                </p>
            )}

            {run.steps.length > 0 && (
                <section>
                    <h3 className="mb-1 text-sm font-semibold">Progress</h3>
                    <ol className="space-y-1">
                        {run.steps.slice(-6).map((step) => (
                            <li
                                key={`${step.at}-${step.step}`}
                                className="flex items-baseline gap-2 text-sm text-muted-foreground"
                            >
                                <span className="shrink-0 text-xs tabular-nums">
                                    {new Date(step.at * 1000).toLocaleTimeString()}
                                </span>
                                <span>{step.step}</span>
                            </li>
                        ))}
                    </ol>
                </section>
            )}

            <div className="flex flex-wrap gap-2">
                {resumeAvailable && (
                    <Button size="sm" variant="outline" onClick={() => onResume?.()}>
                        Resume
                    </Button>
                )}
                {active && (
                    <Button size="sm" variant="outline" onClick={() => onCancel?.()}>
                        Cancel
                    </Button>
                )}
            </div>
        </section>
    );
}
