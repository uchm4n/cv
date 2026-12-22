import { InfiniteScroll } from '@inertiajs/react';
import { ChevronDown, ChevronUp, Loader2 } from 'lucide-react';
import type { MouseEvent } from 'react';
import { useEffect, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import type { EvidenceRow, KnowledgeFilters, TitleMatchRow, TitleMatches } from '@/types';

import { KnowledgePagination, SavedPassage } from './GuideLayout';
import { formatKnowledgeDate, intentLabel, postingsLabel } from './types';

const PREVIEW_COUNT = 3;

interface EmployerEvidenceProps {
    total: number;
    rows: EvidenceRow[];
    filters: KnowledgeFilters;
    topicPath: string;
    onOpenJob: (button: HTMLButtonElement, pipelineId: number) => void;
}

function EvidenceArticle({
    row,
    onOpenJob,
}: {
    row: EvidenceRow;
    onOpenJob: (button: HTMLButtonElement, pipelineId: number) => void;
}) {
    return (
        <article className="border-t border-border/70 py-6 first:border-t-0 first:pt-0">
            <header className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <Badge
                    variant="outline"
                    className="border-vault-rule/60 bg-vault-callout text-vault-callout-foreground"
                >
                    {intentLabel(row.intent)}
                </Badge>
                <h3 className="text-base leading-7 font-semibold">
                    {row.company || 'Unknown company'}
                    <span className="font-normal text-muted-foreground"> · {row.title || 'Unknown role'}</span>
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
                    onClick={(event: MouseEvent<HTMLButtonElement>) => onOpenJob(event.currentTarget, row.pipeline_id)}
                >
                    View job
                </Button>
            </div>
        </article>
    );
}

function TitleOnlyArticle({
    row,
    onOpenJob,
}: {
    row: TitleMatchRow;
    onOpenJob: (button: HTMLButtonElement, pipelineId: number) => void;
}) {
    return (
        <article className="border-t border-border/70 py-6 first:border-t-0 first:pt-0">
            <header className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <h3 className="text-base leading-7 font-semibold">
                    {row.company || 'Unknown company'}
                    <span className="font-normal text-muted-foreground"> · {row.title || 'Unknown role'}</span>
                </h3>
                <time
                    dateTime={row.evaluated_at}
                    title={row.evaluated_at}
                    className="text-sm leading-5 text-muted-foreground"
                >
                    {formatKnowledgeDate(row.evaluated_at)}
                </time>
            </header>
            <div className="mt-3">
                <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={(event: MouseEvent<HTMLButtonElement>) => onOpenJob(event.currentTarget, row.pipeline_id)}
                >
                    View job
                </Button>
            </div>
        </article>
    );
}

export function TitleOnlyMatches({
    matches,
    filters,
    topicPath,
    onOpenJob,
    otherPages,
}: {
    matches: TitleMatches;
    filters: KnowledgeFilters;
    topicPath: string;
    onOpenJob: (button: HTMLButtonElement, pipelineId: number) => void;
    otherPages?: { page?: number; dispute_page?: number };
}) {
    return (
        <section
            id="title-only-matches"
            aria-labelledby="title-only-matches-heading"
            className="mt-10 scroll-mt-6 border-t border-border/70 pt-6"
        >
            <h2 id="title-only-matches-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                Title-only matches
            </h2>
            <p className="mt-2 text-base leading-7 text-muted-foreground">
                Saved postings that mention this subject only in the job title, without description evidence.
            </p>
            {matches.rows.length > 0 ? (
                <div className="mt-4">
                    {matches.rows.map((row) => (
                        <TitleOnlyArticle key={row.pipeline_id} row={row} onOpenJob={onOpenJob} />
                    ))}
                </div>
            ) : (
                <p className="mt-4 text-base leading-7 text-muted-foreground">No title-only matches on this page.</p>
            )}
            <KnowledgePagination
                pagination={matches.pagination}
                path={topicPath}
                filters={filters}
                label="Title-only matches pages"
                pageParam="title_page"
                otherPages={otherPages}
            />
        </section>
    );
}

export default function EmployerEvidence({ total, rows, filters, topicPath, onOpenJob }: EmployerEvidenceProps) {
    const [expanded, setExpanded] = useState(false);
    const [mountedPanel, setMountedPanel] = useState(false);
    const [loadError, setLoadError] = useState<string | null>(null);
    const scrollRef = useRef<HTMLDivElement>(null);
    const savedScrollTop = useRef(0);
    const collapseRef = useRef<HTMLButtonElement>(null);
    const viewAllRef = useRef<HTMLButtonElement>(null);
    const scopeKey = `${topicPath}|${filters.q}|${filters.category}|${filters.company}|${filters.role}`;
    const previousScope = useRef(scopeKey);

    useEffect(() => {
        if (previousScope.current === scopeKey) {
            return;
        }
        previousScope.current = scopeKey;
        savedScrollTop.current = 0;
        setExpanded(false);
        setLoadError(null);
    }, [scopeKey]);

    useEffect(() => {
        if (!expanded) {
            return;
        }
        const frame = window.requestAnimationFrame(() => {
            if (scrollRef.current) {
                scrollRef.current.scrollTop = savedScrollTop.current;
            }
            collapseRef.current?.focus();
        });
        return () => window.cancelAnimationFrame(frame);
    }, [expanded]);

    function expand() {
        setMountedPanel(true);
        setExpanded(true);
    }

    function collapse() {
        savedScrollTop.current = scrollRef.current?.scrollTop ?? 0;
        setExpanded(false);
        window.requestAnimationFrame(() => viewAllRef.current?.focus());
    }

    const preview = rows.slice(0, PREVIEW_COUNT);
    const errorMessage = 'Could not load more postings. Check your connection and try again.';

    return (
        <>
            {!expanded && (
                <div className="mt-4">
                    <div>
                        {preview.map((row) => (
                            <EvidenceArticle key={row.pipeline_id} row={row} onOpenJob={onOpenJob} />
                        ))}
                    </div>
                    {total > PREVIEW_COUNT && (
                        <div className="mt-4 flex justify-center border-t border-border/70 pt-4">
                            <Button
                                ref={viewAllRef}
                                type="button"
                                variant="outline"
                                onClick={expand}
                                aria-expanded="false"
                                aria-controls="employer-evidence-panel"
                            >
                                View all {total} postings
                                <ChevronDown className="size-4" aria-hidden="true" />
                            </Button>
                        </div>
                    )}
                </div>
            )}

            <div
                id="employer-evidence-panel"
                className={expanded ? 'mt-4 overflow-hidden rounded-xl border border-border bg-card/40' : 'hidden'}
            >
                {mountedPanel && (
                    <div ref={scrollRef} className="max-h-[65vh] overflow-y-auto overscroll-contain">
                        <div className="sticky top-0 z-10 flex flex-wrap items-center justify-between gap-3 border-b border-border/70 bg-background/95 px-4 py-3 backdrop-blur">
                            <p role="status" aria-live="polite" className="text-sm leading-5 text-muted-foreground">
                                Showing {rows.length} of {postingsLabel(total)}
                            </p>
                            <Button
                                ref={collapseRef}
                                type="button"
                                variant="outline"
                                size="sm"
                                onClick={collapse}
                                aria-controls="employer-evidence-panel"
                                aria-expanded="true"
                            >
                                Collapse
                                <ChevronUp className="size-4" aria-hidden="true" />
                            </Button>
                        </div>
                        <InfiniteScroll
                            key={scopeKey}
                            data="evidence"
                            onlyNext
                            preserveUrl
                            buffer={300}
                            className="px-4 pt-4"
                            params={{
                                onStart: () => setLoadError(null),
                                onHttpException: () => {
                                    setLoadError(errorMessage);
                                    return false;
                                },
                                onNetworkError: () => {
                                    setLoadError(errorMessage);
                                    return false;
                                },
                            }}
                            next={({ loading, fetch, hasMore }) => (
                                <div className="px-4 pt-2 pb-4">
                                    {loadError && (
                                        <p
                                            role="alert"
                                            className="mb-3 rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm leading-5 text-destructive"
                                        >
                                            {loadError}
                                        </p>
                                    )}
                                    {hasMore ? (
                                        <div className="flex justify-center">
                                            <Button type="button" variant="outline" onClick={fetch} disabled={loading}>
                                                {loading && (
                                                    <Loader2 className="size-4 animate-spin" aria-hidden="true" />
                                                )}
                                                {loading ? 'Loading more…' : 'Load more'}
                                            </Button>
                                        </div>
                                    ) : (
                                        <p className="text-center text-sm leading-5 text-muted-foreground">
                                            You&apos;ve reached the end.
                                        </p>
                                    )}
                                </div>
                            )}
                        >
                            {rows.map((row) => (
                                <EvidenceArticle key={row.pipeline_id} row={row} onOpenJob={onOpenJob} />
                            ))}
                        </InfiniteScroll>
                    </div>
                )}
            </div>
        </>
    );
}
