import type { ReactNode } from 'react';

import type {
    ChapterAuthorship,
    ChapterSummaryView,
    ChapterView,
    KnowledgeFilters,
    Navigation,
    OutlineView,
    ResourceView,
    TopicCounts,
} from '@/types';

export interface GuideLayoutProps {
    navigation: Navigation;
    filters: KnowledgeFilters;
    pending_count: number;
    chapters?: ChapterSummaryView[];
    outline?: OutlineView | null;
    activeChapterId?: number | null;
    titlePage?: number;
    children: ReactNode;
}

export interface HandbookProps {
    topicId: number;
    outline: OutlineView | null;
    chapters: ChapterSummaryView[];
    chapter: ChapterView | null;
    aiConfigured: boolean;
    filters?: KnowledgeFilters;
    resources?: ResourceView[];
    topicPath?: string;
    topicName?: string;
}

interface HrefOptions {
    includeQ?: boolean;
    page?: number;
    dispute_page?: number;
    title_page?: number;
    chapter?: number | null;
}

export function knowledgeHref(path: string, filters: Partial<KnowledgeFilters>, options: HrefOptions = {}): string {
    const params = new URLSearchParams();
    const includeQ = options.includeQ ?? true;

    if (includeQ && filters.q) {
        params.set('q', filters.q);
    }
    if (filters.category) {
        params.set('category', filters.category);
    }
    if (filters.company) {
        params.set('company', filters.company);
    }
    if (filters.role) {
        params.set('role', filters.role);
    }
    if (filters.scope === 'all') {
        params.set('scope', 'all');
    }
    if (options.page && options.page > 1) {
        params.set('page', String(options.page));
    }
    if (options.dispute_page && options.dispute_page > 1) {
        params.set('dispute_page', String(options.dispute_page));
    }
    if (options.title_page && options.title_page > 1) {
        params.set('title_page', String(options.title_page));
    }
    if (options.chapter && options.chapter > 0) {
        params.set('chapter', String(options.chapter));
    }

    const query = params.toString();
    return query ? `${path}?${query}` : path;
}

const dateFormatter = new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    timeZone: 'UTC',
});

export function formatKnowledgeDate(value: string): string {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : dateFormatter.format(date);
}

export function chapterSourceLabel(authorship: ChapterAuthorship): string {
    if (authorship === 'manual') {
        return 'Manually authored';
    }
    if (authorship === 'edited_generated') {
        return 'AI-generated with manual edits';
    }
    return 'AI-generated';
}

export function chapterEditorHref(options: {
    topicId?: number;
    chapterId?: number;
    objective?: string | null;
}): string {
    const params = new URLSearchParams({ section: 'chapters' });
    if (options.topicId !== undefined) {
        params.set('topic_id', String(options.topicId));
    }
    if (options.chapterId !== undefined) {
        params.set('chapter_id', String(options.chapterId));
    }
    if (options.objective) {
        params.set('objective', options.objective);
    }
    return `/admin/knowledge-vault/settings?${params.toString()}#chapter-editor-heading`;
}

export function postingsLabel(count: number): string {
    return `${count} ${count === 1 ? 'posting' : 'postings'}`;
}

export function companiesLabel(count: number): string {
    return `${count} ${count === 1 ? 'company' : 'companies'}`;
}

export function bucketSummary(counts: TopicCounts): string[] {
    const buckets: string[] = [];

    if (counts.required > 0) {
        buckets.push(`${counts.required} required`);
    }
    if (counts.alternative > 0) {
        buckets.push(`${counts.alternative} ${counts.alternative === 1 ? 'alternative' : 'alternatives'}`);
    }
    if (counts.preferred > 0) {
        buckets.push(`${counts.preferred} preferred`);
    }
    if (counts.responsibility > 0) {
        buckets.push(`${counts.responsibility} ${counts.responsibility === 1 ? 'responsibility' : 'responsibilities'}`);
    }

    return buckets;
}

const INTENT_LABELS: Record<string, string> = {
    required: 'Required',
    alternative: 'Alternative',
    preferred: 'Preferred',
    responsibility: 'Responsibility',
    excluded: 'Excluded',
    review: 'Needs review',
};

export function intentLabel(intent: string): string {
    return INTENT_LABELS[intent] ?? `${intent.charAt(0).toUpperCase()}${intent.slice(1)}`;
}

export function filterSummary(filters: KnowledgeFilters): string[] {
    const parts: string[] = [];
    if (filters.q) parts.push(`Search: ${filters.q}`);
    if (filters.category) parts.push(`Category: ${filters.category}`);
    if (filters.company) parts.push(`Company: ${filters.company}`);
    if (filters.role) parts.push(`Role: ${filters.role}`);
    return parts;
}

export function hasActiveFilters(filters: KnowledgeFilters): boolean {
    return Boolean(filters.q || filters.category || filters.company || filters.role);
}

export function errorText(errors: Record<string, unknown>, keys: string[], fallback: string): string {
    for (const key of keys) {
        const value = errors[key];
        if (typeof value === 'string' && value) {
            return value;
        }
        if (Array.isArray(value) && value.length > 0) {
            return value.map(String).join(' ');
        }
    }
    return fallback;
}
