import { xsrfToken } from '@/lib/utils';
import type { PipelineCard, PipelineStatus, ScanView } from '@/types';

export interface Cluster {
    key: string;
    at: string;
    items: PipelineCard[];
}

export function viewRange(view: ScanView, date: Date): { from: Date; to: Date } {
    const year = date.getFullYear();
    const month = date.getMonth();
    const day = date.getDate();

    if (view === 'month') {
        return {
            from: new Date(year, month, 1, 0, 0, 0, 0),
            to: new Date(year, month + 1, 1, 0, 0, 0, 0),
        };
    }

    const offset = view === 'week' ? (date.getDay() + 6) % 7 : 0;
    const from = new Date(year, month, day - offset, 0, 0, 0, 0);
    const to = new Date(year, month, day - offset + (view === 'week' ? 7 : 1), 0, 0, 0, 0);

    return { from, to };
}

export function formatDateParam(date: Date): string {
    const month = String(date.getMonth() + 1).padStart(2, '0');
    const day = String(date.getDate()).padStart(2, '0');

    return `${date.getFullYear()}-${month}-${day}`;
}

export function parseDateParam(value: string): Date {
    const [year, month, day] = value.split('-').map(Number);

    return new Date(year, (month || 1) - 1, day || 1, 0, 0, 0, 0);
}

export function initialCalendarDate(dateProvided: boolean, serverDate: string): Date {
    return dateProvided ? parseDateParam(serverDate) : new Date();
}

export function shiftDate(view: ScanView, date: Date, steps: number): Date {
    const next = new Date(date);

    if (view === 'month') {
        next.setDate(1);
        next.setMonth(next.getMonth() + steps);
    } else if (view === 'week') {
        next.setDate(next.getDate() + steps * 7);
    } else {
        next.setDate(next.getDate() + steps);
    }

    return next;
}

export interface PipelineCardText {
    title: string;
    subtitle: string;
    status: PipelineStatus | null;
}

export function pipelineCardText(card: PipelineCard): PipelineCardText {
    const title = card.title || card.company || card.host;
    const parts: string[] = [];

    if (card.title) {
        if (card.company) {
            parts.push(card.company);
        }

        parts.push(card.host);
    } else if (card.company) {
        parts.push(card.host);
    }

    return {
        title,
        subtitle: parts.join(' · '),
        status: card.status === 'evaluated' ? null : card.status,
    };
}

export function monthGridDays(date: Date): Date[] {
    const first = new Date(date.getFullYear(), date.getMonth(), 1);
    const offset = (first.getDay() + 6) % 7;

    return Array.from(
        { length: 42 },
        (_, index) => new Date(first.getFullYear(), first.getMonth(), 1 - offset + index),
    );
}

export function pipelineCountLabel(count: number): string {
    return `${count} pipeline${count === 1 ? '' : 's'}`;
}

export function groupByDay(entries: PipelineCard[]): Map<string, PipelineCard[]> {
    const groups = new Map<string, PipelineCard[]>();

    for (const entry of entries) {
        const key = formatDateParam(new Date(entry.display_at));
        const group = groups.get(key);

        if (group) {
            group.push(entry);
        } else {
            groups.set(key, [entry]);
        }
    }

    return groups;
}

export function groupByHost(entries: PipelineCard[]): Map<string, PipelineCard[]> {
    const groups = new Map<string, PipelineCard[]>();

    for (const entry of entries) {
        const key = entry.host || 'unknown';
        const group = groups.get(key);

        if (group) {
            group.push(entry);
        } else {
            groups.set(key, [entry]);
        }
    }

    return groups;
}

export function canTailor(status: PipelineStatus, hasScan: boolean): boolean {
    return status === 'evaluated' && hasScan;
}

export function clusterByGap(entries: PipelineCard[], gapMinutes: number): Cluster[] {
    const sorted = [...entries].sort((a, b) => Date.parse(a.display_at) - Date.parse(b.display_at));
    const clusters: Cluster[] = [];
    const gapMs = gapMinutes * 60 * 1000;

    for (const entry of sorted) {
        const cluster = clusters[clusters.length - 1];
        const previous = cluster?.items[cluster.items.length - 1];

        if (!cluster || !previous || Date.parse(entry.display_at) - Date.parse(previous.display_at) > gapMs) {
            clusters.push({ key: String(entry.pipeline_id), at: entry.display_at, items: [entry] });
        } else {
            cluster.items.push(entry);
        }
    }

    return clusters;
}

export async function markPipelineApplied(pipelineId: number): Promise<string> {
    const response = await fetch(`/admin/pipelines/${pipelineId}/applied`, {
        method: 'PUT',
        headers: { Accept: 'application/json', 'X-XSRF-TOKEN': xsrfToken() },
    });
    const payload = (await response.json().catch(() => null)) as {
        applied_at?: unknown;
        message?: string;
    } | null;

    if (!response.ok || typeof payload?.applied_at !== 'string') {
        throw new Error(payload?.message ?? `Could not mark the job as applied (${response.status}).`);
    }

    return payload.applied_at;
}
