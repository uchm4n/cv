import { useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';
import type { PipelineCard, ScanMapData } from '@/types';

import PipelineBlock, { AppliedDot, pipelineTone } from './PipelineBlock';
import { clusterByGap, formatDateParam, groupByHost, pipelineCardText } from './helpers';

const MINUTE_WIDTH = 3;
const HOUR_WIDTH = 60 * MINUTE_WIDTH;
const TRACK_WIDTH = 24 * HOUR_WIDTH;
const LANE_WIDTH = 128;
const CARD_WIDTH = 150;
const AXIS_HOURS = [0, 3, 6, 9, 12, 15, 18, 21];
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });

interface DayViewProps {
    scanMap: ScanMapData;
    onSelect: (pipelineId: number) => void;
    onToday: () => void;
    onWeek: () => void;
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
                        'flex h-[52px] w-[150px] flex-col justify-center rounded-md border px-2 py-1 text-left text-xs transition-colors hover:brightness-95 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring',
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

export default function DayView({ scanMap, onSelect, onToday, onWeek }: DayViewProps) {
    const scrollRef = useRef<HTMLDivElement>(null);
    const [today, setToday] = useState<string | null>(null);
    const [nowLeft, setNowLeft] = useState<number | null>(null);
    const dayKey = formatDateParam(new Date(scanMap.from));
    const lanes = [...groupByHost(scanMap.entries)].sort(([, a], [, b]) => {
        const first = Math.min(...a.map((item) => Date.parse(item.display_at)));
        const second = Math.min(...b.map((item) => Date.parse(item.display_at)));

        return first - second;
    });

    useEffect(() => {
        const todayKey = formatDateParam(new Date());
        setToday(todayKey);

        const scroll = scrollRef.current;

        if (todayKey === dayKey) {
            const now = new Date();
            const nowLeft = (now.getHours() * 60 + now.getMinutes()) * MINUTE_WIDTH;
            setNowLeft(nowLeft);

            if (scroll) {
                const visible = Math.max(0, scroll.clientWidth - LANE_WIDTH);
                scroll.scrollLeft = Math.max(0, nowLeft - visible / 2);
            }

            return;
        }

        setNowLeft(null);

        const first = scanMap.entries.reduce<number | null>((earliest, entry) => {
            const at = new Date(entry.display_at);
            const left = (at.getHours() * 60 + at.getMinutes()) * MINUTE_WIDTH;

            return earliest === null || left < earliest ? left : earliest;
        }, null);

        if (scroll) {
            scroll.scrollLeft = first === null ? 7 * HOUR_WIDTH : Math.max(0, first - 120);
        }
    }, [scanMap.date, scanMap.from, scanMap.entries, dayKey]);

    if (lanes.length === 0) {
        return (
            <div className="flex min-h-40 flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border/70 p-6 text-center">
                <p className="text-sm text-muted-foreground">No scans on this day.</p>
                <div className="flex gap-2">
                    <Button variant="link" size="sm" onClick={onToday}>
                        Today
                    </Button>
                    <Button variant="link" size="sm" onClick={onWeek}>
                        This week
                    </Button>
                </div>
            </div>
        );
    }

    return (
        <div ref={scrollRef} className="max-h-[560px] overflow-auto rounded-md border border-border/70">
            <div style={{ width: LANE_WIDTH + TRACK_WIDTH }}>
                <div className="sticky top-0 z-20 flex border-b border-border bg-card">
                    <div className="sticky left-0 z-20 w-32 shrink-0 border-r border-border bg-card" />
                    <div className="relative shrink-0" style={{ width: TRACK_WIDTH, height: 28 }}>
                        {AXIS_HOURS.map((hour) => (
                            <span
                                key={hour}
                                className="absolute top-1.5 -translate-x-1/2 text-[10px] text-muted-foreground"
                                style={{ left: hour * HOUR_WIDTH }}
                            >
                                {String(hour).padStart(2, '0')}:00
                            </span>
                        ))}
                    </div>
                </div>

                {lanes.map(([host, entries]) => {
                    const clusters = clusterByGap(entries, 60);

                    return (
                        <div key={host} className="flex border-b border-border last:border-b-0">
                            <div className="sticky left-0 z-10 flex w-32 shrink-0 flex-col justify-center border-r border-border bg-card px-2 py-1">
                                <p className="truncate text-xs font-medium" title={host}>
                                    {host}
                                </p>
                                <p className="text-[10px] text-muted-foreground">
                                    {entries.length} pipeline{entries.length === 1 ? '' : 's'}
                                </p>
                            </div>
                            <div className="relative h-16 shrink-0" style={{ width: TRACK_WIDTH }}>
                                {Array.from({ length: 25 }, (_, hour) => (
                                    <div
                                        key={hour}
                                        className="absolute inset-y-0 border-l border-border/40"
                                        style={{ left: hour * HOUR_WIDTH }}
                                    />
                                ))}

                                {clusters.map((cluster) => {
                                    const at = new Date(cluster.at);
                                    const minutes = at.getHours() * 60 + at.getMinutes();
                                    const left = minutes * MINUTE_WIDTH;

                                    return (
                                        <div
                                            key={cluster.key}
                                            className="absolute top-1.5"
                                            style={{ left, width: CARD_WIDTH }}
                                        >
                                            {cluster.items.length === 1 ? (
                                                <PipelineBlock card={cluster.items[0]} compact onSelect={onSelect} />
                                            ) : (
                                                <ClusterCard items={cluster.items} onSelect={onSelect} />
                                            )}
                                        </div>
                                    );
                                })}

                                {today === dayKey && nowLeft !== null && (
                                    <div
                                        className="pointer-events-none absolute inset-y-0 z-20 border-l border-destructive"
                                        style={{ left: nowLeft }}
                                    />
                                )}
                            </div>
                        </div>
                    );
                })}
            </div>
        </div>
    );
}
