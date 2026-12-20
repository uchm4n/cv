import { Head, Link, router } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import type { FormEvent } from 'react';
import { useEffect, useRef, useState } from 'react';

import GuideLayout, { KnowledgePagination } from '@/components/admin/knowledge/GuideLayout';
import TopicList from '@/components/admin/knowledge/TopicList';
import { hasActiveFilters, knowledgeHref } from '@/components/admin/knowledge/types';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';
import type { IndexPage } from '@/types';

type BatchResult =
    | { kind: 'success'; remaining: number | null; component: string }
    | { kind: 'validation' }
    | { kind: 'http'; status: number }
    | { kind: 'network'; message: string }
    | { kind: 'cancelled' };

function postIndexBatch(): Promise<BatchResult> {
    return new Promise((resolve) => {
        let settled = false;
        const finish = (result: BatchResult) => {
            if (!settled) {
                settled = true;
                resolve(result);
            }
        };

        router.post(
            '/admin/knowledge-vault/indexes',
            {},
            {
                preserveScroll: true,
                preserveState: true,
                onSuccess: (page) => {
                    const raw = (page.props as { remaining?: unknown }).remaining;
                    finish({
                        kind: 'success',
                        remaining: typeof raw === 'number' ? raw : null,
                        component: page.component,
                    });
                },
                onError: () => finish({ kind: 'validation' }),
                onHttpException: (response) => finish({ kind: 'http', status: response.status }),
                onNetworkError: (error) => finish({ kind: 'network', message: error.message }),
                onCancel: () => finish({ kind: 'cancelled' }),
            },
        );
    });
}

function IndexSavedJobs({ remaining }: { remaining: number }) {
    const [running, setRunning] = useState(false);
    const [message, setMessage] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const mountedRef = useRef(true);
    const runningRef = useRef(false);
    const cancelledRef = useRef(false);

    useEffect(() => {
        mountedRef.current = true;
        return () => {
            mountedRef.current = false;
            cancelledRef.current = true;
        };
    }, []);

    useEffect(() => {
        if (!running) {
            return;
        }

        const stopOnNavigation = (event: { detail: { visit: { method: string; url: URL } } }) => {
            const visit = event.detail.visit;
            const isOwnBatch =
                visit.method.toLowerCase() === 'post' && visit.url.pathname === '/admin/knowledge-vault/indexes';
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

    async function runIndexing() {
        if (runningRef.current || remaining <= 0) {
            return;
        }

        runningRef.current = true;
        cancelledRef.current = false;
        setRunning(true);
        setError(null);
        setMessage(`Indexing saved jobs… ${remaining} remaining.`);
        let previous = remaining;

        try {
            while (!cancelledRef.current && mountedRef.current && previous > 0) {
                const result = await postIndexBatch();

                if (!mountedRef.current) {
                    return;
                }
                if (cancelledRef.current || result.kind === 'cancelled') {
                    setMessage('Indexing stopped.');
                    return;
                }
                if (result.kind !== 'success') {
                    if (result.kind === 'http') {
                        setError(
                            `Indexing failed (${result.status}). Retry to continue with the remaining saved jobs.`,
                        );
                    } else if (result.kind === 'network') {
                        setError(
                            `Indexing failed${result.message ? `: ${result.message}` : ''}. Retry to continue with the remaining saved jobs.`,
                        );
                    } else {
                        setError('Indexing could not be saved. Retry to continue with the remaining saved jobs.');
                    }
                    return;
                }
                if (result.remaining === null || result.component !== 'admin/Knowledge/Index') {
                    setError(
                        'Indexing stopped because the page state changed. Refresh and retry the remaining saved jobs.',
                    );
                    return;
                }
                if (result.remaining === 0) {
                    setMessage('Indexing complete. All saved jobs are indexed.');
                    return;
                }
                if (result.remaining >= previous) {
                    setError(
                        `Indexing made no progress with ${result.remaining} saved ${result.remaining === 1 ? 'job' : 'jobs'} remaining.`,
                    );
                    return;
                }

                previous = result.remaining;
                setMessage(`Indexing saved jobs… ${previous} remaining.`);
            }

            if (cancelledRef.current && mountedRef.current) {
                setMessage('Indexing stopped.');
            }
        } finally {
            runningRef.current = false;
            if (mountedRef.current) {
                setRunning(false);
            }
        }
    }

    return (
        <div className="space-y-2">
            {remaining > 0 && (
                <div className="rounded-lg border border-vault-rule/50 bg-vault-callout px-4 py-3 text-vault-callout-foreground">
                    <p className="text-base leading-7">
                        {remaining === 1 ? '1 saved job has' : `${remaining} saved jobs have`} not been indexed yet.
                        Indexing uses local parsing only and never calls AI.
                    </p>
                    <div className="mt-3">
                        <Button
                            type="button"
                            size="sm"
                            onClick={() => void runIndexing()}
                            disabled={running}
                            aria-busy={running}
                        >
                            {running && <Loader2 className="animate-spin" aria-hidden="true" />}
                            {running ? 'Indexing…' : 'Index saved jobs'}
                        </Button>
                    </div>
                </div>
            )}
            {message && (
                <p role="status" aria-live="polite" className="text-sm leading-5 text-muted-foreground">
                    {message}
                </p>
            )}
            {error && (
                <p
                    role="alert"
                    className="rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm leading-5 text-destructive"
                >
                    {error}
                </p>
            )}
        </div>
    );
}

const scopeLinkClass = (active: boolean) =>
    cn(
        'rounded-md border px-3 py-1.5 text-sm leading-5 transition-colors',
        active
            ? 'border-vault-rule bg-vault-callout font-semibold text-vault-callout-foreground'
            : 'border-border text-muted-foreground hover:border-vault-rule/60 hover:text-vault-link',
    );

const inlineLinkClass =
    'rounded-sm font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4 transition-colors hover:text-vault-link-hover';

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring';

export default function KnowledgeIndex({
    filters,
    remaining,
    pending_count,
    navigation,
    topics,
    pagination,
}: IndexPage) {
    const [q, setQ] = useState(filters.q);
    const [category, setCategory] = useState(filters.category);
    const [company, setCompany] = useState(filters.company);
    const [role, setRole] = useState(filters.role);

    useEffect(() => {
        setQ(filters.q);
        setCategory(filters.category);
        setCompany(filters.company);
        setRole(filters.role);
    }, [filters.q, filters.category, filters.company, filters.role]);

    const categories = Array.from(
        new Set([
            ...navigation.categories.map((item) => item.name),
            ...topics.map((topic) => topic.category),
            ...(filters.category ? [filters.category] : []),
        ]),
    );
    const activeFilters = hasActiveFilters(filters);
    const clearFiltersHref = knowledgeHref('/admin/knowledge-vault', {
        q: '',
        category: '',
        company: '',
        role: '',
        scope: filters.scope,
    });
    const demandHref = knowledgeHref('/admin/knowledge-vault', { ...filters, scope: 'demand' });
    const allSubjectsHref = knowledgeHref('/admin/knowledge-vault', { ...filters, scope: 'all' });
    const suggestionsHref = knowledgeHref('/admin/knowledge-vault/suggestions', filters, { includeQ: false });

    function submitFilters(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        const nextFilters = {
            q: q.trim(),
            category,
            company: company.trim(),
            role: role.trim(),
            scope: filters.scope,
        };
        router.get(knowledgeHref('/admin/knowledge-vault', nextFilters), {}, { preserveState: true });
    }

    return (
        <GuideLayout navigation={navigation} filters={filters} pending_count={pending_count}>
            <Head title="Knowledge Vault" />

            <header>
                <h1 className="text-[30px] leading-9 font-semibold tracking-tight sm:text-[40px] sm:leading-[44px]">
                    Knowledge Vault
                </h1>
                <p className="mt-3 text-base leading-7 text-muted-foreground">
                    See which subjects keep appearing in the jobs you evaluated, with each employer's exact words and
                    where to start learning.
                </p>
            </header>

            <div className="mt-5 space-y-3">
                <IndexSavedJobs remaining={remaining} />
                <div
                    className={cn(
                        'rounded-lg border px-4 py-3 text-sm leading-5',
                        pending_count > 0
                            ? 'border-vault-rule/50 bg-vault-callout text-vault-callout-foreground'
                            : 'border-border bg-card/50 text-muted-foreground',
                    )}
                >
                    {pending_count === 0
                        ? 'No pending suggestions or disputed matches.'
                        : pending_count === 1
                          ? '1 pending suggestion or disputed match needs review.'
                          : `${pending_count} pending suggestions or disputed matches need review.`}{' '}
                    <Link
                        href={suggestionsHref}
                        className={cn(inlineLinkClass, pending_count > 0 && 'text-vault-callout-foreground')}
                    >
                        {pending_count > 0 ? 'Review suggestions' : 'Open suggestions'}
                    </Link>
                </div>
            </div>

            <section aria-labelledby="browse-heading" className="mt-8">
                <h2 id="browse-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Browse subjects
                </h2>
                <p className="mt-1 text-sm leading-5 text-muted-foreground">
                    {filters.scope === 'all'
                        ? 'All accepted subjects, including foundational subjects with no employer demand yet.'
                        : 'Subjects mentioned in evaluated jobs, ranked by distinct postings.'}
                </p>

                <div className="mt-3 flex flex-wrap items-center gap-2" role="group" aria-label="Subject scope">
                    <Link
                        href={demandHref}
                        aria-current={filters.scope === 'demand' ? 'page' : undefined}
                        className={scopeLinkClass(filters.scope === 'demand')}
                    >
                        In evaluated jobs
                    </Link>
                    <Link
                        href={allSubjectsHref}
                        aria-current={filters.scope === 'all' ? 'page' : undefined}
                        className={scopeLinkClass(filters.scope === 'all')}
                    >
                        All subjects
                    </Link>
                </div>

                <form
                    onSubmit={submitFilters}
                    className="mt-4 space-y-3 rounded-lg border border-border bg-card/50 p-4"
                >
                    <div className="grid gap-3 sm:grid-cols-2">
                        <div className="space-y-1.5 sm:col-span-2">
                            <label htmlFor="knowledge-filter-q" className="text-sm leading-5 font-medium">
                                Search subjects
                            </label>
                            <Input
                                id="knowledge-filter-q"
                                type="search"
                                value={q}
                                onChange={(event) => setQ(event.target.value)}
                                placeholder="Canonical names or aliases"
                            />
                        </div>
                        <div className="space-y-1.5">
                            <label htmlFor="knowledge-filter-category" className="text-sm leading-5 font-medium">
                                Category
                            </label>
                            <select
                                id="knowledge-filter-category"
                                value={category}
                                onChange={(event) => setCategory(event.target.value)}
                                className={selectClass}
                            >
                                <option value="">All categories</option>
                                {categories.map((item) => (
                                    <option key={item} value={item}>
                                        {item}
                                    </option>
                                ))}
                            </select>
                        </div>
                        <div className="space-y-1.5">
                            <label htmlFor="knowledge-filter-company" className="text-sm leading-5 font-medium">
                                Company
                            </label>
                            <Input
                                id="knowledge-filter-company"
                                value={company}
                                onChange={(event) => setCompany(event.target.value)}
                                placeholder="e.g. Acme"
                            />
                        </div>
                        <div className="space-y-1.5">
                            <label htmlFor="knowledge-filter-role" className="text-sm leading-5 font-medium">
                                Role
                            </label>
                            <Input
                                id="knowledge-filter-role"
                                value={role}
                                onChange={(event) => setRole(event.target.value)}
                                placeholder="e.g. Backend Engineer"
                            />
                        </div>
                    </div>
                    <div className="flex flex-wrap items-center gap-3">
                        <Button type="submit" size="sm">
                            Apply filters
                        </Button>
                        {activeFilters && (
                            <Link href={clearFiltersHref} className={cn(inlineLinkClass, 'text-sm leading-5')}>
                                Clear filters
                            </Link>
                        )}
                    </div>
                </form>
            </section>

            <section aria-labelledby="subjects-heading" className="mt-8">
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                    <h2 id="subjects-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                        Subjects
                    </h2>
                    <span className="text-sm leading-5 text-muted-foreground">
                        {pagination.total} {pagination.total === 1 ? 'subject' : 'subjects'}
                    </span>
                </div>

                {topics.length > 0 ? (
                    <>
                        <div className="mt-4">
                            <TopicList
                                topics={topics}
                                hrefFor={(topic) => knowledgeHref(`/admin/knowledge-vault/topics/${topic.id}`, filters)}
                            />
                        </div>
                        <KnowledgePagination
                            pagination={pagination}
                            path="/admin/knowledge-vault"
                            filters={filters}
                            label="Subjects pages"
                        />
                    </>
                ) : (
                    <div className="mt-4 rounded-lg border border-dashed border-border px-4 py-6 text-base leading-7">
                        {activeFilters ? (
                            <>
                                <p className="font-medium">No subjects match these filters.</p>
                                <p className="mt-1 text-muted-foreground">
                                    Try a different search or clear the filters to see subjects in evaluated jobs.
                                </p>
                                <div className="mt-3 flex flex-wrap gap-3 text-sm leading-5">
                                    <Link href={clearFiltersHref} className={inlineLinkClass}>
                                        Clear filters
                                    </Link>
                                    {filters.scope === 'demand' && (
                                        <Link
                                            href={knowledgeHref('/admin/knowledge-vault', {
                                                ...filters,
                                                scope: 'all',
                                            })}
                                            className={inlineLinkClass}
                                        >
                                            Include subjects without demand
                                        </Link>
                                    )}
                                </div>
                            </>
                        ) : remaining > 0 ? (
                            <>
                                <p className="font-medium">No indexed employer demand yet.</p>
                                <p className="mt-1 text-muted-foreground">
                                    Index your saved jobs above using local parsing. No AI call is made and no jobs are
                                    rescored.
                                </p>
                            </>
                        ) : (
                            <>
                                <p className="font-medium">No employer demand yet.</p>
                                <p className="mt-1 text-muted-foreground">
                                    Evaluate a job from Scheduled scans or a scan run. Once evaluated, the subjects it
                                    asks for appear here with the employer's exact words.
                                </p>
                                <div className="mt-3 flex flex-wrap gap-3 text-sm leading-5">
                                    <Link href="/admin/scheduled-scans" className={inlineLinkClass}>
                                        Open Scheduled scans
                                    </Link>
                                    <Link href="/admin" className={inlineLinkClass}>
                                        Go to Dashboard
                                    </Link>
                                    {filters.scope === 'demand' && (
                                        <Link
                                            href={knowledgeHref('/admin/knowledge-vault', {
                                                ...filters,
                                                scope: 'all',
                                            })}
                                            className={inlineLinkClass}
                                        >
                                            Browse all subjects
                                        </Link>
                                    )}
                                </div>
                            </>
                        )}
                    </div>
                )}
            </section>
        </GuideLayout>
    );
}
