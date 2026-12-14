import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';

import type { AssistantMessageView } from '@/types';

import ResultCards from './ResultCards';
import ThinkingBox from './ThinkingBox';

interface AssistantMessageProps {
    message: AssistantMessageView;
    userId: number;
}

export default function AssistantMessage({ message, userId }: AssistantMessageProps) {
    if (message.role === 'user') {
        return (
            <div className="ml-auto max-w-[90%] rounded-lg bg-primary px-3 py-2 text-sm whitespace-pre-wrap text-primary-foreground">
                {message.content}
            </div>
        );
    }

    return (
        <div className="space-y-2">
            <ThinkingBox reasoning={message.reasoning} activities={message.activities} status={message.status} />

            {message.content ? (
                <div className="text-sm leading-relaxed [&_a]:text-primary [&_a]:underline [&_code]:rounded [&_code]:bg-muted [&_code]:px-1 [&_code]:py-0.5 [&_code]:text-xs [&_h1]:mb-2 [&_h1]:text-base [&_h1]:font-semibold [&_h2]:mb-2 [&_h2]:text-sm [&_h2]:font-semibold [&_h3]:mb-1 [&_h3]:text-sm [&_h3]:font-semibold [&_li]:mb-0.5 [&_ol]:mb-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:mb-2 [&_p:last-child]:mb-0 [&_pre]:mb-2 [&_pre]:overflow-x-auto [&_pre]:rounded [&_pre]:bg-muted [&_pre]:p-2 [&_strong]:font-semibold [&_ul]:mb-2 [&_ul]:list-disc [&_ul]:pl-5">
                    <ReactMarkdown
                        remarkPlugins={[remarkGfm]}
                        components={{
                            a: ({ href, children }) => (
                                <a href={href} target="_blank" rel="noreferrer">
                                    {children}
                                </a>
                            ),
                        }}
                    >
                        {message.content}
                    </ReactMarkdown>
                </div>
            ) : (
                message.status === 'streaming' && (
                    <p className="animate-pulse text-xs text-muted-foreground">Working…</p>
                )
            )}

            {message.error && (
                <p className="rounded bg-destructive/10 px-2 py-1 text-xs text-destructive">{message.error}</p>
            )}

            <ResultCards results={message.results} userId={userId} />
        </div>
    );
}
