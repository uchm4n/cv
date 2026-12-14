import { Badge } from '@/components/ui/badge';
import type { AssistantResult } from '@/types';

import AssistantScanRunCard from './AssistantScanRunCard';

interface ResultCardsProps {
    results: AssistantResult[];
    userId: number;
}

export default function ResultCards({ results, userId }: ResultCardsProps) {
    const cards = results.filter((result) => result.kind === 'scan_run' || result.kind === 'tailored_cv');

    if (cards.length === 0) {
        return null;
    }

    return (
        <div className="space-y-1.5">
            <p className="text-xs font-medium text-muted-foreground">Results</p>
            {cards.map((result) => {
                switch (result.kind) {
                    case 'scan_run':
                        return (
                            <AssistantScanRunCard
                                key={`run-${result.run.scan_run_id}`}
                                run={result.run}
                                userId={userId}
                            />
                        );
                    case 'tailored_cv':
                        return (
                            <a
                                key={`tailored-${result.cv_id}`}
                                href={`/admin/cv/${result.cv_id}`}
                                className="flex items-center justify-between gap-2 rounded border border-border px-2 py-1.5 text-xs hover:bg-accent"
                            >
                                <span className="truncate">{result.label}</span>
                                <Badge variant="outline">{result.active ? 'Active' : 'Disabled'}</Badge>
                            </a>
                        );
                }
            })}
        </div>
    );
}
