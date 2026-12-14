import { useEffect, useState } from 'react';

import { cn } from '@/lib/utils';
import type { ScanMapData } from '@/types';

import PipelineBlock from './PipelineBlock';
import { formatDateParam, groupByDay, parseDateParam } from './helpers';

const weekdays = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

interface MonthViewProps {
    scanMap: ScanMapData;
    onSelect: (pipelineId: number) => void;
    onMore: (date: Date) => void;
}

export default function MonthView({ scanMap, onSelect, onMore }: MonthViewProps) {
    const [today, setToday] = useState<string | null>(null);
    const month = parseDateParam(scanMap.date);
    const first = new Date(month.getFullYear(), month.getMonth(), 1);
    const offset = (first.getDay() + 6) % 7;
    const days = Array.from(
        { length: 42 },
        (_, index) => new Date(month.getFullYear(), month.getMonth(), 1 - offset + index),
    );
    const byDay = groupByDay(scanMap.entries);

    useEffect(() => {
        setToday(formatDateParam(new Date()));
    }, [scanMap.date]);

    return (
        <div className="overflow-x-auto">
            <div className="min-w-[840px]">
                <div className="grid grid-cols-7 border-b border-border text-xs font-medium text-muted-foreground">
                    {weekdays.map((day) => (
                        <div key={day} className="px-2 py-1.5 text-center">
                            {day}
                        </div>
                    ))}
                </div>
                <div className="grid grid-cols-7">
                    {days.map((day) => {
                        const key = formatDateParam(day);
                        const entries = [...(byDay.get(key) ?? [])].sort(
                            (a, b) => Date.parse(a.display_at) - Date.parse(b.display_at),
                        );
                        const inMonth = day.getMonth() === month.getMonth();
                        const isToday = key === today;

                        return (
                            <div
                                key={key}
                                className={cn(
                                    'min-h-28 border-r border-b border-border p-1.5 last:border-r-0',
                                    !inMonth && 'bg-muted/40 text-muted-foreground',
                                    isToday && 'bg-accent/40',
                                )}
                            >
                                <div className="mb-1 flex items-center justify-between px-0.5">
                                    <span
                                        className={cn(
                                            'inline-flex size-5 items-center justify-center rounded-full text-xs',
                                            isToday && 'bg-primary font-semibold text-primary-foreground',
                                        )}
                                    >
                                        {day.getDate()}
                                    </span>
                                    {entries.length > 0 && (
                                        <span className="text-[10px] text-muted-foreground">{entries.length}</span>
                                    )}
                                </div>
                                <div className="space-y-1">
                                    {entries.slice(0, 3).map((entry) => (
                                        <PipelineBlock
                                            key={entry.pipeline_id}
                                            card={entry}
                                            compact
                                            onSelect={onSelect}
                                        />
                                    ))}
                                    {entries.length > 3 && (
                                        <button
                                            type="button"
                                            onClick={() => onMore(day)}
                                            className="w-full rounded px-1 py-0.5 text-left text-[11px] font-medium text-primary hover:underline"
                                        >
                                            +{entries.length - 3} more
                                        </button>
                                    )}
                                </div>
                            </div>
                        );
                    })}
                </div>
            </div>
        </div>
    );
}
