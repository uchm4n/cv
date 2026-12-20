import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { EvidenceRow, KnowledgeFilters } from '@/types';

import EmployerEvidence from './EmployerEvidence';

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
});
