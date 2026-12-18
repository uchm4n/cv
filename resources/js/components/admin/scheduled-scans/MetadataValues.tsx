import { Badge } from '@/components/ui/badge';
import { cn } from '@/lib/utils';
import type { SourceMapping } from '@/types';

interface MetadataValuesProps {
    values: Record<string, string[]>;
    fields: SourceMapping['metadata'] | null;
    truncated?: boolean;
    className?: string;
}

export const INTERNAL_KEYS = new Set(['page_type', 'raw_text', 'description_html']);

const SEPARATORS = { comma: ', ', space: ' ', pipe: ' | ' } as const;

export default function MetadataValues({ values, fields, truncated = false, className }: MetadataValuesProps) {
    if (!fields) return null;

    const entries = Object.keys(fields)
        .filter((key) => !INTERNAL_KEYS.has(key))
        .sort()
        .flatMap((key) => {
            const list = values[key];

            return list && list.length > 0 ? [[key, list] as const] : [];
        });

    if (entries.length === 0 && !truncated) return null;

    return (
        <div className={cn('space-y-1 text-xs', className)}>
            {entries.map(([key, list]) => {
                const display = fields[key]?.display ?? 'comma';

                return (
                    <div key={key} className="flex min-w-0 flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
                        <div className="font-medium text-foreground">{key}</div>
                        {display === 'badges' ? (
                            <div className="flex min-w-0 flex-wrap gap-1">
                                {list.map((value, index) => (
                                    <Badge
                                        key={`${index}-${value}`}
                                        variant="secondary"
                                        className="max-w-full whitespace-normal break-words text-left font-normal"
                                    >
                                        {value}
                                    </Badge>
                                ))}
                            </div>
                        ) : (
                            <div className="min-w-0 break-words text-muted-foreground">
                                {list.join(SEPARATORS[display])}
                            </div>
                        )}
                    </div>
                );
            })}
            {truncated ? <div className="text-muted-foreground">… truncated</div> : null}
        </div>
    );
}
