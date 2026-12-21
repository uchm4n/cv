import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { EvidenceRow, KnowledgeFilters } from '@/types';

import EmployerEvidence, { TitleOnlyMatches } from './EmployerEvidence';

const filters: KnowledgeFilters = {
    q: '',
    category: '',
    company: '',
    role: '',
    scope: 'demand',
};

function row(id: number, company: string): EvidenceRow {
    return {
        pipeline_id: id,
        company,
        title: `Engineer ${id}`,
        evaluated_at: '2026-12-20T12:00:00Z',
        intent: 'required',
        passages: [{ heading: null, quote: `${company} requires Rust.`, version: null, group: null }],
    };
}

function render(rows: EvidenceRow[], total = rows.length): string {
    return renderToStaticMarkup(
        <EmployerEvidence
            total={total}
            rows={rows}
            filters={filters}
            topicPath="/admin/knowledge-vault/topics/1"
            onOpenJob={() => {}}
        />,
    );
}

describe('EmployerEvidence', () => {
    it('shows a three-posting preview with a view-all control', () => {
        const html = render([row(1, 'Acme'), row(2, 'Globex'), row(3, 'Cedar'), row(4, 'Orbit')]);

        expect(html).toContain('Acme');
        expect(html).toContain('Globex');
        expect(html).toContain('Cedar');
        expect(html).not.toContain('Orbit');
        expect(html).toContain('View all 4 postings');
        expect(html).toContain('aria-expanded="false"');
        expect(html).toContain('aria-controls="employer-evidence-panel"');
        expect(html).toContain('id="employer-evidence-panel"');
        expect(html).toContain('class="hidden"');
        expect(html).toContain('View job');
    });

    it('does not offer expansion when all postings fit in the preview', () => {
        const html = render([row(1, 'Acme'), row(2, 'Globex'), row(3, 'Cedar')]);

        expect(html).toContain('Cedar');
        expect(html).not.toContain('View all');
    });

    it('shows title-only matches separately with an independent title page', () => {
        const html = renderToStaticMarkup(
            <TitleOnlyMatches
                matches={{
                    rows: [
                        {
                            pipeline_id: 7,
                            company: 'Acme',
                            title: 'Rust Engineer',
                            evaluated_at: '2026-12-20T12:00:00Z',
                        },
                    ],
                    pagination: { page: 1, per_page: 25, total: 26, last_page: 2 },
                }}
                filters={{
                    ...filters,
                    q: 'rust',
                    category: 'Languages',
                    company: 'Acme',
                    role: 'Backend',
                    scope: 'all',
                }}
                topicPath="/admin/knowledge-vault/topics/1"
                onOpenJob={() => {}}
                otherPages={{ page: 3 }}
            />,
        );

        expect(html).toContain('Title-only matches');
        expect(html).toContain('title_page=2');
        expect(html).toContain('page=3');
        expect(html).toContain('company=Acme');
        expect(html).toContain('scope=all');
        expect(html).toContain('Rust Engineer');
        expect(html).toContain('Acme');
        expect(html).toContain('View job');
    });
});
