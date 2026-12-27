import type { LegacyColumnDef } from '@tanstack/react-table/legacy';
import { Check, ExternalLink, Eye, Loader2, MoreHorizontal, Play } from 'lucide-react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Tooltip as TooltipPrimitive } from 'radix-ui';
import type { ScheduledItemCard, SourceMapping } from '@/types';

import MetadataValues, { INTERNAL_KEYS } from './MetadataValues';

export interface SourceColumnHandlers {
    onEvaluate: (id: number) => void;
    onView: (id: number) => void;
    evaluationsBlocked?: boolean;
}

export type EvaluationState = 'new' | 'evaluating' | 'stalled' | 'failed' | 'evaluated';

const NEW_MS = 60 * 60 * 1000;

export function isFresh(fetchedAt: string | null): boolean {
    return fetchedAt !== null && Date.now() - new Date(fetchedAt).getTime() < NEW_MS;
}

export function formatFetchedAt(iso: string): string {
    const date = new Date(iso);

    if (Number.isNaN(date.getTime())) {
        return '—';
    }

    const pad = (value: number) => String(value).padStart(2, '0');

    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

const RELATIVE_TIME = new Intl.RelativeTimeFormat('en', { numeric: 'always', style: 'narrow' });
const TIME_AGO_STEPS: [number, Intl.RelativeTimeFormatUnit][] = [
    [365 * 86400, 'year'],
    [30 * 86400, 'month'],
    [86400, 'day'],
    [3600, 'hour'],
    [60, 'minute'],
    [1, 'second'],
];

export function formatTimeAgo(iso: string, now: number = Date.now()): string {
    const date = new Date(iso);

    if (Number.isNaN(date.getTime())) {
        return '—';
    }

    const seconds = Math.max(0, Math.floor((now - date.getTime()) / 1000));

    for (const [size, unit] of TIME_AGO_STEPS) {
        if (seconds >= size) {
            return RELATIVE_TIME.format(-Math.floor(seconds / size), unit);
        }
    }

    return '0s ago';
}

export const MARK_CLASS = 'rounded-sm bg-amber-200/70 px-0.5 dark:bg-amber-800/60';

export function tagPattern(tags: readonly string[]): RegExp | null {
    const needles = tags
        .map((tag) => tag.trim())
        .filter(Boolean)
        .sort((a, b) => b.length - a.length);

    if (needles.length === 0) {
        return null;
    }

    return new RegExp(needles.map((tag) => tag.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|'), 'gi');
}

export function splitMatches(text: string, tags: readonly string[]): { text: string; match: boolean }[] {
    if (!text) {
        return [];
    }

    const pattern = tagPattern(tags);

    if (!pattern) {
        return [{ text, match: false }];
    }
    const segments: { text: string; match: boolean }[] = [];
    let last = 0;

    for (const match of text.matchAll(pattern)) {
        if (match.index > last) {
            segments.push({ text: text.slice(last, match.index), match: false });
        }
        segments.push({ text: match[0], match: true });
        last = match.index + match[0].length;
    }

    if (last < text.length) {
        segments.push({ text: text.slice(last), match: false });
    }

    return segments;
}

export function Highlighted({ text, tags }: { text: string; tags: readonly string[] }) {
    return (
        <>
            {splitMatches(text, tags).map((segment, index) =>
                segment.match ? (
                    <mark key={index} className={MARK_CLASS}>
                        {segment.text}
                    </mark>
                ) : (
                    <span key={index}>{segment.text}</span>
                ),
            )}
        </>
    );
}

const SKY_STEPS = [
    'bg-sky-500',
    'bg-sky-600',
    'bg-blue-800',
    'bg-blue-900',
    'bg-green-800',
    'bg-green-900',
    'bg-red-800',
    'bg-red-900',
];

export function matchDotClass(count: number): string {
    const index = Math.min(Math.max(count, 1), SKY_STEPS.length) - 1;

    return SKY_STEPS[index];
}

function MatchDot({ tags }: { tags: string[] }) {
    return (
        <TooltipPrimitive.Provider delayDuration={200}>
            <TooltipPrimitive.Root>
                <TooltipPrimitive.Trigger asChild>
                    <span
                        tabIndex={0}
                        role="img"
                        aria-label={`Matched tags: ${tags.join(', ')}`}
                        className={`size-1.5 shrink-0 cursor-help rounded-full ring-2 ring-card ${matchDotClass(tags.length)}`}
                    />
                </TooltipPrimitive.Trigger>
                <TooltipPrimitive.Portal>
                    <TooltipPrimitive.Content
                        side="top"
                        sideOffset={4}
                        className="z-50 w-fit origin-(--radix-tooltip-content-transform-origin) animate-in rounded-md bg-primary px-3 py-1.5 text-xs text-primary-foreground fade-in-0 zoom-in-95 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95"
                    >
                        <div className="whitespace-nowrap">{tags.join(', ')}</div>
                        <TooltipPrimitive.Arrow className="z-50 size-2.5 translate-y-[calc(-50%_-_2px)] rotate-45 rounded-[2px] bg-primary fill-primary" />
                    </TooltipPrimitive.Content>
                </TooltipPrimitive.Portal>
            </TooltipPrimitive.Root>
        </TooltipPrimitive.Provider>
    );
}

export function scoreTone(score: number): string {
    if (score >= 4) {
        return 'border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100';
    }

    if (score >= 3.5) {
        return 'border-sky-300/60 bg-sky-50 text-sky-950 dark:border-sky-700/50 dark:bg-sky-950/30 dark:text-sky-100';
    }

    if (score >= 3) {
        return 'border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100';
    }

    return 'border-border bg-muted/70 text-muted-foreground';
}

export function ScoreBadge({ score }: { score: number | null }) {
    if (score === null) {
        return <span className="text-muted-foreground">—</span>;
    }

    return (
        <Badge variant="outline" className={scoreTone(score)}>
            {score.toFixed(1)} / 5
        </Badge>
    );
}

export function evaluationState(item: ScheduledItemCard, timeoutMs: number): EvaluationState {
    if (item.status === 'evaluated' || item.evaluated_at) {
        return 'evaluated';
    }

    if (item.evaluation_started_at) {
        return Date.now() - new Date(item.evaluation_started_at).getTime() < timeoutMs ? 'evaluating' : 'stalled';
    }

    return item.error ? 'failed' : 'new';
}

function StatusBadge({ item, timeoutMs }: { item: ScheduledItemCard; timeoutMs: number }) {
    const state = evaluationState(item, timeoutMs);

    if (state === 'evaluated') {
        return (
            <Badge
                variant="outline"
                title={item.evaluated_at ? `Evaluated ${new Date(item.evaluated_at).toLocaleString()}` : 'Evaluated'}
                className="border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100"
            >
                <Check /> Evaluated
            </Badge>
        );
    }

    if (state === 'evaluating') {
        return (
            <Badge variant="outline" title="Evaluation running in the background">
                <Loader2 className="animate-spin" /> Evaluating…
            </Badge>
        );
    }

    if (state === 'stalled') {
        return (
            <Badge
                variant="outline"
                title="Evaluation stalled before finishing — you can retry"
                className="border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100"
            >
                Stalled — retry
            </Badge>
        );
    }

    if (state === 'failed') {
        return (
            <Badge
                title={item.error ?? undefined}
                className="border-transparent bg-destructive text-destructive-foreground"
            >
                Failed
            </Badge>
        );
    }

    return <span className="text-muted-foreground">—</span>;
}

export function sourceColumns(
    handlers: SourceColumnHandlers,
    metadataFields: SourceMapping['metadata'] | null = null,
    evaluationTimeoutMs = 300_000,
    includeScore = false,
): LegacyColumnDef<ScheduledItemCard>[] {
    const scoreColumn: LegacyColumnDef<ScheduledItemCard> = {
        accessorKey: 'score',
        header: 'Score',
        cell: ({ row }) => <ScoreBadge score={row.original.score} />,
    };

    return [
        {
            id: 'select',
            header: ({ table }) => (
                <Checkbox
                    checked={
                        table.getIsAllPageRowsSelected()
                            ? true
                            : table.getIsSomePageRowsSelected()
                              ? 'indeterminate'
                              : false
                    }
                    onCheckedChange={(checked) => table.toggleAllPageRowsSelected(checked === true)}
                    aria-label="Select all loaded rows"
                />
            ),
            cell: ({ row }) => (
                <span onClick={(event) => event.stopPropagation()}>
                    <Checkbox
                        checked={row.getIsSelected()}
                        onCheckedChange={(checked) => row.toggleSelected(checked === true)}
                        aria-label={`Select ${row.original.title ?? row.original.url}`}
                    />
                </span>
            ),
            enableSorting: false,
            enableHiding: false,
        },
        {
            accessorKey: 'title',
            header: 'Title',
            cell: ({ row }) => {
                const item = row.original;
                const matches = item.matched_tags;

                return (
                    <div className="flex min-w-[300px] max-w-[420px] items-center gap-2">
                        {(isFresh(item.fetched_at) || matches.length > 0) && (
                            <span className="flex shrink-0 items-center -space-x-0.5">
                                {isFresh(item.fetched_at) && (
                                    <span
                                        className="size-1.5 shrink-0 rounded-full bg-amber-500 ring-2 ring-card"
                                        title="New"
                                    />
                                )}
                                {matches.length > 0 && <MatchDot tags={matches} />}
                            </span>
                        )}
                        <p className="min-w-0 flex-1 truncate font-medium" title={item.title ?? item.url}>
                            {item.title ? <Highlighted text={item.title} tags={item.matched_tags} /> : item.url}
                        </p>
                    </div>
                );
            },
        },
        {
            accessorKey: 'description',
            header: 'Description',
            cell: ({ row }) => {
                const item = row.original;
                const fallback =
                    metadataFields === null
                        ? (item.metadata.skills ?? item.metadata.tags ?? item.metadata.tech_stack)
                        : undefined;
                const hasFallback = Boolean(fallback && fallback.length > 0);
                const visibleMetadataKeys =
                    metadataFields === null ? [] : Object.keys(metadataFields).filter((key) => !INTERNAL_KEYS.has(key));
                const hasMetadata =
                    metadataFields !== null &&
                    (item.metadata_truncated ||
                        visibleMetadataKeys.some((key) => (item.metadata[key]?.length ?? 0) > 0));

                if (!item.description && !hasMetadata && !hasFallback) {
                    return <span className="text-muted-foreground">—</span>;
                }

                return (
                    <div className="min-w-[300px] max-w-[360px] whitespace-normal">
                        {item.description ? (
                            <p className="line-clamp-3 break-words" title={item.description}>
                                <Highlighted text={item.description} tags={item.matched_tags} />
                            </p>
                        ) : null}
                        {metadataFields !== null ? (
                            <MetadataValues
                                values={item.metadata}
                                fields={metadataFields}
                                truncated={item.metadata_truncated}
                            />
                        ) : hasFallback ? (
                            <p className="truncate text-xs text-muted-foreground">{fallback?.join(', ')}</p>
                        ) : null}
                    </div>
                );
            },
        },
        ...(includeScore ? [scoreColumn] : []),
        {
            accessorKey: 'company',
            header: 'Company',
            cell: ({ row }) => row.original.company ?? '—',
        },
        {
            accessorKey: 'location',
            header: 'Location',
            cell: ({ row }) => row.original.location ?? '—',
        },
        {
            accessorKey: 'salary',
            header: 'Price',
            cell: ({ row }) => row.original.salary ?? '—',
        },
        {
            accessorKey: 'posted_at',
            header: 'Posted',
            cell: ({ row }) => row.original.posted_at ?? '—',
        },
        {
            accessorKey: 'fetched_at',
            header: 'Fetched',
            cell: ({ row }) => (row.original.fetched_at ? formatFetchedAt(row.original.fetched_at) : '—'),
        },
        {
            accessorKey: 'status',
            header: 'Status',
            cell: ({ row }) => <StatusBadge item={row.original} timeoutMs={evaluationTimeoutMs} />,
        },
        {
            id: 'actions',
            enableSorting: false,
            enableHiding: false,
            cell: ({ row }) => {
                const item = row.original;
                const evaluating = evaluationState(item, evaluationTimeoutMs) === 'evaluating';
                const evaluated = evaluationState(item, evaluationTimeoutMs) === 'evaluated';

                return (
                    <span onClick={(event) => event.stopPropagation()}>
                        <DropdownMenu>
                            <DropdownMenuTrigger asChild>
                                <Button
                                    variant="ghost"
                                    size="icon"
                                    className="size-8"
                                    aria-label={`Actions for ${item.title ?? item.url}`}
                                >
                                    <MoreHorizontal />
                                </Button>
                            </DropdownMenuTrigger>
                            <DropdownMenuContent align="end">
                                <DropdownMenuItem
                                    disabled={evaluating || evaluated || handlers.evaluationsBlocked}
                                    title={
                                        evaluated
                                            ? 'Already evaluated'
                                            : evaluating
                                              ? 'Evaluation already running'
                                              : handlers.evaluationsBlocked
                                                ? 'Finish setup or configure AI first'
                                                : undefined
                                    }
                                    onSelect={() => handlers.onEvaluate(item.id)}
                                >
                                    <Play /> Evaluate
                                </DropdownMenuItem>
                                <DropdownMenuItem onSelect={() => handlers.onView(item.id)}>
                                    <Eye /> View details
                                </DropdownMenuItem>
                                <DropdownMenuItem asChild>
                                    <a href={item.url} target="_blank" rel="noreferrer">
                                        <ExternalLink /> Open posting
                                    </a>
                                </DropdownMenuItem>
                            </DropdownMenuContent>
                        </DropdownMenu>
                    </span>
                );
            },
        },
    ];
}
