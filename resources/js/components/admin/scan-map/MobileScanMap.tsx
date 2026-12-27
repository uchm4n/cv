import { useEffect, useRef, useState } from 'react';

import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { cn } from '@/lib/utils';
import type { PipelineCard, ScanMapData, ScanView } from '@/types';

import PipelineBlock, { pipelineDotTone } from './PipelineBlock';
import { formatDateParam, groupByDay, groupByHost, monthGridDays, parseDateParam, pipelineCountLabel } from './helpers';

const MAX_DAY_DOTS = 3;
const weekdays = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
const weekdayFormat = new Intl.DateTimeFormat(undefined, { weekday: 'short' });
const fullDayFormat = new Intl.DateTimeFormat(undefined, {
    weekday: 'long',
    month: 'long',
    day: 'numeric',
    year: 'numeric',
});

export interface MobileScanMapProps {
    view: ScanView;
    scanMap: ScanMapData;
    onSelect: (pipelineId: number) => void;
    onToday: () => void;
    onWeek: () => void;
}

export interface DaySheetState {
    day: Date;
    open: boolean;
}

export function openDaySheet(day: Date): DaySheetState {
    return { day, open: true };
}

export function closeDaySheet(state: DaySheetState): DaySheetState {
    return state.open ? { ...state, open: false } : state;
}

function DayDots({ entries }: { entries: PipelineCard[] }) {
    const shown = entries.slice(0, MAX_DAY_DOTS);
    const overflow = entries.length - shown.length;

    return (
        <span className="flex min-h-2 max-w-full flex-wrap items-center justify-center gap-0.5" aria-hidden="true">
            {shown.map((entry) => (
                <span
                    key={entry.pipeline_id}
                    className={cn('size-1.5 shrink-0 rounded-full', pipelineDotTone(entry))}
                />
            ))}
            {overflow > 0 && <span className="text-[9px] leading-none text-muted-foreground">+{overflow}</span>}
        </span>
    );
}

function dayAriaLabel(day: Date, entries: PipelineCard[]): string {
    return `${fullDayFormat.format(day)}, ${pipelineCountLabel(entries.length)}`;
}

function DayCell({
    day,
    entries,
    isToday,
    muted = false,
    showWeekday = false,
    onSelect,
}: {
    day: Date;
    entries: PipelineCard[];
    isToday: boolean;
    muted?: boolean;
    showWeekday?: boolean;
    onSelect: (day: Date) => void;
}) {
    return (
        <button
            type="button"
            onClick={() => onSelect(day)}
            aria-label={dayAriaLabel(day, entries)}
            className={cn(
                'flex min-h-12 min-w-0 flex-col items-center justify-center gap-1 rounded-md px-0.5 py-1.5 text-xs transition-colors hover:bg-accent/40 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring',
                showWeekday && 'min-h-16 border border-border/70 py-2',
                muted && 'text-muted-foreground/50',
                isToday && 'bg-accent/40',
                showWeekday && isToday && 'border-primary/40',
            )}
        >
            {showWeekday && <span className="text-[10px] text-muted-foreground">{weekdayFormat.format(day)}</span>}
            <span
                className={cn(
                    'inline-flex size-5 items-center justify-center rounded-full font-medium',
                    isToday && 'bg-primary text-primary-foreground',
                )}
            >
                {day.getDate()}
            </span>
            <DayDots entries={entries} />
        </button>
    );
}

function WeekOverview({
    start,
    byDay,
    today,
    onSelectDay,
}: {
    start: Date;
    byDay: Map<string, PipelineCard[]>;
    today: string | null;
    onSelectDay: (day: Date) => void;
}) {
    const days = Array.from({ length: 7 }, (_, index) => {
        const day = new Date(start);
        day.setDate(day.getDate() + index);

        return day;
    });

    return (
        <div className="grid grid-cols-7 gap-1">
            {days.map((day) => {
                const key = formatDateParam(day);
                const entries = byDay.get(key) ?? [];

                return (
                    <DayCell
                        key={key}
                        day={day}
                        entries={entries}
                        isToday={key === today}
                        showWeekday
                        onSelect={onSelectDay}
                    />
                );
            })}
        </div>
    );
}

function MonthOverview({
    date,
    byDay,
    today,
    onSelectDay,
}: {
    date: Date;
    byDay: Map<string, PipelineCard[]>;
    today: string | null;
    onSelectDay: (day: Date) => void;
}) {
    const days = monthGridDays(date);

    return (
        <div>
            <div className="grid grid-cols-7 pb-1 text-center text-[11px] font-medium text-muted-foreground">
                {weekdays.map((weekday) => (
                    <div key={weekday}>{weekday}</div>
                ))}
            </div>
            <div className="grid grid-cols-7 gap-1">
                {days.map((day) => {
                    const key = formatDateParam(day);
                    const entries = byDay.get(key) ?? [];
                    const inMonth = day.getMonth() === date.getMonth();

                    return (
                        <DayCell
                            key={key}
                            day={day}
                            entries={entries}
                            isToday={key === today}
                            muted={!inMonth}
                            onSelect={onSelectDay}
                        />
                    );
                })}
            </div>
        </div>
    );
}

export function DaySheetEntries({
    entries,
    onSelect,
}: {
    entries: PipelineCard[];
    onSelect: (pipelineId: number) => void;
}) {
    const sorted = [...entries].sort((a, b) => Date.parse(a.display_at) - Date.parse(b.display_at));

    if (sorted.length === 0) {
        return <p className="px-4 pb-4 text-sm text-muted-foreground">No scans on this day.</p>;
    }

    return (
        <div className="space-y-1.5 px-4 pb-4">
            {sorted.map((entry) => (
                <PipelineBlock key={entry.pipeline_id} card={entry} onSelect={onSelect} />
            ))}
        </div>
    );
}

function DaySheet({
    sheet,
    entries,
    onSelect,
    onOpenChange,
    onClosed,
}: {
    sheet: DaySheetState | null;
    entries: PipelineCard[];
    onSelect: (pipelineId: number) => void;
    onOpenChange: (open: boolean) => void;
    onClosed: () => void;
}) {
    return (
        <Sheet open={sheet?.open ?? false} onOpenChange={onOpenChange}>
            <SheetContent side="bottom" className="max-h-[80vh] gap-0 overflow-y-auto" onCloseAutoFocus={onClosed}>
                {sheet && (
                    <>
                        <SheetHeader>
                            <SheetTitle>{fullDayFormat.format(sheet.day)}</SheetTitle>
                            <SheetDescription>{pipelineCountLabel(entries.length)}</SheetDescription>
                        </SheetHeader>
                        <DaySheetEntries entries={entries} onSelect={onSelect} />
                    </>
                )}
            </SheetContent>
        </Sheet>
    );
}

function MobileDayList({
    scanMap,
    onSelect,
    onToday,
    onWeek,
}: Pick<MobileScanMapProps, 'scanMap' | 'onSelect' | 'onToday' | 'onWeek'>) {
    if (scanMap.entries.length === 0) {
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

    const lanes = [...groupByHost(scanMap.entries)].sort(([, a], [, b]) => {
        const first = Math.min(...a.map((item) => Date.parse(item.display_at)));
        const second = Math.min(...b.map((item) => Date.parse(item.display_at)));

        return first - second;
    });

    return (
        <div className="space-y-4">
            {lanes.map(([host, entries]) => {
                const sorted = [...entries].sort((a, b) => Date.parse(a.display_at) - Date.parse(b.display_at));

                return (
                    <section key={host} className="space-y-1.5">
                        <div className="flex items-baseline justify-between gap-2">
                            <h3 className="min-w-0 truncate text-sm font-medium" title={host}>
                                {host}
                            </h3>
                            <span className="shrink-0 text-xs text-muted-foreground">
                                {pipelineCountLabel(entries.length)}
                            </span>
                        </div>
                        {sorted.map((entry) => (
                            <PipelineBlock key={entry.pipeline_id} card={entry} onSelect={onSelect} />
                        ))}
                    </section>
                );
            })}
        </div>
    );
}

export default function MobileScanMap({ view, scanMap, onSelect, onToday, onWeek }: MobileScanMapProps) {
    const [daySheet, setDaySheet] = useState<DaySheetState | null>(null);
    const pendingPipelineRef = useRef<number | null>(null);
    const [today, setToday] = useState<string | null>(null);
    const byDay = groupByDay(scanMap.entries);

    useEffect(() => {
        setToday(formatDateParam(new Date()));
    }, [scanMap.date]);

    function openDay(day: Date) {
        pendingPipelineRef.current = null;
        setDaySheet(openDaySheet(day));
    }

    function closeSheet() {
        setDaySheet((current) => (current ? closeDaySheet(current) : current));
    }

    function handleSheetClosed() {
        const pipelineId = pendingPipelineRef.current;
        pendingPipelineRef.current = null;

        if (pipelineId !== null) {
            onSelect(pipelineId);
        }
    }

    if (view === 'day') {
        return <MobileDayList scanMap={scanMap} onSelect={onSelect} onToday={onToday} onWeek={onWeek} />;
    }

    const selectedEntries = daySheet ? (byDay.get(formatDateParam(daySheet.day)) ?? []) : [];

    return (
        <>
            {view === 'week' && (
                <WeekOverview start={new Date(scanMap.from)} byDay={byDay} today={today} onSelectDay={openDay} />
            )}
            {view === 'month' && (
                <MonthOverview date={parseDateParam(scanMap.date)} byDay={byDay} today={today} onSelectDay={openDay} />
            )}
            <DaySheet
                sheet={daySheet}
                entries={selectedEntries}
                onSelect={(pipelineId) => {
                    pendingPipelineRef.current = pipelineId;
                    closeSheet();
                }}
                onOpenChange={(open) => {
                    if (!open) {
                        pendingPipelineRef.current = null;
                        closeSheet();
                    }
                }}
                onClosed={handleSheetClosed}
            />
        </>
    );
}
