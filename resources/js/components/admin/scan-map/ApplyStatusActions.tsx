import { Check, Loader2, Send } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';

export interface ApplyStatusActionsProps {
    showApply: boolean;
    applied: boolean;
    applying: boolean;
    applyBlocked: boolean;
    activeRun: boolean;
    marking: boolean;
    onApply: () => void;
    onMarkApplied: () => void;
}

export default function ApplyStatusActions({
    showApply,
    applied,
    applying,
    applyBlocked,
    activeRun,
    marking,
    onApply,
    onMarkApplied,
}: ApplyStatusActionsProps) {
    return (
        <div role="group" aria-label="Application" className="inline-flex">
            {showApply && (
                <Button
                    size="sm"
                    className="rounded-r-none"
                    disabled={applied || applying || applyBlocked}
                    title={
                        applied ? 'Already applied' : applyBlocked ? 'Finish setup or configure AI first' : undefined
                    }
                    onClick={onApply}
                >
                    {applying ? <Loader2 className="animate-spin" /> : <Send />}
                    {applying ? 'Applying…' : 'Apply'}
                </Button>
            )}
            <Button
                size="sm"
                variant="outline"
                aria-pressed={applied}
                className={cn(
                    'rounded-l-none',
                    !showApply && 'rounded-l-md',
                    applied &&
                        'border-emerald-300/60 bg-emerald-50 text-emerald-950 hover:bg-emerald-50 dark:border-emerald-700/50 dark:bg-emerald-950/30 dark:text-emerald-100 dark:hover:bg-emerald-950/30',
                )}
                disabled={applied || activeRun || applying || marking}
                title={applied ? 'Already applied' : activeRun ? 'An application is already running' : undefined}
                onClick={onMarkApplied}
            >
                {marking ? <Loader2 className="animate-spin" /> : <Check />}
                Applied
            </Button>
        </div>
    );
}
