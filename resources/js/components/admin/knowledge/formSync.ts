import type { ArchiveImpact } from '@/types';

export function withServerRevision<T extends { revision: number }>(data: T, revision: number): T {
    return data.revision === revision ? data : { ...data, revision };
}

export function withServerImpact<T extends { impact: ArchiveImpact }>(data: T, impact: ArchiveImpact): T {
    const current = data.impact;
    if (
        current.aliases === impact.aliases &&
        current.links === impact.links &&
        current.relations === impact.relations &&
        current.resources === impact.resources &&
        current.outlines === impact.outlines &&
        current.lessons === impact.lessons
    ) {
        return data;
    }
    return {
        ...data,
        impact: {
            aliases: impact.aliases,
            links: impact.links,
            relations: impact.relations,
            resources: impact.resources,
            outlines: impact.outlines,
            lessons: impact.lessons,
        },
    };
}
