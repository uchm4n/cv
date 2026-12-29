import { useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';

import { parseDateParam } from '@/components/admin/scan-map/helpers';
import { cn } from '@/lib/utils';
import type { ScanView } from '@/types';

import {
    bucketIndexAt,
    buildAppliedActivity,
    nextActiveBucket,
    validActiveIndex,
    type ActivityKey,
} from './applied-activity';

interface AppliedJobsActivityProps {
    view: ScanView;
    date: string;
    appliedInRange: string[];
}

const BAR_HEIGHT = 32;
const NAV_KEYS: readonly string[] = ['ArrowLeft', 'ArrowRight', 'Home', 'End'];

function isActivityKey(key: string): key is ActivityKey {
    return NAV_KEYS.includes(key);
}

function barHeight(count: number, maxCount: number): number {
    if (count === 0) {
        return 2;
    }

    return Math.max(4, Math.round((count / maxCount) * BAR_HEIGHT));
}

function tooltipJustify(index: number, count: number): string {
    if (index < count / 3) {
        return 'justify-start';
    }

    if (index >= (count * 2) / 3) {
        return 'justify-end';
    }

    return 'justify-center';
}

export default function AppliedJobsActivity(props: AppliedJobsActivityProps) {
    return <AppliedJobsActivityChart key={`${props.view}:${props.date}`} {...props} />;
}

function AppliedJobsActivityChart({ view, date, appliedInRange }: AppliedJobsActivityProps) {
    const activity = buildAppliedActivity(view, parseDateParam(date), appliedInRange);
    const [rawActiveIndex, setActiveIndex] = useState<number | null>(null);
    const barAreaRef = useRef<HTMLDivElement>(null);
    const count = activity.buckets.length;
    const activeIndex = validActiveIndex(rawActiveIndex, count);
    const maxCount = Math.max(1, ...activity.buckets.map((bucket) => bucket.count));
    const activeTooltip = activeIndex === null ? '' : activity.buckets[activeIndex].tooltip;

    function indexAt(clientX: number): number {
        const rect = barAreaRef.current?.getBoundingClientRect();

        return rect ? bucketIndexAt(clientX, rect.left, rect.width, count) : 0;
    }

    function handleKeyDown(event: KeyboardEvent<HTMLDivElement>) {
        if (!isActivityKey(event.key)) {
            return;
        }

        event.preventDefault();
        const key = event.key;
        setActiveIndex((current) => nextActiveBucket(validActiveIndex(current, count), key, count));
    }

    function handlePointerDown(event: PointerEvent<HTMLDivElement>) {
        event.currentTarget.setPointerCapture(event.pointerId);
        setActiveIndex(indexAt(event.clientX));
    }

    function handlePointerMove(event: PointerEvent<HTMLDivElement>) {
        if (event.pointerType === 'mouse' || event.currentTarget.hasPointerCapture(event.pointerId)) {
            setActiveIndex(indexAt(event.clientX));
        }
    }

    function releasePointer(event: PointerEvent<HTMLDivElement>) {
        if (event.currentTarget.hasPointerCapture(event.pointerId)) {
            event.currentTarget.releasePointerCapture(event.pointerId);
        }
    }

    function handlePointerUp(event: PointerEvent<HTMLDivElement>) {
        releasePointer(event);
    }

    function handlePointerCancel(event: PointerEvent<HTMLDivElement>) {
        releasePointer(event);
        setActiveIndex(null);
    }

    function handlePointerLeave(event: PointerEvent<HTMLDivElement>) {
        if (event.pointerType === 'mouse') {
            setActiveIndex(null);
        }
    }

    return (
        <div className="mt-3">
            <p className="text-xs text-muted-foreground">{activity.caption}</p>
            <div
                role="img"
                tabIndex={0}
                aria-label={`${activity.summary}. Use left and right arrow keys to inspect bars.`}
                className="relative mt-2 rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
                onBlur={() => setActiveIndex(null)}
                onFocus={() => setActiveIndex((current) => validActiveIndex(current, count) ?? 0)}
                onKeyDown={handleKeyDown}
            >
                {activeIndex !== null && (
                    <div
                        className={cn(
                            'pointer-events-none absolute inset-x-0 bottom-full z-20 mb-1 flex',
                            tooltipJustify(activeIndex, count),
                        )}
                    >
                        <span className="rounded-md bg-foreground px-2 py-1 text-[10px] leading-tight whitespace-nowrap text-background shadow-sm">
                            {activity.buckets[activeIndex].tooltip}
                        </span>
                    </div>
                )}
                <div
                    ref={barAreaRef}
                    className="flex h-8 touch-pan-y items-end gap-[2px] select-none"
                    onPointerDown={handlePointerDown}
                    onPointerMove={handlePointerMove}
                    onPointerUp={handlePointerUp}
                    onPointerCancel={handlePointerCancel}
                    onPointerLeave={handlePointerLeave}
                >
                    {activity.buckets.map((bucket, index) => {
                        const active = activeIndex === index;

                        return (
                            <div
                                key={bucket.key}
                                data-bucket={bucket.key}
                                className="flex h-full min-w-0 flex-1 items-end"
                            >
                                <div
                                    className={cn(
                                        'w-full rounded-t-sm',
                                        bucket.count === 0 ? 'bg-muted-foreground/25' : 'bg-primary',
                                        activeIndex !== null && !active && 'opacity-50',
                                    )}
                                    style={{ height: `${barHeight(bucket.count, maxCount)}px` }}
                                />
                            </div>
                        );
                    })}
                </div>
                <div className="mt-1 flex gap-[2px]" aria-hidden="true">
                    {activity.buckets.map((bucket) => (
                        <span
                            key={bucket.key}
                            className="min-w-0 flex-1 text-center text-[10px] leading-none whitespace-nowrap text-muted-foreground"
                        >
                            {bucket.shortLabel || '\u00a0'}
                        </span>
                    ))}
                </div>
            </div>
            <span className="sr-only" aria-live="polite">
                {activeTooltip}
            </span>
        </div>
    );
}
