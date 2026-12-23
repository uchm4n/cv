import { router, usePage } from '@inertiajs/react';
import { useConnectionStatus, useEcho } from '@laravel/echo-react';
import { Loader2, Sparkles } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { UIEvent } from 'react';

import { shouldRefreshOnReconnect } from '@/components/admin/scan-map/scan-run-helpers';
import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { realtimeChannel } from '@/lib/realtime';
import { xsrfToken } from '@/lib/utils';
import type { AssistantFrame, AssistantHistoryPage, AssistantMessageView, SharedData } from '@/types';

import AssistantMessage from './AssistantMessage';
import Composer from './Composer';
import { mergeOlderMessages, prependScrollTop, rangeIncludesNow } from './history';
import { applyLiveFrame, insertMessage } from './reducer';

interface AssistantPanelProps {
    messages: AssistantMessageView[];
    hasMore: boolean;
    rangeFrom: string;
    rangeTo: string;
    userId: number;
}

const suggestions = [
    'What should I apply to this week?',
    'Scan this URL and score it',
    'Find Rust jobs I have not applied to',
];

export default function AssistantPanel({
    messages: initialMessages,
    hasMore: initialHasMore,
    rangeFrom,
    rangeTo,
    userId,
}: AssistantPanelProps) {
    const [messages, setMessages] = useState(initialMessages);
    const [hasMore, setHasMore] = useState(initialHasMore);
    const [loadingOlder, setLoadingOlder] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [sending, setSending] = useState(false);
    const listRef = useRef<HTMLDivElement>(null);
    const sendingRef = useRef(false);
    const loadingOlderRef = useRef(false);
    const stickToBottom = useRef(true);
    const prependAnchor = useRef<{ scrollTop: number; scrollHeight: number } | null>(null);
    const rangeKey = `${rangeFrom}:${rangeTo}`;
    const currentRange = useRef(rangeKey);
    const connection = useConnectionStatus();
    const previousConnection = useRef(connection);
    const { serverMode, realtime_audience } = usePage<SharedData>().props;
    const streaming = messages.some((message) => message.status === 'streaming');
    const busy = streaming || sending;
    const canChat = rangeIncludesNow(rangeFrom, rangeTo);
    const canChatRef = useRef(canChat);

    useEffect(() => {
        canChatRef.current = canChat;
    }, [canChat]);

    useEffect(() => {
        currentRange.current = rangeKey;
        setMessages(initialMessages);
        setHasMore(initialHasMore);
        stickToBottom.current = true;
        prependAnchor.current = null;
    }, [initialMessages, initialHasMore, rangeKey]);

    useEffect(() => {
        if (shouldRefreshOnReconnect(previousConnection.current, connection)) {
            router.reload({ only: ['assistant_messages', 'assistant_has_more'] });
        }

        previousConnection.current = connection;
    }, [connection]);

    useEcho<AssistantFrame>(
        realtimeChannel('assistant', userId, serverMode, realtime_audience),
        'AssistantStream',
        (frame) => {
            setMessages((current) => applyLiveFrame(current, frame, canChatRef.current));
        },
    );

    useLayoutEffect(() => {
        const list = listRef.current;

        if (!list) {
            return;
        }

        if (prependAnchor.current) {
            list.scrollTop = prependScrollTop(prependAnchor.current, list.scrollHeight);
            prependAnchor.current = null;
            return;
        }

        if (stickToBottom.current) {
            list.scrollTop = list.scrollHeight;
        }
    }, [messages]);

    async function loadOlder() {
        const oldest = messages[0];

        if (!oldest || !hasMore || loadingOlderRef.current) {
            return;
        }

        const requestedRange = rangeKey;
        loadingOlderRef.current = true;
        setLoadingOlder(true);
        setError(null);

        try {
            const params = new URLSearchParams({
                before: String(oldest.id),
                from: rangeFrom,
                to: rangeTo,
            });
            const response = await fetch(`/admin/assistant/messages?${params}`, {
                headers: { Accept: 'application/json' },
            });

            if (!response.ok) {
                throw new Error(`Could not load older messages (${response.status}).`);
            }

            const page = (await response.json()) as AssistantHistoryPage;

            if (currentRange.current !== requestedRange) {
                return;
            }

            const list = listRef.current;
            prependAnchor.current = list ? { scrollTop: list.scrollTop, scrollHeight: list.scrollHeight } : null;
            setMessages((current) => mergeOlderMessages(current, page.messages));
            setHasMore(page.has_more);
        } catch (reason) {
            if (currentRange.current === requestedRange) {
                setError(reason instanceof Error ? reason.message : 'Could not load older messages.');
            }
        } finally {
            loadingOlderRef.current = false;
            setLoadingOlder(false);
        }
    }

    function handleScroll(event: UIEvent<HTMLDivElement>) {
        const list = event.currentTarget;
        stickToBottom.current = list.scrollHeight - list.scrollTop - list.clientHeight < 80;

        if (list.scrollTop < 64) {
            void loadOlder();
        }
    }

    async function send(message: string) {
        if (sendingRef.current) {
            return;
        }

        sendingRef.current = true;
        setSending(true);
        setError(null);

        try {
            const response = await fetch('/admin/assistant/messages', {
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json',
                    Accept: 'application/json',
                    'X-XSRF-TOKEN': xsrfToken(),
                },
                body: JSON.stringify({ message }),
            });

            if (!response.ok) {
                const payload = (await response.json().catch(() => null)) as { message?: string } | null;
                throw new Error(payload?.message ?? `The assistant request failed (${response.status}).`);
            }

            const payload = (await response.json()) as {
                user_message: AssistantMessageView;
                assistant_message: AssistantMessageView;
            };

            if (!canChatRef.current) {
                return;
            }

            setMessages((current) =>
                insertMessage(insertMessage(current, payload.user_message), payload.assistant_message),
            );
            stickToBottom.current = true;
        } catch (reason) {
            setError(reason instanceof Error ? reason.message : 'The assistant request failed.');
        } finally {
            sendingRef.current = false;
            setSending(false);
        }
    }

    return (
        <Card className="flex h-[640px] flex-col xl:sticky xl:top-6">
            <CardHeader className="flex-row items-center justify-between space-y-0">
                <CardTitle className="flex items-center gap-2">
                    <Sparkles className="size-4 text-primary" />
                    AI Assistant
                </CardTitle>
                <Badge variant="secondary">{connection === 'connected' ? 'Live' : 'Reconnecting'}</Badge>
            </CardHeader>

            <CardContent className="flex min-h-0 flex-1 flex-col gap-3">
                <div
                    ref={listRef}
                    onScroll={handleScroll}
                    className="min-h-0 flex-1 space-y-4 overflow-y-auto pr-1"
                    aria-live="polite"
                >
                    {hasMore && (
                        <p className="flex items-center justify-center gap-1.5 text-xs text-muted-foreground">
                            {loadingOlder && <Loader2 className="size-3 animate-spin" />}
                            {loadingOlder ? 'Loading older messages…' : 'Scroll up for older messages'}
                        </p>
                    )}

                    {messages.length === 0 ? (
                        <div className="flex h-full flex-col items-center justify-center gap-3 rounded-lg border border-dashed border-border/70 p-6 text-center">
                            <p className="text-sm text-muted-foreground">
                                {canChat
                                    ? 'Ask about your CV or pipeline. The assistant can search, read, scan, and rescan.'
                                    : 'No messages in this range.'}
                            </p>
                            {canChat && (
                                <div className="flex flex-col gap-1.5">
                                    {suggestions.map((suggestion) => (
                                        <button
                                            key={suggestion}
                                            type="button"
                                            disabled={busy}
                                            onClick={() => void send(suggestion)}
                                            className="rounded-md border border-border px-3 py-1.5 text-xs hover:bg-accent disabled:pointer-events-none disabled:opacity-50"
                                        >
                                            {suggestion}
                                        </button>
                                    ))}
                                </div>
                            )}
                        </div>
                    ) : (
                        messages.map((message) => (
                            <AssistantMessage key={message.id} message={message} userId={userId} />
                        ))
                    )}
                </div>

                {error && <p className="rounded bg-destructive/10 px-2 py-1 text-xs text-destructive">{error}</p>}

                <Composer
                    onSend={(message) => void send(message)}
                    disabled={busy || !canChat}
                    placeholder={!canChat ? 'Viewing another date — go to Today to chat' : undefined}
                />
            </CardContent>
        </Card>
    );
}
