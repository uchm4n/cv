import { Link } from '@inertiajs/react';

import type { TopicSummary } from '@/types';

import { bucketSummary, companiesLabel, postingsLabel } from './types';

interface TopicListProps {
    topics: TopicSummary[];
    hrefFor?: (topic: TopicSummary) => string;
}

export default function TopicList({ topics, hrefFor }: TopicListProps) {
    if (topics.length === 0) {
        return null;
    }

    return (
        <ol className="divide-y divide-border/70 border-y border-border/70">
            {topics.map((topic) => {
                const buckets = bucketSummary(topic.counts);
                const hasDemand = topic.counts.postings > 0;
                const href = hrefFor ? hrefFor(topic) : `/admin/knowledge-vault/topics/${topic.id}`;

                return (
                    <li key={topic.id} className="py-4">
                        <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
                            <Link
                                href={href}
                                className="min-w-0 rounded-sm text-lg leading-7 font-semibold tracking-tight text-foreground underline decoration-vault-rule/60 underline-offset-4 transition-colors hover:text-vault-link hover:decoration-vault-rule"
                            >
                                {topic.name}
                            </Link>
                            <span className="text-sm leading-5 text-muted-foreground">{topic.category}</span>
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm leading-5 text-muted-foreground">
                            {hasDemand ? (
                                <>
                                    <span>
                                        {postingsLabel(topic.counts.postings)} ·{' '}
                                        {companiesLabel(topic.counts.companies)}
                                    </span>
                                    {buckets.length > 0 && (
                                        <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
                                            {buckets.map((bucket, index) => (
                                                <span key={bucket} className="inline-flex items-center gap-2">
                                                    {index > 0 && <span aria-hidden="true">·</span>}
                                                    <span>{bucket}</span>
                                                </span>
                                            ))}
                                        </span>
                                    )}
                                </>
                            ) : (
                                <span>No employer demand yet</span>
                            )}
                        </div>
                    </li>
                );
            })}
        </ol>
    );
}
