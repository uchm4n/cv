import { describe, expect, it } from 'vite-plus/test';

import type { AssistantFrame, AssistantMessageView } from '@/types';

import { applyFrame, applyLiveFrame } from './reducer';

const base = (): AssistantMessageView => ({
    id: 1,
    role: 'assistant',
    status: 'streaming',
    content: '',
    reasoning: '',
    activities: [],
    results: [],
    error: null,
    created_at: '2026-12-06T10:00:00Z',
});

describe('applyFrame', () => {
    it('appends reasoning and text', () => {
        let messages = [base()];
        messages = applyFrame(messages, { type: 'reasoning_delta', message_id: 1, delta: 'think' });
        messages = applyFrame(messages, { type: 'text_delta', message_id: 1, delta: 'hello' });
        expect(messages[0].reasoning).toBe('think');
        expect(messages[0].content).toBe('hello');
    });

    it('records tool activity and results', () => {
        let messages = [base()];
        messages = applyFrame(messages, {
            type: 'tool_start',
            message_id: 1,
            tool: 'search_pipelines',
            input: { query: 'Rust' },
        });
        messages = applyFrame(messages, {
            type: 'tool_end',
            message_id: 1,
            tool: 'search_pipelines',
            output: { kind: 'pipelines', items: [] },
            error: null,
        });
        messages = applyFrame(messages, {
            type: 'result',
            message_id: 1,
            result: { kind: 'pipelines', items: [] },
        });
        expect(messages[0].activities).toHaveLength(1);
        expect(messages[0].activities[0].output).toEqual({ kind: 'pipelines', items: [] });
        expect(messages[0].results).toHaveLength(1);
    });

    it('upserts a missing message and completes it', () => {
        let messages = applyFrame([], { type: 'text_delta', message_id: 5, delta: 'hi' });
        expect(messages[0].id).toBe(5);
        messages = applyFrame(messages, { type: 'done', message_id: 5 });
        expect(messages[0].status).toBe('complete');
    });

    it('marks failures', () => {
        const messages = applyFrame([base()], { type: 'failed', message_id: 1, error: 'boom' });
        expect(messages[0].status).toBe('failed');
        expect(messages[0].error).toBe('boom');
    });
});

describe('applyLiveFrame', () => {
    const frame: AssistantFrame = { type: 'text_delta', message_id: 2, delta: 'hello' };

    it('ignores frames when the visible range cannot receive new messages', () => {
        const messages = [base()];

        expect(applyLiveFrame(messages, frame, false)).toBe(messages);
    });

    it('applies frames when the visible range includes now', () => {
        const messages = applyLiveFrame([], frame, true);

        expect(messages.map((item) => item.id)).toEqual([2]);
        expect(messages[0].content).toBe('hello');
    });
});
