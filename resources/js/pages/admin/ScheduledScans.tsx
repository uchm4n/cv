import { Head, Link, router, usePage } from '@inertiajs/react';
import { Plus } from 'lucide-react';
import { useEffect, useState } from 'react';

import { setupIncomplete, type OnboardingStep } from '@/components/admin/onboarding';
import AddSourceDialog from '@/components/admin/scheduled-scans/AddSourceDialog';
import SourceGroup from '@/components/admin/scheduled-scans/SourceGroup';
import { Button } from '@/components/ui/button';
import AdminLayout from '@/layouts/AdminLayout';
import { MAX_SCAN_POLL_SECONDS, scanPollSeconds } from '@/lib/scan-intervals';
import type { ScanSourceCard, SharedData } from '@/types';

interface ScheduledScansProps {
    sources: ScanSourceCard[];
    onboarding_step: OnboardingStep | null;
    ai_configured: boolean;
}

export default function ScheduledScans({ sources, onboarding_step, ai_configured }: ScheduledScansProps) {
    const { auth, local_standalone, serverMode, remoteBrowserUrl } = usePage<SharedData>().props;
    const user = auth.user;
    const [addOpen, setAddOpen] = useState(false);
    const pending = setupIncomplete(onboarding_step);
    const evaluationsBlocked = pending || (local_standalone && !ai_configured);
    const blockedLabel = pending ? 'Continue setup' : 'Configure AI';

    const enabledIntervals = sources
        .filter((source) => source.enabled)
        .map((source) => source.settings.scan_interval_seconds);
    const pollSeconds =
        enabledIntervals.length === 0 ? MAX_SCAN_POLL_SECONDS : scanPollSeconds(Math.min(...enabledIntervals));

    useEffect(() => {
        const poll = router.poll(pollSeconds * 1000, { only: ['sources'] });

        return () => poll.destroy();
    }, [pollSeconds]);

    return (
        <AdminLayout active="scheduled-scans">
            <Head title="Scheduled scans" />

            <header className="mb-6 flex flex-wrap items-start justify-between gap-3">
                <div>
                    <h1 className="text-2xl font-semibold tracking-tight">Scheduled scans</h1>
                    <p className="mt-1 text-sm text-muted-foreground">
                        New postings from your sources, gathered on each source's schedule. Evaluation is always manual.
                    </p>
                </div>
                <Button
                    onClick={() => setAddOpen(true)}
                    disabled={pending}
                    title={pending ? 'Finish setup first' : undefined}
                >
                    <Plus /> Add URL
                </Button>
            </header>

            {evaluationsBlocked && (
                <p role="status" className="mb-6 rounded-md bg-muted px-3 py-2 text-sm">
                    Evaluation and Apply are unavailable until setup is finished.{' '}
                    <Link href="/admin/onboarding" className="font-medium text-primary hover:underline">
                        {blockedLabel}
                    </Link>
                </p>
            )}

            {sources.length === 0 ? (
                <div className="rounded-xl border border-dashed px-4 py-10 text-center">
                    <p className="text-sm text-muted-foreground">
                        No sources yet. Add a feed or listing URL and its new postings will land here.
                    </p>
                    <Button
                        className="mt-4"
                        onClick={() => setAddOpen(true)}
                        disabled={pending}
                        title={pending ? 'Finish setup first' : undefined}
                    >
                        <Plus /> Add URL
                    </Button>
                </div>
            ) : (
                <div className="space-y-4">
                    {sources.map((source) => (
                        <SourceGroup
                            key={source.id}
                            source={source}
                            userId={user?.id ?? 0}
                            serverMode={serverMode}
                            remoteBrowserUrl={remoteBrowserUrl}
                            evaluationsBlocked={evaluationsBlocked}
                            evaluationsBlockedLabel={blockedLabel}
                            onChanged={() => router.reload({ only: ['sources'] })}
                        />
                    ))}
                </div>
            )}

            <AddSourceDialog open={addOpen} onOpenChange={setAddOpen} />
        </AdminLayout>
    );
}
