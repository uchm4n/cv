import { useConnectionStatus, useEcho } from '@laravel/echo-react';
import { Link, router, usePage } from '@inertiajs/react';
import { Check, Download, ExternalLink, FileText, Loader2, Mail, RotateCcw, Send, Sparkles } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';

import MetadataValues from '@/components/admin/scheduled-scans/MetadataValues';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { realtimeChannel } from '@/lib/realtime';
import { cn, xsrfToken, truncateText } from '@/lib/utils';
import { Highlighted, MARK_CLASS, tagPattern } from '@/components/admin/scheduled-scans/columns';
import type { ApplyRunCard, ApplyRunFrame, PipelineDetail, SharedData } from '@/types';

import { canTailor } from './helpers';
import { shouldRefreshOnReconnect } from './scan-run-helpers';

interface PipelineDetailSheetProps {
    pipelineId: number | null;
    userId: number;
    hasActiveRun: boolean;
    open: boolean;
    applyBlocked?: boolean;
    applyBlockedLabel?: string;
    allowRescan?: boolean;
    onEvaluate?: (pipelineId: number) => void | Promise<void>;
    evaluating?: boolean;
    onOpenChange: (open: boolean) => void;
}

const decisionLabel: Record<string, string> = {
    apply: 'Apply',
    consider: 'Consider',
    research_first: 'Research first',
    skip: 'Skip',
};

const applyRunStatusLabel: Record<string, string> = {
    queued: 'Queued',
    running: 'Working',
    needs_human: 'Needs you',
    ready: 'Ready',
    failed: 'Failed',
    cancelled: 'Cancelled',
};

function applyRunStatusClass(status: string): string {
    switch (status) {
        case 'running':
            return 'border-sky-300/60 bg-sky-50 text-sky-950 dark:border-sky-700/50 dark:bg-sky-950/30 dark:text-sky-100';
        case 'needs_human':
            return 'border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100';
        case 'ready':
            return 'border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100';
        case 'failed':
            return 'border-destructive/30 bg-destructive/10 text-destructive';
        default:
            return 'border-border bg-muted/60 text-muted-foreground';
    }
}

function timestamp(value: string | null): string {
    return value ? new Date(value).toLocaleString() : '—';
}

const sectionClass = 'border-t border-border/60 pt-5';
const sectionTitleClass = 'mb-2 text-sm font-semibold tracking-tight text-foreground';

function isPlainHtmlFragment(html: string): boolean {
    return !/<(?:p|div|br|li|ul|ol|h[1-6]|blockquote|pre)\b/i.test(html);
}

function List({ title, items }: { title: string; items: string[] }) {
    if (items.length === 0) {
        return null;
    }

    return (
        <section className={sectionClass}>
            <h3 className={sectionTitleClass}>{title}</h3>
            <ul className="list-disc space-y-1.5 pl-5 text-sm leading-relaxed text-foreground/80 marker:text-muted-foreground">
                {items.map((item) => (
                    <li key={item}>{item}</li>
                ))}
            </ul>
        </section>
    );
}

export default function PipelineDetailSheet({
    pipelineId,
    userId,
    hasActiveRun,
    open,
    applyBlocked = false,
    applyBlockedLabel,
    allowRescan = true,
    onEvaluate,
    evaluating = false,
    onOpenChange,
}: PipelineDetailSheetProps) {
    const [detail, setDetail] = useState<PipelineDetail | null>(null);
    const [loading, setLoading] = useState(false);
    const [tailoring, setTailoring] = useState(false);
    const [evalPending, setEvalPending] = useState(false);
    const [writingCoverLetter, setWritingCoverLetter] = useState(false);
    const [applying, setApplying] = useState(false);
    const [run, setRun] = useState<ApplyRunCard | null>(null);
    const [error, setError] = useState<string | null>(null);
    const currentPipelineId = useRef(pipelineId);
    const errorRef = useRef<HTMLParagraphElement>(null);
    const descriptionRef = useRef<HTMLDivElement>(null);
    const connection = useConnectionStatus();
    const previousConnection = useRef(connection);
    const { serverMode, realtime_audience } = usePage<SharedData>().props;
    const active = run !== null && ['queued', 'running', 'needs_human'].includes(run.status);

    useEffect(() => {
        currentPipelineId.current = pipelineId;
        setWritingCoverLetter(false);
        setApplying(false);
        setEvalPending(false);
        setRun(null);
    }, [pipelineId]);

    useEffect(() => {
        if (error) {
            errorRef.current?.scrollIntoView({ block: 'nearest' });
        }
    }, [error]);

    function loadDetail(targetPipelineId: number) {
        if (currentPipelineId.current !== targetPipelineId) {
            return;
        }

        setLoading(true);
        setError(null);

        return fetch(`/admin/pipelines/${targetPipelineId}`, { headers: { Accept: 'application/json' } })
            .then(async (response) => {
                if (!response.ok) {
                    throw new Error(`Could not load the pipeline (${response.status}).`);
                }

                return (await response.json()) as PipelineDetail;
            })
            .then((next) => {
                if (currentPipelineId.current !== targetPipelineId) {
                    return;
                }

                setDetail(next);
                setRun(next.apply_run);
            })
            .catch((reason: unknown) => {
                if (currentPipelineId.current !== targetPipelineId) {
                    return;
                }

                setError(reason instanceof Error ? reason.message : 'Could not load the pipeline.');
            })
            .finally(() => {
                if (currentPipelineId.current === targetPipelineId) {
                    setLoading(false);
                }
            });
    }

    useEffect(() => {
        if (!open || pipelineId === null) {
            return;
        }

        setDetail(null);
        void loadDetail(pipelineId);
    }, [open, pipelineId]);

    useEffect(() => {
        if (open && pipelineId !== null && shouldRefreshOnReconnect(previousConnection.current, connection)) {
            void loadDetail(pipelineId);
        }

        previousConnection.current = connection;
    }, [connection, open, pipelineId]);

    useEcho<ApplyRunFrame>(
        realtimeChannel('apply-runs', userId, serverMode, realtime_audience),
        'ApplyRunStream',
        (frame) => {
            if (frame.run.pipeline_id !== currentPipelineId.current) {
                return;
            }

            setRun(frame.run);
            setDetail((current) => (current ? { ...current, apply_run: frame.run } : current));

            if (frame.run.status === 'ready') {
                void loadDetail(frame.run.pipeline_id);
                router.reload({ only: ['scan_map', 'stats'] });
            }
        },
    );

    const payload = detail?.payload;
    const metadataEntries = detail ? Object.entries(detail.metadata).filter(([, values]) => values.length > 0) : [];
    const scan = detail?.scan;
    const evaluateable = onEvaluate !== undefined && detail !== null && detail.status === 'fetched' && !scan;
    const evalFresh = detail?.evaluation_started_at
        ? Date.now() - new Date(detail.evaluation_started_at).getTime() < 15 * 60 * 1000
        : false;
    const evalBusy = evaluating || evalPending || evalFresh;

    useEffect(() => {
        if (!open || pipelineId === null || !evalFresh) {
            return;
        }

        const interval = setInterval(() => {
            void loadDetail(pipelineId);
        }, 5000);

        return () => clearInterval(interval);
    }, [open, pipelineId, evalFresh]);

    useEffect(() => {
        const container = descriptionRef.current;
        const pattern = tagPattern(detail?.matched_tags ?? []);

        if (!container || !pattern) {
            return;
        }

        const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT, {
            acceptNode(node) {
                if (node.parentElement?.closest('mark')) {
                    return NodeFilter.FILTER_REJECT;
                }

                pattern.lastIndex = 0;

                return pattern.test(node.textContent ?? '') ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
            },
        });
        const nodes: Text[] = [];
        let current = walker.nextNode();

        while (current) {
            nodes.push(current as Text);
            current = walker.nextNode();
        }

        for (const node of nodes) {
            const text = node.textContent ?? '';
            const fragment = document.createDocumentFragment();
            let last = 0;

            pattern.lastIndex = 0;

            for (const match of text.matchAll(pattern)) {
                if (match.index > last) {
                    fragment.append(document.createTextNode(text.slice(last, match.index)));
                }

                const mark = document.createElement('mark');
                mark.className = MARK_CLASS;
                mark.textContent = match[0];
                fragment.append(mark);
                last = match.index + match[0].length;
            }

            if (last === 0) {
                continue;
            }

            if (last < text.length) {
                fragment.append(document.createTextNode(text.slice(last)));
            }

            node.replaceWith(fragment);
        }
    }, [detail]);

    const tailorable = detail !== null && canTailor(detail.status, Boolean(scan));
    const documentConflict = detail?.document_conflict ?? false;
    const title = payload?.title || detail?.url || 'Pipeline';
    const appliedAt = detail?.applied_at ?? null;
    const applied = appliedAt !== null;

    async function evaluate() {
        if (pipelineId === null || onEvaluate === undefined || evalPending) {
            return;
        }

        const targetPipelineId = pipelineId;
        setEvalPending(true);

        try {
            await onEvaluate(targetPipelineId);

            if (currentPipelineId.current === targetPipelineId) {
                await loadDetail(targetPipelineId);
            }
        } finally {
            if (currentPipelineId.current === targetPipelineId) {
                setEvalPending(false);
            }
        }
    }

    function tailor() {
        if (pipelineId === null) {
            return;
        }

        router.post(
            `/admin/pipelines/${pipelineId}/tailored-cvs`,
            {},
            {
                preserveScroll: true,
                onStart: () => setTailoring(true),
                onFinish: () => setTailoring(false),
            },
        );
    }

    async function writeCoverLetter() {
        if (pipelineId === null || writingCoverLetter) {
            return;
        }

        const targetPipelineId = pipelineId;
        setWritingCoverLetter(true);
        setError(null);

        try {
            const response = await fetch(`/admin/pipelines/${targetPipelineId}/cover-letters`, {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
            });
            const payload = (await response.json().catch(() => null)) as { id?: number; message?: string } | null;

            if (!response.ok || payload?.id === undefined) {
                throw new Error(payload?.message ?? `Could not generate the cover letter (${response.status}).`);
            }

            if (currentPipelineId.current !== targetPipelineId) {
                return;
            }

            const id = payload.id;
            setDetail((current) => (current ? { ...current, cover_letter_id: id } : current));

            if (documentConflict) {
                void loadDetail(targetPipelineId);
            }
        } catch (reason) {
            if (currentPipelineId.current === targetPipelineId) {
                setError(reason instanceof Error ? reason.message : 'Could not generate the cover letter.');
            }
        } finally {
            if (currentPipelineId.current === targetPipelineId) {
                setWritingCoverLetter(false);
            }
        }
    }

    async function apply() {
        if (pipelineId === null || applying) {
            return;
        }

        const targetPipelineId = pipelineId;
        setApplying(true);
        setError(null);

        try {
            const response = await fetch(`/admin/pipelines/${targetPipelineId}/applications`, {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
            });
            const payload = (await response.json().catch(() => null)) as {
                run?: ApplyRunCard;
                message?: string;
            } | null;
            const nextRun = payload?.run;

            if (!response.ok || nextRun === undefined) {
                throw new Error(payload?.message ?? `Could not start the application (${response.status}).`);
            }

            if (currentPipelineId.current !== targetPipelineId) {
                return;
            }

            setRun(nextRun);
            setDetail((current) => (current ? { ...current, apply_run: nextRun } : current));
        } catch (reason) {
            if (currentPipelineId.current === targetPipelineId) {
                setError(reason instanceof Error ? reason.message : 'Could not start the application.');
            }
        } finally {
            if (currentPipelineId.current === targetPipelineId) {
                setApplying(false);
            }
        }
    }

    async function resume() {
        if (run === null) {
            return;
        }

        const targetPipelineId = run.pipeline_id;
        setError(null);

        try {
            const response = await fetch(`/admin/apply-runs/${run.apply_run_id}/resume`, {
                method: 'POST',
                headers: { Accept: 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
            });

            if (!response.ok) {
                const payload = (await response.json().catch(() => null)) as { message?: string } | null;
                throw new Error(payload?.message ?? `Could not resume the application (${response.status}).`);
            }

            void loadDetail(targetPipelineId);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Could not resume the application.');
        }
    }

    async function cancel() {
        if (run === null) {
            return;
        }

        if (
            run.status === 'running' &&
            !window.confirm('Cancel the running application? The agent will stop in Chrome.')
        ) {
            return;
        }

        const targetPipelineId = run.pipeline_id;
        setError(null);

        try {
            const response = await fetch(`/admin/apply-runs/${run.apply_run_id}/cancel`, {
                method: 'POST',
                headers: { Accept: 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
            });

            if (!response.ok) {
                const payload = (await response.json().catch(() => null)) as { message?: string } | null;
                throw new Error(payload?.message ?? `Could not cancel the application (${response.status}).`);
            }

            void loadDetail(targetPipelineId);
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'Could not cancel the application.');
        }
    }

    return (
        <Sheet open={open} onOpenChange={onOpenChange}>
            <SheetContent side="right" className="w-full gap-0 overflow-y-auto p-0 sm:max-w-[60vw]">
                <SheetHeader className="border-b border-border/70 px-6 py-5">
                    <div className="flex items-start justify-between gap-2 pr-8">
                        <SheetTitle className="line-clamp-3 text-lg">
                            {payload?.title ? <Highlighted text={title} tags={detail?.matched_tags ?? []} /> : title}
                        </SheetTitle>
                        {appliedAt && (
                            <Badge
                                title={`Applied ${new Date(appliedAt).toLocaleString()}`}
                                className="shrink-0 border-transparent bg-emerald-600 text-white"
                            >
                                Applied
                            </Badge>
                        )}
                    </div>
                    <SheetDescription>
                        {payload?.company || 'Unknown company'}
                        <strong>{payload?.location ? ` · ${payload.location}` : ''}</strong>
                    </SheetDescription>
                </SheetHeader>

                <div className="max-w-3xl space-y-6 px-6 py-6">
                    {loading && (
                        <div className="flex items-center gap-2 text-sm text-muted-foreground">
                            <Loader2 className="size-4 animate-spin" /> Loading scan…
                        </div>
                    )}

                    {error && (
                        <p
                            ref={errorRef}
                            role="alert"
                            className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive"
                        >
                            {error}
                        </p>
                    )}

                    {detail && (
                        <>
                            <div className="space-y-3">
                                <div className="flex flex-wrap gap-1.5">
                                    <Badge variant="outline">{detail.status}</Badge>
                                    {scan && (
                                        <>
                                            <Badge>{scan.score.toFixed(1)} / 5</Badge>
                                            <Badge variant="secondary">
                                                {decisionLabel[scan.decision] ?? scan.decision}
                                            </Badge>
                                            <Badge variant="outline">{scan.confidence} confidence</Badge>
                                        </>
                                    )}
                                </div>

                                {scan?.summary && (
                                    <p className="text-sm leading-relaxed text-foreground/85">{scan.summary}</p>
                                )}
                                {detail.error && (
                                    <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
                                        {detail.error}
                                    </p>
                                )}
                                {documentConflict && (
                                    <p
                                        role="alert"
                                        className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive"
                                    >
                                        These documents belong to a different CV profile than the current evaluation.
                                        Regenerate them before applying.
                                    </p>
                                )}
                            </div>

                            {payload && (
                                <section className={sectionClass}>
                                    <h3 className={sectionTitleClass}>Description</h3>
                                    {payload.description_html ? (
                                        <div
                                            ref={descriptionRef}
                                            className={cn(
                                                'max-w-prose break-words text-sm leading-relaxed text-foreground/90 [&_a]:text-primary [&_a]:underline [&_blockquote]:my-3 [&_blockquote]:border-l-2 [&_blockquote]:border-border [&_blockquote]:pl-3 [&_code]:rounded [&_code]:bg-muted [&_code]:px-1 [&_code]:py-0.5 [&_code]:text-xs [&_div]:mb-2 [&_h3]:mt-4 [&_h3]:mb-2 [&_h3]:font-semibold [&_h3]:text-foreground [&_h4]:mt-3 [&_h4]:mb-1 [&_h4]:font-semibold [&_h4]:text-foreground [&_li]:mb-1 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:mb-3 [&_p:last-child]:mb-0 [&_pre]:my-3 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:bg-muted [&_pre]:p-3 [&_pre]:text-xs [&_strong]:font-semibold [&_strong]:text-foreground [&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5',
                                                isPlainHtmlFragment(payload.description_html) && 'whitespace-pre-wrap',
                                            )}
                                            // Sanitized server-side with ammonia at capture time.
                                            dangerouslySetInnerHTML={{ __html: payload.description_html }}
                                        />
                                    ) : payload.description ? (
                                        <p className="max-w-prose whitespace-pre-wrap break-words text-sm leading-relaxed text-foreground/90">
                                            <Highlighted text={payload.description} tags={detail.matched_tags} />
                                        </p>
                                    ) : (
                                        <p className="text-sm text-muted-foreground italic">
                                            No description was captured for this posting.
                                        </p>
                                    )}
                                </section>
                            )}

                            {metadataEntries.length > 0 && (
                                <section className={sectionClass}>
                                    <h3 className={sectionTitleClass}>Metadata</h3>
                                    {detail.metadata_fields ? (
                                        <MetadataValues
                                            values={detail.metadata}
                                            fields={detail.metadata_fields}
                                            className="text-sm"
                                        />
                                    ) : (
                                        <dl className="grid max-w-2xl grid-cols-[minmax(6rem,auto)_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-sm">
                                            {metadataEntries.map(([key, values]) => (
                                                <div key={key} className="contents">
                                                    <dt className="text-muted-foreground">{key}</dt>
                                                    <dd className="break-words text-foreground/90">
                                                        {values.join(', ')}
                                                    </dd>
                                                </div>
                                            ))}
                                        </dl>
                                    )}
                                </section>
                            )}

                            <section className={sectionClass}>
                                <dl className="grid max-w-2xl grid-cols-[6.5rem_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
                                    {payload && (
                                        <>
                                            <dt className="text-muted-foreground">Company</dt>
                                            <dd className="text-foreground/90">{payload.company ?? '—'}</dd>
                                            <dt className="text-muted-foreground">Location</dt>
                                            <dd className="text-foreground/90">{payload.location ?? '—'}</dd>
                                            <dt className="text-muted-foreground">Price</dt>
                                            <dd className="text-foreground/90">{payload.salary ?? '—'}</dd>
                                            <dt className="text-muted-foreground">Type</dt>
                                            <dd className="text-foreground/90">{payload.employment_type ?? '—'}</dd>
                                            <dt className="text-muted-foreground">Posted</dt>
                                            <dd className="text-foreground/90">{payload.posted_at ?? '—'}</dd>
                                            {payload.apply_url && (
                                                <>
                                                    <dt className="text-muted-foreground">Apply URL</dt>
                                                    <dd className="break-all text-foreground/90">
                                                        <a
                                                            href={payload.apply_url}
                                                            target="_blank"
                                                            rel="noreferrer"
                                                            className="underline underline-offset-2 hover:text-primary"
                                                        >
                                                            {payload.apply_url}
                                                        </a>
                                                    </dd>
                                                </>
                                            )}
                                        </>
                                    )}
                                    <dt className="text-muted-foreground">Posting URL</dt>
                                    <dd className="break-all text-foreground/90">
                                        <a
                                            href={detail.url}
                                            target="_blank"
                                            rel="noreferrer"
                                            className="underline underline-offset-2 hover:text-primary"
                                        >
                                            {truncateText(detail.url, 150)}
                                        </a>
                                    </dd>
                                    <dt className="text-muted-foreground">Fetched</dt>
                                    <dd className="text-foreground/90">{timestamp(detail.fetched_at)}</dd>
                                    {scan && (
                                        <>
                                            <dt className="text-muted-foreground">Evaluated</dt>
                                            <dd className="text-foreground/90">{timestamp(scan.evaluated_at)}</dd>
                                            <dt className="text-muted-foreground">Model</dt>
                                            <dd className="text-foreground/90">{scan.model}</dd>
                                        </>
                                    )}
                                </dl>
                            </section>

                            <section className={sectionClass}>
                                <div className="flex flex-wrap gap-2">
                                    <Button asChild variant="outline" size="sm">
                                        <a href={detail.url} target="_blank" rel="noreferrer">
                                            <ExternalLink /> Open posting
                                        </a>
                                    </Button>
                                    {tailorable && !active && !documentConflict && (
                                        <Button
                                            size="sm"
                                            disabled={applied || applying || applyBlocked}
                                            title={
                                                applied
                                                    ? 'Already applied'
                                                    : applyBlocked
                                                      ? 'Finish setup or configure AI first'
                                                      : undefined
                                            }
                                            onClick={() => void apply()}
                                        >
                                            {applying ? (
                                                <Loader2 className="animate-spin" />
                                            ) : applied ? (
                                                <Check />
                                            ) : (
                                                <Send />
                                            )}
                                            {applying ? 'Applying…' : applied ? 'Applied' : 'Apply'}
                                        </Button>
                                    )}
                                    {evaluateable ? (
                                        <Button
                                            size="sm"
                                            disabled={evalBusy || applyBlocked}
                                            title={
                                                evalFresh
                                                    ? 'Evaluation already running'
                                                    : applyBlocked
                                                      ? 'Finish setup or configure AI first'
                                                      : undefined
                                            }
                                            onClick={() => void evaluate()}
                                        >
                                            {evalBusy ? <Loader2 className="animate-spin" /> : <Sparkles />}
                                            {evalBusy ? 'Evaluating…' : 'Evaluate'}
                                        </Button>
                                    ) : allowRescan ? (
                                        <Button
                                            variant="outline"
                                            size="sm"
                                            disabled={hasActiveRun || applyBlocked}
                                            title={
                                                hasActiveRun
                                                    ? 'A scan is already running'
                                                    : applyBlocked
                                                      ? 'Finish setup or configure AI first'
                                                      : undefined
                                            }
                                            onClick={() => {
                                                if (pipelineId !== null) {
                                                    router.post(
                                                        `/admin/pipelines/${pipelineId}/rescans`,
                                                        {},
                                                        {
                                                            preserveScroll: true,
                                                            onSuccess: () => onOpenChange(false),
                                                        },
                                                    );
                                                }
                                            }}
                                        >
                                            <RotateCcw /> Rescan
                                        </Button>
                                    ) : null}
                                    {tailorable && detail.tailored_cv_id !== null && !documentConflict && (
                                        <Button asChild variant="outline" size="sm">
                                            <Link href={`/admin/cv/${detail.tailored_cv_id}`}>
                                                <FileText /> View tailored CV
                                            </Link>
                                        </Button>
                                    )}
                                    {tailorable && (detail.tailored_cv_id === null || documentConflict) && (
                                        <Button
                                            size="sm"
                                            disabled={tailoring || applyBlocked}
                                            title={applyBlocked ? 'Finish setup or configure AI first' : undefined}
                                            onClick={tailor}
                                        >
                                            {tailoring ? <Loader2 className="animate-spin" /> : <Sparkles />}
                                            {tailoring
                                                ? 'Tailoring…'
                                                : detail.tailored_cv_id === null
                                                  ? 'Tailor CV'
                                                  : 'Regenerate CV'}
                                        </Button>
                                    )}
                                    {tailorable && (detail.cover_letter_id === null || documentConflict) && (
                                        <Button
                                            size="sm"
                                            disabled={writingCoverLetter || applyBlocked}
                                            title={applyBlocked ? 'Finish setup or configure AI first' : undefined}
                                            onClick={() => void writeCoverLetter()}
                                        >
                                            {writingCoverLetter ? <Loader2 className="animate-spin" /> : <Mail />}
                                            {writingCoverLetter
                                                ? 'Writing…'
                                                : detail.cover_letter_id === null
                                                  ? 'Cover letter'
                                                  : 'Regenerate cover letter'}
                                        </Button>
                                    )}
                                    {detail.cover_letter_id !== null && (
                                        <>
                                            <Button asChild variant="outline" size="sm">
                                                <a
                                                    href={`/admin/cover-letters/${detail.cover_letter_id}`}
                                                    target="_blank"
                                                    rel="noreferrer"
                                                >
                                                    <Mail /> View cover letter
                                                </a>
                                            </Button>
                                            <Button asChild variant="outline" size="sm">
                                                <a
                                                    href={`/admin/cover-letters/${detail.cover_letter_id}/pdf`}
                                                    target="_blank"
                                                    rel="noreferrer"
                                                >
                                                    <Download /> Download PDF
                                                </a>
                                            </Button>
                                        </>
                                    )}
                                </div>

                                {(tailorable || evaluateable || allowRescan) && applyBlocked && !active && (
                                    <p role="status" className="mt-3 text-sm text-muted-foreground">
                                        Generation and scan actions are unavailable until setup is finished.{' '}
                                        <Link
                                            href="/admin/onboarding"
                                            className="font-medium text-primary hover:underline"
                                        >
                                            {applyBlockedLabel ?? 'Continue setup'}
                                        </Link>
                                    </p>
                                )}
                            </section>

                            {run && (
                                <section role="status" aria-live="polite" className={cn(sectionClass, 'space-y-3')}>
                                    <div className="flex flex-wrap items-center gap-2">
                                        <span
                                            className={cn(
                                                'inline-flex items-center rounded border px-1.5 py-0.5 text-[10px] font-semibold',
                                                applyRunStatusClass(run.status),
                                            )}
                                        >
                                            {applyRunStatusLabel[run.status] ?? run.status}
                                        </span>
                                        {active && (
                                            <Badge variant="secondary">
                                                {connection === 'connected' ? 'Live' : 'Reconnecting…'}
                                            </Badge>
                                        )}
                                    </div>

                                    {run.status === 'failed' && (run.message || run.error) && (
                                        <p className="rounded-md bg-destructive/10 px-3 py-2 text-sm text-destructive">
                                            {run.error ?? run.message}
                                        </p>
                                    )}

                                    {run.status === 'cancelled' && run.message && (
                                        <p className="rounded-md border border-border bg-muted/60 px-3 py-2 text-sm text-muted-foreground">
                                            {run.message}
                                        </p>
                                    )}

                                    {run.status === 'ready' && (
                                        <section className="rounded-md border border-emerald-300/60 bg-emerald-50 px-3 py-2 text-sm text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100">
                                            <h3 className="mb-1 font-semibold">
                                                Form filled — review and press submit in Chrome.
                                            </h3>
                                            {run.message && <p>{run.message}</p>}
                                        </section>
                                    )}

                                    {run.status === 'needs_human' && (
                                        <section className="rounded-md border border-amber-300/60 bg-amber-50 px-3 py-2 text-sm text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100">
                                            <h3 className="mb-1 font-semibold">Needs you:</h3>
                                            {run.message && <p>{run.message}</p>}
                                        </section>
                                    )}

                                    {run.current_url && (
                                        <p className="text-sm">
                                            <a
                                                href={run.current_url}
                                                target="_blank"
                                                rel="noreferrer"
                                                className="text-foreground underline underline-offset-2 hover:text-primary"
                                            >
                                                {run.current_url}
                                            </a>
                                        </p>
                                    )}

                                    {run.steps.length > 0 && (
                                        <section>
                                            <h3 className="mb-1 text-sm font-semibold">Progress</h3>
                                            <ol className="space-y-1">
                                                {run.steps.slice(-6).map((step) => (
                                                    <li
                                                        key={`${step.at}-${step.step}`}
                                                        className="flex items-baseline gap-2 text-sm text-muted-foreground"
                                                    >
                                                        <span className="shrink-0 text-xs tabular-nums">
                                                            {new Date(step.at * 1000).toLocaleTimeString()}
                                                        </span>
                                                        <span>{step.step}</span>
                                                    </li>
                                                ))}
                                            </ol>
                                        </section>
                                    )}

                                    <div className="flex flex-wrap gap-2">
                                        {run.status === 'needs_human' && (
                                            <Button size="sm" variant="outline" onClick={() => void resume()}>
                                                Resume
                                            </Button>
                                        )}
                                        {active && (
                                            <Button size="sm" variant="outline" onClick={() => void cancel()}>
                                                Cancel
                                            </Button>
                                        )}
                                    </div>
                                </section>
                            )}

                            {scan && (
                                <>
                                    {scan.evaluation.dimensions.length > 0 && (
                                        <section className={sectionClass}>
                                            <h3 className={sectionTitleClass}>Dimensions</h3>
                                            <div className="divide-y divide-border/60 text-sm">
                                                {scan.evaluation.dimensions.map((dimension) => (
                                                    <div key={dimension.name} className="py-3 first:pt-0 last:pb-0">
                                                        <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                                                            <span className="font-medium text-foreground">
                                                                {dimension.name}
                                                            </span>
                                                            <span className="text-xs text-muted-foreground">
                                                                {dimension.score === null
                                                                    ? 'n/a'
                                                                    : dimension.score.toFixed(1)}
                                                                {' · '}
                                                                {dimension.evidence}
                                                            </span>
                                                        </div>
                                                        <p className="mt-1 leading-relaxed text-foreground/80">
                                                            {dimension.reason}
                                                        </p>
                                                    </div>
                                                ))}
                                            </div>
                                        </section>
                                    )}

                                    {scan.evaluation.requirements.length > 0 && (
                                        <section className={sectionClass}>
                                            <h3 className={sectionTitleClass}>Requirements</h3>
                                            <div className="divide-y divide-border/60 text-sm">
                                                {scan.evaluation.requirements.map((requirement) => (
                                                    <div
                                                        key={`${requirement.requirement}-${requirement.match}`}
                                                        className="py-3 first:pt-0 last:pb-0"
                                                    >
                                                        <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                                                            <span className="font-medium text-foreground">
                                                                {requirement.requirement}
                                                            </span>
                                                            <span className="text-xs text-muted-foreground">
                                                                {requirement.importance} · {requirement.match}
                                                            </span>
                                                        </div>
                                                        <p className="mt-1 leading-relaxed text-foreground/80">
                                                            {requirement.evidence}
                                                        </p>
                                                    </div>
                                                ))}
                                            </div>
                                        </section>
                                    )}

                                    <List title="Strengths" items={scan.evaluation.strengths} />
                                    <List title="Gaps" items={scan.evaluation.gaps} />
                                    <List title="Red flags" items={scan.evaluation.red_flags} />

                                    {scan.evaluation.next_action && (
                                        <section className={sectionClass}>
                                            <h3 className={sectionTitleClass}>Next action</h3>
                                            <p className="max-w-prose text-sm leading-relaxed text-foreground/85">
                                                {scan.evaluation.next_action}
                                            </p>
                                        </section>
                                    )}
                                </>
                            )}
                        </>
                    )}
                </div>
            </SheetContent>
        </Sheet>
    );
}
