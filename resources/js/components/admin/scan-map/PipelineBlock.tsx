import { cn } from '@/lib/utils';
import type { PipelineCard } from '@/types';

import { pipelineCardText } from './helpers';

interface PipelineBlockProps {
    card: PipelineCard;
    compact?: boolean;
    onSelect: (pipelineId: number) => void;
}

const timeFormat = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });

export function AppliedDot({ appliedAt }: { appliedAt: string | null }) {
    if (!appliedAt) {
        return null;
    }

    return (
        <span
            aria-hidden="true"
            title={`Applied ${new Date(appliedAt).toLocaleString()}`}
            className="size-1.5 shrink-0 rounded-full bg-emerald-500"
        />
    );
}

export function pipelineTone(card: PipelineCard): string {
    if (card.status === 'failed') {
        return 'border-destructive/30 bg-destructive/10 text-destructive';
    }

    if (card.status === 'skipped') {
        return 'border-border bg-muted/70 text-muted-foreground';
    }

    switch (card.decision) {
        case 'apply':
            return 'border-emerald-300/60 bg-emerald-50 text-emerald-950 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100';
        case 'consider':
            return 'border-sky-300/60 bg-sky-50 text-sky-950 dark:border-sky-700/50 dark:bg-sky-950/30 dark:text-sky-100';
        case 'research_first':
            return 'border-amber-300/60 bg-amber-50 text-amber-950 dark:border-amber-700/50 dark:bg-amber-950/30 dark:text-amber-100';
        case 'skip':
            return 'border-border bg-muted/70 text-muted-foreground';
        default:
            return 'border-border bg-card text-card-foreground';
    }
}

export function pipelineDotTone(card: PipelineCard): string {
    if (card.status === 'failed') {
        return 'bg-destructive';
    }

    if (card.status === 'skipped') {
        return 'bg-muted-foreground/40';
    }

    switch (card.decision) {
        case 'apply':
            return 'bg-emerald-500';
        case 'consider':
            return 'bg-sky-500';
        case 'research_first':
            return 'bg-amber-500';
        case 'skip':
            return 'bg-muted-foreground/50';
        default:
            return 'bg-muted-foreground/40';
    }
}

export default function PipelineBlock({ card, compact = false, onSelect }: PipelineBlockProps) {
    const text = pipelineCardText(card);
    const score = card.score === null ? null : card.score.toFixed(1);
    const time = timeFormat.format(new Date(card.display_at));
    const ariaLabel = [
        text.title,
        text.subtitle,
        text.status,
        card.decision,
        score === null ? null : `score ${score}`,
        card.applied_at === null ? null : 'applied',
        time,
    ]
        .filter(Boolean)
        .join(', ');

    return (
        <button
            type="button"
            title={`${text.title}${text.subtitle ? ` — ${text.subtitle}` : ''}${text.status ? ` · ${text.status}` : ''}${card.applied_at ? ` · Applied ${new Date(card.applied_at).toLocaleString()}` : ''}`}
            aria-label={ariaLabel}
            onClick={() => onSelect(card.pipeline_id)}
            className={cn(
                'block w-full rounded-md border px-2 py-1.5 text-left transition-colors hover:brightness-95 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring',
                pipelineTone(card),
                compact ? 'text-[11px]' : 'text-xs',
            )}
        >
            <span className="flex items-center justify-between gap-2">
                <span className="flex min-w-0 items-center gap-1.5">
                    <AppliedDot appliedAt={card.applied_at} />
                    <span className="min-w-0 truncate font-medium">{text.title}</span>
                </span>
                <span className="flex shrink-0 items-center gap-1">
                    {text.status && (
                        <span className="rounded bg-background/70 px-1 text-[10px] font-semibold">{text.status}</span>
                    )}
                    {score !== null && <span className="rounded bg-background/60 px-1 font-mono">{score}</span>}
                </span>
            </span>
            {!compact && (
                <span className="mt-0.5 flex items-center justify-between gap-2 opacity-70">
                    <span className="min-w-0 truncate">{text.subtitle}</span>
                    <span className="shrink-0">{time}</span>
                </span>
            )}
        </button>
    );
}
