import { Head, Link, router, usePage } from '@inertiajs/react';
import { Download, Pencil, Power, Trash2, Upload } from 'lucide-react';
import { useState } from 'react';

import CvImportDialog from '@/components/admin/CvImportDialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import AdminLayout from '@/layouts/AdminLayout';
import type { CvSummary, SharedData } from '@/types';

interface CvIndexProps {
    cvs: CvSummary[];
    onboarding_step: string | null;
    ai_configured: boolean;
}

export default function CvIndex({ cvs, onboarding_step, ai_configured }: CvIndexProps) {
    const { local_standalone } = usePage<SharedData>().props;
    const [importKind, setImportKind] = useState<'json' | 'pdf' | null>(null);
    const pdfBlocked = local_standalone && !ai_configured;
    const setupPending = onboarding_step !== null && onboarding_step !== 'complete';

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
                        </CardHeader>
                        <CardContent className="flex justify-end gap-2">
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
