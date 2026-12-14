import { ChevronDown, ChevronRight } from 'lucide-react';
import { useEffect, useState } from 'react';

import type { AssistantActivity, AssistantStatus } from '@/types';

interface ThinkingBoxProps {
    reasoning: string | null;
    activities: AssistantActivity[];
    status: AssistantStatus;
}

function summarize(value: unknown): string {
    if (value === null || value === undefined) {
        return '';
    }

    const text = typeof value === 'string' ? value : JSON.stringify(value);

    return text.length > 120 ? `${text.slice(0, 117)}…` : text;
}

export default function ThinkingBox({ reasoning, activities, status }: ThinkingBoxProps) {
    const hasReasoning = Boolean(reasoning);
    const [open, setOpen] = useState(status === 'streaming');

    useEffect(() => {
        setOpen(status === 'streaming');
    }, [status]);

    if (!hasReasoning && activities.length === 0) {
        return null;
    }

    return (
        <details
            open={open}
            onToggle={(event) => setOpen(event.currentTarget.open)}
            className="rounded-md border border-border bg-muted/40 text-xs text-muted-foreground"
        >
            <summary className="flex cursor-pointer list-none items-center gap-1.5 px-2.5 py-1.5 font-medium [&::-webkit-details-marker]:hidden">
                {open ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                {status === 'streaming' ? 'Thinking…' : 'Thoughts'}
            </summary>
            <div className="space-y-2 border-t border-border/60 px-2.5 py-2">
                {reasoning && <p className="whitespace-pre-wrap leading-relaxed">{reasoning}</p>}
                {activities.map((activity, index) => {
                    const input = summarize(activity.input);
                    const output = summarize(activity.output);

                    return (
                        <div
                            key={`${activity.tool}-${index}`}
                            className="rounded border border-border/60 bg-background/50 px-2 py-1"
                        >
                            <p className="font-medium text-foreground/80">{activity.tool}</p>
                            {input && <p className="truncate font-mono text-[10px]">{input}</p>}
                            {activity.error && <p className="text-[10px] text-destructive">{activity.error}</p>}
                            {output && <p className="truncate font-mono text-[10px] opacity-70">{output}</p>}
                        </div>
                    );
                })}
            </div>
        </details>
    );
}
