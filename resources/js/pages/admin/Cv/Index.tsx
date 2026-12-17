import { Head, Link, router, usePage } from '@inertiajs/react';
import { Download, ExternalLink, Pencil, Power, Trash2, Upload } from 'lucide-react';
import { useState } from 'react';

import CvImportDialog from '@/components/admin/CvImportDialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import AdminLayout from '@/layouts/AdminLayout';
import type { CvSummary, SharedData } from '@/types';

interface CvIndexProps {
    cvs: CvSummary[];
    onboarding_step: string | null;
    ai_configured: boolean;
}

const updatedFormat = new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    timeZone: 'UTC',
});

function formatUpdated(value: string): string {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : updatedFormat.format(date);
}

function cvStats(cv: CvSummary): string {
    const work = `${cv.work_entries} work ${cv.work_entries === 1 ? 'entry' : 'entries'}`;
    const skills = `${cv.skills} ${cv.skills === 1 ? 'skill' : 'skills'}`;
    const projects = `${cv.projects} ${cv.projects === 1 ? 'project' : 'projects'}`;
    return `${work} · ${skills} · ${projects}`;
}

export default function CvIndex({ cvs, onboarding_step, ai_configured }: CvIndexProps) {
    const { local_standalone } = usePage<SharedData>().props;
    const [importKind, setImportKind] = useState<'json' | 'pdf' | null>(null);
    const pdfBlocked = local_standalone && !ai_configured;
    const setupPending = onboarding_step !== null && onboarding_step !== 'complete';
    const activeCv = cvs.find((cv) => cv.active);

    return (
        <AdminLayout active="cv">
            <Head title="CV Editor" />

            <header className="mb-6 flex flex-wrap items-start justify-between gap-3">
                <div>
                    <h1 className="text-2xl font-semibold tracking-tight">CV Editor</h1>
                    <p className="mt-1 text-sm text-muted-foreground">
                        The active CV is shown on your public profile. Tailored CVs stay disabled until you activate
                        them.
                    </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                    <Button type="button" variant="outline" size="sm" onClick={() => setImportKind('json')}>
                        <Upload />
                        Import JSON
                    </Button>
                    <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        disabled={pdfBlocked}
                        title={pdfBlocked ? 'Configure an AI provider first' : undefined}
                        onClick={() => setImportKind('pdf')}
                    >
                        <Upload />
                        Import PDF
                    </Button>
                    {pdfBlocked && (
                        <Link href="/admin/onboarding" className="text-sm font-medium text-primary hover:underline">
                            Configure AI
                        </Link>
                    )}
                    {setupPending && !pdfBlocked && (
                        <Link href="/admin/onboarding" className="text-sm font-medium text-primary hover:underline">
                            Continue setup
                        </Link>
                    )}
                    <Button asChild size="sm">
                        <Link href="/admin/cv/create">New CV profile</Link>
                    </Button>
                </div>
            </header>

            {importKind && <CvImportDialog kind={importKind} onClose={() => setImportKind(null)} fromWizard={false} />}

            {cvs.length === 0 && (
                <div className="mb-6 rounded-lg border border-dashed p-6 text-center">
                    <p className="font-medium">No CV profiles yet.</p>
                    <p className="mt-1 text-sm text-muted-foreground">
                        Create your first profile to get started, or import one from a JSON or PDF file above.
                    </p>
                    <Button asChild className="mt-4" size="sm">
                        <Link href="/admin/cv/create">Create CV profile</Link>
                    </Button>
                </div>
            )}

            {activeCv && (
                <Card className="mb-6">
                    <CardHeader>
                        <CardTitle>Active CV</CardTitle>
                        <CardDescription>The CV currently shown at your public profile.</CardDescription>
                    </CardHeader>
                    <CardContent>
                        <p className="text-sm font-medium">{activeCv.label}</p>
                        <p className="mt-1 text-sm text-muted-foreground">
                            {activeCv.full_name} · {activeCv.role}
                        </p>
                        <p className="mt-1 text-sm text-muted-foreground">
                            Updated {formatUpdated(activeCv.updated_at)} · {cvStats(activeCv)}
                            {activeCv.pipeline_id !== null && (
                                <>
                                    {' · '}
                                    <Link
                                        href={`/admin?pipeline=${activeCv.pipeline_id}`}
                                        className="font-medium text-primary hover:underline"
                                    >
                                        View source job
                                    </Link>
                                </>
                            )}
                        </p>
                        <div className="mt-4 flex flex-wrap gap-3">
                            {setupPending ? (
                                <>
                                    <span
                                        aria-disabled="true"
                                        title="Finish setup first"
                                        className="inline-flex cursor-not-allowed items-center gap-1 whitespace-nowrap text-sm font-medium text-muted-foreground"
                                    >
                                        <span>View public CV</span>
                                        <ExternalLink className="shrink-0" size={12} />
                                    </span>
                                    <span
                                        aria-disabled="true"
                                        title="Finish setup first"
                                        className="cursor-not-allowed text-sm font-medium text-muted-foreground"
                                    >
                                        Download PDF
                                    </span>
                                    <span
                                        aria-disabled="true"
                                        title="Finish setup first"
                                        className="cursor-not-allowed text-sm font-medium text-muted-foreground"
                                    >
                                        Preview
                                    </span>
                                </>
                            ) : (
                                <>
                                    <a
                                        href="/"
                                        target="_blank"
                                        rel="noreferrer"
                                        className="inline-flex items-center gap-1 whitespace-nowrap text-sm font-medium text-primary hover:underline"
                                    >
                                        <span>View public CV</span>
                                        <ExternalLink className="shrink-0" size={12} />
                                    </a>
                                    <a href="/cv.pdf" className="text-sm font-medium text-primary hover:underline">
                                        Download PDF
                                    </a>
                                    <a
                                        href={`/admin/cv/${activeCv.id}/preview`}
                                        target="_blank"
                                        rel="noreferrer"
                                        className="inline-flex items-center gap-1 whitespace-nowrap text-sm font-medium text-primary hover:underline"
                                    >
                                        <span>Preview</span>
                                        <ExternalLink className="shrink-0" size={12} />
                                    </a>
                                </>
                            )}
                            <Link
                                href={`/admin/cv/${activeCv.id}`}
                                className="text-sm font-medium text-primary hover:underline"
                            >
                                Edit
                            </Link>
                        </div>
                    </CardContent>
                </Card>
            )}

            <div className="grid gap-4 sm:grid-cols-2">
                {cvs.map((cv) => (
                    <Card key={cv.id}>
                        <CardHeader>
                            <CardTitle className="flex flex-wrap items-center gap-2">
                                {cv.label}
                                <span className="text-sm font-normal text-muted-foreground">#{cv.id}</span>
                                {cv.active ? <Badge>Active</Badge> : <Badge variant="outline">Disabled</Badge>}
                            </CardTitle>
                            <p className="text-sm text-muted-foreground">
                                {cv.full_name} · {cv.role}
                            </p>
                            <p className="text-xs text-muted-foreground">
                                Updated {formatUpdated(cv.updated_at)} · {cvStats(cv)}
                                {cv.pipeline_id !== null && (
                                    <>
                                        {' · '}
                                        <Link
                                            href={`/admin?pipeline=${cv.pipeline_id}`}
                                            className="font-medium text-primary hover:underline"
                                        >
                                            View source job
                                        </Link>
                                    </>
                                )}
                            </p>
                        </CardHeader>
                        <CardContent className="flex flex-wrap justify-end gap-2">
                            {!cv.active && (
                                <Button
                                    variant="outline"
                                    size="sm"
                                    onClick={() =>
                                        router.post(`/admin/cv/${cv.id}/activate`, {}, { preserveScroll: true })
                                    }
                                >
                                    <Power />
                                    Activate
                                </Button>
                            )}
                            {setupPending ? (
                                <Button variant="outline" size="sm" disabled title="Finish setup first">
                                    <ExternalLink />
                                    Preview
                                </Button>
                            ) : (
                                <Button asChild variant="outline" size="sm">
                                    <a href={`/admin/cv/${cv.id}/preview`} target="_blank" rel="noreferrer">
                                        <ExternalLink />
                                        Preview
                                    </a>
                                </Button>
                            )}
                            <Button asChild variant="outline" size="sm">
                                <a href={`/admin/cv/${cv.id}/export`}>
                                    <Download />
                                    Export
                                </a>
                            </Button>
                            <Button asChild variant="outline" size="sm">
                                <Link href={`/admin/cv/${cv.id}`}>
                                    <Pencil />
                                    Edit
                                </Link>
                            </Button>
                            {!cv.active && (
                                <Button
                                    variant="outline"
                                    size="sm"
                                    className="text-destructive hover:text-destructive"
                                    onClick={() => {
                                        if (window.confirm(`Delete "${cv.label}"? This can't be undone.`)) {
                                            router.delete(`/admin/cv/${cv.id}`, { preserveScroll: true });
                                        }
                                    }}
                                >
                                    <Trash2 />
                                    Delete
                                </Button>
                            )}
                        </CardContent>
                    </Card>
                ))}
            </div>
        </AdminLayout>
    );
}
