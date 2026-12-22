import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vite-plus/test';

import type { ChapterSummaryView, ChapterView, KnowledgeFilters, LessonContent, OutlineView } from '@/types';

import Handbook, {
    ActionError,
    archivedGenerationConflict,
    busyReloadOptions,
    FollowUpForm,
    validateFollowUpObjective,
} from './Handbook';
import { filterSummary, type HandbookProps } from './types';

const filters: KnowledgeFilters = {
    q: '',
    category: '',
    company: '',
    role: '',
    scope: 'demand',
};

const readyOutline: OutlineView = {
    id: 12,
    state: 'ready',
    model: 'outline-model',
    generated_at: '2026-12-19T12:00:00Z',
    objectives: [
        { objective: 'Borrow shared data', chapter_id: 21 },
        { objective: 'Ownership', chapter_id: null },
    ],
};

function lessonContent(overrides: Partial<LessonContent> = {}): LessonContent {
    return {
        kind: 'lesson',
        explanation: 'Explain the idea clearly.',
        examples: [{ explanation: 'Show a small worked example.', code: 'let handle = value;' }],
        exercise: 'Try it yourself.',
        solution: 'Compare your answer with this solution.',
        ...overrides,
    };
}

function lesson(overrides: Partial<ChapterView> = {}): ChapterView {
    const objective = overrides.objective ?? 'Borrow shared data';
    return {
        id: 21,
        kind: 'lesson',
        objective,
        title: objective,
        content: lessonContent(),
        authorship: 'generated',
        model: 'knowledge-test',
        generated_at: '2026-12-20T12:00:00Z',
        edited_at: null,
        revision: 1,
        ...overrides,
    };
}

function chapterSummary(overrides: Partial<ChapterSummaryView> = {}): ChapterSummaryView {
    const objective = overrides.objective === undefined ? 'Borrow shared data' : overrides.objective;
    return {
        id: 21,
        kind: 'lesson',
        objective,
        state: 'ready',
        title: typeof objective === 'string' ? objective : null,
        revision: 1,
        ...overrides,
    };
}

function renderHandbook(overrides: Partial<HandbookProps> = {}): string {
    return renderToStaticMarkup(
        <Handbook
            topicId={1}
            outline={null}
            chapters={[]}
            chapter={null}
            aiConfigured={true}
            filters={filters}
            resources={[]}
            {...overrides}
        />,
    );
}

describe('Handbook', () => {
    it('omits index scope from evidence filters', () => {
        expect(filterSummary({ ...filters, scope: 'all' })).toEqual([]);
    });

    it.each([0, -1, 1.5])('rejects unusable chapter id %s', (chapter_id) => {
        const outline = { ...readyOutline, objectives: [{ objective: 'Broken', chapter_id }] };
        expect(renderHandbook({ outline })).not.toContain('Open chapter');
    });

    it('renders a lesson with escaped paragraphs, labelled long code, exercise, solution and attribution', () => {
        const longCode = `const longValue = ${'a'.repeat(400)};`;
        const html = renderHandbook({
            outline: {
                ...readyOutline,
                objectives: [{ objective: 'Escape <script>alert(1)</script>', chapter_id: 21 }],
            },
            chapters: [chapterSummary({ objective: 'Escape <script>alert(1)</script>' })],
            chapter: lesson({
                objective: 'Escape <script>alert(1)</script>',
                content: lessonContent({
                    explanation:
                        'First paragraph with <script>alert(1)</script> and javascript:alert(1).\n\nSecond <b>paragraph</b> with <img src=x onerror=alert(1)>.',
                    examples: [
                        {
                            explanation: 'Try a long example.',
                            code: longCode,
                        },
                        {
                            explanation: 'A plain mentoring example without code.',
                        },
                    ],
                    exercise: 'Practice <svg onload=alert(1)> here.',
                    solution: 'Solution with [link](javascript:alert(1)) and https://evil.example/path.',
                }),
            }),
        });

        expect(html).toContain('<details');
        expect(html).toContain('Show solution');
        expect(html).toContain('&lt;script&gt;');
        expect(html).not.toContain('<script>');
        expect(html).not.toContain('href="javascript:');
        expect(html).not.toContain('href="https://evil.example');
        expect(html).toContain('First paragraph with');
        expect(html).toContain('Second &lt;b&gt;paragraph&lt;/b&gt;');
        expect(html).toContain('id="handbook-explanation-1"');
        expect(html).toContain('id="handbook-explanation-2"');
        expect(html).toContain('href="#handbook-explanation-heading"');
        expect(html).toContain('<pre');
        expect(html).toContain('<code>');
        expect(html).toContain('aria-label="Example 1 code"');
        expect(html).toContain(longCode);
        expect(html).toContain('Show solution');
        expect(html).toContain('AI-generated lesson');
        expect(html).toContain('knowledge-test');
        expect(html).toContain('Dec 20, 2026');
        expect(html).toContain('No curated resources for this subject yet.');
    });

    it('renders a plain mentoring example without an empty code block and leaves link-like text inert', () => {
        const html = renderHandbook({
            chapter: lesson({
                content: lessonContent({
                    explanation:
                        'Mentor a junior by asking questions. Do not open javascript:alert(1) or https://evil.example.',
                    examples: [
                        {
                            explanation: 'Pair with a junior on a code review and ask what they would change next.',
                        },
                    ],
                }),
            }),
        });

        expect(html).toContain('Mentor a junior by asking questions.');
        expect(html).toContain('Pair with a junior on a code review');
        expect(html).not.toContain('<pre');
        expect(html).not.toContain('href="javascript:');
        expect(html).not.toContain('href="https://evil.example');
        expect(html).toContain('No curated resources for this subject yet.');
    });

    it('shows Generate chapter and Open chapter for a three-item outline with only the middle lesson written', () => {
        const outline: OutlineView = {
            ...readyOutline,
            objectives: [
                { objective: 'First objective', chapter_id: null },
                { objective: 'Middle objective', chapter_id: 20 },
                { objective: 'Third objective', chapter_id: null },
            ],
        };
        const html = renderHandbook({
            outline,
            chapters: [chapterSummary({ id: 20, objective: 'Middle objective' })],
            chapter: lesson({ id: 20, objective: 'Middle objective' }),
        });

        expect(html).toContain('Generate chapter');
        expect(html).toContain('aria-label="Generate chapter: First objective"');
        expect(html).toContain('aria-label="Generate chapter: Third objective"');
        expect(html).toContain('Open chapter');
        expect(html).not.toContain('href="javascript:');
        expect(html).toContain('href="/admin/knowledge-vault/topics/1?chapter=20#handbook"');
        expect(html).toContain('id="handbook-objective-1"');
        expect(html).toContain('id="handbook-objective-2"');
        expect(html).toContain('id="handbook-objective-3"');
        expect(html).toContain('href="#handbook-objective-1"');
        expect(html).toContain('href="#handbook-objective-3"');
    });

    it('links saved previous and next chapters without generating them', () => {
        const outline: OutlineView = {
            ...readyOutline,
            objectives: [
                { objective: 'Previous chapter', chapter_id: 11 },
                { objective: 'Current chapter', chapter_id: 20 },
                { objective: 'Next chapter', chapter_id: 13 },
            ],
        };
        const html = renderHandbook({
            outline,
            chapters: [
                chapterSummary({ id: 11, objective: 'Previous chapter' }),
                chapterSummary({ id: 20, objective: 'Current chapter' }),
                chapterSummary({ id: 13, objective: 'Next chapter' }),
            ],
            chapter: lesson({ id: 20, objective: 'Current chapter' }),
        });

        expect(html).toContain('href="/admin/knowledge-vault/topics/1?chapter=11#handbook"');
        expect(html).toContain('href="/admin/knowledge-vault/topics/1?chapter=13#handbook"');
        expect(html).not.toContain('href="#handbook-objective-');
    });

    it('keeps saved follow-up chapters reachable without an outline and preserves filters', () => {
        const html = renderHandbook({
            topicId: 7,
            outline: null,
            chapters: [chapterSummary({ id: 31, objective: 'Mentoring follow-up' })],
            chapter: lesson({ id: 31, objective: 'Mentoring follow-up' }),
            filters: { ...filters, company: 'Acme', scope: 'all' },
        });

        expect(html).toContain('Mentoring follow-up');
        expect(html).toContain('Generate outline');
        expect(html).toContain('Generate chapter');
        const hrefs = [...html.matchAll(/href="([^"]+)"/g)].map((match) => match[1].replaceAll('&amp;', '&'));
        expect(hrefs).toContain('/admin/knowledge-vault/topics/7?company=Acme&scope=all&chapter=31#handbook');
    });

    it('marks the solution disclosure as a focusable deep-link target', () => {
        const html = renderHandbook({ chapter: lesson() });

        expect(html).toContain('id="handbook-solution"');
        expect(html).toContain('tabindex="-1"');
        expect(html).toContain('href="#handbook-solution"');
    });

    it('shows an unavailable message while keeping saved lessons readable without an AI provider', () => {
        const html = renderHandbook({
            aiConfigured: false,
            outline: readyOutline,
            chapters: [chapterSummary()],
            chapter: lesson(),
        });

        expect(html).toContain('AI generation is unavailable');
        expect(html).toContain('Saved outlines and chapters remain readable');
        expect(html).toContain('AI-generated lesson');
        expect(html).toContain('knowledge-test');
        expect(html).toMatch(/<button[^>]*disabled[^>]*>Generate outline<\/button>/);
        expect(html).toMatch(/<button[^>]*disabled[^>]*>Generate chapter<\/button>/);
    });

    it('renders Retry for failed and retryable chapters and outlines', () => {
        const html = renderHandbook({
            outline: {
                id: 12,
                state: 'failed',
                objectives: [],
                model: null,
                generated_at: null,
            },
            chapters: [chapterSummary({ id: 40, objective: 'Expired chapter', state: 'retryable' })],
            chapter: null,
        });

        expect(html).toContain('Retry');
        expect(html).toContain('aria-label="Retry chapter: Expired chapter"');
        expect(html).toContain('aria-label="Retry outline"');
        expect(html).toContain('Expired chapter');
        expect(html).toContain('The previous attempt expired');
        expect(html).toContain('The outline could not be generated');
    });

    it('renders pending states without offering Retry', () => {
        const html = renderHandbook({
            outline: {
                id: 12,
                state: 'pending',
                objectives: [],
                model: null,
                generated_at: null,
            },
            chapters: [chapterSummary({ id: 41, objective: 'Pending chapter', state: 'pending' })],
            chapter: null,
        });

        expect(html).toContain('An outline is being generated');
        expect(html).toContain('Pending chapter');
        expect(html).toContain('Generating chapter');
        expect(html).not.toContain('>Retry<');
    });

    it('renders a minimal unavailable state for malformed chapter and outline content', () => {
        const malformedChapter = {
            id: 22,
            kind: 'lesson',
            objective: 'Broken chapter',
            content: { kind: 'lesson', explanation: 42, examples: null },
            model: 'knowledge-test',
            generated_at: '2026-12-20T12:00:00Z',
        } as unknown as ChapterView;
        const html = renderHandbook({
            outline: {
                id: 12,
                state: 'ready',
                objectives: 'not-an-array',
                model: 'outline-model',
                generated_at: '2026-12-19T12:00:00Z',
            } as unknown as OutlineView,
            chapters: [chapterSummary({ id: 22, objective: 'Broken chapter' })],
            chapter: malformedChapter,
        });

        expect(html).toContain('This saved outline is unavailable.');
        expect(html).toContain('This saved chapter is unavailable.');
        expect(html).not.toContain('<script>');
        expect(html).not.toContain('explanation');
    });

    it('links only curated HTTPS resources and outline objectives, never model-supplied URLs', () => {
        const html = renderHandbook({
            outline: {
                ...readyOutline,
                objectives: [
                    { objective: 'Related saved objective', chapter_id: 33 },
                    { objective: 'Related missing objective', chapter_id: null },
                ],
            },
            chapters: [chapterSummary({ id: 33, objective: 'Related saved objective' })],
            chapter: lesson({
                id: 31,
                objective: 'Current lesson',
                content: lessonContent({
                    explanation: 'Read https://model.example/page and javascript:alert(9) for more.',
                }),
            }),
            resources: [
                { id: 1, kind: 'Documentation', title: 'Official docs', url: 'https://example.com/docs' },
                { id: 2, kind: 'Unsafe', title: 'Unsafe resource', url: 'javascript:alert(1)' },
            ],
        });

        expect(html).toContain('href="https://example.com/docs"');
        expect(html).not.toContain('href="https://model.example');
        expect(html).not.toContain('href="javascript:');
        expect(html).toContain('Official docs');
        expect(html).toContain('Unsafe resource');
        expect(html).toContain('Related saved objective');
        expect(html).toContain('?chapter=33#handbook');
        expect(html).toContain('href="#handbook-objective-2"');
    });

    it('does not initiate network generation during static rendering', () => {
        const fetchSpy = vi.spyOn(globalThis, 'fetch');

        renderHandbook({
            outline: readyOutline,
            chapters: [chapterSummary()],
            chapter: lesson(),
        });

        expect(fetchSpy).not.toHaveBeenCalled();
        fetchSpy.mockRestore();
    });

    it('manual editing works without generation', () => {
        const fetchSpy = vi.spyOn(globalThis, 'fetch');
        const manual = renderHandbook({
            aiConfigured: false,
            outline: {
                ...readyOutline,
                model: null,
                generated_at: null,
                objectives: [
                    { objective: 'Vector embeddings', chapter_id: 42 },
                    { objective: 'Next objective', chapter_id: null },
                ],
            },
            chapters: [
                chapterSummary({
                    id: 42,
                    objective: 'Vector embeddings',
                    title: 'Vector spaces',
                    revision: 3,
                }),
            ],
            chapter: lesson({
                id: 42,
                objective: 'Vector embeddings',
                title: 'Vector spaces',
                authorship: 'manual',
                model: null,
                generated_at: null,
                edited_at: null,
                revision: 3,
                content: lessonContent({
                    explanation: 'Manual <script>alert(1)</script> explanation.',
                    examples: [
                        {
                            explanation: 'Optional code example <b>bold</b>.',
                            code: '    return <x>;\n',
                        },
                        { explanation: 'No code example.', code: null },
                    ],
                    exercise: 'Manual exercise <img src=x>.',
                    solution: 'Manual solution.',
                }),
            }),
        });

        expect(manual).toContain('Manually authored');
        expect(manual).not.toContain('Model ');
        expect(manual).toContain('Vector spaces');
        expect(manual).toContain('&lt;script&gt;');
        expect(manual).not.toContain('<script>');
        expect(manual).toContain('&lt;x&gt;');
        expect(manual).toContain('    return &lt;x&gt;;');
        expect(manual).toContain('No code example.');
        expect(manual.match(/<pre/g)?.length).toBe(1);
        expect(manual).toContain('Edit chapter');
        expect(manual).toContain('section=chapters&amp;chapter_id=42');
        expect(manual).toContain('Write chapter');
        expect(manual).toContain('objective=Next+objective');
        expect(fetchSpy).not.toHaveBeenCalled();
        fetchSpy.mockRestore();

        const noKey = renderHandbook({ aiConfigured: false, outline: readyOutline });
        expect(noKey).toContain('Write chapter');
        expect(noKey).toContain('AI generation is unavailable');
    });

    it('editing generated work preserves attribution', () => {
        const edited = renderHandbook({
            outline: {
                ...readyOutline,
                objectives: [{ objective: 'Borrow shared data', chapter_id: 21 }],
            },
            chapters: [chapterSummary({ id: 21, title: 'Owning values', revision: 4 })],
            chapter: lesson({
                id: 21,
                objective: 'Borrow shared data',
                title: 'Owning values',
                authorship: 'edited_generated',
                model: 'knowledge-test',
                generated_at: '2026-12-20T12:00:00Z',
                edited_at: '2026-12-21T12:00:00Z',
                revision: 4,
            }),
        });

        expect(edited).toContain('AI-generated with manual edits');
        expect(edited).toContain('knowledge-test');
        expect(edited).toContain('Dec 20, 2026');
        expect(edited).toContain('Edited');
        expect(edited).toContain('Dec 21, 2026');
        expect(edited).toContain('Owning values');
        expect(edited).toContain('Edit chapter');
        expect(edited).toContain('chapter_id=21');
        expect(edited).not.toContain('Manually authored');
    });
});

describe('Handbook archived objective messaging', () => {
    it('turns an archived generation conflict into a restore link instead of a busy reload', () => {
        const conflict = archivedGenerationConflict(409, {
            archived: true,
            message: 'This objective is archived. Restore it from Archive before generating it again.',
            restore_url: '/admin/knowledge-vault/settings?section=archive&chapter_id=12#chapter-12',
        });
        expect(conflict?.restoreUrl).toBe('/admin/knowledge-vault/settings?section=archive&chapter_id=12#chapter-12');
        expect(
            archivedGenerationConflict(409, {
                message: 'This chapter is already being generated. Refresh and try again.',
            }),
        ).toBeNull();
        expect(archivedGenerationConflict(500, { restore_url: '/bad' })).toBeNull();

        const html = renderToStaticMarkup(
            <ActionError
                id="handbook-outline-error"
                message={conflict?.message ?? null}
                restoreUrl={conflict?.restoreUrl}
            />,
        );
        expect(html).toContain('Restore in Archive');
        expect(html).toContain('href="/admin/knowledge-vault/settings?section=archive&amp;chapter_id=12#chapter-12"');
    });
});

describe('Handbook follow-up validation and busy reload', () => {
    it('accepts 160 Unicode codepoints including emoji and rejects blank or longer objectives', () => {
        expect(validateFollowUpObjective('   ')).toBe('Enter a learning objective.');
        expect(validateFollowUpObjective('  Ownership  ')).toBeNull();
        expect(validateFollowUpObjective('a'.repeat(160))).toBeNull();
        expect(validateFollowUpObjective('a'.repeat(161))).toBe(
            'Keep the learning objective to 160 characters or fewer.',
        );
        expect(validateFollowUpObjective('😀'.repeat(160))).toBeNull();
        expect(validateFollowUpObjective('😀'.repeat(161))).toBe(
            'Keep the learning objective to 160 characters or fewer.',
        );
    });

    it('renders required validation attributes and associates the inline error with the follow-up input', () => {
        const html = renderToStaticMarkup(
            <FollowUpForm
                context="Go deeper after “Ownership”. This follow-up is related to that objective."
                value="x"
                error="Keep the learning objective to 160 characters or fewer."
                disabled={false}
                loading={false}
                onChange={() => {}}
                onSubmit={() => {}}
            />,
        );

        expect(html).toContain('required=""');
        expect(html).toContain('aria-invalid="true"');
        expect(html).toContain(
            'aria-describedby="handbook-follow-up-context handbook-follow-up-hint handbook-follow-up-error"',
        );
        expect(html).toContain('id="handbook-follow-up-error"');
        expect(html).toContain('role="alert"');
        expect(html).toContain('Go deeper after “Ownership”. This follow-up is related to that objective.');
        expect(html.indexOf('id="handbook-follow-up-objective"')).toBeLessThan(
            html.indexOf('id="handbook-follow-up-error"'),
        );
        expect(html.indexOf('id="handbook-follow-up-error"')).toBeLessThan(html.indexOf('Generate chapter'));
    });

    it('does not mark the follow-up input invalid when there is no error', () => {
        const html = renderToStaticMarkup(
            <FollowUpForm
                context="Start a focused chapter with a specific objective."
                value=""
                error={null}
                disabled={false}
                loading={false}
                onChange={() => {}}
                onSubmit={() => {}}
            />,
        );

        expect(html).toContain('required=""');
        expect(html).not.toContain('aria-invalid');
        expect(html).toContain('aria-describedby="handbook-follow-up-context handbook-follow-up-hint"');
        expect(html).not.toContain('id="handbook-follow-up-error"');
    });

    it('clears busy-reload status and error state when the read-only reload finishes', () => {
        const clear = vi.fn();
        const options = busyReloadOptions(clear);

        expect(options.onFinish).toBe(clear);
        options.onFinish();
        expect(clear).toHaveBeenCalledTimes(1);
    });
});
