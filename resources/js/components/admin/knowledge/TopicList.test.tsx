import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { TopicCounts, TopicSummary } from '@/types';

import TopicList from './TopicList';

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
