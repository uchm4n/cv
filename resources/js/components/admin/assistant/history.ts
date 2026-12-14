import type { AssistantMessageView } from '@/types';

export function mergeOlderMessages(
    current: AssistantMessageView[],
    older: AssistantMessageView[],
): AssistantMessageView[] {
    const loaded = new Set(current.map((message) => message.id));

    return [...older.filter((message) => !loaded.has(message.id)), ...current];
}

export function prependScrollTop(
    previous: { scrollTop: number; scrollHeight: number },
    nextScrollHeight: number,
): number {
    return nextScrollHeight - previous.scrollHeight + previous.scrollTop;
}

export function rangeIncludesNow(from: string, to: string, now = Date.now()): boolean {
    return Date.parse(from) <= now && now < Date.parse(to);
}
