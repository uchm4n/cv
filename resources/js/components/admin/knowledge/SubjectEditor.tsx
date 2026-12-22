import { Link, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect } from 'react';

import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { cn } from '@/lib/utils';
import type { KnowledgeConflict, SettingsSubjectRow } from '@/types';

import { withServerRevision } from './formSync';

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50';

export interface SubjectCategoryOption {
    id: number;
    name: string;
}

interface SubjectEditorProps {
    mode: 'create' | 'edit';
    subject: SettingsSubjectRow | null;
    categories: SubjectCategoryOption[];
    revision: number;
    errors?: Record<string, unknown>;
    processing?: boolean;
    conflict?: KnowledgeConflict | null;
}

export function conflictHref(conflict: KnowledgeConflict): string {
    const { owner } = conflict;
    switch (owner.action) {
        case 'edit': {
            const params = new URLSearchParams({ section: 'subjects', topic_id: String(owner.id) });
            return `/admin/knowledge-vault/settings?${params.toString()}`;
        }
        case 'review':
            return `/admin/knowledge-vault/suggestions?q=${encodeURIComponent(owner.name)}`;
        case 'reclaim': {
            const params = new URLSearchParams({ section: 'subjects', q: owner.name });
            return `/admin/knowledge-vault/settings?${params.toString()}#subject-${owner.id}`;
        }
        case 'restore': {
            const params = new URLSearchParams({ section: 'archive', topic_id: String(owner.id) });
            return `/admin/knowledge-vault/settings?${params.toString()}#subject-${owner.id}`;
        }
    }
}

export function conflictLabel(conflict: KnowledgeConflict): string {
    const prefix = {
        edit: 'Edit',
        review: 'Review',
        reclaim: 'Reclaim',
        restore: 'Restore',
    }[conflict.owner.action];
    return `${prefix} ${conflict.owner.name}`;
}

function messageFor(errors: Record<string, unknown> | undefined, field: string): string | null {
    if (!errors) {
        return null;
    }
    const keys =
        field === 'aliases'
            ? Object.keys(errors)
                  .filter((key) => key === 'aliases' || key.startsWith('aliases.'))
                  .sort()
            : [field];
    for (const key of keys) {
        const value = errors[key];
        if (typeof value === 'string' && value) {
            return value;
        }
        if (Array.isArray(value) && value.length > 0) {
            return value.map(String).join(' ');
        }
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

export function SubjectEditor({
    mode,
    subject,
    categories,
    revision,
    errors: errorsOverride,
    processing: processingOverride,
    conflict = null,
}: SubjectEditorProps) {
    const form = useForm({
        name: subject?.name ?? '',
        category_id: String(subject?.category_id ?? categories[0]?.id ?? ''),
        aliases: subject?.aliases.join('\n') ?? '',
        keep_old_name: mode === 'edit',
        recognize_versions: subject?.recognize_versions ?? false,
        case_sensitive: subject?.case_sensitive ?? false,
        require_review: subject?.require_review ?? false,
        revision,
    });
    useEffect(() => {
        const next = withServerRevision(form.data, revision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision]);
    const errors = errorsOverride ?? (form.errors as Record<string, unknown>);
    const busy = processingOverride ?? form.processing;
    const nameError = messageFor(errors, 'name');
    const categoryError = messageFor(errors, 'category_id');
    const aliasesError = messageFor(errors, 'aliases');
    const revisionError = messageFor(errors, 'revision');
    const conflictLink =
        conflict && (errors[conflict.field] !== undefined || messageFor(errors, conflict.field) !== null) ? (
            <p className="text-sm leading-5">
                <Link
                    href={conflictHref(conflict)}
                    className="font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                >
                    {conflictLabel(conflict)}
                </Link>
            </p>
        ) : null;

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (busy) {
            return;
        }
        form.transform((data) => ({
            name: data.name,
            category_id: Number(data.category_id),
            aliases: data.aliases
                .split(/\r?\n/)
                .map((alias) => alias.trim())
                .filter(Boolean),
            keep_old_name: data.keep_old_name,
            recognize_versions: data.recognize_versions,
            case_sensitive: data.case_sensitive,
            require_review: data.require_review,
            revision: data.revision,
        }));
        if (mode === 'edit' && subject) {
            form.patch(`/admin/knowledge-vault/subjects/${subject.id}`, { preserveScroll: true });
        } else {
            form.post('/admin/knowledge-vault/subjects', {
                preserveScroll: true,
                onSuccess: () => {
                    if (mode === 'create') {
                        form.reset(
                            'name',
                            'category_id',
                            'aliases',
                            'keep_old_name',
                            'recognize_versions',
                            'case_sensitive',
                            'require_review',
                        );
                    }
                },
            });
        }
    }

    return (
        <form onSubmit={submit} className="rounded-lg border border-border bg-card/50 p-4">
            <h2 className="text-lg leading-7 font-semibold">
                {mode === 'edit' && subject ? `Edit ${subject.name}` : 'Add a subject'}
            </h2>
            <div className="mt-3 grid gap-3 sm:grid-cols-2">
                <div className="space-y-1.5">
                    <label htmlFor="subject-name" className="text-sm leading-5 font-medium">
                        Name
                    </label>
                    <Input
                        id="subject-name"
                        value={form.data.name}
                        onChange={(event) => form.setData('name', event.target.value)}
                        disabled={busy}
                        aria-invalid={nameError ? true : undefined}
                        aria-describedby={nameError ? 'subject-name-error' : undefined}
                    />
                    <FieldError message={nameError} id="subject-name-error" />
                    {conflict?.field === 'name' && conflictLink}
                </div>
                <div className="space-y-1.5">
                    <label htmlFor="subject-category" className="text-sm leading-5 font-medium">
                        Category
                    </label>
                    <select
                        id="subject-category"
                        value={form.data.category_id}
                        onChange={(event) => form.setData('category_id', event.target.value)}
                        disabled={busy}
                        aria-invalid={categoryError ? true : undefined}
                        aria-describedby={categoryError ? 'subject-category-error' : undefined}
                        className={cn(selectClass)}
                    >
                        {categories.map((category) => (
                            <option key={category.id} value={category.id}>
                                {category.name}
                            </option>
                        ))}
                    </select>
                    <FieldError message={categoryError} id="subject-category-error" />
                </div>
            </div>
            <div className="mt-3 space-y-1.5">
                <label htmlFor="subject-aliases" className="text-sm leading-5 font-medium">
                    Additional aliases
                </label>
                <p className="text-xs leading-5 text-muted-foreground">
                    One spelling per line. The subject name is its canonical spelling and does not need repeating.
                </p>
                <Textarea
                    id="subject-aliases"
                    rows={3}
                    value={form.data.aliases}
                    onChange={(event) => form.setData('aliases', event.target.value)}
                    disabled={busy}
                    aria-invalid={aliasesError ? true : undefined}
                    aria-describedby={aliasesError ? 'subject-aliases-error' : undefined}
                />
                <FieldError message={aliasesError} id="subject-aliases-error" />
                {conflict?.field === 'aliases' && conflictLink}
            </div>
            {mode === 'edit' && (
                <label className="mt-3 flex items-start gap-2 text-sm leading-5">
                    <input
                        type="checkbox"
                        checked={form.data.keep_old_name}
                        onChange={(event) => form.setData('keep_old_name', event.target.checked)}
                        disabled={busy}
                        className="mt-0.5 size-4 accent-vault-rule"
                    />
                    <span>
                        Keep previous name{' '}
                        <span className="text-muted-foreground">as an additional alias after renaming</span>
                    </span>
                </label>
            )}
            <fieldset className="mt-4 space-y-2 rounded-md border border-border/70 p-3">
                <legend className="px-1 text-sm leading-5 font-semibold">Advanced matching</legend>
                <p className="text-xs leading-5 text-muted-foreground">
                    These controls are independent. Changes apply to future matching; saved jobs are not reindexed
                    automatically.
                </p>
                <label className="flex items-start gap-2 text-sm leading-5">
                    <input
                        type="checkbox"
                        checked={form.data.recognize_versions}
                        onChange={(event) => form.setData('recognize_versions', event.target.checked)}
                        disabled={busy}
                        className="mt-0.5 size-4 accent-vault-rule"
                    />
                    <span>
                        Recognize versions{' '}
                        <span className="text-muted-foreground">
                            capture a separate or attached numeric version suffix
                        </span>
                    </span>
                </label>
                <label className="flex items-start gap-2 text-sm leading-5">
                    <input
                        type="checkbox"
                        checked={form.data.case_sensitive}
                        onChange={(event) => form.setData('case_sensitive', event.target.checked)}
                        disabled={busy}
                        className="mt-0.5 size-4 accent-vault-rule"
                    />
                    <span>
                        Case-sensitive matching{' '}
                        <span className="text-muted-foreground">compare the job spelling with configured casing</span>
                    </span>
                </label>
                <label className="flex items-start gap-2 text-sm leading-5">
                    <input
                        type="checkbox"
                        checked={form.data.require_review}
                        onChange={(event) => form.setData('require_review', event.target.checked)}
                        disabled={busy}
                        className="mt-0.5 size-4 accent-vault-rule"
                    />
                    <span>
                        Require contextual review{' '}
                        <span className="text-muted-foreground">
                            route potential positive description matches to review
                        </span>
                    </span>
                </label>
            </fieldset>
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <FieldError message={revisionError} id="subject-revision-error" />
            <div className="mt-4 flex items-center gap-2">
                <Button
                    type="submit"
                    disabled={busy}
                    aria-describedby={revisionError ? 'subject-revision-error' : undefined}
                >
                    {busy && <Loader2 className="animate-spin" aria-hidden="true" />}
                    {busy ? 'Saving…' : mode === 'edit' ? 'Save subject' : 'Create subject'}
                </Button>
            </div>
        </form>
    );
}

export default SubjectEditor;
