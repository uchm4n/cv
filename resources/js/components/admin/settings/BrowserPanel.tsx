import { router, useForm } from '@inertiajs/react';
import { useEffect, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

import {
    browserHealthDetail,
    browserHealthLabel,
    browserStateLabel,
    serviceAction,
    type RuntimeStatusView,
    type ServiceActionResult,
    type SettingsView,
} from './preferences';

interface BrowserPanelProps {
    settings: SettingsView;
    serverMode?: boolean;
    remoteBrowserUrl?: string | null;
    runtimeStatus?: RuntimeStatusView | null;
}

export const BROWSER_STATUS_POLL_MS = 5000;

export function browserStatusReloadOptions() {
    return { only: ['runtimeStatus', 'settings'], preserveScroll: true, preserveState: true };
}

export default function BrowserPanel({
    settings,
    serverMode = false,
    remoteBrowserUrl = null,
    runtimeStatus = null,
}: BrowserPanelProps) {
    const browser = settings.browser;
    const defaults = settings.defaults;
    const liveBrowser = serverMode ? (runtimeStatus?.browser ?? null) : null;
    const browserDisplay = liveBrowser ? liveBrowser.display : browser.display;
    const browserLabel = liveBrowser ? browserHealthLabel(liveBrowser) : browserStateLabel(browser.state);
    const browserRunning = liveBrowser
        ? liveBrowser.state === 'ready' && liveBrowser.running
        : browser.state === 'ready';
    const healthDetail = liveBrowser ? browserHealthDetail(liveBrowser) : null;
    const form = useForm({
        revision: settings.revision,
        browser_mode: browser.mode,
        browser_window: browser.window,
        browser_timeout_seconds: browser.timeout_seconds,
        browser_settle_ms: browser.settle_ms,
    });
    const [actionResult, setActionResult] = useState<ServiceActionResult | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);
    const [actionPending, setActionPending] = useState(false);

    useEffect(() => {
        if (!serverMode) {
            return;
        }
        const timer = window.setInterval(() => {
            router.reload(browserStatusReloadOptions());
        }, BROWSER_STATUS_POLL_MS);
        return () => window.clearInterval(timer);
    }, [serverMode]);

    async function runBrowserAction(action: string) {
        setActionPending(true);
        setActionError(null);
        try {
            setActionResult(await serviceAction(action));
        } catch (reason) {
            setActionError(reason instanceof Error ? reason.message : 'Browser action failed.');
            setActionResult(null);
        } finally {
            setActionPending(false);
            if (serverMode) {
                router.reload(browserStatusReloadOptions());
            }
        }
    }

    function submit(event: React.FormEvent<HTMLFormElement>) {
        event.preventDefault();
        form.transform((data) =>
            serverMode
                ? {
                      revision: data.revision,
                      browser_mode: data.browser_mode,
                      browser_timeout_seconds: data.browser_timeout_seconds,
                      browser_settle_ms: data.browser_settle_ms,
                  }
                : data,
        );
        form.patch('/admin/settings/browser');
    }

    return (
        <Card>
            <CardHeader>
                <CardTitle>Browser &amp; scanner</CardTitle>
                <CardDescription>
                    {serverMode
                        ? 'The server uses one visible Chrome profile on its configured display when available. Fetch mode, timeout and settle time remain adjustable; if Chrome is unavailable, HTTP scanning and the editor still work.'
                        : 'The dedicated automation browser is separate from this dashboard browser. If no browser is installed, HTTP scanning and the editor still work. Headless mode is rejected for interactive Apply.'}
                </CardDescription>
            </CardHeader>
            <CardContent className="space-y-4">
                {serverMode ? (
                    <div className="space-y-2 rounded-md border p-3 text-sm">
                        <p className="flex flex-wrap items-center gap-2">
                            Chrome <Badge variant={browserRunning ? 'secondary' : 'outline'}>{browserLabel}</Badge>
                        </p>
                        {browserDisplay ? (
                            <p>Display {browserDisplay}</p>
                        ) : (
                            <p className="text-muted-foreground">
                                No server display is configured; browser actions will report unavailable.
                            </p>
                        )}
                        {healthDetail && <p className="text-muted-foreground">{healthDetail}</p>}
                        <p className="text-muted-foreground">
                            Server-managed: visible window on the server display, port 49739, fixed profile. Status
                            reflects the supervisor browser health check when available.
                        </p>
                        {remoteBrowserUrl ? (
                            <p>
                                <a
                                    href={remoteBrowserUrl}
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    className="font-medium underline underline-offset-4"
                                >
                                    Open remote browser ↗
                                </a>
                            </p>
                        ) : browserDisplay ? (
                            <p className="text-muted-foreground">
                                Only the local display is configured; no remote browser URL was provided at server
                                launch.
                            </p>
                        ) : (
                            <p className="text-muted-foreground">
                                No remote browser URL was provided at server launch.
                            </p>
                        )}
                    </div>
                ) : (
                    <p className="text-sm text-muted-foreground">
                        Configured executable: {browser.executable ?? 'auto-detected'}
                        <br />
                        Detected: {browser.detected_executable ?? 'none found'}
                    </p>
                )}

                <form onSubmit={submit} className="space-y-4">
                    <div className="grid gap-4 sm:grid-cols-2">
                        <div className="space-y-2">
                            <label htmlFor="browser-mode" className="text-sm font-medium">
                                Fetch mode
                            </label>
                            <Select
                                value={form.data.browser_mode}
                                onValueChange={(value) => form.setData('browser_mode', value)}
                            >
                                <SelectTrigger
                                    id="browser-mode"
                                    className="w-full"
                                    aria-invalid={Boolean(form.errors.browser_mode)}
                                    aria-describedby={form.errors.browser_mode ? 'browser-mode-error' : undefined}
                                >
                                    <SelectValue />
                                </SelectTrigger>
                                <SelectContent>
                                    <SelectItem value="auto">Auto (HTTP, then browser)</SelectItem>
                                    <SelectItem value="http">HTTP only</SelectItem>
                                    <SelectItem value="browser">Browser only</SelectItem>
                                </SelectContent>
                            </Select>
                            <p className="text-xs text-muted-foreground">Default: {defaults.browser_mode}</p>
                            {form.errors.browser_mode && (
                                <p id="browser-mode-error" className="text-xs text-destructive">
                                    {form.errors.browser_mode}
                                </p>
                            )}
                        </div>
                        {!serverMode && (
                            <div className="space-y-2">
                                <label htmlFor="browser-window" className="text-sm font-medium">
                                    Window
                                </label>
                                <Select
                                    value={form.data.browser_window}
                                    onValueChange={(value) => form.setData('browser_window', value)}
                                >
                                    <SelectTrigger
                                        id="browser-window"
                                        className="w-full"
                                        aria-invalid={Boolean(form.errors.browser_window)}
                                        aria-describedby={
                                            form.errors.browser_window ? 'browser-window-error' : undefined
                                        }
                                    >
                                        <SelectValue />
                                    </SelectTrigger>
                                    <SelectContent>
                                        <SelectItem value="minimized">Minimized</SelectItem>
                                        <SelectItem value="visible">Visible</SelectItem>
                                        <SelectItem value="headless">Headless</SelectItem>
                                    </SelectContent>
                                </Select>
                                <p className="text-xs text-muted-foreground">Default: {defaults.browser_window}</p>
                                {form.errors.browser_window && (
                                    <p id="browser-window-error" className="text-xs text-destructive">
                                        {form.errors.browser_window}
                                    </p>
                                )}
                            </div>
                        )}
                        <div className="space-y-2">
                            <label htmlFor="browser-timeout" className="text-sm font-medium">
                                Timeout (seconds, 1–120)
                            </label>
                            <Input
                                id="browser-timeout"
                                type="number"
                                min={1}
                                max={120}
                                value={form.data.browser_timeout_seconds}
                                onChange={(event) =>
                                    form.setData('browser_timeout_seconds', Number(event.target.value))
                                }
                                aria-invalid={Boolean(form.errors.browser_timeout_seconds)}
                                aria-describedby={
                                    form.errors.browser_timeout_seconds ? 'browser-timeout-error' : undefined
                                }
                            />
                            <p className="text-xs text-muted-foreground">Default: {defaults.browser_timeout_seconds}</p>
                            {form.errors.browser_timeout_seconds && (
                                <p id="browser-timeout-error" className="text-xs text-destructive">
                                    {form.errors.browser_timeout_seconds}
                                </p>
                            )}
                        </div>
                        <div className="space-y-2">
                            <label htmlFor="browser-settle" className="text-sm font-medium">
                                Settle time (ms, 0–10000)
                            </label>
                            <Input
                                id="browser-settle"
                                type="number"
                                min={0}
                                max={10000}
                                value={form.data.browser_settle_ms}
                                onChange={(event) => form.setData('browser_settle_ms', Number(event.target.value))}
                                aria-invalid={Boolean(form.errors.browser_settle_ms)}
                                aria-describedby={form.errors.browser_settle_ms ? 'browser-settle-error' : undefined}
                            />
                            <p className="text-xs text-muted-foreground">Default: {defaults.browser_settle_ms}</p>
                            {form.errors.browser_settle_ms && (
                                <p id="browser-settle-error" className="text-xs text-destructive">
                                    {form.errors.browser_settle_ms}
                                </p>
                            )}
                        </div>
                    </div>

                    <Button type="submit" disabled={form.processing}>
                        {form.processing ? 'Saving…' : 'Save browser settings'}
                    </Button>
                </form>

                <div className="flex flex-wrap gap-2 border-t pt-4">
                    <Button
                        type="button"
                        variant="outline"
                        disabled={actionPending}
                        onClick={() => runBrowserAction('detect-browser')}
                    >
                        Detect browser
                    </Button>
                    <Button
                        type="button"
                        variant="outline"
                        disabled={actionPending}
                        onClick={() => runBrowserAction('test-browser')}
                    >
                        Test browser
                    </Button>
                    {serverMode ? (
                        <Button
                            type="button"
                            variant="outline"
                            disabled={actionPending}
                            onClick={() => runBrowserAction('open-browser')}
                        >
                            Open manual browser
                        </Button>
                    ) : (
                        <Button
                            type="button"
                            variant="outline"
                            disabled={actionPending}
                            onClick={() => runBrowserAction('open-browser')}
                        >
                            Open dedicated profile
                        </Button>
                    )}
                </div>

                {serverMode && (
                    <p className="text-sm text-muted-foreground">
                        This manual browser action opens the dedicated server profile only and does not navigate to a
                        URL or confirm that URL automation succeeded.
                    </p>
                )}

                {actionError && (
                    <p role="alert" className="text-sm text-destructive">
                        {actionError}
                    </p>
                )}
                {actionResult && (
                    <p role="status" className="text-sm text-muted-foreground">
                        {actionResult.action}: {actionResult.status}
                        {actionResult.message ? ` — ${actionResult.message}` : ''}
                    </p>
                )}
            </CardContent>
        </Card>
    );
}
