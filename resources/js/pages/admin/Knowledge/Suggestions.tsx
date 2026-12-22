import { Form, Head, Link, router, useForm } from '@inertiajs/react';
import { Loader2 } from 'lucide-react';
import { Tooltip as TooltipPrimitive } from 'radix-ui';
import type { FormEvent, RefObject } from 'react';
import { useCallback, useEffect, useRef, useState } from 'react';

import CategorySelect from '@/components/admin/knowledge/CategorySelect';
import GuideLayout, { KnowledgePagination, SavedPassage } from '@/components/admin/knowledge/GuideLayout';
import {
    bucketSummary,
    companiesLabel,
    errorText,
    formatKnowledgeDate,
    intentLabel,
    knowledgeHref,
    postingsLabel,
} from '@/components/admin/knowledge/types';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogClose,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
    DialogTrigger,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';
import type {
    Dispute,
    KnowledgeExcerpt,
    KnowledgeFilters,
    KnowledgeReviewDecision,
    MergeTarget,
    Suggestion,
    SuggestionsPage,
} from '@/types';

const inlineLinkClass =
    'rounded-sm font-medium text-vault-link underline decoration-vault-rule/70 underline-offset-4 transition-colors hover:text-vault-link-hover';

const selectClass =
    'flex h-9 w-full rounded-md border border-input bg-background px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50';

const DECISION_OPTIONS: {
    value: KnowledgeReviewDecision;
    label: string;
    description: string;
}[] = [
    {
        value: 'required',
        label: 'Required',
        description: 'The job requires this subject. Adds one required posting.',
    },
    {
        value: 'alternative',
        label: 'Alternative',
        description: 'Part of an “or” choice. Each subject is an alternative posting, not individually mandatory.',
    },
    {
        value: 'preferred',
        label: 'Preferred',
        description: 'A plus or nice-to-have. Adds one preferred posting.',
    },
    {
        value: 'responsibility',
        label: 'Responsibility',
        description: 'A duty such as mentoring. Adds one posting under responsibilities.',
    },
    {
        value: 'excluded',
        label: 'Excluded',
        description: 'Negated, incidental, benefits-only or obsolete. Adds no employer count.',
    },
];

export type ExpiryTone = 'neutral' | 'amber' | 'red';

export interface ExpiryLabel {
    text: string;
    tone: ExpiryTone;
}

const DAY_SECONDS = 86_400;
const HOUR_SECONDS = 3_600;

function padTwo(value: number): string {
    return String(value).padStart(2, '0');
}

export function expiryLabel(seconds: number): ExpiryLabel | null {
    if (seconds <= 0) {
        return null;
    }

    if (seconds >= 2 * DAY_SECONDS) {
        const days = Math.floor(seconds / DAY_SECONDS);
        return { text: `Expires in ${days} ${days === 1 ? 'day' : 'days'}`, tone: 'neutral' };
    }

    if (seconds >= HOUR_SECONDS) {
        const hours = Math.floor(seconds / HOUR_SECONDS);
        return { text: `Expires in ${hours} ${hours === 1 ? 'hour' : 'hours'}`, tone: 'neutral' };
    }

    if (seconds > 5 * 60) {
        const minutes = Math.ceil(seconds / 60);
        return { text: `Expires in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}`, tone: 'neutral' };
    }

    const minutes = Math.floor(seconds / 60);
    const remainder = seconds % 60;
    return {
        text: `Expires in ${padTwo(minutes)}:${padTwo(remainder)}`,
        tone: seconds > 60 ? 'amber' : 'red',
    };
}

export function cleanupMessage(subjects: number, matches: number): string {
    const subjectLabel = `${subjects} ${subjects === 1 ? 'pending subject' : 'pending subjects'}`;
    const matchLabel = `${matches} ${matches === 1 ? 'unresolved match' : 'unresolved matches'}`;
    return `This will remove ${subjectLabel} and ${matchLabel} across all pages.`;
}

const EXPIRY_TONE_CLASS: Record<ExpiryTone, string> = {
    neutral: 'text-muted-foreground',
    amber: 'border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100',
    red: 'border-destructive/40 bg-destructive/10 text-destructive dark:border-destructive/50',
};

export function ExpiryBadge({ expiresAt, now }: { expiresAt: number; now: number }) {
    const label = expiryLabel(expiresAt - now);

    if (!label) {
        return null;
    }

    const iso = new Date(expiresAt * 1000).toISOString();

    return (
        <TooltipPrimitive.Provider delayDuration={200}>
            <TooltipPrimitive.Root>
                <TooltipPrimitive.Trigger asChild>
                    <Badge
                        variant="outline"
                        tabIndex={0}
                        className={cn(EXPIRY_TONE_CLASS[label.tone], 'cursor-help tabular-nums')}
                    >
                        <time dateTime={iso}>{label.text}</time>
                    </Badge>
                </TooltipPrimitive.Trigger>
                <TooltipPrimitive.Portal>
                    <TooltipPrimitive.Content
                        side="top"
                        sideOffset={4}
                        className="z-50 w-fit origin-(--radix-tooltip-content-transform-origin) animate-in rounded-md bg-primary px-3 py-1.5 text-xs text-primary-foreground fade-in-0 zoom-in-95 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95"
                    >
                        <div className="whitespace-nowrap">{new Date(expiresAt * 1000).toLocaleString()}</div>
                        <TooltipPrimitive.Arrow className="z-50 size-2.5 translate-y-[calc(-50%_-_2px)] rotate-45 rounded-[2px] bg-primary fill-primary" />
                    </TooltipPrimitive.Content>
                </TooltipPrimitive.Portal>
            </TooltipPrimitive.Root>
        </TooltipPrimitive.Provider>
    );
}

function GroupedExcerpts({ excerpts }: { excerpts: KnowledgeExcerpt[] }) {
    const groups: { key: string; items: KnowledgeExcerpt[] }[] = [];

    for (const excerpt of excerpts) {
        const key = `${excerpt.pipeline_id}-${excerpt.extraction_id}-${excerpt.intent}`;
        const group = groups.find((candidate) => candidate.key === key);
        if (group) {
            group.items.push(excerpt);
        } else {
            groups.push({ key, items: [excerpt] });
        }
    }

    return (
        <ul className="mt-3 space-y-4">
            {groups.map(({ key, items }) => {
                const first = items[0];
                return (
                    <li key={key}>
                        <p className="flex flex-wrap items-baseline gap-x-2 gap-y-1 text-sm leading-5 text-muted-foreground">
                            <span className="font-medium text-foreground">{first.company || 'Unknown company'}</span>
                            <span aria-hidden="true">·</span>
                            <span>{first.title || 'Unknown role'}</span>
                            <span aria-hidden="true">·</span>
                            <span>{intentLabel(first.intent)}</span>
                            <span aria-hidden="true">·</span>
                            <time dateTime={first.evaluated_at} title={first.evaluated_at}>
                                {formatKnowledgeDate(first.evaluated_at)}
                            </time>
                        </p>
                        <div className="mt-2 space-y-2">
                            {items.map((excerpt, index) => (
                                <SavedPassage key={`${key}-${index}`} passage={excerpt} />
                            ))}
                        </div>
                    </li>
                );
            })}
        </ul>
    );
}

function RowError({
    error,
    errorId,
    errorRef,
    onRefresh,
}: {
    error: string;
    errorId: string;
    errorRef?: RefObject<HTMLParagraphElement | null>;
    onRefresh: () => void;
}) {
    return (
        <div className="mt-3 rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm leading-5 text-destructive">
            <p ref={errorRef} id={errorId} role="alert" tabIndex={-1}>
                {error}
            </p>
            <button
                type="button"
                onClick={onRefresh}
                className="mt-1 rounded-sm font-medium underline underline-offset-4"
            >
                Refresh suggestions
            </button>
        </div>
    );
}

interface SuggestionCardProps {
    categories: string[];
    suggestion: Suggestion;
    mergeTargets: MergeTarget[];
    nextFocusKey: string | null;
    error: string | null;
    now: number;
    onError: (message: string) => void;
    onStartAction: () => void;
    onRefresh: () => void;
    onReviewed: (message: string, nextFocusKey: string | null) => void;
}

function SuggestionCard({
    categories,
    suggestion,
    mergeTargets,
    nextFocusKey,
    error,
    now,
    onError,
    onStartAction,
    onRefresh,
    onReviewed,
}: SuggestionCardProps) {
    const [busy, setBusy] = useState<'accept' | 'merge' | 'dismiss' | null>(null);
    const rowKey = `suggestion-${suggestion.id}`;
    const errorId = `${rowKey}-error`;
    const buckets = bucketSummary(suggestion.counts);
    const hasMergeTargets = mergeTargets.length > 0;

    function startAction(action: 'accept' | 'merge' | 'dismiss') {
        onStartAction();
        setBusy(action);
    }

    function handleError(errors: Record<string, unknown>) {
        const message = errorText(
            errors,
            ['action', 'target_id', 'category'],
            'Could not update this suggestion. Refresh and try again.',
        );
        onError(message);
    }

    return (
        <article
            data-review-row={rowKey}
            aria-labelledby={`${rowKey}-title`}
            aria-busy={busy !== null}
            tabIndex={-1}
            className="border-t border-border/70 py-6 first:border-t-0 first:pt-0"
        >
            <span role="status" aria-live="polite" className="sr-only">
                {busy ? 'Saving review…' : ''}
            </span>

            <header className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
                <h3 id={`${rowKey}-title`} className="min-w-0 text-base leading-7 font-semibold break-words">
                    {suggestion.name}
                </h3>
                <span className="text-sm leading-5 text-muted-foreground">
                    {postingsLabel(suggestion.counts.postings)} · {companiesLabel(suggestion.counts.companies)}
                </span>
                <ExpiryBadge expiresAt={suggestion.expires_at} now={now} />
            </header>
            {buckets.length > 0 && (
                <p className="mt-1 text-sm leading-5 text-muted-foreground">{buckets.join(' · ')}</p>
            )}

            <GroupedExcerpts excerpts={suggestion.excerpts} />

            {error && <RowError error={error} errorId={errorId} onRefresh={onRefresh} />}

            <div className="mt-4 flex flex-wrap items-center gap-2">
                {suggestion.decisions.includes('accept') && (
                    <Form
                        className="flex flex-wrap items-center gap-2"
                        action={`/admin/knowledge-vault/suggestions/${suggestion.id}`}
                        method="patch"
                        options={{ preserveScroll: true, preserveState: true }}
                        onStart={() => startAction('accept')}
                        onFinish={() => setBusy(null)}
                        onSuccess={() => onReviewed(`Accepted ${suggestion.name}.`, nextFocusKey)}
                        onError={(errors) => handleError(errors)}
                    >
                        <input type="hidden" name="action" value="accept" />
                        <CategorySelect
                            topic={suggestion}
                            categories={categories}
                            disabled={busy !== null}
                            errorId={error ? errorId : undefined}
                        />
                        <Button
                            type="submit"
                            size="sm"
                            disabled={busy !== null}
                            aria-describedby={error ? errorId : undefined}
                        >
                            {busy === 'accept' && <Loader2 className="animate-spin" aria-hidden="true" />}
                            {busy === 'accept' ? 'Accepting…' : 'Accept'}
                        </Button>
                    </Form>
                )}

                {suggestion.decisions.includes('dismiss') && (
                    <Form
                        action={`/admin/knowledge-vault/suggestions/${suggestion.id}`}
                        method="patch"
                        options={{ preserveScroll: true, preserveState: true }}
                        onStart={() => startAction('dismiss')}
                        onFinish={() => setBusy(null)}
                        onSuccess={() => onReviewed(`Dismissed ${suggestion.name}.`, nextFocusKey)}
                        onError={(errors) => handleError(errors)}
                    >
                        <input type="hidden" name="action" value="dismiss" />
                        <Button
                            type="submit"
                            variant="outline"
                            size="sm"
                            disabled={busy !== null}
                            aria-describedby={error ? errorId : undefined}
                        >
                            {busy === 'dismiss' && <Loader2 className="animate-spin" aria-hidden="true" />}
                            {busy === 'dismiss' ? 'Dismissing…' : 'Dismiss'}
                        </Button>
                    </Form>
                )}
            </div>

            {suggestion.decisions.includes('merge') && (
                <Form
                    action={`/admin/knowledge-vault/suggestions/${suggestion.id}`}
                    method="patch"
                    options={{ preserveScroll: true, preserveState: true }}
                    onStart={() => startAction('merge')}
                    onFinish={() => setBusy(null)}
                    onSuccess={() => onReviewed(`Merged ${suggestion.name} into the selected subject.`, nextFocusKey)}
                    onError={(errors) => handleError(errors)}
                    className="mt-3 flex flex-wrap items-end gap-2"
                >
                    <input type="hidden" name="action" value="merge" />
                    <div className="min-w-0 flex-1 space-y-1">
                        <label htmlFor={`merge-target-${suggestion.id}`} className="text-sm leading-5 font-medium">
                            Merge into
                        </label>
                        <select
                            key={mergeTargets.map((target) => target.id).join('-')}
                            id={`merge-target-${suggestion.id}`}
                            name="target_id"
                            required
                            defaultValue=""
                            disabled={busy !== null || !hasMergeTargets}
                            aria-invalid={error ? true : undefined}
                            aria-describedby={error ? errorId : undefined}
                            className={cn(selectClass)}
                        >
                            <option value="">
                                {hasMergeTargets ? 'Choose an accepted subject…' : 'No matching accepted subjects'}
                            </option>
                            {mergeTargets.map((target) => (
                                <option key={target.id} value={target.id}>
                                    {target.name} — {target.category}
                                </option>
                            ))}
                        </select>
                        {!hasMergeTargets && (
                            <p className="text-sm leading-5 text-muted-foreground">
                                Clear the merge search to see accepted subjects.
                            </p>
                        )}
                    </div>
                    <Button
                        type="submit"
                        variant="outline"
                        size="sm"
                        disabled={busy !== null || !hasMergeTargets}
                        aria-describedby={error ? errorId : undefined}
                    >
                        {busy === 'merge' && <Loader2 className="animate-spin" aria-hidden="true" />}
                        {busy === 'merge' ? 'Merging…' : 'Merge'}
                    </Button>
                </Form>
            )}
        </article>
    );
}

interface DisputeCardProps {
    dispute: Dispute;
    nextFocusKey: string | null;
    error: string | null;
    now: number;
    onError: (message: string) => void;
    onStartAction: () => void;
    onRefresh: () => void;
    onReviewed: (message: string, nextFocusKey: string | null) => void;
}

function DisputeCard({
    dispute,
    nextFocusKey,
    error,
    now,
    onError,
    onStartAction,
    onRefresh,
    onReviewed,
}: DisputeCardProps) {
    const [busy, setBusy] = useState(false);
    const rowKey = `dispute-${dispute.topic_id}-${dispute.pipeline_id}`;
    const errorId = `${rowKey}-error`;
    const options = DECISION_OPTIONS.filter((option) => dispute.decisions.includes(option.value));

    function handleError(errors: Record<string, unknown>) {
        const message = errorText(
            errors,
            ['decision', 'extraction_id'],
            'Could not save this decision. Refresh and try again.',
        );
        onError(message);
    }

    return (
        <article
            data-review-row={rowKey}
            aria-labelledby={`${rowKey}-title`}
            aria-busy={busy}
            tabIndex={-1}
            className="border-t border-border/70 py-6 first:border-t-0 first:pt-0"
        >
            <span role="status" aria-live="polite" className="sr-only">
                {busy ? 'Saving decision…' : ''}
            </span>

            <header className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
                <h3 id={`${rowKey}-title`} className="min-w-0 text-base leading-7 font-semibold break-words">
                    {dispute.topic_name}
                </h3>
                <Badge variant="outline">{dispute.topic_category}</Badge>
                <Badge
                    variant="outline"
                    className="border-vault-rule/60 bg-vault-callout text-vault-callout-foreground"
                >
                    {intentLabel(dispute.intent)}
                </Badge>
                <ExpiryBadge expiresAt={dispute.expires_at} now={now} />
            </header>

            <p className="mt-1 flex flex-wrap items-baseline gap-x-2 gap-y-1 text-sm leading-5 text-muted-foreground">
                <span className="font-medium text-foreground">{dispute.company || 'Unknown company'}</span>
                <span aria-hidden="true">·</span>
                <span>{dispute.title || 'Unknown role'}</span>
                <span aria-hidden="true">·</span>
                <time dateTime={dispute.evaluated_at} title={dispute.evaluated_at}>
                    {formatKnowledgeDate(dispute.evaluated_at)}
                </time>
                <span aria-hidden="true">·</span>
                <span>Extraction #{dispute.extraction_id}</span>
            </p>

            <GroupedExcerpts excerpts={dispute.excerpts} />

            {error && <RowError error={error} errorId={errorId} onRefresh={onRefresh} />}

            <Form
                action={`/admin/knowledge-vault/topics/${dispute.topic_id}/matches/${dispute.pipeline_id}`}
                method="patch"
                options={{ preserveScroll: true, preserveState: true }}
                onStart={() => {
                    onStartAction();
                    setBusy(true);
                }}
                onFinish={() => setBusy(false)}
                onSuccess={() => onReviewed(`Saved the decision for ${dispute.topic_name}.`, nextFocusKey)}
                onError={(errors) => handleError(errors)}
                className="mt-4 space-y-3"
            >
                <input type="hidden" name="extraction_id" value={dispute.extraction_id} />
                <fieldset aria-describedby={error ? errorId : undefined}>
                    <legend className="text-sm leading-5 font-semibold">How should this mention be classified?</legend>
                    <div className="mt-2 space-y-2">
                        {options.map((option) => (
                            <label
                                key={option.value}
                                className="flex items-start gap-2 rounded-md border border-border/70 p-2 text-sm leading-5"
                            >
                                <input
                                    type="radio"
                                    name="decision"
                                    value={option.value}
                                    required
                                    disabled={busy}
                                    className="mt-0.5 size-4 accent-vault-rule"
                                />
                                <span>
                                    <span className="font-medium text-foreground">{option.label}</span>
                                    <span className="block text-muted-foreground">{option.description}</span>
                                </span>
                            </label>
                        ))}
                    </div>
                </fieldset>
                <Button type="submit" size="sm" disabled={busy} aria-describedby={error ? errorId : undefined}>
                    {busy && <Loader2 className="animate-spin" aria-hidden="true" />}
                    {busy ? 'Saving…' : 'Save decision'}
                </Button>
            </Form>
        </article>
    );
}

export default function KnowledgeSuggestions({
    categories,
    filters,
    remaining,
    pending_count,
    navigation,
    suggestions,
    disputes,
    merge_targets,
    pagination,
    dispute_pagination,
    server_now,
    next_expiry,
    cleanup_snapshot,
}: SuggestionsPage) {
    const [mergeQuery, setMergeQuery] = useState(filters.q);
    const [reviewMessage, setReviewMessage] = useState('');
    const [reviewError, setReviewError] = useState<{ rowKey: string; message: string } | null>(null);
    const [pendingFocus, setPendingFocus] = useState<{ key: string | null } | null>(null);
    const [now, setNow] = useState(() => server_now);
    const [reloadFailed, setReloadFailed] = useState(false);
    const [cleanAllOpen, setCleanAllOpen] = useState(false);
    const [cleanAllConfirm, setCleanAllConfirm] = useState<{
        subjects: number;
        matches: number;
        snapshot: string;
    } | null>(null);
    const mergeSearchRef = useRef<HTMLInputElement>(null);
    const statusRef = useRef<HTMLParagraphElement>(null);
    const pageAlertRef = useRef<HTMLParagraphElement>(null);
    const nextExpiryRef = useRef(next_expiry);
    const mutatingRef = useRef(false);
    const reloadingRef = useRef(false);
    const reloadFailedRef = useRef(false);

    const cleanupForm = useForm<{ confirmed: boolean; snapshot: string }>({ confirmed: true, snapshot: '' });

    useEffect(() => {
        setMergeQuery(filters.q);
    }, [filters.q]);

    // Reconcile the local clock with fresh server props after a reload or review.
    useEffect(() => {
        setNow(server_now);
        nextExpiryRef.current = next_expiry;
        reloadFailedRef.current = false;
        setReloadFailed(false);
    }, [server_now, next_expiry]);

    // Tick the page clock once per second.
    useEffect(() => {
        const timer = window.setInterval(() => setNow((prev) => prev + 1), 1000);
        return () => window.clearInterval(timer);
    }, []);

    // Track in-flight Inertia visits so expiry reloads defer during mutations.
    useEffect(() => {
        const start = () => {
            mutatingRef.current = true;
        };
        const finish = () => {
            mutatingRef.current = false;
        };
        const removeStart = router.on('start', start);
        const removeFinish = router.on('finish', finish);
        return () => {
            removeStart();
            removeFinish();
        };
    }, []);

    const scheduleReload = useCallback(() => {
        if (reloadingRef.current || mutatingRef.current || reloadFailedRef.current) {
            return;
        }
        reloadingRef.current = true;
        router.reload({
            onError: () => {
                reloadFailedRef.current = true;
                setReloadFailed(true);
            },
            onNetworkError: () => {
                reloadFailedRef.current = true;
                setReloadFailed(true);
            },
            onFinish: () => {
                reloadingRef.current = false;
            },
        });
    }, []);

    // Reload once the earliest deadline arrives.
    useEffect(() => {
        const due = nextExpiryRef.current;
        if (due === null || now < due) {
            return;
        }
        scheduleReload();
    }, [now, scheduleReload]);

    // Reconcile when the tab returns to the foreground.
    useEffect(() => {
        function onVisibilityChange() {
            if (document.visibilityState === 'visible') {
                scheduleReload();
            }
        }
        document.addEventListener('visibilitychange', onVisibilityChange);
        return () => document.removeEventListener('visibilitychange', onVisibilityChange);
    }, [scheduleReload]);

    useEffect(() => {
        if (!pendingFocus) {
            return;
        }

        const timer = window.setTimeout(() => {
            const nextRow = pendingFocus.key
                ? document.querySelector<HTMLElement>(`[data-review-row="${pendingFocus.key}"]`)
                : null;
            const target =
                nextRow?.querySelector<HTMLElement>(
                    'button:not([disabled]), select:not([disabled]), input:not([type="hidden"]):not([disabled]), a[href]',
                ) ??
                nextRow ??
                statusRef.current;
            target?.focus({ preventScroll: false });
            setPendingFocus(null);
        }, 120);

        return () => window.clearTimeout(timer);
    }, [pendingFocus, suggestions, disputes]);

    useEffect(() => {
        if (!reviewError) {
            return;
        }
        const exists =
            suggestions.some((suggestion) => `suggestion-${suggestion.id}` === reviewError.rowKey) ||
            disputes.some((dispute) => `dispute-${dispute.topic_id}-${dispute.pipeline_id}` === reviewError.rowKey);
        if (exists) {
            return;
        }
        const frame = window.requestAnimationFrame(() => pageAlertRef.current?.focus({ preventScroll: false }));
        return () => window.cancelAnimationFrame(frame);
    }, [reviewError, suggestions, disputes]);

    function submitMergeSearch(event: FormEvent<HTMLFormElement>) {
        event.preventDefault();
        const nextFilters: KnowledgeFilters = { ...filters, q: mergeQuery.trim() };
        router.get(
            knowledgeHref('/admin/knowledge-vault/suggestions', nextFilters),
            {},
            {
                preserveScroll: true,
                preserveState: true,
            },
        );
    }

    function clearMergeSearch() {
        const nextFilters: KnowledgeFilters = { ...filters, q: '' };
        router.get(
            knowledgeHref('/admin/knowledge-vault/suggestions', nextFilters),
            {},
            {
                preserveScroll: true,
                preserveState: true,
            },
        );
        window.setTimeout(() => mergeSearchRef.current?.focus(), 100);
    }

    function handleReviewed(message: string, nextFocusKey: string | null) {
        setReviewError(null);
        setReviewMessage(message);
        setPendingFocus({ key: nextFocusKey });
    }

    function handleReviewError(rowKey: string, message: string) {
        setReviewError({ rowKey, message });
        window.setTimeout(() => {
            const row = document.querySelector<HTMLElement>(`[data-review-row="${rowKey}"]`);
            const inline = row?.querySelector<HTMLElement>('[role="alert"]');
            (inline ?? pageAlertRef.current)?.focus({ preventScroll: false });
        }, 120);
    }

    function refreshSuggestions() {
        setReviewError(null);
        setPendingFocus(null);
        router.reload();
    }

    function startReviewAction() {
        setReviewError(null);
    }

    function handleCleanAllOpen(open: boolean) {
        if (open) {
            setCleanAllConfirm({
                subjects: pagination.total,
                matches: dispute_pagination.total,
                snapshot: cleanup_snapshot,
            });
        }
        setCleanAllOpen(open);
    }

    function submitCleanAll() {
        if (cleanupForm.processing || !cleanAllConfirm) {
            return;
        }
        const snapshot = cleanAllConfirm.snapshot;
        cleanupForm.transform(() => ({ confirmed: true, snapshot }));
        cleanupForm.delete('/admin/knowledge-vault/suggestions', {
            preserveScroll: true,
            preserveState: true,
            onSuccess: () => {
                setCleanAllOpen(false);
                setCleanAllConfirm(null);
                setReviewError(null);
                setReviewMessage('Suggestions cleared.');
                setPendingFocus({ key: null });
            },
            onError: (errors) => {
                setCleanAllOpen(false);
                setCleanAllConfirm(null);
                setReviewError({
                    rowKey: '',
                    message: errorText(errors, ['snapshot'], 'Could not clear suggestions. Refresh and try again.'),
                });
            },
        });
    }

    function rowError(rowKey: string): string | null {
        return reviewError?.rowKey === rowKey ? reviewError.message : null;
    }

    const errorRowPresent = reviewError
        ? suggestions.some((suggestion) => `suggestion-${suggestion.id}` === reviewError.rowKey) ||
          disputes.some((dispute) => `dispute-${dispute.topic_id}-${dispute.pipeline_id}` === reviewError.rowKey)
        : false;

    function nextSuggestionFocus(index: number): string | null {
        if (index + 1 < suggestions.length) {
            return `suggestion-${suggestions[index + 1].id}`;
        }
        if (disputes.length > 0) {
            return `dispute-${disputes[0].topic_id}-${disputes[0].pipeline_id}`;
        }
        return null;
    }

    function nextDisputeFocus(index: number): string | null {
        if (index + 1 < disputes.length) {
            return `dispute-${disputes[index + 1].topic_id}-${disputes[index + 1].pipeline_id}`;
        }
        return null;
    }

    const suggestionsPath = '/admin/knowledge-vault/suggestions';

    return (
        <GuideLayout navigation={navigation} filters={filters} pending_count={pending_count}>
            <Head title="Suggestions · Knowledge Vault" />

            <header className="flex flex-wrap items-start justify-between gap-4">
                <div className="min-w-0">
                    <h1 className="text-[30px] leading-9 font-semibold tracking-tight sm:text-[40px] sm:leading-[44px]">
                        Suggestions
                    </h1>
                    <p className="mt-3 text-base leading-7 text-muted-foreground">
                        Review unfamiliar subjects found in saved job text and settle unclear or conflicting mentions.
                        Decisions are yours to make; nothing here calls AI.
                    </p>
                    <p className="mt-2 text-sm leading-5 text-muted-foreground">
                        {pending_count === 0
                            ? 'No pending items.'
                            : pending_count === 1
                              ? '1 pending item needs review.'
                              : `${pending_count} pending items need review.`}
                    </p>
                </div>
                <Dialog open={cleanAllOpen} onOpenChange={handleCleanAllOpen}>
                    <DialogTrigger asChild>
                        <Button type="button" variant="destructive" disabled={pending_count === 0}>
                            Clean All
                        </Button>
                    </DialogTrigger>
                    <DialogContent>
                        <DialogHeader>
                            <DialogTitle>Clean all suggestions?</DialogTitle>
                            <DialogDescription>
                                {cleanAllConfirm && (
                                    <>
                                        {cleanupMessage(cleanAllConfirm.subjects, cleanAllConfirm.matches)} Your saved
                                        jobs, accepted subjects and handbook chapters will remain untouched. Future
                                        scans can rediscover these suggestions.
                                    </>
                                )}
                            </DialogDescription>
                        </DialogHeader>
                        <DialogFooter>
                            <DialogClose asChild>
                                <Button type="button" variant="outline" disabled={cleanupForm.processing}>
                                    Cancel
                                </Button>
                            </DialogClose>
                            <Button
                                type="button"
                                variant="destructive"
                                onClick={submitCleanAll}
                                disabled={cleanupForm.processing}
                            >
                                {cleanupForm.processing ? 'Clearing…' : 'Clean All'}
                            </Button>
                        </DialogFooter>
                    </DialogContent>
                </Dialog>
            </header>

            {remaining > 0 && (
                <p className="mt-4 rounded-lg border border-vault-rule/50 bg-vault-callout px-4 py-3 text-sm leading-5 text-vault-callout-foreground">
                    {remaining === 1 ? '1 saved job has' : `${remaining} saved jobs have`} not been indexed yet. Pending
                    subjects appear after local indexing.{' '}
                    <Link
                        href={knowledgeHref('/admin/knowledge-vault', filters, { includeQ: false })}
                        className={cn(inlineLinkClass, 'text-vault-callout-foreground')}
                    >
                        Go to Knowledge Vault
                    </Link>
                </p>
            )}

            <p
                ref={statusRef}
                role="status"
                aria-live="polite"
                tabIndex={-1}
                className={cn(
                    reviewMessage
                        ? 'mt-4 rounded-md border border-vault-rule/50 bg-vault-callout px-3 py-2 text-sm leading-5 text-vault-callout-foreground'
                        : 'sr-only',
                )}
            >
                {reviewMessage}
            </p>

            {reviewError && !errorRowPresent && (
                <RowError
                    error={reviewError.message}
                    errorId="review-error"
                    errorRef={pageAlertRef}
                    onRefresh={refreshSuggestions}
                />
            )}

            {reloadFailed && (
                <RowError
                    error="Could not refresh expiring suggestions automatically."
                    errorId="expiry-refresh-error"
                    onRefresh={refreshSuggestions}
                />
            )}

            <section aria-labelledby="suggestions-heading" className="mt-8">
                <h2 id="suggestions-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Pending subjects
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Accept promotes a subject, Merge reassigns its spellings and matching evidence to an accepted
                    subject, and Dismiss remembers the suppression.
                </p>

                {suggestions.length > 0 ? (
                    <>
                        <div className="mt-4 rounded-lg border border-border bg-card/50 p-4">
                            <form role="search" onSubmit={submitMergeSearch} className="space-y-2">
                                <label htmlFor="merge-target-search" className="text-sm leading-5 font-medium">
                                    Search accepted subjects for merges
                                </label>
                                <div className="flex flex-wrap items-center gap-2">
                                    <Input
                                        ref={mergeSearchRef}
                                        id="merge-target-search"
                                        type="search"
                                        value={mergeQuery}
                                        onChange={(event) => setMergeQuery(event.target.value)}
                                        placeholder="Search canonical names or aliases"
                                        className="min-w-0 flex-1 basis-56"
                                    />
                                    <Button type="submit" variant="outline" size="sm">
                                        Search
                                    </Button>
                                    {filters.q && (
                                        <Button type="button" variant="ghost" size="sm" onClick={clearMergeSearch}>
                                            Clear search
                                        </Button>
                                    )}
                                </div>
                                <p className="text-sm leading-5 text-muted-foreground">
                                    {merge_targets.length === 0 && filters.q
                                        ? `No accepted subjects match “${filters.q}”. Clear the search to see merge targets.`
                                        : 'This search filters the merge targets in each row below; it does not filter pending subjects.'}
                                </p>
                            </form>
                        </div>

                        <div className="mt-4">
                            {suggestions.map((suggestion, index) => {
                                const rowKey = `suggestion-${suggestion.id}`;
                                return (
                                    <SuggestionCard
                                        key={suggestion.id}
                                        categories={categories}
                                        suggestion={suggestion}
                                        mergeTargets={merge_targets}
                                        nextFocusKey={nextSuggestionFocus(index)}
                                        error={rowError(rowKey)}
                                        now={now}
                                        onError={(message) => handleReviewError(rowKey, message)}
                                        onStartAction={startReviewAction}
                                        onRefresh={refreshSuggestions}
                                        onReviewed={handleReviewed}
                                    />
                                );
                            })}
                        </div>
                        <KnowledgePagination
                            pagination={pagination}
                            path={suggestionsPath}
                            filters={filters}
                            label="Pending subjects pages"
                            pageParam="page"
                            otherPages={{ dispute_page: dispute_pagination.page }}
                        />
                    </>
                ) : (
                    <p className="mt-4 rounded-lg border border-dashed border-border px-4 py-6 text-base leading-7 text-muted-foreground">
                        No pending subjects to review.
                    </p>
                )}
            </section>

            <section aria-labelledby="disputes-heading" className="mt-10 scroll-mt-6 border-t border-border/70 pt-6">
                <h2 id="disputes-heading" className="text-2xl leading-8 font-semibold tracking-tight">
                    Matches to review
                </h2>
                <p className="mt-2 text-base leading-7 text-muted-foreground">
                    Ambiguous or conflicting mentions on accepted subjects. Decisions apply to the current extraction
                    shown for each job; changed text clears the decision.
                </p>

                {disputes.length > 0 ? (
                    <>
                        <div className="mt-4">
                            {disputes.map((dispute, index) => {
                                const rowKey = `dispute-${dispute.topic_id}-${dispute.pipeline_id}`;
                                return (
                                    <DisputeCard
                                        key={`${dispute.topic_id}-${dispute.pipeline_id}`}
                                        dispute={dispute}
                                        nextFocusKey={nextDisputeFocus(index)}
                                        error={rowError(rowKey)}
                                        now={now}
                                        onError={(message) => handleReviewError(rowKey, message)}
                                        onStartAction={startReviewAction}
                                        onRefresh={refreshSuggestions}
                                        onReviewed={handleReviewed}
                                    />
                                );
                            })}
                        </div>
                        <KnowledgePagination
                            pagination={dispute_pagination}
                            path={suggestionsPath}
                            filters={filters}
                            label="Matches to review pages"
                            pageParam="dispute_page"
                            otherPages={{ page: pagination.page }}
                        />
                    </>
                ) : (
                    <p className="mt-4 rounded-lg border border-dashed border-border px-4 py-6 text-base leading-7 text-muted-foreground">
                        No disputed matches to review.
                    </p>
                )}
            </section>
        </GuideLayout>
    );
}
