import { Head, Link, useForm } from '@inertiajs/react';
import { FileJson, FileText, Play, RotateCcw, SkipForward } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

import CvImportDialog from '@/components/admin/CvImportDialog';
import type { OnboardingStep } from '@/components/admin/onboarding';
import { ONBOARDING_STEPS, previousStep, setupIncomplete } from '@/components/admin/onboarding';
import AiPanel from '@/components/admin/settings/AiPanel';
import BackupPanel from '@/components/admin/settings/BackupPanel';
import BrowserPanel from '@/components/admin/settings/BrowserPanel';
import type {
    BrowserCheckView,
    CredentialView,
    ProviderView,
    RuntimeStatusView,
    SettingsView,
} from '@/components/admin/settings/preferences';
import SecurityPanel from '@/components/admin/settings/SecurityPanel';
import ServerMaintenanceNotice from '@/components/admin/settings/ServerMaintenanceNotice';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import AdminLayout from '@/layouts/AdminLayout';
import { GeneralPanel } from '@/pages/admin/Settings';

interface OnboardingProps {
    step: OnboardingStep;
    wizard_attempt: string | null;
    aiConfigured: boolean;
    browserDetected: boolean;
    serverMode: boolean;
    remoteBrowserUrl: string | null;
    serverOriginUrl: string | null;
    panels: {
        settings: SettingsView;
        providers: ProviderView[];
        credential: CredentialView;
        security: { password_enabled: boolean };
        runtimeStatus: RuntimeStatusView;
    };
}

export function BrowserStepIntro({
    browserDetected,
    serverMode,
    remoteBrowserUrl,
    browserDisplay = null,
    browserState = null,
    browserHealth = null,
}: {
    browserDetected: boolean;
    serverMode: boolean;
    remoteBrowserUrl: string | null;
    browserDisplay?: string | null;
    browserState?: string | null;
    browserHealth?: BrowserCheckView | null;
}) {
    if (serverMode) {
        const live = browserHealth ?? null;
        const effectiveDisplay = live ? live.display : browserDisplay;
        const effectiveState = live ? live.state : browserState;
        const displayMissing = !effectiveDisplay;
        const chromeMissing = effectiveState === 'missing' || (!effectiveState && !browserDetected);
        const running = live ? live.state === 'ready' && live.running : null;
        const readyCopy = live
            ? running
                ? 'Chrome is running on the server display for scanning and Apply.'
                : live.state === 'unavailable'
                  ? 'Chrome is configured for the server display, but it is not running or could not be verified. Check the display sign-in, then use Test browser.'
                  : 'Chrome is configured for the server display but is not running yet. Use Test browser to start it.'
            : 'Chrome is configured for the server display for scanning and Apply.';
        return (
            <div role="status" className="space-y-2 text-sm text-muted-foreground">
                <p>
                    {chromeMissing && displayMissing
                        ? 'No Chrome or Chromium was detected, and no server display is configured. HTTP scanning and the editor still work; browser-only scans and Apply need both later.'
                        : chromeMissing
                          ? 'No Chrome or Chromium was detected on the server. HTTP scanning and the editor still work; browser-only scans and Apply need Chrome later.'
                          : displayMissing
                            ? 'Chrome is installed on the server, but no server display is configured. Start the display service before browser scans and Apply; HTTP scanning and the editor still work.'
                            : readyCopy}
                </p>
                {remoteBrowserUrl ? (
                    <p>
                        Sign in to sites in the remote browser, then return here to run browser scans.{' '}
                        <a
                            href={remoteBrowserUrl}
                            target="_blank"
                            rel="noopener noreferrer"
                            className="font-medium underline underline-offset-4"
                        >
                            Open remote browser ↗
                        </a>
                    </p>
                ) : effectiveDisplay ? (
                    <p>
                        Only the server display is configured; no remote browser URL was provided at server launch. Sign
                        in to sites on the server display, then return here to run browser scans.
                    </p>
                ) : (
                    <p>
                        No remote browser URL was provided at server launch. Configure the server display and a remote
                        browser URL before relying on browser scans.
                    </p>
                )}
            </div>
        );
    }

    return (
        <p role="status" className="text-sm text-muted-foreground">
            {browserDetected
                ? 'A Chrome or Chromium browser was detected for scanning and Apply.'
                : 'No Chrome or Chromium browser was detected. HTTP scanning and the editor still work; browser-only scans and Apply need one later.'}
        </p>
    );
}

const STEP_LABELS: Record<OnboardingStep, string> = {
    welcome: 'Welcome',
    profile: 'Your profile',
    ai: 'AI provider',
    browser: 'Browser',
    preferences: 'Preferences',
    complete: 'Complete',
};

function Wizard({
    step,
    aiConfigured,
    browserDetected,
    serverMode,
    remoteBrowserUrl,
    panels,
}: Omit<OnboardingProps, 'wizard_attempt' | 'serverOriginUrl'>) {
    const headingRef = useRef<HTMLHeadingElement>(null);
    const [importKind, setImportKind] = useState<'json' | 'pdf' | null>(null);
    const form = useForm({ expected_step: step, action: 'next' });

    useEffect(() => {
        headingRef.current?.focus();
    }, []);

    const index = ONBOARDING_STEPS.indexOf(step);
    const progress = setupIncomplete(step)
        ? `Step ${index + 1} of ${ONBOARDING_STEPS.length - 1}: ${STEP_LABELS[step]}`
        : 'Setup complete';
    const previous = previousStep(step);
    const actionError = form.errors.action ?? form.errors.expected_step;
    const actionDescribedBy = actionError ? 'onboarding-action-error' : undefined;

    function transition(action: 'next' | 'skip' | 'finish' | 'back' | 'reopen') {
        form.transform((data) => ({ ...data, action }));
        form.patch('/admin/onboarding', { preserveScroll: true });
    }

    const nav = (finishLabel?: string) => (
        <div className="mt-6 flex flex-wrap items-center gap-2">
            {previous !== step && (
                <Button
                    type="button"
                    variant="outline"
                    disabled={form.processing}
                    aria-describedby={actionDescribedBy}
                    onClick={() => transition('back')}
                >
                    Back
                </Button>
            )}
            {step !== 'preferences' && step !== 'complete' && step !== 'profile' && (
                <Button
                    type="button"
                    variant="ghost"
                    disabled={form.processing}
                    aria-describedby={actionDescribedBy}
                    onClick={() => transition('skip')}
                >
                    <SkipForward />
                    Skip for now
                </Button>
            )}
            <span className="ml-auto flex gap-2">
                {step === 'preferences' && (
                    <Button
                        type="button"
                        variant="ghost"
                        disabled={form.processing}
                        aria-describedby={actionDescribedBy}
                        onClick={() => transition('skip')}
                    >
                        <SkipForward />
                        Skip for now
                    </Button>
                )}
                {step === 'complete' ? (
                    <>
                        <Button
                            type="button"
                            variant="outline"
                            disabled={form.processing}
                            aria-describedby={actionDescribedBy}
                            onClick={() => transition('reopen')}
                        >
                            <RotateCcw />
                            Run setup again
                        </Button>
                        <Button asChild>
                            <Link href="/admin">Go to dashboard</Link>
                        </Button>
                    </>
                ) : (
                    <Button
                        type="button"
                        disabled={form.processing}
                        aria-describedby={actionDescribedBy}
                        onClick={() => transition(step === 'preferences' ? 'finish' : 'next')}
                    >
                        <Play />
                        {form.processing ? 'Saving…' : (finishLabel ?? 'Continue')}
                    </Button>
                )}
            </span>
        </div>
    );

    return (
        <>
            <h1 ref={headingRef} tabIndex={-1} className="text-2xl font-semibold tracking-tight outline-none">
                {STEP_LABELS[step]}
            </h1>
            <p role="status" aria-live="polite" className="mt-1 text-sm text-muted-foreground">
                {progress}
            </p>
            {actionError && (
                <p id="onboarding-action-error" role="alert" className="mt-3 text-sm text-destructive">
                    {actionError}
                </p>
            )}

            <div className="mt-6">
                {step === 'welcome' && (
                    <Card>
                        <CardHeader>
                            <CardTitle>Set up your workspace</CardTitle>
                            <CardDescription>
                                {serverMode
                                    ? 'A short walkthrough: add your profile, optionally connect an AI provider and the server browser, then choose your preferences. Everything except a profile is optional — you can skip any step and finish later.'
                                    : 'A short walkthrough: add your profile, optionally connect an AI provider and a browser, then choose how the app starts. Everything except a profile is optional — you can skip any step and finish later.'}
                            </CardDescription>
                        </CardHeader>
                        <CardContent>
                            <p className="text-sm text-muted-foreground">
                                Nothing is sent anywhere during setup. Imported files are only reviewed after you check
                                them, and a PDF is read locally first.
                            </p>
                            {nav()}
                        </CardContent>
                    </Card>
                )}

                {step === 'welcome' && serverMode && (
                    <div className="mt-6">
                        <p className="mb-3 text-sm text-muted-foreground">
                            Restoring an existing workspace ZIP is available before any profile or AI key exists. After
                            the restore you will sign in again with the same password; your AI key is cleared and
                            scheduled sources stay off.
                        </p>
                        <BackupPanel passwordEnabled={panels.security.password_enabled} serverMode />
                    </div>
                )}

                {step === 'profile' && (
                    <Card>
                        <CardHeader>
                            <CardTitle>How would you like to start?</CardTitle>
                            <CardDescription>
                                Create your first CV profile. Imports are reviewed in the editor before anything is
                                saved.
                            </CardDescription>
                        </CardHeader>
                        <CardContent className="space-y-4">
                            {!aiConfigured && (
                                <p role="status" className="rounded-md bg-muted px-3 py-2 text-sm">
                                    Importing a PDF needs an AI provider to turn the extracted text into a draft.
                                    Configure one first, then come back to this step — the other options work offline
                                    right away.
                                </p>
                            )}
                            <div className="grid gap-3 sm:grid-cols-2">
                                <Button
                                    type="button"
                                    variant="outline"
                                    className="h-auto justify-start px-4 py-3 text-left"
                                    aria-describedby={actionDescribedBy}
                                    onClick={() => (aiConfigured ? setImportKind('pdf') : transition('next'))}
                                >
                                    <FileText />
                                    <span>
                                        <span className="block font-medium">Import PDF</span>
                                        <span className="block text-xs font-normal text-muted-foreground">
                                            {aiConfigured
                                                ? 'Read locally, then sent only after you consent.'
                                                : 'Configure AI first.'}
                                        </span>
                                    </span>
                                </Button>
                                <Button
                                    type="button"
                                    variant="outline"
                                    className="h-auto justify-start px-4 py-3 text-left"
                                    onClick={() => setImportKind('json')}
                                >
                                    <FileJson />
                                    <span>
                                        <span className="block font-medium">Import JSON</span>
                                        <span className="block text-xs font-normal text-muted-foreground">
                                            Works offline; reviewed before saving.
                                        </span>
                                    </span>
                                </Button>
                                <Button asChild variant="outline" className="h-auto justify-start px-4 py-3 text-left">
                                    <Link href="/admin/cv/create">
                                        <FileText />
                                        <span>
                                            <span className="block font-medium">Start from scratch</span>
                                            <span className="block text-xs font-normal text-muted-foreground">
                                                Open the editor with a blank profile.
                                            </span>
                                        </span>
                                    </Link>
                                </Button>
                                <Button
                                    type="button"
                                    variant="outline"
                                    className="h-auto justify-start px-4 py-3 text-left"
                                    aria-describedby={actionDescribedBy}
                                    onClick={() => transition('skip')}
                                >
                                    <SkipForward />
                                    <span>
                                        <span className="block font-medium">Skip for now</span>
                                        <span className="block text-xs font-normal text-muted-foreground">
                                            Add a profile later from the CV editor.
                                        </span>
                                    </span>
                                </Button>
                            </div>
                            {nav()}
                        </CardContent>
                    </Card>
                )}

                {step === 'ai' && (
                    <div className="space-y-4">
                        <p className="text-sm text-muted-foreground">
                            Optional unless you import a PDF or want scans evaluated. You can test the connection here,
                            then continue — or skip and configure it later in Settings.
                        </p>
                        <AiPanel
                            key={panels.settings.revision}
                            settings={panels.settings}
                            providers={panels.providers}
                            credential={panels.credential}
                            serverMode={serverMode}
                        />
                        {nav()}
                    </div>
                )}

                {step === 'browser' && (
                    <div className="space-y-4">
                        <BrowserStepIntro
                            browserDetected={browserDetected}
                            serverMode={serverMode}
                            remoteBrowserUrl={remoteBrowserUrl}
                            browserDisplay={panels.settings.browser.display ?? null}
                            browserState={panels.settings.browser.state ?? null}
                            browserHealth={panels.runtimeStatus.browser}
                        />
                        <BrowserPanel
                            key={panels.settings.revision}
                            settings={panels.settings}
                            serverMode={serverMode}
                            remoteBrowserUrl={remoteBrowserUrl}
                            runtimeStatus={panels.runtimeStatus}
                        />
                        {nav()}
                    </div>
                )}

                {step === 'preferences' && (
                    <div className="space-y-6">
                        <p className="text-sm text-muted-foreground">
                            {serverMode
                                ? 'Applicant contact used when applying, scheduled scans, update checks, and your password. Contact details are saved with the general settings below; you can return here afterwards with “Continue setup”.'
                                : 'Applicant contact used when applying, plus startup, notification, and password choices. Contact details are saved with the general settings below; you can return here afterwards with “Continue setup”.'}
                        </p>
                        <GeneralPanel
                            key={panels.settings.revision}
                            settings={panels.settings}
                            serverMode={serverMode}
                        />
                        <SecurityPanel passwordEnabled={panels.security.password_enabled} serverMode={serverMode} />
                        {nav('Finish setup')}
                    </div>
                )}

                {step === 'complete' && (
                    <Card>
                        <CardHeader>
                            <CardTitle>Setup is complete</CardTitle>
                            <CardDescription>
                                You can re-run the walkthrough any time, or head to the dashboard.
                            </CardDescription>
                        </CardHeader>
                        <CardContent>{nav()}</CardContent>
                    </Card>
                )}
            </div>

            {importKind && <CvImportDialog kind={importKind} fromWizard onClose={() => setImportKind(null)} />}
        </>
    );
}

export default function Onboarding({
    step,
    aiConfigured,
    browserDetected,
    serverMode,
    remoteBrowserUrl,
    panels,
}: OnboardingProps) {
    return (
        <AdminLayout active="onboarding">
            <Head title="Setup" />
            <div className="mx-auto w-full max-w-3xl">
                {serverMode && <ServerMaintenanceNotice />}
                <Wizard
                    key={`${step}-${panels.settings.revision}-${String(aiConfigured)}`}
                    step={step}
                    aiConfigured={aiConfigured}
                    browserDetected={browserDetected}
                    serverMode={serverMode}
                    remoteBrowserUrl={remoteBrowserUrl}
                    panels={panels}
                />
            </div>
        </AdminLayout>
    );
}
