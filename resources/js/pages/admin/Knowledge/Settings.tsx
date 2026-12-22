import { Head, Link, router, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect, useRef, useState } from 'react';

import { ArchiveButton, ArchiveSettings } from '@/components/admin/knowledge/Archive';
import ChapterEditor from '@/components/admin/knowledge/ChapterEditor';
import GuideLayout from '@/components/admin/knowledge/GuideLayout';
import SubjectEditor, { type SubjectCategoryOption } from '@/components/admin/knowledge/SubjectEditor';
import { withServerRevision } from '@/components/admin/knowledge/formSync';
import { chapterEditorHref, chapterSourceLabel } from '@/components/admin/knowledge/types';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';
import type {
    ChapterView,
    KnowledgeConflict,
    Pagination,
    SettingsCategoryRow,
    SettingsChapterRow,
    SettingsPage,
    SettingsReindex,
    SettingsSubjectRow,
    SettingsSubjectTarget,
} from '@/types';

export { ArchiveButton, ArchiveSettings, ChapterEditor, SubjectEditor };

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50';

const IDLE_REINDEX: SettingsReindex = {
    run_id: 0,
    after_id: 0,
    through_id: null,
    remaining: 0,
    stale: false,
};

type ReindexResult =
    | { kind: 'success'; reindex: SettingsReindex; component: string }
    | { kind: 'validation' }
    | { kind: 'http'; status: number }
    | { kind: 'network'; message: string }
    | { kind: 'cancelled' };

function parseReindexProps(props: unknown): SettingsReindex | null {
    if (typeof props !== 'object' || props === null) {
        return null;
    }
    const raw = (props as { reindex?: unknown }).reindex;
    if (typeof raw !== 'object' || raw === null) {
        return null;
    }
    const value = raw as Record<string, unknown>;
    if (
        typeof value.run_id !== 'number' ||
        typeof value.after_id !== 'number' ||
        typeof value.remaining !== 'number' ||
        typeof value.stale !== 'boolean' ||
        (value.through_id !== null && typeof value.through_id !== 'number')
    ) {
        return null;
    }
    return {
        run_id: value.run_id,
        after_id: value.after_id,
        through_id: value.through_id as number | null,
        remaining: value.remaining,
        stale: value.stale,
    };
}

function requestReindex(
    method: 'post' | 'patch',
    url: string,
    body: { revision: number } | { after_id: number },
): Promise<ReindexResult> {
    return new Promise((resolve) => {
        let settled = false;
        const finish = (result: ReindexResult) => {
            if (!settled) {
                settled = true;
                resolve(result);
            }
        };
        const options = {
            preserveScroll: true,
            preserveState: true,
            onSuccess: (page: { props: unknown; component: string }) => {
                const reindex = parseReindexProps(page.props);
                if (reindex === null) {
                    finish({ kind: 'validation' });
                    return;
                }
                finish({ kind: 'success', reindex, component: page.component });
            },
            onError: () => finish({ kind: 'validation' }),
            onHttpException: (response: { status: number }) => finish({ kind: 'http', status: response.status }),
            onNetworkError: (error: { message: string }) => finish({ kind: 'network', message: error.message }),
            onCancel: () => finish({ kind: 'cancelled' }),
        };
        if (method === 'post') {
            router.post(url, body, options);
        } else {
            router.patch(url, body, options);
        }
    });
}

function requestReindexReload(): Promise<ReindexResult> {
    return new Promise((resolve) => {
        let settled = false;
        const finish = (result: ReindexResult) => {
            if (!settled) {
                settled = true;
                resolve(result);
            }
        };
        router.reload({
            onSuccess: (page: { props: unknown; component: string }) => {
                const reindex = parseReindexProps(page.props);
                if (reindex === null) {
                    finish({ kind: 'validation' });
                    return;
                }
                finish({ kind: 'success', reindex, component: page.component });
            },
            onError: () => finish({ kind: 'validation' }),
            onHttpException: (response: { status: number }) => finish({ kind: 'http', status: response.status }),
            onNetworkError: (error: { message: string }) => finish({ kind: 'network', message: error.message }),
            onCancel: () => finish({ kind: 'cancelled' }),
        });
    });
}

function reindexIsActive(reindex: SettingsReindex): boolean {
    return reindex.through_id !== null && reindex.after_id < reindex.through_id && reindex.remaining > 0;
}

export async function retryReindexWithServerCursor(
    lastKnown: SettingsReindex,
    reload: () => Promise<SettingsReindex | null>,
    request: (progress: SettingsReindex) => Promise<ReindexResult>,
): Promise<{ progress: SettingsReindex; result: ReindexResult | null; refreshed: boolean }> {
    const refreshed = await reload();
    if (refreshed === null) {
        return { progress: lastKnown, result: null, refreshed: false };
    }
    if (!reindexIsActive(refreshed) || refreshed.stale) {
        return { progress: refreshed, result: null, refreshed: true };
    }
    const result = await request(refreshed);
    return { progress: refreshed, result, refreshed: true };
}

export function ReindexSettings({ revision, reindex = IDLE_REINDEX }: { revision: number; reindex?: SettingsReindex }) {
    const [running, setRunning] = useState(false);
    const [progress, setProgress] = useState<SettingsReindex>(reindex);
    const [message, setMessage] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [failed, setFailed] = useState(false);
    const mountedRef = useRef(true);
    const runningRef = useRef(false);
    const cancelledRef = useRef(false);
    const progressRef = useRef(reindex);

    useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            cancelledRef.current = true;
        };
    }, []);

    useEffect(() => {
        if (!runningRef.current) {
            progressRef.current = reindex;
            setProgress(reindex);
        }
    }, [reindex]);

    useEffect(() => {
        if (!running) {
            return;
        }

        const stopOnNavigation = (event: { detail: { visit: { method: string; url: URL } } }) => {
            const visit = event.detail.visit;
            const method = visit.method.toLowerCase();
            const path = visit.url.pathname;
            const isOwnRefresh = method === 'get' && path === '/admin/knowledge-vault/settings';
            const isOwnBatch =
                isOwnRefresh ||
                (method === 'post' && path === '/admin/knowledge-vault/reindexes') ||
                (method === 'patch' && path.startsWith('/admin/knowledge-vault/reindexes/'));
            if (!isOwnBatch) {
                cancelledRef.current = true;
            }
        };
        const stopOnPopState = () => {
            cancelledRef.current = true;
        };

        const removeListener = router.on('before', stopOnNavigation);
        window.addEventListener('popstate', stopOnPopState);

        return () => {
            removeListener();
            window.removeEventListener('popstate', stopOnPopState);
        };
    }, [running]);

    async function reloadReindexProgress(): Promise<SettingsReindex | null> {
        const result = await requestReindexReload();
        return result.kind === 'success' ? result.reindex : null;
    }

    async function fail(result: Exclude<ReindexResult, { kind: 'success' }>) {
        let message = '';
        if (result.kind === 'http') {
            message = `Reindex paused (${result.status}). Retry to continue from the last saved position.`;
        } else if (result.kind === 'network') {
            message = `Reindex paused${result.message ? `: ${result.message}` : ''}. Retry to continue from the last saved position.`;
        } else {
            message = 'Reindex could not be saved. Retry to continue from the last saved position.';
        }
        const wasActive = reindexIsActive(progressRef.current);
        const refreshed = await reloadReindexProgress();
        if (!mountedRef.current) {
            return;
        }
        if (refreshed !== null) {
            progressRef.current = refreshed;
            setProgress(refreshed);
            if (wasActive && !reindexIsActive(refreshed) && !refreshed.stale) {
                setMessage('Reindex complete. Saved jobs were revisited against the current catalog.');
                setError(null);
                setFailed(false);
                return;
            }
        } else {
            message += ' Could not refresh progress; Retry will reload the saved position first.';
        }
        setError(message);
        setFailed(true);
    }

    async function runReindex(kind: 'start' | 'resume') {
        if (runningRef.current) {
            return;
        }
        runningRef.current = true;
        cancelledRef.current = false;
        setRunning(true);
        setError(null);
        setFailed(false);
        let current = progressRef.current;
        let started = kind === 'resume';
        let pending: ReindexResult | null = null;
        setMessage(
            started && reindexIsActive(current)
                ? `Reindexing saved jobs… ${current.remaining} remaining.`
                : started
                  ? 'Refreshing reindex progress…'
                  : 'Starting reindex…',
        );

        try {
            if (started) {
                const resumed = await retryReindexWithServerCursor(
                    progressRef.current,
                    reloadReindexProgress,
                    (fresh) =>
                        !mountedRef.current || cancelledRef.current
                            ? Promise.resolve({ kind: 'cancelled' as const })
                            : requestReindex('patch', `/admin/knowledge-vault/reindexes/${fresh.run_id}`, {
                                  after_id: fresh.after_id,
                              }),
                );
                if (!mountedRef.current) {
                    return;
                }
                if (cancelledRef.current || resumed.result?.kind === 'cancelled') {
                    setMessage('Reindex paused.');
                    return;
                }
                if (!resumed.refreshed) {
                    setError('Could not refresh reindex progress. Retry will reload the saved position first.');
                    setFailed(true);
                    return;
                }
                current = resumed.progress;
                progressRef.current = current;
                setProgress(current);
                if (resumed.result === null) {
                    if (current.stale) {
                        setError('The catalog changed during reindex. Restart against the current catalog.');
                        setFailed(true);
                    } else if (!reindexIsActive(current)) {
                        setMessage('Reindex complete. Saved jobs were revisited against the current catalog.');
                    } else {
                        setError('Could not refresh reindex progress. Retry will reload the saved position first.');
                        setFailed(true);
                    }
                    return;
                }
                pending = resumed.result;
                setMessage(`Reindexing saved jobs… ${current.remaining} remaining.`);
            }

            while (mountedRef.current) {
                if (cancelledRef.current) {
                    setMessage('Reindex paused.');
                    return;
                }
                if (!started) {
                    const result = await requestReindex('post', '/admin/knowledge-vault/reindexes', { revision });
                    if (!mountedRef.current) {
                        return;
                    }
                    if (cancelledRef.current || result.kind === 'cancelled') {
                        setMessage('Reindex paused.');
                        return;
                    }
                    if (result.kind !== 'success') {
                        await fail(result);
                        return;
                    }
                    if (result.component !== 'admin/Knowledge/Settings') {
                        setError('Reindex stopped because the page state changed. Refresh and retry.');
                        setFailed(true);
                        return;
                    }
                    started = true;
                    current = result.reindex;
                    progressRef.current = current;
                    setProgress(current);
                    if (!reindexIsActive(current)) {
                        setMessage('Reindex complete. No eligible saved jobs remain to revisit.');
                        return;
                    }
                    setMessage(`Reindexing saved jobs… ${current.remaining} remaining.`);
                    continue;
                }
                if (pending === null) {
                    if (!reindexIsActive(current)) {
                        setMessage('Reindex complete. Saved jobs were revisited against the current catalog.');
                        return;
                    }
                    if (current.stale) {
                        setError('The catalog changed during reindex. Reload and restart against the current catalog.');
                        setFailed(true);
                        return;
                    }
                    const result = await requestReindex('patch', `/admin/knowledge-vault/reindexes/${current.run_id}`, {
                        after_id: current.after_id,
                    });
                    if (!mountedRef.current) {
                        return;
                    }
                    if (cancelledRef.current || result.kind === 'cancelled') {
                        setMessage('Reindex paused.');
                        return;
                    }
                    pending = result;
                }
                const result = pending;
                pending = null;
                if (result.kind !== 'success') {
                    await fail(result);
                    return;
                }
                if (result.component !== 'admin/Knowledge/Settings') {
                    setError('Reindex stopped because the page state changed. Reload to continue.');
                    setFailed(true);
                    return;
                }
                const next = result.reindex;
                if (next.run_id !== current.run_id) {
                    setError('A newer reindex run replaced this one. Reload to see its progress.');
                    setFailed(true);
                    return;
                }
                if (next.stale) {
                    progressRef.current = next;
                    setProgress(next);
                    setError('The catalog changed during reindex. Reload and restart against the current catalog.');
                    setFailed(true);
                    return;
                }
                if (!reindexIsActive(next)) {
                    progressRef.current = next;
                    setProgress(next);
                    setMessage('Reindex complete. Saved jobs were revisited against the current catalog.');
                    return;
                }
                if (next.after_id <= current.after_id && next.remaining >= current.remaining) {
                    setError(`Reindex made no progress with ${next.remaining} saved jobs remaining.`);
                    setFailed(true);
                    return;
                }
                current = next;
                progressRef.current = current;
                setProgress(current);
                setMessage(`Reindexing saved jobs… ${current.remaining} remaining.`);
            }
        } finally {
            runningRef.current = false;
            if (mountedRef.current) {
                setRunning(false);
            }
        }
    }

    const active = reindexIsActive(progress);
    const stale = progress.stale;
    const resumeLabel = failed ? 'Retry' : 'Resume';

    return (
        <section
            aria-labelledby="reindex-heading"
            className="rounded-lg border border-vault-rule/50 bg-vault-callout px-4 py-3 text-vault-callout-foreground"
        >
            <h2 id="reindex-heading" className="text-base leading-7 font-semibold">
                Reindex saved jobs
            </h2>
            <p className="mt-1 text-sm leading-5">
                Revisits all eligible saved evaluations against the current catalog, including already indexed jobs.
                Uses saved job text and local parsing only; it never fetches jobs, calls AI or changes scores.
            </p>
            {stale && (
                <p
                    role="alert"
                    className="mt-2 rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm leading-5 text-destructive"
                >
                    The catalog changed after this reindex started. Restart to revisit saved jobs against the current
                    catalog.
                </p>
            )}
            {active && !stale && (
                <p role="status" aria-live="polite" className="mt-2 text-sm leading-5">
                    {progress.remaining} saved {progress.remaining === 1 ? 'job remains' : 'jobs remain'} to revisit.
                </p>
            )}
            <div className="mt-3">
                {running ? (
                    <Button type="button" size="sm" disabled aria-busy="true">
                        <Loader2 className="animate-spin" aria-hidden="true" />
                        Reindexing…
                    </Button>
                ) : stale ? (
                    <Button type="button" size="sm" onClick={() => void runReindex('start')}>
                        Restart reindex
                    </Button>
                ) : active ? (
                    <Button type="button" size="sm" onClick={() => void runReindex('resume')}>
                        {resumeLabel}
                    </Button>
                ) : (
                    <Button type="button" size="sm" onClick={() => void runReindex('start')}>
                        {failed ? 'Retry' : 'Reindex saved jobs'}
                    </Button>
                )}
            </div>
            {message && (
                <p role="status" aria-live="polite" className="mt-2 text-sm leading-5">
                    {message}
                </p>
            )}
            {error && (
                <p
                    role="alert"
                    className="mt-2 rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm leading-5 text-destructive"
                >
                    {error}
                </p>
            )}
        </section>
    );
}

const SECTION_LINKS = [
    { key: 'categories', label: 'Categories', href: '/admin/knowledge-vault/settings?section=categories' },
    { key: 'subjects', label: 'Subjects', href: '/admin/knowledge-vault/settings?section=subjects' },
    { key: 'chapters', label: 'Chapters', href: '/admin/knowledge-vault/settings?section=chapters' },
    { key: 'archive', label: 'Archive', href: '/admin/knowledge-vault/settings?section=archive' },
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
        form.post('/admin/knowledge-vault/categories', {
            preserveScroll: true,
            onSuccess: () => form.reset('name', 'make_fallback'),
        });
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
                <Button
                    type="submit"
                    disabled={form.processing}
                    aria-describedby={revisionError ? 'new-category-revision-error' : undefined}
                >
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
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <FieldError message={revisionError} id="new-category-revision-error" />
        </form>
    );
}

function RenameCategoryForm({ row, revision }: { row: SettingsCategoryRow; revision: number }) {
    const form = useForm({ name: row.name, make_fallback: false, revision });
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
                <Button
                    type="submit"
                    variant="outline"
                    size="sm"
                    disabled={form.processing}
                    aria-describedby={revisionError ? `category-revision-${row.id}-error` : undefined}
                >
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
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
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
    useEffect(() => {
        const next = withServerRevision(form.data, revision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision]);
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
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <FieldError message={revisionError} id={`category-delete-revision-${row.id}-error`} />
            <Button
                type="submit"
                variant="outline"
                size="sm"
                disabled={form.processing}
                aria-describedby={revisionError ? `category-delete-revision-${row.id}-error` : undefined}
            >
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
    reindex = IDLE_REINDEX,
}: {
    rows: SettingsCategoryRow[];
    categories: string[];
    revision: number;
    reindex?: SettingsReindex;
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

            <ReindexSettings revision={revision} reindex={reindex} />

            <CreateCategoryForm revision={revision} />

            <ul className="space-y-4">
                {rows.map((row) => (
                    <li key={row.id} className="rounded-lg border border-border bg-card/50 p-4">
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
                            <RenameCategoryForm row={row} revision={revision} />
                            {row.is_fallback ? (
                                <p className="text-sm leading-5 text-muted-foreground">
                                    Choose another fallback category before deleting this one.
                                </p>
                            ) : (
                                <DeleteCategoryForm row={row} rows={rows} revision={revision} />
                            )}
                        </div>
                    </li>
                ))}
            </ul>
        </section>
    );
}

function subjectSettingsHref(q: string, page: number, topicId?: number): string {
    const params = new URLSearchParams({ section: 'subjects' });
    if (q.trim()) {
        params.set('q', q.trim());
    }
    if (page > 1) {
        params.set('page', String(page));
    }
    if (topicId !== undefined) {
        params.set('topic_id', String(topicId));
    }
    return `/admin/knowledge-vault/settings?${params.toString()}`;
}

function statusLabel(row: SettingsSubjectRow): string {
    if (row.archived) {
        return 'Archived';
    }
    return `${row.status.charAt(0).toUpperCase()}${row.status.slice(1)}`;
}

export function reclaimFormKey(rowId: number): string {
    return `reclaim-${rowId}`;
}

function DismissedReclaimForm({
    row,
    targets,
    revision,
}: {
    row: SettingsSubjectRow;
    targets: SettingsSubjectTarget[];
    revision: number;
}) {
    const form = useForm({ target_id: '', revision });
    useEffect(() => {
        const next = withServerRevision(form.data, revision);
        if (next !== form.data) {
            form.setData(next);
        }
    }, [form, revision]);
    const targetError = messageFor(form.errors, 'target_id');
    const revisionError = messageFor(form.errors, 'revision');

    function submit(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        if (form.processing) {
            return;
        }
        form.transform((data) => ({
            target_id: data.target_id === '' ? null : Number(data.target_id),
            revision: data.revision,
        }));
        form.post(`/admin/knowledge-vault/reclaims/${row.id}`, { preserveScroll: true });
    }

    return (
        <form onSubmit={submit} className="mt-2 space-y-2 rounded-md border border-border/70 p-3">
            <p className="text-sm leading-5 text-muted-foreground">
                Dismissing removed its recorded links. Reclaiming does not index history; fresh matching or an optional
                reindex can recover supporting text still present in saved jobs.
            </p>
            <div className="space-y-1">
                <label htmlFor={`reclaim-target-${row.id}`} className="text-sm leading-5 font-medium">
                    Merge into an active subject (optional)
                </label>
                <select
                    id={`reclaim-target-${row.id}`}
                    value={form.data.target_id}
                    onChange={(event) => form.setData('target_id', event.target.value)}
                    disabled={form.processing}
                    aria-invalid={targetError ? true : undefined}
                    aria-describedby={targetError ? `reclaim-target-${row.id}-error` : undefined}
                    className={cn(selectClass)}
                >
                    <option value="">Reclaim in place</option>
                    {targets.map((target) => (
                        <option key={target.id} value={target.id}>
                            {target.name}
                        </option>
                    ))}
                </select>
                <FieldError message={targetError} id={`reclaim-target-${row.id}-error`} />
            </div>
            <input type="hidden" name="revision" value={form.data.revision} readOnly />
            <FieldError message={revisionError} id={`reclaim-revision-${row.id}-error`} />
            <Button
                type="submit"
                variant="outline"
                size="sm"
                disabled={form.processing}
                aria-describedby={revisionError ? `reclaim-revision-${row.id}-error` : undefined}
            >
                {form.processing && <Loader2 className="animate-spin" aria-hidden="true" />}
                {form.processing ? 'Reclaiming…' : 'Reclaim'}
            </Button>
        </form>
    );
}

export function SubjectSettings({
    subjects,
    selectedSubject,
    targets,
    categories,
    revision,
    q = '',
    pagination,
    reindex = IDLE_REINDEX,
    conflict = null,
}: {
    subjects: SettingsSubjectRow[];
    selectedSubject: SettingsSubjectRow | null;
    targets: SettingsSubjectTarget[];
    categories: SubjectCategoryOption[];
    revision: number;
    q?: string;
    pagination?: Pagination;
    reindex?: SettingsReindex;
    conflict?: KnowledgeConflict | null;
}) {
    return (
        <section aria-labelledby="subjects-heading" className="mt-6 space-y-6">
            <div>
                <h2 id="subjects-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Subjects
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Find subjects by name or alias, create or edit spellings, move categories and configure matching.
                    Dismissed suggestions keep their reserved spellings until reclaimed or merged.{' '}
                    <Link
                        href="/admin/knowledge-vault/settings?section=archive"
                        className="font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                    >
                        Archived subjects and lessons
                    </Link>
                    .
                </p>
            </div>

            <ReindexSettings revision={revision} reindex={reindex} />

            <form role="search" method="get" action="/admin/knowledge-vault/settings" className="flex flex-wrap gap-2">
                <input type="hidden" name="section" value="subjects" />
                <label htmlFor="settings-subject-search" className="sr-only">
                    Search subjects
                </label>
                <Input
                    id="settings-subject-search"
                    type="search"
                    name="q"
                    defaultValue={q}
                    placeholder="Search subjects by name or alias…"
                    className="min-w-0 flex-1"
                />
                <Button type="submit" variant="outline">
                    Search
                </Button>
            </form>

            <SubjectEditor
                mode="create"
                subject={null}
                categories={categories}
                revision={revision}
                conflict={conflict}
            />

            {selectedSubject && (
                <SubjectEditor
                    key={`edit-subject-${selectedSubject.id}`}
                    mode="edit"
                    subject={selectedSubject}
                    categories={categories}
                    revision={revision}
                    conflict={conflict}
                />
            )}

            {subjects.length === 0 ? (
                <p className="text-sm leading-5 text-muted-foreground">No subjects match this search.</p>
            ) : (
                <ul className="space-y-3">
                    {subjects.map((row) => (
                        <li
                            key={row.id}
                            id={`subject-${row.id}`}
                            className="scroll-mt-6 rounded-lg border border-border bg-card/50 p-4"
                        >
                            <div className="flex flex-wrap items-center gap-2">
                                <h3 className="text-base leading-7 font-semibold">{row.name}</h3>
                                <span className="rounded-full border border-border px-2 py-0.5 text-xs font-medium">
                                    {statusLabel(row)}
                                </span>
                                <span className="text-sm leading-5 text-muted-foreground">{row.category}</span>
                            </div>
                            {row.aliases.length > 0 && (
                                <p className="mt-1 text-sm leading-5 text-muted-foreground">
                                    Aliases: {row.aliases.join(', ')}
                                </p>
                            )}
                            {row.status === 'accepted' && !row.archived && (
                                <div className="mt-2 flex flex-wrap items-start gap-3">
                                    <Link
                                        href={subjectSettingsHref(q, pagination?.page ?? 1, row.id)}
                                        className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                    >
                                        Edit
                                    </Link>
                                    <ArchiveButton
                                        key={`archive-subject-${row.id}`}
                                        kind="subject"
                                        id={row.id}
                                        revision={revision}
                                    />
                                </div>
                            )}
                            {row.status === 'pending' && (
                                <Link
                                    href={`/admin/knowledge-vault/suggestions?q=${encodeURIComponent(row.name)}`}
                                    className="mt-2 inline-block text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                >
                                    Review
                                </Link>
                            )}
                            {row.status === 'dismissed' && (
                                <DismissedReclaimForm
                                    key={reclaimFormKey(row.id)}
                                    row={row}
                                    targets={targets}
                                    revision={revision}
                                />
                            )}
                            {row.archived && (
                                <p className="mt-2 text-sm leading-5 text-muted-foreground">
                                    Restore this subject from Archive before editing.
                                </p>
                            )}
                        </li>
                    ))}
                </ul>
            )}

            {pagination && pagination.last_page > 1 && (
                <nav aria-label="Subject pages" className="flex items-center justify-between gap-3">
                    {pagination.page > 1 ? (
                        <Link href={subjectSettingsHref(q, pagination.page - 1)} className="text-sm text-vault-link">
                            Previous
                        </Link>
                    ) : (
                        <span className="text-sm text-muted-foreground">Previous</span>
                    )}
                    <span className="text-sm text-muted-foreground">
                        Page {pagination.page} of {pagination.last_page}
                    </span>
                    {pagination.page < pagination.last_page ? (
                        <Link href={subjectSettingsHref(q, pagination.page + 1)} className="text-sm text-vault-link">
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

const CHAPTER_STATE_LABELS: Record<SettingsChapterRow['state'], string> = {
    ready: 'Ready',
    pending: 'Generating',
    failed: 'Failed',
    retryable: 'Retryable',
    archived: 'Archived',
};

function chapterSettingsHref(q: string, page: number): string {
    const params = new URLSearchParams({ section: 'chapters' });
    if (q.trim()) {
        params.set('q', q.trim());
    }
    if (page > 1) {
        params.set('page', String(page));
    }
    return `/admin/knowledge-vault/settings?${params.toString()}`;
}

export interface ChapterSettingsProps {
    chapters: SettingsChapterRow[];
    pagination?: Pagination;
    selectedSubject: SettingsSubjectRow | null;
    subjects: SettingsSubjectTarget[];
    selectedChapter: ChapterView | null;
    initialObjective?: string | null;
    q?: string;
}

export function ChapterSettings({
    chapters,
    pagination,
    selectedSubject,
    subjects,
    selectedChapter,
    initialObjective = null,
    q = '',
}: ChapterSettingsProps) {
    const selectedTarget = selectedSubject ? { id: selectedSubject.id, name: selectedSubject.name } : null;

    return (
        <section aria-labelledby="chapters-heading" className="mt-6 space-y-6">
            <div>
                <h2 id="chapters-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Chapters
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Find saved lessons by subject or title, write or edit them without an AI provider, move them between
                    subjects, or archive them. Generation and retries stay behind the explicit controls on each subject
                    page.
                </p>
            </div>

            {selectedChapter ? (
                <div className="space-y-2">
                    <p className="text-sm leading-5">
                        <Link
                            href="/admin/knowledge-vault/settings?section=chapters#chapter-editor-heading"
                            className="font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                        >
                            Write a new chapter
                        </Link>
                    </p>
                    <ChapterEditor
                        key={`edit-chapter-${selectedChapter.id}`}
                        selectedSubject={selectedTarget}
                        subjects={subjects}
                        chapter={selectedChapter}
                    />
                </div>
            ) : (
                <ChapterEditor
                    key={`create-chapter-${selectedSubject?.id ?? 'none'}-${initialObjective ?? ''}`}
                    selectedSubject={selectedTarget}
                    subjects={subjects}
                    initialObjective={initialObjective}
                />
            )}

            <form role="search" method="get" action="/admin/knowledge-vault/settings" className="flex flex-wrap gap-2">
                <input type="hidden" name="section" value="chapters" />
                <label htmlFor="settings-chapter-search" className="sr-only">
                    Search chapters
                </label>
                <Input
                    id="settings-chapter-search"
                    type="search"
                    name="q"
                    defaultValue={q}
                    placeholder="Search chapters by subject or title…"
                    className="min-w-0 flex-1"
                />
                <Button type="submit" variant="outline">
                    Search
                </Button>
            </form>

            {chapters.length === 0 ? (
                <p className="text-sm leading-5 text-muted-foreground">No chapters match this search.</p>
            ) : (
                <ul className="space-y-3">
                    {chapters.map((row) => (
                        <li key={row.id} className="rounded-lg border border-border bg-card/50 p-4">
                            <div className="flex flex-wrap items-center gap-2">
                                <h3 className="text-base leading-7 font-semibold">{row.title}</h3>
                                <span className="rounded-full border border-border px-2 py-0.5 text-xs font-medium">
                                    {CHAPTER_STATE_LABELS[row.state]}
                                </span>
                                <span className="text-sm leading-5 text-muted-foreground">
                                    {chapterSourceLabel(row.source)}
                                </span>
                                <span className="text-sm leading-5 text-muted-foreground">{row.subject}</span>
                                <span className="text-sm leading-5 text-muted-foreground">Revision {row.revision}</span>
                            </div>
                            {row.title !== row.objective && (
                                <p className="mt-1 text-sm leading-5 text-muted-foreground">
                                    Objective: {row.objective}
                                </p>
                            )}
                            <div className="mt-2 flex flex-wrap items-start gap-3">
                                {row.state === 'ready' && (
                                    <>
                                        <Link
                                            href={`/admin/knowledge-vault/settings?section=chapters&chapter_id=${row.id}#chapter-editor-heading`}
                                            className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                        >
                                            Edit
                                        </Link>
                                        <Link
                                            href={`/admin/knowledge-vault/settings?section=chapters&chapter_id=${row.id}#chapter-subject`}
                                            className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                        >
                                            Move
                                        </Link>
                                        <Link
                                            href={`/admin/knowledge-vault/topics/${row.topic_id}#handbook`}
                                            className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                        >
                                            Request generation
                                        </Link>
                                        <ArchiveButton
                                            key={`archive-chapter-${row.id}`}
                                            kind="chapter"
                                            id={row.id}
                                            revision={row.revision}
                                        />
                                    </>
                                )}
                                {(row.state === 'failed' || row.state === 'retryable') && (
                                    <>
                                        <Link
                                            href={chapterEditorHref({
                                                topicId: row.topic_id,
                                                objective: row.objective,
                                            })}
                                            className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                        >
                                            Write chapter
                                        </Link>
                                        <Link
                                            href={`/admin/knowledge-vault/topics/${row.topic_id}#handbook`}
                                            className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                        >
                                            Retry generation
                                        </Link>
                                    </>
                                )}
                                {row.state === 'pending' && (
                                    <Link
                                        href={`/admin/knowledge-vault/topics/${row.topic_id}#handbook`}
                                        className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                    >
                                        Generation controls
                                    </Link>
                                )}
                                {row.state === 'archived' && (
                                    <Link
                                        href={`/admin/knowledge-vault/settings?section=archive&chapter_id=${row.id}#chapter-${row.id}`}
                                        className="text-sm leading-5 font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4"
                                    >
                                        Restore
                                    </Link>
                                )}
                            </div>
                        </li>
                    ))}
                </ul>
            )}

            {pagination && pagination.last_page > 1 && (
                <nav aria-label="Chapter pages" className="flex items-center justify-between gap-3">
                    {pagination.page > 1 ? (
                        <Link href={chapterSettingsHref(q, pagination.page - 1)} className="text-sm text-vault-link">
                            Previous
                        </Link>
                    ) : (
                        <span className="text-sm text-muted-foreground">Previous</span>
                    )}
                    <span className="text-sm text-muted-foreground">
                        Page {pagination.page} of {pagination.last_page}
                    </span>
                    {pagination.page < pagination.last_page ? (
                        <Link href={chapterSettingsHref(q, pagination.page + 1)} className="text-sm text-vault-link">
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

export default function KnowledgeSettings({
    filters,
    pending_count,
    navigation,
    section,
    revision,
    categories,
    rows,
    subjects,
    subject_pagination,
    selected_subject,
    subject_targets,
    chapters,
    chapter_pagination,
    selected_chapter,
    chapter_objective,
    archive,
    archive_pagination,
    reindex,
    knowledge_conflict = null,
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

            {section === 'categories' && (
                <CategorySettings rows={rows} categories={categories} revision={revision} reindex={reindex} />
            )}
            {section === 'subjects' && (
                <SubjectSettings
                    subjects={subjects}
                    selectedSubject={selected_subject}
                    targets={subject_targets}
                    categories={rows.map((row) => ({ id: row.id, name: row.name }))}
                    revision={revision}
                    q={filters.q}
                    pagination={subject_pagination}
                    reindex={reindex}
                    conflict={knowledge_conflict}
                />
            )}
            {section === 'chapters' && (
                <ChapterSettings
                    chapters={chapters}
                    pagination={chapter_pagination}
                    selectedSubject={selected_subject}
                    subjects={subject_targets}
                    selectedChapter={selected_chapter}
                    initialObjective={chapter_objective}
                    q={filters.q}
                />
            )}
            {section === 'archive' && (
                <ArchiveSettings
                    rows={archive}
                    pagination={archive_pagination}
                    reindex={<ReindexSettings revision={revision} reindex={reindex} />}
                />
            )}
        </GuideLayout>
    );
}
