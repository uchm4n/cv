import { useEffect, useRef, useState } from 'react';

import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';
import type { PipelineCard, ScanMapData } from '@/types';

import PipelineBlock, { AppliedDot, pipelineTone } from './PipelineBlock';
import { clusterByGap, formatDateParam, groupByDay, pipelineCardText } from './helpers';

const HOUR_HEIGHT = 64;
const DAY_HEIGHT = 24 * HOUR_HEIGHT;
const CARD_HEIGHT = 52;
const AXIS_HOURS = [0, 3, 6, 9, 12, 15, 18, 21];
const weekdayFormat = new Intl.DateTimeFormat(undefined, { weekday: 'short' });
const dateFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });

interface WeekViewProps {
    scanMap: ScanMapData;
    onSelect: (pipelineId: number) => void;
}

interface ClusterCardProps {
    items: PipelineCard[];
    onSelect: (pipelineId: number) => void;
}

function ClusterCard({ items, onSelect }: ClusterCardProps) {
    const [open, setOpen] = useState(false);
    const first = items[0];
    const text = pipelineCardText(first);
    const meta = [text.subtitle, text.status].filter(Boolean).join(' · ');

    function select(pipelineId: number) {
        setOpen(false);
        onSelect(pipelineId);
    }

    return (
        <Popover open={open} onOpenChange={setOpen}>
            <PopoverTrigger asChild>
                <button
                    type="button"
                    aria-label={`${text.title}${items.some((item) => item.applied_at !== null) ? ', applied' : ''}, ${items.length} pipelines`}
                    className={cn(
                        'flex h-[52px] w-full flex-col justify-center rounded-md border px-2 py-1 text-left text-xs transition-colors hover:brightness-95 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring',
                        pipelineTone(first),
                    )}
                >
                    <span className="flex items-center justify-between gap-1">
                        <span className="flex min-w-0 items-center gap-1">
                            <AppliedDot
                                appliedAt={items.find((item) => item.applied_at !== null)?.applied_at ?? null}
                            />
                            <span className="min-w-0 truncate font-medium">{text.title}</span>
                        </span>
                        <span className="shrink-0 rounded bg-background/70 px-1 text-[10px] font-semibold">
                            +{items.length}
                        </span>
                    </span>
                    <span className="mt-0.5 flex items-center justify-between gap-1 text-[10px] opacity-70">
                        <span className="min-w-0 truncate">{meta}</span>
                        <span className="shrink-0">{timeFormat.format(new Date(first.display_at))}</span>
                    </span>
                </button>
            </PopoverTrigger>
            <PopoverContent align="start" className="max-h-[70vh] w-80 overflow-y-auto p-2">
                <p className="px-1 pb-1.5 text-xs font-medium text-muted-foreground">
                    {items.length} pipelines at this time
                </p>
                <div className="space-y-1">
                    {items.map((item) => (
                        <PipelineBlock key={item.pipeline_id} card={item} compact onSelect={select} />
                    ))}
                </div>
            </PopoverContent>
        </Popover>
    );
}

export default function WeekView({ scanMap, onSelect }: WeekViewProps) {
    const scrollRef = useRef<HTMLDivElement>(null);
    const [today, setToday] = useState<string | null>(null);
    const start = new Date(scanMap.from);
    const days = Array.from({ length: 7 }, (_, index) => {
        const day = new Date(start);
        day.setDate(day.getDate() + index);

        return day;
    });
    const byDay = groupByDay(scanMap.entries);

    useEffect(() => {
        setToday(formatDateParam(new Date()));

        if (scrollRef.current) {
            scrollRef.current.scrollTop = 7 * HOUR_HEIGHT;
        }
    }, [scanMap.date]);

    const now = new Date();
    const nowMinutes = now.getHours() * 60 + now.getMinutes();
    const nowTop = (nowMinutes / 1440) * DAY_HEIGHT;

    return (
        <div ref={scrollRef} className="max-h-[640px] overflow-auto rounded-md border border-border/70">
            <div className="min-w-[920px]">
                <div className="sticky top-0 z-10 grid grid-cols-[48px_repeat(7,minmax(0,1fr))] border-b border-border bg-card">
                    <div />
                    {days.map((day) => {
                        const key = formatDateParam(day);
                        const isToday = key === today;

                        return (
                            <div
                                key={key}
                                className={cn(
                                    'border-l border-border px-2 py-2 text-center text-xs',
                                    isToday && 'bg-accent/40',
                                )}
                            >
                                <p className="font-medium">{weekdayFormat.format(day)}</p>
                                <p className="text-muted-foreground">{dateFormat.format(day)}</p>
                            </div>
                        );
                    })}
                </div>

                <div className="grid grid-cols-[48px_repeat(7,minmax(0,1fr))]">
                    <div className="relative" style={{ height: DAY_HEIGHT }}>
                        {AXIS_HOURS.map((hour) => (
                            <span
                                key={hour}
                                className="absolute right-1 -translate-y-1/2 text-[10px] text-muted-foreground"
                                style={{ top: hour * HOUR_HEIGHT }}
                            >
                                {String(hour).padStart(2, '0')}:00
                            </span>
                        ))}
                    </div>

                    {days.map((day) => {
                        const key = formatDateParam(day);
                        const isToday = key === today;
                        const clusters = clusterByGap(byDay.get(key) ?? [], 60);

                        return (
                            <div
                                key={key}
                                className={cn('relative border-l border-border', isToday && 'bg-accent/10')}
                                style={{ height: DAY_HEIGHT }}
                            >
                                {clusters.map((cluster) => {
                                    const at = new Date(cluster.at);
                                    const minutes = at.getHours() * 60 + at.getMinutes();
                                    const top = (minutes / 1440) * DAY_HEIGHT;

                                    return (
                                        <div
                                            key={cluster.key}
                                            className="absolute inset-x-1"
                                            style={{ top, height: CARD_HEIGHT }}
                                        >
                                            {cluster.items.length === 1 ? (
                                                <PipelineBlock card={cluster.items[0]} compact onSelect={onSelect} />
                                            ) : (
                                                <ClusterCard items={cluster.items} onSelect={onSelect} />
                                            )}
                                        </div>
                                    );
                                })}

                                {isToday && (
                                    <div
                                        className="pointer-events-none absolute inset-x-0 z-10"
                                        style={{ top: nowTop }}
                                    >
                                        <div className="relative border-t border-destructive">
                                            <span className="absolute -top-0.5 left-0 size-1.5 -translate-x-1/2 rounded-full bg-destructive" />
                                        </div>
                                    </div>
                                )}
                            </div>
                        );
                    })}
                </div>
            </div>
        </div>
    );
}
