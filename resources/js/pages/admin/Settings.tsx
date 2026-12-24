import { Head, Link, router, useForm } from '@inertiajs/react';
import { useState } from 'react';

import AiPanel from '@/components/admin/settings/AiPanel';
import BackupPanel from '@/components/admin/settings/BackupPanel';
import BrowserPanel from '@/components/admin/settings/BrowserPanel';
import SecurityPanel from '@/components/admin/settings/SecurityPanel';
import ServerMaintenanceNotice from '@/components/admin/settings/ServerMaintenanceNotice';
import StoragePanel from '@/components/admin/settings/StoragePanel';
import UpdateControls from '@/components/admin/settings/UpdateControls';
import {
    serverWebsocketEndpoint,
    serviceAction,
    type CredentialView,
    type PathView,
    type ProviderView,
    type RuntimeStatusView,
    type SettingsView,
} from '@/components/admin/settings/preferences';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import AdminLayout from '@/layouts/AdminLayout';

interface SettingsPageProps {
    settings: SettingsView;
    runtimeStatus: RuntimeStatusView;
    paths: PathView[];
    providers: ProviderView[];
    credential: CredentialView;
    security: { password_enabled: boolean };
    version: string;
    onboarding_step: string;
    serverMode: boolean;
    remoteBrowserUrl: string | null;
    serverOriginUrl: string | null;
}

function Field({
    id,
    label,
    error,
    hint,
    children,
}: {
    id: string;
    label: string;
    error?: string;
    hint?: string;
    children: React.ReactNode;
}) {
    return (
        <div className="space-y-2">
            <label htmlFor={id} className="text-sm font-medium">
                {label}
            </label>
            {children}
            {hint && !error && <p className="text-xs text-muted-foreground">{hint}</p>}
            {error && (
                <p id={`${id}-error`} className="text-xs text-destructive">
                    {error}
                </p>
            )}
        </div>
    );
}

function ToggleField({
    id,
    label,
    hint,
    checked,
    onChange,
    disabled,
}: {
    id: string;
    label: string;
    hint?: string;
    checked: boolean;
    onChange: (checked: boolean) => void;
    disabled: boolean;
}) {
    return (
        <div className="flex items-start gap-2">
            <Checkbox
                id={id}
                checked={checked}
                onCheckedChange={(value) => onChange(value === true)}
                disabled={disabled}
            />
            <div>
                <label htmlFor={id} className="text-sm font-medium">
                    {label}
                </label>
                {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
            </div>
        </div>
    );
}

export function GeneralPanel({ settings, serverMode = false }: { settings: SettingsView; serverMode?: boolean }) {
    const general = settings.general;
    const form = useForm({
        revision: settings.revision,
        contact_name: general.contact_name ?? '',
        contact_email: general.contact_email ?? '',
        contact_phone: general.contact_phone ?? '',
        open_browser_on_launch: general.open_browser_on_launch,
        login_startup: general.login_startup,
        notifications: general.notifications,
        scheduled_scans: general.scheduled_scans,
        update_checks_enabled: general.update_checks_enabled,
    });
    const [resetOpen, setResetOpen] = useState(false);
    const resetForm = useForm({ revision: settings.revision });

    function submit(event: React.FormEvent<HTMLFormElement>) {
        event.preventDefault();
        form.transform((data) =>
            serverMode
                ? {
                      revision: data.revision,
                      contact_name: data.contact_name,
                      contact_email: data.contact_email,
                      contact_phone: data.contact_phone,
                      scheduled_scans: data.scheduled_scans,
                      update_checks_enabled: data.update_checks_enabled,
                  }
                : data,
        );
        form.patch('/admin/settings/general');
    }

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>General</CardTitle>
                    <CardDescription>
                        Applicant contact used in job applications. This is separate from your sign-in identity and is
                        never filled in from it.
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <form onSubmit={submit} className="space-y-4">
                        <div className="grid gap-4 sm:grid-cols-2">
                            <Field id="contact-name" label="Applicant name" error={form.errors.contact_name}>
                                <Input
                                    id="contact-name"
                                    value={form.data.contact_name}
                                    onChange={(event) => form.setData('contact_name', event.target.value)}
                                    autoComplete="name"
                                    aria-invalid={Boolean(form.errors.contact_name)}
                                    aria-describedby={form.errors.contact_name ? 'contact-name-error' : undefined}
                                />
                            </Field>
                            <Field id="contact-email" label="Applicant email" error={form.errors.contact_email}>
                                <Input
                                    id="contact-email"
                                    type="email"
                                    value={form.data.contact_email}
                                    onChange={(event) => form.setData('contact_email', event.target.value)}
                                    autoComplete="email"
                                    aria-invalid={Boolean(form.errors.contact_email)}
                                    aria-describedby={form.errors.contact_email ? 'contact-email-error' : undefined}
                                />
                            </Field>
                            <Field id="contact-phone" label="Applicant phone" error={form.errors.contact_phone}>
                                <Input
                                    id="contact-phone"
                                    type="tel"
                                    value={form.data.contact_phone}
                                    onChange={(event) => form.setData('contact_phone', event.target.value)}
                                    autoComplete="tel"
                                    aria-invalid={Boolean(form.errors.contact_phone)}
                                    aria-describedby={form.errors.contact_phone ? 'contact-phone-error' : undefined}
                                />
                            </Field>
                        </div>

                        <div className="grid gap-3 sm:grid-cols-2">
                            {!serverMode && (
                                <>
                                    <ToggleField
                                        id="open-browser-on-launch"
                                        label="Open browser on launch"
                                        checked={form.data.open_browser_on_launch}
                                        onChange={(checked) => form.setData('open_browser_on_launch', checked)}
                                        disabled={form.processing}
                                    />
                                    <ToggleField
                                        id="login-startup"
                                        label="Start at login"
                                        hint="Quiet startup; the dashboard does not open automatically."
                                        checked={form.data.login_startup}
                                        onChange={(checked) => form.setData('login_startup', checked)}
                                        disabled={form.processing}
                                    />
                                    <ToggleField
                                        id="notifications"
                                        label="Notifications"
                                        checked={form.data.notifications}
                                        onChange={(checked) => form.setData('notifications', checked)}
                                        disabled={form.processing}
                                    />
                                </>
                            )}
                            <ToggleField
                                id="scheduled-scans"
                                label="Scheduled scans"
                                checked={form.data.scheduled_scans}
                                onChange={(checked) => form.setData('scheduled_scans', checked)}
                                disabled={form.processing}
                            />
                            <ToggleField
                                id="update-checks"
                                label="Check for updates"
                                hint="At most once a day, in the background. Updates are never installed automatically."
                                checked={form.data.update_checks_enabled}
                                onChange={(checked) => form.setData('update_checks_enabled', checked)}
                                disabled={form.processing}
                            />
                        </div>

                        {serverMode && (
                            <p className="text-xs text-muted-foreground">
                                Startup, notifications, and auto-open are managed by the server.
                            </p>
                        )}

                        <Button type="submit" disabled={form.processing}>
                            {form.processing ? 'Saving…' : 'Save general settings'}
                        </Button>
                    </form>
                </CardContent>
            </Card>

            {!serverMode && (
                <Card>
                    <CardHeader>
                        <CardTitle>Reset preferences</CardTitle>
                        <CardDescription>
                            Restores preference defaults. Your password, data, AI key reference, and installation
                            identity are preserved.
                        </CardDescription>
                    </CardHeader>
                    <CardContent>
                        <Dialog open={resetOpen} onOpenChange={setResetOpen}>
                            <DialogTrigger asChild>
                                <Button type="button" variant="outline">
                                    Reset preferences…
                                </Button>
                            </DialogTrigger>
                            <DialogContent>
                                <DialogHeader>
                                    <DialogTitle>Reset preferences?</DialogTitle>
                                    <DialogDescription>
                                        General, browser, and network preferences return to their defaults. Security,
                                        data, and credentials are not touched.
                                    </DialogDescription>
                                </DialogHeader>
                                <DialogFooter>
                                    <Button
                                        type="button"
                                        variant="outline"
                                        onClick={() => setResetOpen(false)}
                                        disabled={resetForm.processing}
                                    >
                                        Cancel
                                    </Button>
                                    <Button
                                        type="button"
                                        disabled={resetForm.processing}
                                        onClick={() =>
                                            resetForm.patch('/admin/settings/reset', {
                                                onSuccess: () => setResetOpen(false),
                                            })
                                        }
                                    >
                                        {resetForm.processing ? 'Resetting…' : 'Reset preferences'}
                                    </Button>
                                </DialogFooter>
                            </DialogContent>
                        </Dialog>
                    </CardContent>
                </Card>
            )}
        </div>
    );
}

export function RestartServicesForm({
    password,
    pending,
    error,
    onPasswordChange,
    onSubmit,
    onCancel,
}: {
    password: string;
    pending: boolean;
    error: string | null;
    onPasswordChange: (value: string) => void;
    onSubmit: () => void;
    onCancel: () => void;
}) {
    return (
        <form
            onSubmit={(event) => {
                event.preventDefault();
                onSubmit();
            }}
            className="space-y-4"
        >
            <div className="space-y-2">
                <label htmlFor="server-restart-password" className="text-sm font-medium">
                    Current server password
                </label>
                <Input
                    id="server-restart-password"
                    type="password"
                    value={password}
                    onChange={(event) => onPasswordChange(event.target.value)}
                    autoComplete="current-password"
                    disabled={pending}
                    aria-invalid={Boolean(error)}
                    aria-describedby={error ? 'server-restart-password-error' : undefined}
                />
                {error && (
                    <p id="server-restart-password-error" role="alert" className="text-xs text-destructive">
                        {error}
                    </p>
                )}
            </div>
            <DialogFooter>
                <Button type="button" variant="outline" onClick={onCancel} disabled={pending}>
                    Cancel
                </Button>
                <Button type="submit" disabled={pending}>
                    {pending ? 'Restarting…' : 'Restart services'}
                </Button>
            </DialogFooter>
        </form>
    );
}

export function NetworkPanel({
    settings,
    runtimeStatus,
    serverMode = false,
    serverOriginUrl = null,
}: {
    settings: SettingsView;
    runtimeStatus: RuntimeStatusView;
    serverMode?: boolean;
    serverOriginUrl?: string | null;
}) {
    const network = settings.network;
    const defaults = settings.defaults;
    const form = useForm({
        revision: settings.revision,
        http_port: network.http_port,
        reverb_port: network.reverb_port,
        chrome_port: network.chrome_port,
        port_fallback: network.port_fallback,
        worker_concurrency: network.worker_concurrency,
    });
    const [restartOpen, setRestartOpen] = useState(false);
    const [restartPassword, setRestartPassword] = useState('');
    const [restartPending, setRestartPending] = useState(false);
    const [restartError, setRestartError] = useState<string | null>(null);
    const [restartNotice, setRestartNotice] = useState<string | null>(null);
    const websocketEndpoint = serverOriginUrl ? serverWebsocketEndpoint(serverOriginUrl) : '';

    async function restartServices() {
        if (!restartPassword) {
            setRestartError('Enter your current server password.');
            return;
        }
        setRestartPending(true);
        setRestartError(null);
        setRestartNotice(null);
        try {
            await serviceAction('restart', { current_password: restartPassword });
            setRestartPassword('');
            setRestartOpen(false);
            setRestartNotice('Restart requested. This page will reconnect after services restart.');
        } catch (reason) {
            setRestartError(reason instanceof Error ? reason.message : 'The restart could not be requested.');
        } finally {
            setRestartPending(false);
        }
    }

    function setRestartDialogOpen(open: boolean) {
        setRestartOpen(open);
        if (!open) {
            setRestartPassword('');
            setRestartError(null);
        }
    }

    const portField = (
        id: 'http_port' | 'reverb_port' | 'chrome_port',
        label: string,
        preferred: number,
        fallbackDefault: number,
        effective: number,
    ) => (
        <Field
            id={id}
            label={label}
            error={form.errors[id]}
            hint={`Default ${fallbackDefault}; effective now ${effective}`}
        >
            <Input
                id={id}
                type="number"
                min={49152}
                max={65535}
                value={form.data[id]}
                onChange={(event) => form.setData(id, Number(event.target.value))}
                aria-invalid={Boolean(form.errors[id])}
                aria-describedby={form.errors[id] ? `${id}-error` : undefined}
                data-preferred={preferred}
            />
        </Field>
    );

    return (
        <div className="space-y-6">
            <Card>
                <CardHeader>
                    <CardTitle>Network &amp; services</CardTitle>
                    <CardDescription>
                        {serverMode
                            ? 'Service ports are fixed by the server: HTTP 49737, realtime 49738, Chrome 49739. Port fallback is disabled; worker concurrency remains adjustable.'
                            : 'Managed loopback ports (49152–65535). Preferred ports are what you choose; effective ports are what this generation actually bound.'}
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <form
                        onSubmit={(event) => {
                            event.preventDefault();
                            form.transform((data) =>
                                serverMode
                                    ? { revision: data.revision, worker_concurrency: data.worker_concurrency }
                                    : data,
                            );
                            form.patch('/admin/settings/network');
                        }}
                        className="space-y-4"
                    >
                        {!serverMode && (
                            <>
                                <div className="grid gap-4 sm:grid-cols-3">
                                    {portField(
                                        'http_port',
                                        'Dashboard port',
                                        network.http_port,
                                        defaults.http_port,
                                        runtimeStatus.ports.http,
                                    )}
                                    {portField(
                                        'reverb_port',
                                        'Realtime port',
                                        network.reverb_port,
                                        defaults.reverb_port,
                                        runtimeStatus.ports.reverb,
                                    )}
                                    {portField(
                                        'chrome_port',
                                        'Browser debug port',
                                        network.chrome_port,
                                        defaults.chrome_port,
                                        runtimeStatus.ports.chrome,
                                    )}
                                </div>

                                <ToggleField
                                    id="port-fallback"
                                    label="Fall back to a free managed port when a preferred port is busy"
                                    checked={form.data.port_fallback}
                                    onChange={(checked) => form.setData('port_fallback', checked)}
                                    disabled={form.processing}
                                />
                            </>
                        )}

                        <Field
                            id="worker-concurrency"
                            label="Worker concurrency (1–8)"
                            error={form.errors.worker_concurrency}
                            hint={`Default ${defaults.worker_concurrency}`}
                        >
                            <Input
                                id="worker-concurrency"
                                type="number"
                                min={1}
                                max={8}
                                value={form.data.worker_concurrency}
                                onChange={(event) => form.setData('worker_concurrency', Number(event.target.value))}
                                aria-invalid={Boolean(form.errors.worker_concurrency)}
                                aria-describedby={
                                    form.errors.worker_concurrency ? 'worker-concurrency-error' : undefined
                                }
                            />
                        </Field>

                        <Button type="submit" disabled={form.processing}>
                            {form.processing ? 'Saving…' : 'Save network settings'}
                        </Button>
                        <p className="text-xs text-muted-foreground">Saving asks for a restart to apply.</p>
                    </form>
                </CardContent>
            </Card>

            <Card>
                <CardHeader>
                    <CardTitle>Diagnostics</CardTitle>
                </CardHeader>
                <CardContent className="space-y-2 text-sm">
                    {serverMode && (
                        <>
                            <p>
                                Application endpoint:{' '}
                                <span className="font-mono text-xs break-all">{serverOriginUrl || 'Unavailable'}</span>
                            </p>
                            <p>
                                WebSocket endpoint:{' '}
                                <span className="font-mono text-xs break-all">
                                    {websocketEndpoint || 'Unavailable'}
                                </span>
                            </p>
                        </>
                    )}
                    <p>
                        Generation: <span className="font-mono text-xs">{runtimeStatus.generation || '—'}</span>
                    </p>
                    <p>Settings revision: {runtimeStatus.revision}</p>
                    {serverMode && <p className="font-medium">Role health</p>}
                    <ul className="space-y-1">
                        {runtimeStatus.services.map((service) => (
                            <li key={service.name} className="flex items-center gap-2">
                                <span>{service.name}</span>
                                <Badge variant={service.running ? 'secondary' : 'outline'}>
                                    {service.running ? 'running' : 'stopped'}
                                </Badge>
                            </li>
                        ))}
                        {runtimeStatus.services.length === 0 && (
                            <li className="text-muted-foreground">No service status reported.</li>
                        )}
                    </ul>
                    {serverMode && (
                        <div className="space-y-2 border-t pt-4">
                            <Dialog open={restartOpen} onOpenChange={setRestartDialogOpen}>
                                <DialogTrigger asChild>
                                    <Button type="button" variant="outline">
                                        Restart services…
                                    </Button>
                                </DialogTrigger>
                                <DialogContent>
                                    <DialogHeader>
                                        <DialogTitle>Restart services?</DialogTitle>
                                        <DialogDescription>
                                            Running work drains gracefully first. Enter your current server password to
                                            confirm this restart; the password is sent only for this action.
                                        </DialogDescription>
                                    </DialogHeader>
                                    <RestartServicesForm
                                        password={restartPassword}
                                        pending={restartPending}
                                        error={restartError}
                                        onPasswordChange={setRestartPassword}
                                        onSubmit={() => void restartServices()}
                                        onCancel={() => setRestartDialogOpen(false)}
                                    />
                                </DialogContent>
                            </Dialog>
                            {restartNotice && (
                                <p role="status" className="text-sm text-muted-foreground">
                                    {restartNotice}
                                </p>
                            )}
                        </div>
                    )}
                </CardContent>
            </Card>
        </div>
    );
}

export default function SettingsPage({
    settings,
    runtimeStatus,
    paths,
    providers,
    credential,
    security,
    version,
    onboarding_step,
    serverMode,
    remoteBrowserUrl,
    serverOriginUrl,
}: SettingsPageProps) {
    return (
        <AdminLayout active="settings">
            <Head title="Settings" />
            <header className="mb-6 flex flex-wrap items-start justify-between gap-3">
                <div>
                    <h1 className="text-2xl font-semibold tracking-tight">Settings</h1>
                    <p className="mt-1 text-sm text-muted-foreground">
                        Version {version} · Settings revision {settings.revision}
                    </p>
                </div>
                {onboarding_step === 'complete' ? (
                    <Button
                        type="button"
                        variant="outline"
                        onClick={() =>
                            router.patch('/admin/onboarding', { expected_step: 'complete', action: 'reopen' })
                        }
                    >
                        Run setup again
                    </Button>
                ) : (
                    <Button asChild variant="outline">
                        <Link href="/admin/onboarding">Continue setup</Link>
                    </Button>
                )}
            </header>

            {serverMode && <ServerMaintenanceNotice />}

            <UpdateControls initial={settings.update} serverMode={serverMode} />

            <Tabs defaultValue="general">
                <TabsList aria-label="Settings sections" className="flex h-auto w-full flex-wrap justify-start">
                    <TabsTrigger value="general">General</TabsTrigger>
                    <TabsTrigger value="ai">AI</TabsTrigger>
                    <TabsTrigger value="browser">Browser &amp; scanner</TabsTrigger>
                    <TabsTrigger value="storage">Storage</TabsTrigger>
                    <TabsTrigger value="backup">Backup</TabsTrigger>
                    <TabsTrigger value="security">Security</TabsTrigger>
                    <TabsTrigger value="network">Network &amp; services</TabsTrigger>
                </TabsList>

                <TabsContent value="general" className="mt-6">
                    <GeneralPanel key={settings.revision} settings={settings} serverMode={serverMode} />
                </TabsContent>
                <TabsContent value="ai" className="mt-6">
                    <AiPanel
                        key={settings.revision}
                        settings={settings}
                        providers={providers}
                        credential={credential}
                        serverMode={serverMode}
                    />
                </TabsContent>
                <TabsContent value="browser" className="mt-6">
                    <BrowserPanel
                        key={settings.revision}
                        settings={settings}
                        serverMode={serverMode}
                        remoteBrowserUrl={remoteBrowserUrl}
                        runtimeStatus={runtimeStatus}
                    />
                </TabsContent>
                <TabsContent value="storage" className="mt-6">
                    <StoragePanel paths={paths} serverMode={serverMode} />
                </TabsContent>
                <TabsContent value="backup" className="mt-6">
                    <BackupPanel passwordEnabled={security.password_enabled} serverMode={serverMode} />
                </TabsContent>
                <TabsContent value="security" className="mt-6">
                    <SecurityPanel passwordEnabled={security.password_enabled} serverMode={serverMode} />
                </TabsContent>
                <TabsContent value="network" className="mt-6">
                    <NetworkPanel
                        key={settings.revision}
                        settings={settings}
                        runtimeStatus={runtimeStatus}
                        serverMode={serverMode}
                        serverOriginUrl={serverOriginUrl}
                    />
                </TabsContent>
            </Tabs>
        </AdminLayout>
    );
}
