import { Head, Link, router, usePage } from '@inertiajs/react';
import { Activity, CalendarRange, ExternalLink, FileText, Gauge, Send } from 'lucide-react';

import AssistantPanel from '@/components/admin/assistant/AssistantPanel';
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

    const kpis = [
        { label: 'Base CV profiles', value: String(stats.cv_profiles), icon: FileText },
        { label: 'Tracked Sites', value: String(stats.tracked_sites), icon: Activity },
        { label: 'Applied Jobs', value: String(stats.applied_jobs), icon: Send },
        {
            label: 'Average Score',
            value: stats.average_score > 0 ? stats.average_score.toFixed(1) : '—',
            icon: Gauge,
        },
        { label: 'Scans This Week', value: String(stats.scans_this_week), icon: CalendarRange },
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

            <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-5">
                {kpis.map(({ label, value, icon: Icon }) => (
                    <Card key={label}>
                        <CardContent className="flex items-start justify-between p-5">
                            <div>
                                <p className="text-sm text-muted-foreground">{label}</p>
                                <p className="mt-1 text-3xl font-semibold tracking-tight">{value}</p>
                            </div>
                            <div className="flex size-10 items-center justify-center rounded-lg bg-primary/10 text-primary">
                                <Icon className="size-5" />
                            </div>
                        </CardContent>
                    </Card>
                ))}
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
