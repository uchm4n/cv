import { Head, Link, router, useForm } from '@inertiajs/react';
import { useState } from 'react';

import AiPanel from '@/components/admin/settings/AiPanel';
import BackupPanel from '@/components/admin/settings/BackupPanel';
import BrowserPanel from '@/components/admin/settings/BrowserPanel';
import SecurityPanel from '@/components/admin/settings/SecurityPanel';
import StoragePanel from '@/components/admin/settings/StoragePanel';
import type {
    CredentialView,
    PathView,
    ProviderView,
    RuntimeStatusView,
    SettingsView,
    UpdateView,
} from '@/components/admin/settings/preferences';
import { serviceAction } from '@/components/admin/settings/preferences';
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

export function GeneralPanel({ settings }: { settings: SettingsView }) {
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
                    <form
                        onSubmit={(event) => {
                            event.preventDefault();
                            form.patch('/admin/settings/general');
                        }}
                        className="space-y-4"
                    >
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

                        <Button type="submit" disabled={form.processing}>
                            {form.processing ? 'Saving…' : 'Save general settings'}
                        </Button>
                    </form>
                </CardContent>
            </Card>

            <Card>
                <CardHeader>
                    <CardTitle>Reset preferences</CardTitle>
                    <CardDescription>
                        Restores preference defaults. Your password, data, AI key reference, and installation identity
                        are preserved.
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
                                    General, browser, and network preferences return to their defaults. Security, data,
                                    and credentials are not touched.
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
        </div>
    );
}

function NetworkPanel({ settings, runtimeStatus }: { settings: SettingsView; runtimeStatus: RuntimeStatusView }) {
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
                        Managed loopback ports (49152–65535). Preferred ports are what you choose; effective ports are
                        what this generation actually bound.
                    </CardDescription>
                </CardHeader>
                <CardContent>
                    <form
                        onSubmit={(event) => {
                            event.preventDefault();
                            form.patch('/admin/settings/network');
                        }}
                        className="space-y-4"
                    >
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
                    <p>
                        Generation: <span className="font-mono text-xs">{runtimeStatus.generation || '—'}</span>
                    </p>
                    <p>Settings revision: {runtimeStatus.revision}</p>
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
                </CardContent>
            </Card>
        </div>
    );
}

function AboutPanel({ update }: { update: UpdateView }) {
    const [checking, setChecking] = useState(false);
    const notice = update.update;
    const statusText =
        update.status === 'disabled'
            ? 'Update checks are off.'
            : update.status === 'unavailable'
              ? 'Update checks are unavailable in this build.'
              : update.status === 'update_available' && notice
                ? `Version ${notice.version} is available.`
                : update.status === 'up_to_date'
                  ? "You're up to date."
                  : 'Updates have not been checked yet.';
    const lastChecked = update.last_checked_at ? new Date(update.last_checked_at * 1000).toLocaleDateString() : null;

    const checkNow = () => {
        setChecking(true);
        serviceAction('check-updates')
            .then(() => router.reload())
            .catch(() => undefined)
            .finally(() => setChecking(false));
    };
    const dismiss = () => {
        if (!notice) {
            return;
        }
        serviceAction('dismiss-update', { update_version: notice.version })
            .then(() => router.reload())
            .catch(() => undefined);
    };

    return (
        <Card className="mb-6">
            <CardHeader>
                <CardTitle>About &amp; updates</CardTitle>
                <CardDescription>
                    Installed version {update.installed_version}. {statusText}
                    {lastChecked && update.status !== 'update_available' ? ` Last checked ${lastChecked}.` : ''}
                </CardDescription>
            </CardHeader>
            <CardContent className="space-y-3">
                <div className="flex flex-wrap gap-2">
                    <Button
                        type="button"
                        variant="outline"
                        onClick={checkNow}
                        disabled={checking || !update.enabled || !update.configured}
                    >
                        {checking ? 'Checking…' : 'Check now'}
                    </Button>
                    {notice && (
                        <>
                            <Button asChild variant="outline">
                                <a href={notice.notes_url} target="_blank" rel="noreferrer">
                                    Release notes for {notice.version}
                                </a>
                            </Button>
                            <Button asChild>
                                <a href={notice.download_url} target="_blank" rel="noreferrer">
                                    Download for this device
                                </a>
                            </Button>
                            <Button type="button" variant="ghost" onClick={dismiss}>
                                Dismiss
                            </Button>
                        </>
                    )}
                </div>
                <p className="text-xs text-muted-foreground">
                    CV never downloads or installs updates itself. Downloading and replacing the app is manual; the next
                    launch takes the usual pre-upgrade backup before applying any database migration.
                </p>
            </CardContent>
        </Card>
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

            <AboutPanel update={settings.update} />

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
                    <GeneralPanel key={settings.revision} settings={settings} />
                </TabsContent>
                <TabsContent value="ai" className="mt-6">
                    <AiPanel
                        key={settings.revision}
                        settings={settings}
                        providers={providers}
                        credential={credential}
                    />
                </TabsContent>
                <TabsContent value="browser" className="mt-6">
                    <BrowserPanel key={settings.revision} settings={settings} />
                </TabsContent>
                <TabsContent value="storage" className="mt-6">
                    <StoragePanel paths={paths} />
                </TabsContent>
                <TabsContent value="backup" className="mt-6">
                    <BackupPanel passwordEnabled={security.password_enabled} />
                </TabsContent>
                <TabsContent value="security" className="mt-6">
                    <SecurityPanel passwordEnabled={security.password_enabled} />
                </TabsContent>
                <TabsContent value="network" className="mt-6">
                    <NetworkPanel key={settings.revision} settings={settings} runtimeStatus={runtimeStatus} />
                </TabsContent>
            </Tabs>
        </AdminLayout>
    );
}
