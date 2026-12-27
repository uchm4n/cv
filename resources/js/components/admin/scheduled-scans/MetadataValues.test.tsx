import type { ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { ScheduledItemCard, SourceMapping } from '@/types';

import { sourceColumns } from './columns';
import MetadataValues from './MetadataValues';

function field(overrides: Partial<NonNullable<SourceMapping['metadata'][string]>> = {}) {
    return {
        select: '.value',
        attr: null,
        many: true,
        index: 0,
        children: false,
        display: 'comma' as const,
        ...overrides,
    };
}

describe('MetadataValues', () => {
    it('renders each key independently', () => {
        const html = renderToStaticMarkup(
            <MetadataValues
                values={{ cities: ['Washington, DC', 'Boston'], skills: ['Rust', 'React'] }}
                fields={{
                    cities: field(),
                    skills: field({ display: 'pipe' }),
                }}
            />,
        );

        expect(html).toContain('Washington, DC');
        expect(html).toContain('Washington, DC, Boston');
        expect(html).toContain('Rust | React');
        expect(html).not.toContain('Rust, React');
        expect(html.indexOf('cities')).toBeLessThan(html.indexOf('skills'));
    });

    it('defaults to comma and supports space and pipe', () => {
        const values = { cities: ['Washington, DC', 'Boston'] };
        const defaultFields: SourceMapping['metadata'] = {
            cities: { select: '.city', attr: null, many: true },
        };

        expect(renderToStaticMarkup(<MetadataValues values={values} fields={defaultFields} />)).toContain(
            'Washington, DC, Boston',
        );
        expect(
            renderToStaticMarkup(<MetadataValues values={values} fields={{ cities: field({ display: 'comma' }) }} />),
        ).toContain('Washington, DC, Boston');
        expect(
            renderToStaticMarkup(<MetadataValues values={values} fields={{ cities: field({ display: 'space' }) }} />),
        ).toContain('Washington, DC Boston');
        expect(
            renderToStaticMarkup(<MetadataValues values={values} fields={{ cities: field({ display: 'pipe' }) }} />),
        ).toContain('Washington, DC | Boston');
    });

    it('renders one badge element per value including duplicates', () => {
        const fields: SourceMapping['metadata'] = { cities: field({ display: 'badges' }) };
        const badgePattern = /inline-flex items-center rounded-md border/g;

        const html = renderToStaticMarkup(
            <MetadataValues values={{ cities: ['Washington, DC', 'Boston'] }} fields={fields} />,
        );
        expect(html.match(badgePattern) ?? []).toHaveLength(2);
        expect(html).toContain('Washington, DC');
        expect(html).toContain('Boston');

        const duplicates = renderToStaticMarkup(
            <MetadataValues values={{ cities: ['Boston', 'Boston'] }} fields={fields} />,
        );
        expect(duplicates.match(badgePattern) ?? []).toHaveLength(2);
    });

    it('escapes markup in labels and values', () => {
        const html = renderToStaticMarkup(
            <MetadataValues
                values={{ skills: ['Rust <b>Dev</b>', '<script>alert(1)</script>'] }}
                fields={{ skills: field({ display: 'pipe' }) }}
            />,
        );

        expect(html).toContain('skills');
        expect(html).toContain('&lt;b&gt;Dev&lt;/b&gt;');
        expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
        expect(html).not.toContain('<b>Dev</b>');
        expect(html).not.toContain('<script>');
    });

    it('renders nothing for empty mappings or missing values', () => {
        expect(renderToStaticMarkup(<MetadataValues values={{ skills: ['Rust'] }} fields={{}} />)).toBe('');
        expect(renderToStaticMarkup(<MetadataValues values={{ skills: ['Rust'] }} fields={null} />)).toBe('');
        expect(
            renderToStaticMarkup(<MetadataValues values={{}} fields={{ skills: field({ display: 'pipe' }) }} />),
        ).toBe('');
        expect(renderToStaticMarkup(<MetadataValues values={{ skills: [] }} fields={{ skills: field() }} />)).toBe('');
    });

    it('omits internal payload keys', () => {
        const html = renderToStaticMarkup(
            <MetadataValues
                values={{ description_html: ['<p>internal</p>'], skills: ['Rust'] }}
                fields={{ description_html: field(), skills: field() }}
            />,
        );

        expect(html).toContain('Rust');
        expect(html).not.toContain('description_html');
        expect(html).not.toContain('internal');
    });

    it('shows a visible truncation indicator', () => {
        const html = renderToStaticMarkup(
            <MetadataValues values={{ skills: ['Rust'] }} fields={{ skills: field() }} truncated />,
        );

        expect(html).toContain('truncated');
    });

    it('allows callers to override the text size', () => {
        const fields: SourceMapping['metadata'] = { skills: field({ display: 'badges' }) };
        const values = { skills: ['Rust'] };

        expect(renderToStaticMarkup(<MetadataValues values={values} fields={fields} />)).toContain(
            'class="space-y-1 text-xs"',
        );
        expect(renderToStaticMarkup(<MetadataValues values={values} fields={fields} className="text-sm" />)).toContain(
            'class="space-y-1 text-sm"',
        );
    });
});

describe('Description cell metadata', () => {
    function item(overrides: Partial<ScheduledItemCard> = {}): ScheduledItemCard {
        return {
            id: 1,
            url: 'https://example.com/jobs/1',
            title: 'Rust Dev',
            company: null,
            location: null,
            description: null,
            salary: null,
            score: null,
            metadata: {},
            metadata_truncated: false,
            posted_at: null,
            status: 'fetched',
            error: null,
            evaluated_at: null,
            evaluation_started_at: null,
            fetched_at: null,
            matched_tags: [],
            ...overrides,
        };
    }

    function renderDescription(fields: SourceMapping['metadata'] | null, row: ScheduledItemCard): string {
        const columns = sourceColumns({ onEvaluate: () => {}, onView: () => {} }, fields);
        const column = columns.find(
            (candidate) => (candidate as { accessorKey?: string }).accessorKey === 'description',
        );
        const cell = column?.cell as unknown as (context: { row: { original: ScheduledItemCard } }) => ReactNode;

        return renderToStaticMarkup(<>{cell({ row: { original: row } })}</>);
    }

    it('renders metadata even when description is absent', () => {
        const html = renderDescription(
            { skills: field({ display: 'pipe' }), cities: field() },
            item({ metadata: { skills: ['Rust', 'React'], cities: ['Washington, DC', 'Boston'] } }),
        );

        expect(html).toContain('Rust | React');
        expect(html).toContain('Washington, DC, Boston');
        expect(html).not.toContain('—');
    });

    it('treats internal-only metadata as absent', () => {
        const html = renderDescription(
            { description_html: field() },
            item({ metadata: { description_html: ['<p>internal</p>'] } }),
        );

        expect(html).toBe('<span class="text-muted-foreground">—</span>');
    });

    it('uses the legacy fallback only when the source has no mapping', () => {
        const row = item({
            metadata: { tags: ['Tokio'], skills: ['Rust, React'], tech_stack: ['Axum'] },
        });

        expect(renderDescription(null, row)).toContain('Rust, React');
        expect(renderDescription(null, row)).not.toContain('Tokio');
        expect(renderDescription({}, row)).toContain('—');
    });
});
