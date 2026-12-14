import type { AssistantFrame, AssistantMessageView } from '@/types';

function placeholder(messageId: number): AssistantMessageView {
    return {
        id: messageId,
        role: 'assistant',
        status: 'streaming',
        content: '',
        reasoning: '',
        activities: [],
        results: [],
        error: null,
        created_at: new Date().toISOString(),
    };
}

export function insertMessage(messages: AssistantMessageView[], message: AssistantMessageView): AssistantMessageView[] {
    if (messages.some((existing) => existing.id === message.id)) {
        return messages;
    }

    return [...messages, message];
}

export function applyLiveFrame(
    messages: AssistantMessageView[],
    frame: AssistantFrame,
    inRange: boolean,
): AssistantMessageView[] {
    return inRange ? applyFrame(messages, frame) : messages;
}

export function applyFrame(messages: AssistantMessageView[], frame: AssistantFrame): AssistantMessageView[] {
    const index = messages.findIndex((message) => message.id === frame.message_id);
    const next = index === -1 ? placeholder(frame.message_id) : messages[index];
    let updated: AssistantMessageView = {
        ...next,
        activities: [...next.activities],
        results: [...next.results],
    };

    switch (frame.type) {
        case 'reasoning_delta':
            updated.reasoning = `${updated.reasoning ?? ''}${frame.delta}`;
            break;
        case 'text_delta':
            updated.content = `${updated.content}${frame.delta}`;
            break;
        case 'tool_start':
            updated.activities.push({
                tool: frame.tool,
                input: frame.input,
                output: null,
                error: null,
            });
            break;
        case 'tool_end': {
            const activityIndex = updated.activities.findLastIndex(
                (activity) => activity.tool === frame.tool && activity.output === null,
            );

            // A replayed tool call has no pending activity; the first result already stands.
            if (activityIndex === -1) {
                break;
            }

            updated.activities[activityIndex] = {
                ...updated.activities[activityIndex],
                output: frame.output,
                error: frame.error,
            };
            break;
        }
        case 'result':
            updated.results.push(frame.result);
            break;
        case 'done':
            updated.status = 'complete';
            break;
        case 'failed':
            updated.status = 'failed';
            updated.error = frame.error;
            break;
    }

    if (index === -1) {
        return [...messages, updated];
    }

    return messages.map((message, messageIndex) => (messageIndex === index ? updated : message));
}
