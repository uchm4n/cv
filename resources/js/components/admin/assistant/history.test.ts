import { describe, expect, it } from 'vite-plus/test';

import type { AssistantMessageView } from '@/types';

import { mergeOlderMessages, prependScrollTop, rangeIncludesNow } from './history';

function message(id: number): AssistantMessageView {
    return {
        id,
        role: 'user',
        status: 'complete',
        content: '',
        reasoning: null,
        activities: [],
        results: [],
        error: null,
        created_at: '',
    };
}

describe('mergeOlderMessages', () => {
    it('prepends older messages and drops duplicates', () => {
        expect(mergeOlderMessages([message(2), message(3)], [message(1), message(2)]).map((item) => item.id)).toEqual([
            1, 2, 3,
        ]);
    });
});

describe('prependScrollTop', () => {
    it('keeps the same content under the viewport after prepending', () => {
        expect(prependScrollTop({ scrollTop: 100, scrollHeight: 500 }, 700)).toBe(300);
    });
});

describe('rangeIncludesNow', () => {
    const from = '2026-12-07T00:00:00Z';
    const to = '2026-12-08T00:00:00Z';

    it('includes from, excludes to, and rejects outside values', () => {
        expect(rangeIncludesNow(from, to, Date.parse(from))).toBe(true);
        expect(rangeIncludesNow(from, to, Date.parse('2026-12-07T12:00:00Z'))).toBe(true);
        expect(rangeIncludesNow(from, to, Date.parse(to))).toBe(false);
        expect(rangeIncludesNow(from, to, Date.parse(from) - 1)).toBe(false);
    });
});
