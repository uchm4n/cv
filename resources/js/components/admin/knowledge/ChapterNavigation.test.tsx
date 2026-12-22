import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { ChapterSummaryView, KnowledgeFilters, OutlineView } from '@/types';

import ChapterNavigation, { orderedLessons, pickActiveSection } from './ChapterNavigation';

const filters: KnowledgeFilters = {
    q: '',
    category: '',
    company: '',
    role: '',
    scope: 'demand',
};

function lesson(overrides: Partial<ChapterSummaryView> = {}): ChapterSummaryView {
    const objective = overrides.objective === undefined ? 'Objective' : overrides.objective;
    return {
        id: 1,
        kind: 'lesson',
        objective,
        state: 'ready',
        title: typeof objective === 'string' ? objective : null,
        revision: 1,
        ...overrides,
    };
}

function outline(objectives: OutlineView['objectives']): OutlineView {
    return {
        id: 5,
        state: 'ready',
        objectives,
        model: null,
        generated_at: null,
    };
}

describe('orderedLessons', () => {
    it('orders ready chapters by outline then creation', () => {
        const rows = [
            lesson({ id: 31, objective: 'Follow-up', title: 'Follow-up' }),
            lesson({ id: 21, objective: 'First outline', title: 'First outline' }),
            lesson({ id: 11, objective: 'Second outline', title: 'Second outline' }),
            lesson({ id: 41, objective: 'Failed', state: 'failed' }),
            lesson({ id: 42, objective: 'Pending', state: 'pending' }),
            lesson({ id: 43, kind: 'outline', objective: null, title: null }),
            lesson({ id: 44, objective: null, title: null }),
            lesson({ id: 21, objective: 'Repeated', title: 'Repeated' }),
        ];
        const readyOutline = outline([
            { objective: 'First objective', chapter_id: 21 },
            { objective: 'Missing objective', chapter_id: 999 },
            { objective: 'Second objective', chapter_id: 11 },
            { objective: 'Repeated objective', chapter_id: 21 },
            { objective: 'Unwritten objective', chapter_id: null },
        ]);

        expect(orderedLessons(rows, readyOutline).map((x) => x.id)).toEqual([21, 11, 31]);
        expect(orderedLessons([], readyOutline)).toEqual([]);
        expect(orderedLessons(rows, null).map((x) => x.id)).toEqual([11, 21, 31]);
    });
});

describe('pickActiveSection', () => {
    it('prefers a visible targeted section over the first visible section', () => {
        const visible = new Set(['handbook-exercise-heading', 'handbook-solution']);
        expect(pickActiveSection(visible, '#handbook-solution')).toBe('handbook-solution');
        expect(pickActiveSection(new Set(['handbook-exercise-heading']), '#handbook-solution')).toBe(
            'handbook-exercise-heading',
        );
        expect(pickActiveSection(visible, '#handbook')).toBe('handbook-exercise-heading');
        expect(pickActiveSection(new Set(), '#handbook-solution')).toBeNull();
    });
});

describe('ChapterNavigation', () => {
    const longTitle =
        'A deliberately long chapter title that must be truncated visually while remaining complete for assistive technology and keyboard focus';
    const lessons = orderedLessons(
        [
            lesson({ id: 31, objective: 'Follow-up', title: 'Follow-up' }),
            lesson({ id: 21, objective: 'Long chapter', title: longTitle }),
            lesson({ id: 11, objective: 'Active chapter', title: 'Active chapter' }),
        ],
        outline([
            { objective: 'Long chapter', chapter_id: 21 },
            { objective: 'Active chapter', chapter_id: 11 },
        ]),
    );

    function renderNavigation(overrides: Partial<Parameters<typeof ChapterNavigation>[0]> = {}): string {
        return renderToStaticMarkup(
            <ChapterNavigation
                topicId={7}
                filters={{ ...filters, company: 'ACME' }}
                lessons={lessons}
                activeChapterId={11}
                idPrefix="chapters"
                {...overrides}
            />,
        );
    }

    it('links sections with filters and full titles', () => {
        const html = renderNavigation();

        expect(html).toContain('chapter=21#handbook-solution');
        expect(html).toContain('company=ACME');
        expect(html).toContain('aria-expanded="true"');
        expect(html).toContain(longTitle);

        expect(html).toContain('Subject overview');
        expect(html).toContain('/admin/knowledge-vault/topics/7?company=ACME');
        expect(html).toContain('chapter=21#handbook-explanation-heading');
        expect(html).toContain('chapter=21#handbook-examples-heading');
        expect(html).toContain('chapter=21#handbook-exercise-heading');
        expect(html).toContain('href="#handbook-explanation-heading"');
        expect(html).toContain('href="#handbook-examples-heading"');
        expect(html).toContain('href="#handbook-exercise-heading"');
        expect(html).toContain('href="#handbook-solution"');
        expect(html).toContain(`title="${longTitle}"`);
        expect(html).toContain('aria-expanded="false"');
    });

    it('uses unique disclosure IDs across instances', () => {
        const html = renderNavigation() + renderNavigation({ idPrefix: 'chapters-drawer' });
        const ids = [...html.matchAll(/\sid="([^"]+)"/g)].map((match) => match[1]);
        const controls = [...html.matchAll(/aria-controls="([^"]+)"/g)].map((match) => match[1]);

        expect(new Set(ids).size).toBe(ids.length);
        expect(controls).toHaveLength(lessons.length * 2);
        expect(new Set(controls).size).toBe(lessons.length * 2);
        for (const id of controls) {
            expect(ids).toContain(id);
        }
    });

    it('renders no menu for an outline alone', () => {
        const outlineOnly = outline([{ objective: 'Only outline objective', chapter_id: null }]);
        const rows = [lesson({ id: 50, kind: 'outline', objective: null, title: null })];
        const html = renderToStaticMarkup(
            <ChapterNavigation
                topicId={7}
                filters={filters}
                lessons={orderedLessons(rows, outlineOnly)}
                activeChapterId={null}
                idPrefix="only"
            />,
        );

        expect(orderedLessons(rows, outlineOnly)).toEqual([]);
        expect(html).toBe('');
    });

    it('escapes chapter titles', () => {
        const html = renderNavigation({
            lessons: [lesson({ id: 21, title: '<script>alert(1)</script>' })],
            activeChapterId: null,
        });

        expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
        expect(html).not.toContain('<script>');
    });
});
