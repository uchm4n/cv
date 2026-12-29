import { Head, Link, router, usePage } from '@inertiajs/react';
import { ExternalLink, Send } from 'lucide-react';

import AssistantPanel from '@/components/admin/assistant/AssistantPanel';
import AppliedJobsActivity from '@/components/admin/dashboard/AppliedJobsActivity';
import { setupIncomplete, type OnboardingStep } from '@/components/admin/onboarding';
import ScanMap from '@/components/admin/scan-map/ScanMap';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import AdminLayout from '@/layouts/AdminLayout';
import type { AssistantMessageView, CvOption, DashboardStats, ScanMapData, ScanRunCard, SharedData } from '@/types';

interface DashboardProps {
    stats: DashboardStats;
    scan_map: ScanMapData;
    scan_runs: ScanRunCard[];
    assistant_messages: AssistantMessageView[];
    assistant_has_more: boolean;
    cv_options: CvOption[];
    active_base_cv_id: number | null;
    active_cv_label: string;
    active_cv_id: number | null;
    onboarding_step: OnboardingStep | null;
    ai_configured: boolean;
}

export default function Dashboard({
    stats,
    scan_map,
    scan_runs,
    assistant_messages,
    assistant_has_more,
    cv_options,
    active_base_cv_id,
    active_cv_label,
    active_cv_id,
    onboarding_step,
    ai_configured,
}: DashboardProps) {
    const { auth, local_standalone } = usePage<SharedData>().props;
    const user = auth.user;
    const pending = setupIncomplete(onboarding_step);
    const scanBlocked = pending ? 'setup' : local_standalone && !ai_configured ? 'ai' : null;
    const publicLinksBlocked = pending || active_cv_id === null;

    const overviewStats = [
        { label: 'Base CV profiles', value: String(stats.cv_profiles) },
        { label: 'Tracked Sites', value: String(stats.tracked_sites) },
        { label: 'Average Score', value: stats.average_score > 0 ? stats.average_score.toFixed(1) : '—' },
        { label: 'Scans This Week', value: String(stats.scans_this_week) },
    ];

    return (
        <AdminLayout active="dashboard">
            <Head title="Dashboard" />

            <header className="mb-6">
                <h1 className="text-2xl font-semibold tracking-tight">Dashboard</h1>
                <p className="mt-1 text-sm text-muted-foreground">
                    {user ? `Welcome back, ${user.name}.` : 'Welcome back.'}
                </p>
            </header>

            <div className="grid gap-4 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
                <Card>
                    <CardContent className="p-5">
                        <div className="flex items-start justify-between gap-3">
                            <div className="min-w-0">
                                <p className="text-sm text-muted-foreground">Applied Jobs</p>
                                <p className="mt-1 text-3xl font-semibold tracking-tight">{stats.applied_jobs}</p>
                            </div>
                            <div className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                                <Send className="size-5" />
                            </div>
                        </div>
                        <AppliedJobsActivity
                            view={scan_map.view}
                            date={scan_map.date}
                            appliedInRange={stats.applied_in_range}
                        />
                    </CardContent>
                </Card>
                <Card>
                    <CardContent className="p-5">
                        <p className="text-sm text-muted-foreground">Overview</p>
                        <dl className="mt-4 grid grid-cols-2 gap-x-6 gap-y-4 sm:grid-cols-4 lg:grid-cols-2">
                            {overviewStats.map(({ label, value }) => (
                                <div key={label} className="min-w-0">
                                    <dt className="text-xs text-muted-foreground">{label}</dt>
                                    <dd className="mt-0.5 text-2xl font-semibold tracking-tight">{value}</dd>
                                </div>
                            ))}
                        </dl>
                    </CardContent>
                </Card>
            </div>

            {onboarding_step !== null && stats.cv_profiles === 0 && (
                <Card className="mt-6">
                    <CardHeader>
                        <CardTitle>Get started</CardTitle>
                        <CardDescription>
                            {pending
                                ? 'Finish setup to add your first CV profile, or import one now.'
                                : 'Add your first CV profile to start scanning and applying.'}
                        </CardDescription>
                    </CardHeader>
                    <CardContent className="flex flex-wrap gap-2">
                        {pending ? (
                            <Button asChild size="sm">
                                <Link href="/admin/onboarding">Continue setup</Link>
                            </Button>
                        ) : (
                            <Button asChild size="sm">
                                <Link href="/admin/cv/create">Create CV profile</Link>
                            </Button>
                        )}
                        <Button asChild variant="outline" size="sm">
                            <Link href="/admin/cv">Import a CV</Link>
                        </Button>
                    </CardContent>
                </Card>
            )}

            <div className="mt-6 grid grid-cols-1 gap-6 xl:grid-cols-[minmax(0,1fr)_420px]">
                <div className="min-w-0 space-y-6">
                    <ScanMap
                        scanMap={scan_map}
                        scanRuns={scan_runs}
                        cvOptions={cv_options}
                        activeBaseCvId={active_base_cv_id}
                        userId={user?.id ?? 0}
                        scanBlocked={scanBlocked}
                        onScanFinished={() => router.reload({ only: ['scan_map', 'stats', 'scan_runs'] })}
                    />

                    <Card>
                        <CardHeader>
                            <CardTitle>Active CV</CardTitle>
                            <CardDescription>The CV currently shown at your public profile.</CardDescription>
                        </CardHeader>
                        <CardContent>
                            <p className="text-sm font-medium">{active_cv_label}</p>
                            <p className="mt-1 text-sm text-muted-foreground">
                                {stats.work_entries} work entries · {stats.projects} projects
                            </p>
                            <div className="mt-4 flex flex-wrap gap-3">
                                <Link
                                    href={active_cv_id ? `/admin/cv/${active_cv_id}` : '/admin/cv'}
                                    className="text-sm font-medium text-primary hover:underline"
                                >
                                    Edit CV
                                </Link>
                                {publicLinksBlocked ? (
                                    <>
                                        <span
                                            aria-disabled="true"
                                            title="Finish setup or activate a CV first"
                                            className="inline-flex cursor-not-allowed items-center gap-1 whitespace-nowrap text-sm font-medium text-muted-foreground"
                                        >
                                            <span>View public CV</span>
                                            <ExternalLink className="shrink-0" size={12} />
                                        </span>
                                        <span
                                            aria-disabled="true"
                                            title="Finish setup or activate a CV first"
                                            className="cursor-not-allowed text-sm font-medium text-muted-foreground"
                                        >
                                            Download PDF
                                        </span>
                                        {pending ? (
                                            <Link
                                                href="/admin/onboarding"
                                                className="text-sm font-medium text-primary hover:underline"
                                            >
                                                Continue setup
                                            </Link>
                                        ) : (
                                            <Link
                                                href="/admin/cv/create"
                                                className="text-sm font-medium text-primary hover:underline"
                                            >
                                                Create CV profile
                                            </Link>
                                        )}
                                    </>
                                ) : (
                                    <>
                                        <a
                                            href="/"
                                            target="_blank"
                                            className="inline-flex items-center gap-1 whitespace-nowrap text-sm font-medium text-primary hover:underline"
                                        >
                                            <span>View public CV</span>
                                            <ExternalLink className="shrink-0" size={12} />
                                        </a>
                                        <a href="/cv.pdf" className="text-sm font-medium text-primary hover:underline">
                                            Download PDF
                                        </a>
                                    </>
                                )}
                            </div>
                        </CardContent>
                    </Card>
                </div>

                <AssistantPanel
                    messages={assistant_messages}
                    hasMore={assistant_has_more}
                    rangeFrom={scan_map.from}
                    rangeTo={scan_map.to}
                    userId={user?.id ?? 0}
                />
            </div>
        </AdminLayout>
    );
}
