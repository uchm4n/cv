import { Link, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent, ReactNode } from 'react';
import { useEffect } from 'react';

import { Button } from '@/components/ui/button';
import type { ArchiveImpact, Pagination, SettingsArchiveRow } from '@/types';

import { withServerImpact, withServerRevision } from './formSync';

function messageFor(errors: unknown, field: string): string | null {
    if (typeof errors !== 'object' || errors === null) {
        return null;
    }
    const value = (errors as Record<string, unknown>)[field];
    if (typeof value === 'string' && value) {
        return value;
    }
    if (Array.isArray(value) && value.length > 0) {
        return value.map(String).join(' ');
    }
    return null;
}

function FieldError({ message, id }: { message: string | null; id: string }) {
    if (!message) {
        return null;
    }
    return (
        <p id={id} role="alert" className="text-sm leading-5 text-destructive">
            {message}
        </p>
    );
}

export function ImpactCounts({ impact }: { impact: ArchiveImpact }) {
    const entries: [number, string, string][] = [
        [impact.aliases, 'alias', 'aliases'],
        [impact.links, 'link', 'links'],
        [impact.relations, 'relation', 'relations'],
        [impact.resources, 'resource', 'resources'],
        [impact.outlines, 'outline', 'outlines'],
        [impact.lessons, 'lesson', 'lessons'],
    ];
    return (
        <ul aria-label="Affected records" className="grid gap-1 text-sm leading-5 text-muted-foreground sm:grid-cols-2">
            {entries.map(([count, singular, plural]) => (
                <li key={plural}>
                    {count} {count === 1 ? singular : plural}
                </li>
            ))}
        </ul>
    );
}

export function ArchiveButton({
    kind,
    id,
    revision,
    label = 'Archive',
}: {
    kind: 'subject' | 'chapter';
    id: number;
    revision: number;
    label?: string;
}) {
    const form = useForm({ revision });
    useEffect(() => {
        const next = withServerRevision(form.data, revision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision]);

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.post(`/admin/knowledge-vault/archives/${kind}/${id}`, { preserveScroll: true });
    }

    const error = messageFor(form.errors, 'chapters') ?? messageFor(form.errors, 'revision');

    return (
        <form onSubmit={submit} className="mt-2 space-y-1">
            <Button type="submit" variant="outline" size="sm" disabled={form.processing}>
                {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                {form.processing ? 'Archiving…' : label}
            </Button>
            <FieldError message={error} id={`archive-${kind}-${id}-error`} />
        </form>
    );
}

function RestoreForm({ kind, id, revision }: { kind: 'subject' | 'chapter'; id: number; revision: number }) {
    const form = useForm({ revision });
    useEffect(() => {
        const next = withServerRevision(form.data, revision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision]);

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.patch(`/admin/knowledge-vault/archives/${kind}/${id}`, { preserveScroll: true });
    }

    const revisionError = messageFor(form.errors, 'revision');

    return (
        <form onSubmit={submit} className="space-y-2">
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <Button
                type="submit"
                variant="outline"
                size="sm"
                disabled={form.processing}
                aria-describedby={revisionError ? `restore-${kind}-${id}-error` : undefined}
            >
                {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                {form.processing ? 'Restoring…' : 'Restore'}
            </Button>
            <FieldError message={revisionError} id={`restore-${kind}-${id}-error`} />
        </form>
    );
}

function PurgeForm({
    kind,
    id,
    name,
    revision,
    impact,
}: {
    kind: 'subject' | 'chapter';
    id: number;
    name: string;
    revision: number;
    impact: ArchiveImpact;
}) {
    const form = useForm({
        revision,
        confirmed: false,
        impact: {
            aliases: impact.aliases,
            links: impact.links,
            relations: impact.relations,
            resources: impact.resources,
            outlines: impact.outlines,
            lessons: impact.lessons,
        },
    });
    useEffect(() => {
        const revisioned = withServerRevision(form.data, revision);
        const next = withServerImpact(revisioned, impact);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision, impact]);

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.delete(`/admin/knowledge-vault/archives/${kind}/${id}`, { preserveScroll: true });
    }

    const confirmedError = messageFor(form.errors, 'confirmed');
    const impactError = messageFor(form.errors, 'impact');
    const revisionError = messageFor(form.errors, 'revision');

    return (
        <form onSubmit={submit} className="space-y-2 rounded-md border border-border/70 p-3">
            <p className="text-sm leading-5 text-muted-foreground">
                Permanently delete {name} and its owned records. Job history, scores, shared extractions and related
                subjects are kept.
            </p>
            <ImpactCounts impact={impact} />
            <label className="flex items-start gap-2 text-sm leading-5">
                <input
                    type="checkbox"
                    checked={form.data.confirmed}
                    onChange={(event) => form.setData('confirmed', event.target.checked)}
                    disabled={form.processing}
                    required
                    className="mt-0.5 size-4 accent-vault-rule"
                />
                <span>I confirm I want to permanently delete this {kind === 'subject' ? 'subject' : 'lesson'}.</span>
            </label>
            <FieldError message={confirmedError} id={`purge-${kind}-${id}-confirmed-error`} />
            <FieldError message={impactError} id={`purge-${kind}-${id}-impact-error`} />
            <FieldError message={revisionError} id={`purge-${kind}-${id}-revision-error`} />
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <Button type="submit" variant="outline" size="sm" disabled={form.processing}>
                {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                {form.processing ? 'Deleting…' : 'Permanently delete'}
            </Button>
        </form>
    );
}

export interface ArchiveControlsProps {
    kind: 'subject' | 'chapter';
    id: number;
    name: string;
    revision: number;
    impact: ArchiveImpact;
    archived?: boolean;
    parentArchived?: boolean;
}

export function ArchiveControls({
    kind,
    id,
    name,
    revision,
    impact,
    archived = true,
    parentArchived = false,
}: ArchiveControlsProps) {
    if (parentArchived) {
        return (
            <p className="mt-3 text-sm leading-5 text-muted-foreground">
                Restore the parent subject first before restoring or permanently deleting this lesson.
            </p>
        );
    }
    if (!archived) {
        return <ArchiveButton kind={kind} id={id} revision={revision} />;
    }
    return (
        <div className="mt-3 space-y-3">
            <RestoreForm key={`restore-${kind}-${id}`} kind={kind} id={id} revision={revision} />
            <PurgeForm
                key={`purge-${kind}-${id}`}
                kind={kind}
                id={id}
                name={name}
                revision={revision}
                impact={impact}
            />
        </div>
    );
}

function archivePageHref(page: number): string {
    const params = new URLSearchParams({ section: 'archive' });
    if (page > 1) {
        params.set('page', String(page));
    }
    return `/admin/knowledge-vault/settings?${params.toString()}`;
}

export function ArchiveSettings({
    rows,
    pagination,
    reindex,
}: {
    rows: SettingsArchiveRow[];
    pagination?: Pagination;
    reindex?: ReactNode;
}) {
    return (
        <section aria-labelledby="archive-heading" className="mt-6 space-y-6">
            <div>
                <h2 id="archive-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Archive
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Review affected records, restore archived subjects and lessons, or permanently delete them. Restore
                    the parent subject before restoring or deleting one of its lessons.
                </p>
            </div>

            {reindex}

            {rows.length === 0 ? (
                <p className="text-sm leading-5 text-muted-foreground">Nothing is archived.</p>
            ) : (
                <ul className="space-y-4">
                    {rows.map((row) => (
                        <li
                            key={`archive-${row.kind}-${row.id}`}
                            id={`${row.kind === 'subject' ? 'subject' : 'chapter'}-${row.id}`}
                            className="scroll-mt-6 rounded-lg border border-border bg-card/50 p-4"
                        >
                            <div className="flex flex-wrap items-center gap-2">
                                <h3 className="text-base leading-7 font-semibold">{row.name}</h3>
                                <span className="rounded-full border border-border px-2 py-0.5 text-xs font-medium">
                                    {row.kind === 'subject' ? 'Archived subject' : 'Archived lesson'}
                                </span>
                                <span className="text-sm leading-5 text-muted-foreground">{row.detail}</span>
                            </div>
                            <ArchiveControls
                                kind={row.kind}
                                id={row.id}
                                name={row.name}
                                revision={row.revision}
                                impact={row.impact}
                                archived
                                parentArchived={row.parent_archived}
                            />
                        </li>
                    ))}
                </ul>
            )}

            {pagination && pagination.last_page > 1 && (
                <nav aria-label="Archive pages" className="flex items-center justify-between gap-3">
                    {pagination.page > 1 ? (
                        <Link href={archivePageHref(pagination.page - 1)} className="text-sm text-vault-link">
                            Previous
                        </Link>
                    ) : (
                        <span className="text-sm text-muted-foreground">Previous</span>
                    )}
                    <span className="text-sm text-muted-foreground">
                        Page {pagination.page} of {pagination.last_page}
                    </span>
                    {pagination.page < pagination.last_page ? (
                        <Link href={archivePageHref(pagination.page + 1)} className="text-sm text-vault-link">
                            Next
                        </Link>
                    ) : (
                        <span className="text-sm text-muted-foreground">Next</span>
                    )}
                </nav>
            )}
        </section>
    );
}
