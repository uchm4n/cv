import { Head, Link, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';

import GuideLayout from '@/components/admin/knowledge/GuideLayout';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';
import type { SettingsCategoryRow, SettingsPage } from '@/types';

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50';

const SECTION_LINKS = [
    { key: 'categories', label: 'Categories', href: '/admin/knowledge-vault/settings?section=categories' },
];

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

function CreateCategoryForm({ revision }: { revision: number }) {
    const form = useForm({ name: '', make_fallback: false, revision });

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.post('/admin/knowledge-vault/categories', { preserveScroll: true });
    }

    const nameError = messageFor(form.errors, 'name');
    const revisionError = messageFor(form.errors, 'revision');

    return (
        <form onSubmit={submit} className="rounded-lg border border-border bg-card/50 p-4">
            <h2 className="text-lg leading-7 font-semibold">Add a category</h2>
            <div className="mt-3 grid gap-3 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-end">
                <div className="space-y-1.5">
                    <label htmlFor="new-category-name" className="text-sm leading-5 font-medium">
                        Category name
                    </label>
                    <Input
                        id="new-category-name"
                        value={form.data.name}
                        onChange={(event) => form.setData('name', event.target.value)}
                        disabled={form.processing}
                        aria-invalid={nameError ? true : undefined}
                        aria-describedby={nameError ? 'new-category-name-error' : undefined}
                    />
                    <FieldError message={nameError} id="new-category-name-error" />
                </div>
                <Button type="submit" disabled={form.processing}>
                    {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                    {form.processing ? 'Adding…' : 'Add category'}
                </Button>
            </div>
            <label className="mt-3 flex items-center gap-2 text-sm leading-5">
                <input
                    type="checkbox"
                    checked={form.data.make_fallback}
                    onChange={(event) => form.setData('make_fallback', event.target.checked)}
                    disabled={form.processing}
                    className="size-4 accent-vault-rule"
                />
                Use as fallback category
            </label>
            <input type="hidden" name="revision" value={revision} readOnly />
            <FieldError message={revisionError} id="new-category-revision-error" />
        </form>
    );
}

function RenameCategoryForm({ row, revision }: { row: SettingsCategoryRow; revision: number }) {
    const form = useForm({ name: row.name, make_fallback: false, revision });

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.patch(`/admin/knowledge-vault/categories/${row.id}`, { preserveScroll: true });
    }

    const nameError = messageFor(form.errors, 'name');
    const revisionError = messageFor(form.errors, 'revision');

    return (
        <form onSubmit={submit} className="space-y-2">
            <div className="flex flex-wrap items-end gap-2">
                <div className="min-w-0 flex-1 space-y-1">
                    <label htmlFor={`category-name-${row.id}`} className="text-sm leading-5 font-medium">
                        Rename {row.name}
                    </label>
                    <Input
                        id={`category-name-${row.id}`}
                        value={form.data.name}
                        onChange={(event) => form.setData('name', event.target.value)}
                        disabled={form.processing}
                        aria-invalid={nameError ? true : undefined}
                        aria-describedby={nameError ? `category-name-${row.id}-error` : undefined}
                    />
                    <FieldError message={nameError} id={`category-name-${row.id}-error`} />
                </div>
                <Button type="submit" variant="outline" size="sm" disabled={form.processing}>
                    {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                    {form.processing ? 'Saving…' : 'Save'}
                </Button>
            </div>
            {!row.is_fallback && (
                <label className="flex items-center gap-2 text-sm leading-5">
                    <input
                        type="checkbox"
                        checked={form.data.make_fallback}
                        onChange={(event) => form.setData('make_fallback', event.target.checked)}
                        disabled={form.processing}
                        className="size-4 accent-vault-rule"
                    />
                    Make fallback category
                </label>
            )}
            <input type="hidden" name="revision" value={revision} readOnly />
            <FieldError message={revisionError} id={`category-revision-${row.id}-error`} />
        </form>
    );
}

function DeleteCategoryForm({
    row,
    rows,
    revision,
}: {
    row: SettingsCategoryRow;
    rows: SettingsCategoryRow[];
    revision: number;
}) {
    const form = useForm({ destination_id: '', revision, confirmed: false });
    const destinations = rows.filter((candidate) => candidate.id !== row.id);
    const destinationError = messageFor(form.errors, 'destination_id');
    const confirmedError = messageFor(form.errors, 'confirmed');
    const revisionError = messageFor(form.errors, 'revision');

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.transform((data) => ({
            destination_id: data.destination_id === '' ? null : Number(data.destination_id),
            revision: data.revision,
            confirmed: data.confirmed,
        }));
        form.delete(`/admin/knowledge-vault/categories/${row.id}`, { preserveScroll: true });
    }

    return (
        <form onSubmit={submit} className="space-y-2 rounded-md border border-border/70 p-3">
            {row.member_count > 0 ? (
                <>
                    <p className="text-sm leading-5 text-muted-foreground">
                        Moving this category reassigns {row.member_count}{' '}
                        {row.member_count === 1 ? 'subject' : 'subjects'} to the selected category.
                    </p>
                    <div className="space-y-1">
                        <label htmlFor={`category-destination-${row.id}`} className="text-sm leading-5 font-medium">
                            Move subjects to
                        </label>
                        <select
                            id={`category-destination-${row.id}`}
                            value={form.data.destination_id}
                            onChange={(event) => form.setData('destination_id', event.target.value)}
                            required
                            disabled={form.processing}
                            aria-invalid={destinationError ? true : undefined}
                            aria-describedby={destinationError ? `category-destination-${row.id}-error` : undefined}
                            className={cn(selectClass)}
                        >
                            <option value="">Choose a category…</option>
                            {destinations.map((destination) => (
                                <option key={destination.id} value={destination.id}>
                                    {destination.name}
                                </option>
                            ))}
                        </select>
                        <FieldError message={destinationError} id={`category-destination-${row.id}-error`} />
                    </div>
                </>
            ) : (
                <p className="text-sm leading-5 text-muted-foreground">This category has no subjects.</p>
            )}
            <label className="flex items-start gap-2 text-sm leading-5">
                <input
                    type="checkbox"
                    checked={form.data.confirmed}
                    onChange={(event) => form.setData('confirmed', event.target.checked)}
                    disabled={form.processing}
                    required
                    className="mt-0.5 size-4 accent-vault-rule"
                />
                <span>I confirm I want to delete this category.</span>
            </label>
            <FieldError message={confirmedError} id={`category-confirmed-${row.id}-error`} />
            <input type="hidden" name="revision" value={revision} readOnly />
            <FieldError message={revisionError} id={`category-delete-revision-${row.id}-error`} />
            <Button type="submit" variant="outline" size="sm" disabled={form.processing}>
                {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                {form.processing ? 'Deleting…' : 'Delete category'}
            </Button>
        </form>
    );
}

export function CategorySettings({
    rows,
    categories,
    revision,
}: {
    rows: SettingsCategoryRow[];
    categories: string[];
    revision: number;
}) {
    return (
        <section aria-labelledby="categories-heading" className="mt-6 space-y-6">
            <div>
                <h2 id="categories-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Categories
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Rename categories, choose the fallback for unknown or removed labels, and reassign subjects before
                    deleting a category.
                </p>
                <p className="mt-1 text-sm leading-5 text-muted-foreground">
                    {categories.length} {categories.length === 1 ? 'category' : 'categories'} in the current catalog.
                </p>
            </div>

            <CreateCategoryForm key={`create-${revision}`} revision={revision} />

            <ul className="space-y-4">
                {rows.map((row) => (
                    <li key={`${row.id}-${revision}`} className="rounded-lg border border-border bg-card/50 p-4">
                        <div className="flex flex-wrap items-center gap-2">
                            <h3 className="text-base leading-7 font-semibold">{row.name}</h3>
                            {row.is_fallback && (
                                <span className="rounded-full border border-vault-rule/60 bg-vault-callout px-2 py-0.5 text-xs font-medium text-vault-callout-foreground">
                                    Fallback
                                </span>
                            )}
                            <span className="text-sm leading-5 text-muted-foreground">
                                {row.member_count} {row.member_count === 1 ? 'subject' : 'subjects'}
                            </span>
                        </div>

                        <div className="mt-3 space-y-4">
                            <RenameCategoryForm key={`rename-${row.id}-${revision}`} row={row} revision={revision} />
                            {row.is_fallback ? (
                                <p className="text-sm leading-5 text-muted-foreground">
                                    Choose another fallback category before deleting this one.
                                </p>
                            ) : (
                                <DeleteCategoryForm
                                    key={`delete-${row.id}-${revision}`}
                                    row={row}
                                    rows={rows}
                                    revision={revision}
                                />
                            )}
                        </div>
                    </li>
                ))}
            </ul>
        </section>
    );
}

export default function KnowledgeSettings({
    filters,
    pending_count,
    navigation,
    section,
    revision,
    categories,
    rows,
}: SettingsPage) {
    return (
        <GuideLayout navigation={navigation} filters={filters} pending_count={pending_count}>
            <Head title="Vault Settings · Knowledge Vault" />

            <header>
                <h1 className="text-[30px] leading-9 font-semibold tracking-tight sm:text-[40px] sm:leading-[44px]">
                    Vault Settings
                </h1>
                <p className="mt-3 text-base leading-7 text-muted-foreground">
                    Manage the subjects, categories and saved chapters used across the Knowledge Vault.
                </p>
            </header>

            <nav aria-label="Vault settings sections" className="mt-5 border-b border-border/70">
                <ul className="-mb-px flex flex-wrap gap-4 text-sm leading-5">
                    {SECTION_LINKS.map((link) => {
                        const active = section === link.key;
                        return (
                            <li key={link.key}>
                                <Link
                                    href={link.href}
                                    aria-current={active ? 'page' : undefined}
                                    className={cn(
                                        'inline-flex border-b-2 px-1 pb-2 font-medium transition-colors',
                                        active
                                            ? 'border-vault-rule text-vault-link'
                                            : 'border-transparent text-muted-foreground hover:text-vault-link',
                                    )}
                                >
                                    {link.label}
                                </Link>
                            </li>
                        );
                    })}
                </ul>
            </nav>

            {section === 'categories' && <CategorySettings rows={rows} categories={categories} revision={revision} />}
        </GuideLayout>
    );
}
