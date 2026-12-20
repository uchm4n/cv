import { Form, Head, Link, usePage } from '@inertiajs/react';
import type { MouseEvent } from 'react';
import { useEffect, useRef, useState } from 'react';

import CategorySelect from '@/components/admin/knowledge/CategorySelect';
import GuideLayout, { KnowledgePagination, SavedPassage } from '@/components/admin/knowledge/GuideLayout';
import Handbook from '@/components/admin/knowledge/Handbook';
import {
    companiesLabel,
    filterSummary,
    formatKnowledgeDate,
    intentLabel,
    knowledgeHref,
    postingsLabel,
} from '@/components/admin/knowledge/types';
import PipelineDetailSheet from '@/components/admin/scan-map/PipelineDetailSheet';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import type { SharedData, ShowPage } from '@/types';

const inlineLinkClass =
    'rounded-sm font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4 transition-colors hover:text-vault-link-hover';

const sectionHeadingClass = 'text-2xl leading-8 font-semibold tracking-tight';

const buckets: { key: keyof ShowPage['topic']['counts']; label: string }[] = [
    { key: 'required', label: 'Required' },
    { key: 'alternative', label: 'Alternative' },
    { key: 'preferred', label: 'Preferred' },
    { key: 'responsibility', label: 'Responsibility' },
];

function isHttps(url: string): boolean {
    return url.startsWith('https://');
}

export default function KnowledgeShow({
    categories,
    filters,
    remaining,
    pending_count,
    navigation,
    topic,
    evidence,
    paths,
    resources,
    pagination,
    ai_configured,
    outline,
    chapters,
    chapter,
}: ShowPage) {
    const { auth } = usePage<SharedData>().props;
    const userId = auth.user?.id ?? 0;
    const [openPipelineId, setOpenPipelineId] = useState<number | null>(null);
    const openerRef = useRef<HTMLButtonElement | null>(null);
    const restoreFrameRef = useRef<number | null>(null);
    const restoreTimerRef = useRef<number | null>(null);

    const clearRestore = () => {
        if (restoreFrameRef.current !== null) {
            window.cancelAnimationFrame(restoreFrameRef.current);
            restoreFrameRef.current = null;
        }
        if (restoreTimerRef.current !== null) {
            window.clearTimeout(restoreTimerRef.current);
            restoreTimerRef.current = null;
        }
    };

    useEffect(() => {
        clearRestore();
        setOpenPipelineId(null);
    }, [topic.id]);

    useEffect(() => clearRestore, []);

    function openJob(button: HTMLButtonElement, pipelineId: number) {
        clearRestore();
        openerRef.current = button;
        setOpenPipelineId(pipelineId);
    }

    function handleSheetOpenChange(open: boolean) {
        if (open) {
            return;
        }

        const opener = openerRef.current;
        setOpenPipelineId(null);
        clearRestore();
        const restoreFocus = () => opener?.focus({ preventScroll: true });
        restoreFrameRef.current = window.requestAnimationFrame(restoreFocus);
        restoreTimerRef.current = window.setTimeout(restoreFocus, 350);
    }

    const activeFilters = filterSummary(filters);
    const topicPath = `/admin/knowledge-vault/topics/${topic.id}`;

    return (
        <GuideLayout
            navigation={navigation}
            filters={filters}
            pending_count={pending_count}
            chapters={chapters}
            activeChapterId={chapter?.id ?? null}
        >
            <Head title={`${topic.name} · Knowledge Vault`} />

            <nav aria-label="Breadcrumb" className="text-sm leading-5 text-muted-foreground">
                <ol className="flex flex-wrap items-center gap-1.5">
                    <li>
                        <Link
                            href={knowledgeHref('/admin/knowledge-vault', filters, { includeQ: false })}
                            className="rounded-sm underline decoration-vault-rule/50 underline-offset-4 hover:text-vault-link"
                        >
                            Knowledge Vault
                        </Link>
                    </li>
                    <li aria-hidden="true">/</li>
                    <li>
                        <Link
                            href={knowledgeHref(
                                '/admin/knowledge-vault',
                                { ...filters, category: topic.category },
                                { includeQ: false },
                            )}
                            className="rounded-sm underline decoration-vault-rule/50 underline-offset-4 hover:text-vault-link"
                        >
                            {topic.category}
                        </Link>
                    </li>
                    <li aria-hidden="true">/</li>
                    <li aria-current="page" className="text-foreground">
                        {topic.name}
                    </li>
                </ol>
            </nav>

            <header className="mt-4">
                <h1 className="text-[30px] leading-9 font-semibold tracking-tight sm:text-[40px] sm:leading-[44px]">
                    {topic.name}
                </h1>
                <Form
                    key={topic.id}
                    action={topicPath}
                    method="patch"
                    options={{ preserveScroll: true }}
                    className="mt-3 flex flex-wrap items-center gap-2"
                >
                    {({ processing, errors, recentlySuccessful }) => (
                        <>
                            <CategorySelect
                                topic={topic}
                                categories={categories}
                                disabled={processing}
                                errorId={errors.category ? 'category-error' : undefined}
                            />
                            <Button type="submit" size="sm" disabled={processing}>
                                {processing ? 'Saving…' : 'Save category'}
                            </Button>
                            {errors.category && (
                                <span id="category-error" role="alert" className="text-sm text-destructive">
                                    {errors.category}
                                </span>
                            )}
                            {recentlySuccessful && <span role="status">Category saved.</span>}
                        </>
                    )}
                </Form>
                <p className="mt-3 text-base leading-7 text-muted-foreground">
                    {postingsLabel(topic.counts.postings)} · {companiesLabel(topic.counts.companies)}
                </p>
                <dl className="mt-3 grid grid-cols-2 gap-x-4 gap-y-2 border-y border-border/60 py-3 text-sm leading-5 sm:grid-cols-4">
                    {buckets.map((bucket) => (
                        <div key={bucket.key} className="flex items-baseline justify-between gap-2 sm:block">
                            <dt className="text-muted-foreground">{bucket.label}</dt>
                            <dd className="font-semibold tabular-nums text-foreground">{topic.counts[bucket.key]}</dd>
                        </div>
                    ))}
                </dl>
            </header>

            {activeFilters.length > 0 && (
                <div className="mt-4 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg border border-vault-rule/40 bg-vault-callout px-4 py-2 text-sm leading-5 text-vault-callout-foreground">
                    <span>Filtered by {activeFilters.join(' · ')}</span>
                    <Link href={topicPath} className={cn(inlineLinkClass, 'text-vault-callout-foreground')}>
                        Reset filters
                    </Link>
                </div>
            )}

            {remaining > 0 && (
                <p className="mt-4 rounded-lg border border-vault-rule/50 bg-vault-callout px-4 py-3 text-sm leading-5 text-vault-callout-foreground">
                    {remaining === 1 ? '1 saved job has' : `${remaining} saved jobs have`} not been indexed yet.{' '}
                    <Link
                        href={knowledgeHref('/admin/knowledge-vault', filters, { includeQ: false })}
                        className={cn(inlineLinkClass, 'text-vault-callout-foreground')}
                    >
                        Index saved jobs
                    </Link>
                </p>
            )}

            <nav aria-label="On this page" className="mt-5 border-y border-border/70 py-3 text-sm leading-5">
                <p className="font-semibold text-foreground">On this page</p>
                <ul className="mt-2 flex flex-wrap gap-x-4 gap-y-1">
                    <li>
                        <a href="#employers" className={inlineLinkClass}>
                            Employers
                        </a>
                    </li>
                    <li>
                        <a href="#learning-paths" className={inlineLinkClass}>
                            Learning paths
                        </a>
                    </li>
                    <li>
                        <a href="#handbook" className={inlineLinkClass}>
                            Handbook
                        </a>
                    </li>
                    <li>
                        <a href="#resources" className={inlineLinkClass}>
                            Resources
                        </a>
                    </li>
                </ul>
            </nav>

            <section id="employers" aria-labelledby="employers-heading" className="mt-10 scroll-mt-6">
                <h2 id="employers-heading" className={sectionHeadingClass}>
                    What employers ask for
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Quotes come from the saved posting at evaluation time, not from a live page.
                </p>

                {evidence.length > 0 ? (
                    <div className="mt-4">
                        {evidence.map((row) => (
                            <article
                                key={row.pipeline_id}
                                className="border-t border-border/70 py-6 first:border-t-0 first:pt-0"
                            >
                                <header className="flex flex-wrap items-center gap-x-3 gap-y-1">
                                    <Badge
                                        variant="outline"
                                        className="border-vault-rule/60 bg-vault-callout text-vault-callout-foreground"
                                    >
                                        {intentLabel(row.intent)}
                                    </Badge>
                                    <h3 className="text-base leading-7 font-semibold">
                                        {row.company || 'Unknown company'}
                                        <span className="font-normal text-muted-foreground">
                                            {' '}
                                            · {row.title || 'Unknown role'}
                                        </span>
                                    </h3>
                                    <time
                                        dateTime={row.evaluated_at}
                                        title={row.evaluated_at}
                                        className="text-sm leading-5 text-muted-foreground"
                                    >
                                        {formatKnowledgeDate(row.evaluated_at)}
                                    </time>
                                </header>

                                <div className="mt-3 space-y-3">
                                    {row.passages.map((passage, index) => (
                                        <SavedPassage key={`${row.pipeline_id}-${index}`} passage={passage} />
                                    ))}
                                </div>

                                <div className="mt-3">
                                    <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        onClick={(event: MouseEvent<HTMLButtonElement>) =>
                                            openJob(event.currentTarget, row.pipeline_id)
                                        }
                                    >
                                        View job
                                    </Button>
                                </div>
                            </article>
                        ))}
                        <KnowledgePagination
                            pagination={pagination}
                            path={topicPath}
                            filters={filters}
                            label="Employer evidence pages"
                        />
                    </div>
                ) : (
                    <div className="mt-4 rounded-lg border border-dashed border-border px-4 py-6 text-base leading-7">
                        {activeFilters.length > 0 ? (
                            <>
                                <p className="font-medium">No employer evidence matches these filters.</p>
                                <p className="mt-1 text-muted-foreground">
                                    Reset the filters to see all employer evidence for {topic.name}.
                                </p>
                                <Link
                                    href={topicPath}
                                    className={cn(inlineLinkClass, 'mt-3 inline-block text-sm leading-5')}
                                >
                                    Reset filters
                                </Link>
                            </>
                        ) : (
                            <>
                                <p className="font-medium">No employer demand recorded for this subject yet.</p>
                                <p className="mt-1 text-muted-foreground">
                                    Foundational subjects appear here before any evaluated job mentions them.
                                </p>
                            </>
                        )}
                    </div>
                )}
            </section>

            <section
                id="learning-paths"
                aria-labelledby="learning-paths-heading"
                className="mt-10 scroll-mt-6 border-t border-border/70 pt-6"
            >
                <h2 id="learning-paths-heading" className={sectionHeadingClass}>
                    Learning paths
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Foundational subjects to study before this topic. These curated paths are separate from employer
                    evidence.
                </p>

                {paths.length > 0 ? (
                    <ol className="mt-4 space-y-4">
                        {paths.map((path, pathIndex) => (
                            <li key={path.map((node) => node.id).join('-')}>
                                <p className="text-sm leading-5 font-medium text-muted-foreground">
                                    Foundational path {pathIndex + 1}
                                </p>
                                <ol className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-base leading-7">
                                    {path.map((node, nodeIndex) => (
                                        <li key={node.id} className="flex items-center gap-2">
                                            {nodeIndex > 0 && (
                                                <span aria-hidden="true" className="text-muted-foreground">
                                                    →
                                                </span>
                                            )}
                                            {node.id === topic.id ? (
                                                <span aria-current="page" className="font-semibold text-foreground">
                                                    {node.name}
                                                </span>
                                            ) : (
                                                <Link
                                                    href={knowledgeHref(
                                                        `/admin/knowledge-vault/topics/${node.id}`,
                                                        filters,
                                                        { includeQ: false },
                                                    )}
                                                    className={inlineLinkClass}
                                                >
                                                    {node.name}
                                                </Link>
                                            )}
                                        </li>
                                    ))}
                                </ol>
                            </li>
                        ))}
                    </ol>
                ) : (
                    <p className="mt-4 text-base leading-7 text-muted-foreground">
                        No foundational learning path is defined for this subject yet.
                    </p>
                )}
            </section>

            <section
                id="handbook"
                aria-labelledby="handbook-heading"
                className="mt-10 scroll-mt-6 border-t border-border/70 pt-6"
            >
                <h2 id="handbook-heading" className={sectionHeadingClass}>
                    Handbook
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    On-request outlines and saved lessons for {topic.name}. AI-generated material is marked with its
                    model and date, and saved chapters remain readable without an AI key.
                </p>
                <Handbook
                    topicId={topic.id}
                    outline={outline}
                    chapters={chapters}
                    chapter={chapter}
                    aiConfigured={ai_configured}
                    filters={filters}
                    resources={resources}
                    topicPath={topicPath}
                    topicName={topic.name}
                />
            </section>

            <section
                id="resources"
                aria-labelledby="resources-heading"
                className="mt-10 scroll-mt-6 border-t border-border/70 pt-6"
            >
                <h2 id="resources-heading" className={sectionHeadingClass}>
                    Resources
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Curated external documentation and learning material.
                </p>

                {resources.length > 0 ? (
                    <ul className="mt-4 space-y-3">
                        {resources.map((resource) => (
                            <li key={resource.id} className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
                                {isHttps(resource.url) ? (
                                    <a
                                        href={resource.url}
                                        target="_blank"
                                        rel="noreferrer"
                                        className={cn(inlineLinkClass, 'break-words')}
                                    >
                                        {resource.title}
                                        <span className="sr-only"> (opens in a new tab)</span>
                                    </a>
                                ) : (
                                    <span className="text-base leading-7 font-medium text-foreground">
                                        {resource.title}
                                    </span>
                                )}
                                <span className="text-sm leading-5 text-muted-foreground">{resource.kind}</span>
                            </li>
                        ))}
                    </ul>
                ) : (
                    <p className="mt-4 text-base leading-7 text-muted-foreground">
                        No curated resources for this subject yet.
                    </p>
                )}
            </section>

            <PipelineDetailSheet
                pipelineId={openPipelineId}
                userId={userId}
                hasActiveRun={false}
                open={openPipelineId !== null}
                allowRescan={false}
                onOpenChange={handleSheetOpenChange}
            />
        </GuideLayout>
    );
}
