import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { KnowledgeFilters, Navigation, Pagination, TopicCounts, TopicSummary } from '@/types';

import { KnowledgePagination, SubjectNavigation } from './GuideLayout';
import TopicList from './TopicList';
import { knowledgeHref } from './types';

function topic(overrides: Partial<TopicSummary> = {}): TopicSummary {
    const counts: TopicCounts = {
        postings: 3,
        companies: 2,
        required: 2,
        alternative: 1,
        preferred: 0,
        responsibility: 0,
        ...overrides.counts,
    };

    return {
        id: 1,
        name: 'Rust',
        category: 'Languages',
        ...overrides,
        counts,
    };
}

describe('SubjectNavigation counts', () => {
    const navigation: Navigation = {
        categories: [
            {
                name: 'Languages',
                topics: [
                    { id: 1, name: 'Rust', postings: 3 },
                    { id: 2, name: 'Go', postings: 0 },
                ],
            },
        ],
    };

    it('shows right-aligned posting counters and mutes zero-demand subjects', () => {
        const html = renderToStaticMarkup(
            <SubjectNavigation
                navigation={navigation}
                filters={{ q: '', category: '', company: 'ACME', role: '', scope: 'demand' }}
                pending_count={0}
                idPrefix="test"
                isIndex={false}
                isSuggestions={false}
                activeTopicId={null}
            />,
        );

        expect(html).toContain('Languages');
        expect(html).toContain('(2)');
        expect(html).toContain('aria-label="Rust (3 postings)"');
        expect(html).toContain('aria-label="Go (0 postings)"');
        expect(html).toMatch(/justify-between gap-2[^>]*><span>Rust<\/span><span[^>]*>\(3\)/);
        expect(html).toMatch(/opacity-60[^>]*>\(0\)/);
        expect(html).toContain('company=ACME');
        expect(html).not.toContain('category=Languages');
        expect(html).toContain('Vault Settings');
        expect(html).not.toContain('Saved chapters');
    });
});

describe('TopicList', () => {
    it('renders linked topic rows with demand and classification counts', () => {
        const html = renderToStaticMarkup(<TopicList topics={[topic()]} />);

        expect(html).toContain('Rust');
        expect(html).toContain('Languages');
        expect(html).toContain('/admin/knowledge-vault/topics/1');
        expect(html).toContain('3 postings');
        expect(html).toContain('2 companies');
        expect(html).toContain('1 alternative');
    });

    it('keeps postings with an unknown company and singular labels', () => {
        const html = renderToStaticMarkup(
            <TopicList
                topics={[
                    topic({
                        id: 2,
                        name: 'Rust',
                        counts: {
                            postings: 1,
                            companies: 0,
                            required: 1,
                            alternative: 0,
                            preferred: 0,
                            responsibility: 0,
                        },
                    }),
                ]}
            />,
        );

        expect(html).toContain('1 posting');
        expect(html).toContain('0 companies');
        expect(html).toContain('1 required');
        expect(html).not.toContain('1 postings');
    });

    it('pluralizes companies, alternatives and responsibilities', () => {
        const html = renderToStaticMarkup(
            <TopicList
                topics={[
                    topic({
                        id: 3,
                        name: 'Mentoring',
                        category: 'Professional skills',
                        counts: {
                            postings: 2,
                            companies: 1,
                            required: 0,
                            alternative: 2,
                            preferred: 1,
                            responsibility: 1,
                        },
                    }),
                ]}
            />,
        );

        expect(html).toContain('2 postings');
        expect(html).toContain('1 company');
        expect(html).toContain('2 alternatives');
        expect(html).toContain('1 preferred');
        expect(html).toContain('1 responsibility');
    });

    it('renders zero-demand foundations without false demand counts', () => {
        const html = renderToStaticMarkup(
            <TopicList
                topics={[
                    topic({
                        id: 4,
                        name: 'PostgreSQL',
                        category: 'Databases',
                        counts: {
                            postings: 0,
                            companies: 0,
                            required: 0,
                            alternative: 0,
                            preferred: 0,
                            responsibility: 0,
                        },
                    }),
                ]}
            />,
        );

        expect(html).toContain('PostgreSQL');
        expect(html).toContain('No employer demand yet');
        expect(html).toContain('/admin/knowledge-vault/topics/4');
        expect(html).not.toContain('0 postings');
    });

    it('escapes markup in topic names and categories', () => {
        const html = renderToStaticMarkup(
            <TopicList
                topics={[
                    topic({
                        name: '<script>alert(1)</script>',
                        category: '<b>Languages</b>',
                    }),
                ]}
            />,
        );

        expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
        expect(html).not.toContain('<script>');
        expect(html).not.toContain('<b>Languages</b>');
    });

    it('allows callers to preserve filters in topic links', () => {
        const html = renderToStaticMarkup(
            <TopicList
                topics={[topic()]}
                hrefFor={(item) => `/admin/knowledge-vault/topics/${item.id}?company=Acme`}
            />,
        );

        expect(html).toContain('/admin/knowledge-vault/topics/1?company=Acme');
    });
});

const filters: KnowledgeFilters = {
    q: 'rust',
    category: 'Languages',
    company: 'Acme',
    role: 'Backend',
    scope: 'all',
};

const paginationPath = '/admin/knowledge-vault/suggestions';

function pagination(overrides: Partial<Pagination> = {}): Pagination {
    return {
        page: 1,
        per_page: 25,
        total: 60,
        last_page: 3,
        ...overrides,
    };
}

function paginationHrefs(html: string): string[] {
    return [...html.matchAll(/<a[^>]*href="([^"]+)"[^>]*>/g)].map((match) => match[1].replaceAll('&amp;', '&'));
}

describe('Knowledge pagination', () => {
    it('keeps page and dispute_page independent while preserving filters', () => {
        const resetPage = new URL(
            knowledgeHref(paginationPath, filters, { page: 1, dispute_page: 3 }),
            'http://localhost',
        );
        const resetDisputePage = new URL(
            knowledgeHref(paginationPath, filters, { page: 2, dispute_page: 1 }),
            'http://localhost',
        );

        expect(resetPage.searchParams.has('page')).toBe(false);
        expect(resetPage.searchParams.get('dispute_page')).toBe('3');
        expect(resetPage.searchParams.get('q')).toBe('rust');
        expect(resetPage.searchParams.get('category')).toBe('Languages');
        expect(resetPage.searchParams.get('company')).toBe('Acme');
        expect(resetPage.searchParams.get('role')).toBe('Backend');
        expect(resetPage.searchParams.get('scope')).toBe('all');

        expect(resetDisputePage.searchParams.get('page')).toBe('2');
        expect(resetDisputePage.searchParams.has('dispute_page')).toBe(false);
        expect(resetDisputePage.searchParams.get('company')).toBe('Acme');
        expect(resetDisputePage.searchParams.get('role')).toBe('Backend');
    });

    it('renders suggestions Next on page without forcing dispute_page', () => {
        const html = renderToStaticMarkup(
            <KnowledgePagination
                pagination={pagination()}
                path={paginationPath}
                filters={filters}
                label="Pending subjects pages"
                pageParam="page"
            />,
        );
        const next = new URL(paginationHrefs(html)[0], 'http://localhost');

        expect(next.searchParams.get('page')).toBe('2');
        expect(next.searchParams.has('dispute_page')).toBe(false);
        expect(next.searchParams.get('q')).toBe('rust');
        expect(next.searchParams.get('scope')).toBe('all');
    });

    it('preserves the other list page independently in both directions', () => {
        const suggestionsHtml = renderToStaticMarkup(
            <KnowledgePagination
                pagination={pagination()}
                path={paginationPath}
                filters={filters}
                label="Pending subjects pages"
                pageParam="page"
                otherPages={{ dispute_page: 3 }}
            />,
        );
        const nextSuggestions = new URL(paginationHrefs(suggestionsHtml)[0], 'http://localhost');

        expect(nextSuggestions.searchParams.get('page')).toBe('2');
        expect(nextSuggestions.searchParams.get('dispute_page')).toBe('3');

        const disputesHtml = renderToStaticMarkup(
            <KnowledgePagination
                pagination={pagination({ page: 2 })}
                path={paginationPath}
                filters={filters}
                label="Matches to review pages"
                pageParam="dispute_page"
                otherPages={{ page: 2 }}
            />,
        );
        const disputeHrefs = paginationHrefs(disputesHtml).map((href) => new URL(href, 'http://localhost'));

        expect(disputeHrefs[0].searchParams.get('page')).toBe('2');
        expect(disputeHrefs[0].searchParams.has('dispute_page')).toBe(false);
        expect(disputeHrefs[1].searchParams.get('page')).toBe('2');
        expect(disputeHrefs[1].searchParams.get('dispute_page')).toBe('3');
    });
});
