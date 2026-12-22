import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import ChapterEditor, { buildLessonPayload } from '@/components/admin/knowledge/ChapterEditor';
import { withServerImpact, withServerRevision } from '@/components/admin/knowledge/formSync';
import type {
    ChapterView,
    KnowledgeConflict,
    SettingsArchiveRow,
    SettingsCategoryRow,
    SettingsChapterRow,
    SettingsReindex,
    SettingsSubjectRow,
} from '@/types';

import {
    ArchiveSettings,
    CategorySettings,
    ChapterSettings,
    ReindexSettings,
    reclaimFormKey,
    retryReindexWithServerCursor,
    SubjectEditor,
    SubjectSettings,
} from './Settings';

function category(overrides: Partial<SettingsCategoryRow>): SettingsCategoryRow {
    return {
        id: 1,
        name: 'Languages',
        source_label: 'Languages',
        is_fallback: false,
        member_count: 0,
        ...overrides,
    };
}

describe('Knowledge Settings', () => {
    it('lists empty categories and protects the fallback', () => {
        const rows = [
            category({ id: 1, name: 'Languages', member_count: 2 }),
            category({ id: 8, name: 'Data and AI', source_label: null, member_count: 0 }),
            category({ id: 7, name: 'Other', source_label: 'Other', is_fallback: true }),
        ];
        const html = renderToStaticMarkup(
            <CategorySettings rows={rows} categories={['Languages', 'Other', 'Data and AI']} revision={4} />,
        );

        expect(html).toContain('Data and AI');
        expect(html).toContain('Fallback');
        expect(html).toContain('0 subjects');
        expect(html).toContain('name="revision"');
    });

    it('edits subjects with independent matching controls, retained spelling and inline errors', () => {
        const subject = settingsSubject();
        const html = renderToStaticMarkup(
            <SubjectEditor
                mode="edit"
                subject={subject}
                categories={[
                    { id: 7, name: 'Other' },
                    { id: 4, name: 'Infrastructure' },
                ]}
                revision={4}
            />,
        );

        expect(html).toContain('Advanced matching');
        expect(html).toContain('Keep previous name');
        expect(html).toContain('Recognize versions');
        expect(html).toContain('Case-sensitive matching');
        expect(html).toContain('Require contextual review');
        expect(html).toContain('checked');

        const busy = renderToStaticMarkup(
            <SubjectEditor
                mode="edit"
                subject={subject}
                categories={[{ id: 7, name: 'Other' }]}
                revision={4}
                errors={{ name: 'Enter a subject name.', aliases: 'AI is already used by Artificial Intelligence.' }}
                processing
            />,
        );
        expect(busy).toContain('Enter a subject name.');
        expect(busy).toContain('AI is already used by Artificial Intelligence.');
        expect(busy).toContain('Saving…');
        expect(busy).toContain('aria-describedby="subject-name-error"');
        expect(busy).toContain('aria-describedby="subject-aliases-error"');
    });

    it('shows dismissed subjects with recovery actions', () => {
        const html = renderToStaticMarkup(
            <SubjectSettings
                subjects={[
                    settingsSubject(),
                    settingsSubject({
                        id: 9,
                        name: 'Kube',
                        category_id: 4,
                        category: 'Infrastructure',
                        status: 'dismissed',
                        aliases: [],
                    }),
                ]}
                selectedSubject={null}
                targets={[{ id: 2, name: 'Kubernetes' }]}
                categories={[
                    { id: 7, name: 'Other' },
                    { id: 4, name: 'Infrastructure' },
                ]}
                revision={4}
            />,
        );

        expect(html).toContain('Kube');
        expect(html).toContain('Dismissed');
        expect(html).toContain('Reclaim');
        expect(html).toContain('fresh matching');
    });

    it('links subject conflicts to the owner action', () => {
        const cases: { conflict: KnowledgeConflict; href: string; label: string }[] = [
            {
                conflict: {
                    field: 'aliases',
                    message: 'active alias is already used by Active Owner.',
                    owner: { id: 12, name: 'Active Owner', state: 'accepted', action: 'edit' },
                },
                href: '/admin/knowledge-vault/settings?section=subjects&amp;topic_id=12',
                label: 'Edit Active Owner',
            },
            {
                conflict: {
                    field: 'aliases',
                    message: 'pending alias is reserved by Pending Claim.',
                    owner: { id: 13, name: 'Pending Claim', state: 'pending', action: 'review' },
                },
                href: '/admin/knowledge-vault/suggestions?q=Pending%20Claim',
                label: 'Review Pending Claim',
            },
            {
                conflict: {
                    field: 'name',
                    message: 'Dismissed Claim belongs to the dismissed suggestion.',
                    owner: { id: 14, name: 'Dismissed Claim', state: 'dismissed', action: 'reclaim' },
                },
                href: '/admin/knowledge-vault/settings?section=subjects&amp;q=Dismissed+Claim#subject-14',
                label: 'Reclaim Dismissed Claim',
            },
            {
                conflict: {
                    field: 'aliases',
                    message: 'archived alias is reserved by Archived Claim.',
                    owner: { id: 15, name: 'Archived Claim', state: 'archived', action: 'restore' },
                },
                href: '/admin/knowledge-vault/settings?section=archive&amp;topic_id=15#subject-15',
                label: 'Restore Archived Claim',
            },
        ];
        for (const item of cases) {
            const html = renderToStaticMarkup(
                <SubjectEditor
                    mode="create"
                    subject={null}
                    categories={[{ id: 7, name: 'Other' }]}
                    revision={4}
                    errors={{ [item.conflict.field]: item.conflict.message }}
                    conflict={item.conflict}
                />,
            );
            expect(html).toContain(`href="${item.href}"`);
            expect(html).toContain(item.label);
        }
    });

    it('lists archived subjects and lessons with restore, impact and permanent deletion controls', () => {
        const rows: SettingsArchiveRow[] = [
            {
                kind: 'subject',
                id: 1,
                name: 'Artificial Intelligence',
                detail: 'Other',
                archived_at: '2026-12-21T10:00:00Z',
                revision: 5,
                parent_archived: false,
                impact: { aliases: 2, links: 4, relations: 1, resources: 2, outlines: 1, lessons: 2 },
            },
            {
                kind: 'chapter',
                id: 9,
                name: 'Vector embeddings',
                detail: 'Artificial Intelligence',
                archived_at: '2026-12-21T11:00:00Z',
                revision: 3,
                parent_archived: false,
                impact: { aliases: 0, links: 0, relations: 0, resources: 0, outlines: 0, lessons: 1 },
            },
            {
                kind: 'chapter',
                id: 10,
                name: 'Hidden child lesson',
                detail: 'Archived Subject',
                archived_at: '2026-12-21T12:00:00Z',
                revision: 1,
                parent_archived: true,
                impact: { aliases: 0, links: 0, relations: 0, resources: 0, outlines: 0, lessons: 1 },
            },
        ];
        const html = renderToStaticMarkup(<ArchiveSettings rows={rows} reindex={<ReindexSettings revision={4} />} />);

        expect(html).toContain('Restore');
        expect(html).toContain('Permanently delete');
        expect(html).toContain('Artificial Intelligence');
        expect(html).toContain('Vector embeddings');
        expect(html).toContain('4 links');
        expect(html).toContain('2 lessons');
        expect(html).toContain('Restore the parent subject first');
        expect(html).toContain('id="subject-1"');
        expect(html).toContain('id="chapter-9"');
        expect(html).toContain('scroll-mt-6');
        expect(html).toContain('Reindex saved jobs');
    });

    it('links Archive from Subjects and offers an archive control', () => {
        const html = renderToStaticMarkup(
            <SubjectSettings
                subjects={[settingsSubject()]}
                selectedSubject={null}
                targets={[]}
                categories={[{ id: 7, name: 'Other' }]}
                revision={4}
                q=""
            />,
        );

        expect(html).toContain('/admin/knowledge-vault/settings?section=archive');
        expect(html).toContain('Archive');
    });

    it('keys dismissed reclaim forms by row rather than catalog revision', () => {
        expect(reclaimFormKey(9)).toBe('reclaim-9');
        expect(reclaimFormKey(10)).not.toBe(reclaimFormKey(9));
    });

    it('syncs server revisions and purge impacts without dropping local form state', () => {
        const draft = { revision: 4, name: 'Draft subject', aliases: 'AI\nML', keep_old_name: true };
        const renewed = withServerRevision(draft, 5);
        expect(renewed).toEqual({ ...draft, revision: 5 });
        expect(renewed.name).toBe('Draft subject');
        expect(withServerRevision(renewed, 5)).toBe(renewed);

        const oldImpact = { aliases: 1, links: 2, relations: 0, resources: 1, outlines: 0, lessons: 1 };
        const newImpact = { aliases: 1, links: 3, relations: 0, resources: 1, outlines: 0, lessons: 1 };
        const purge = { revision: 4, confirmed: true, impact: oldImpact };
        const synced = withServerImpact(purge, newImpact);
        expect(synced).toEqual({ revision: 4, confirmed: true, impact: newImpact });
        expect(synced.confirmed).toBe(true);
        expect(withServerImpact(synced, newImpact)).toBe(synced);
    });

    it('offers local reindexing after catalog saves and shows paused progress', () => {
        const html = renderToStaticMarkup(
            <CategorySettings
                rows={[category({ id: 1, name: 'Languages', member_count: 2 })]}
                categories={['Languages', 'Other']}
                revision={4}
            />,
        );
        expect(html).toContain('Reindex saved jobs');

        const paused = renderToStaticMarkup(
            <ReindexSettings
                revision={4}
                reindex={{ run_id: 3, after_id: 50, through_id: 120, remaining: 12, stale: false }}
            />,
        );
        expect(paused).toContain('Resume');
    });

    it('refreshes the saved cursor before retrying a partially committed batch', async () => {
        const stale: SettingsReindex = { run_id: 3, after_id: 0, through_id: 120, remaining: 101, stale: false };
        const refreshed: SettingsReindex = { run_id: 3, after_id: 49, through_id: 120, remaining: 52, stale: false };
        const calls: string[] = [];
        const cursors: number[] = [];
        const outcome = await retryReindexWithServerCursor(
            stale,
            async () => {
                calls.push('reload');
                return refreshed;
            },
            async (progress) => {
                calls.push('patch');
                cursors.push(progress.after_id);
                return {
                    kind: 'success',
                    reindex: { ...progress, after_id: progress.after_id + 1, remaining: progress.remaining - 1 },
                    component: 'admin/Knowledge/Settings',
                };
            },
        );

        expect(calls).toEqual(['reload', 'patch']);
        expect(cursors).toEqual([49]);
        expect(outcome.progress.after_id).toBe(49);
        expect(outcome.refreshed).toBe(true);
        expect(outcome.result?.kind).toBe('success');
    });

    it('creates and edits chapters with field errors, save state and conflict guidance', () => {
        const subjects = [
            { id: 1, name: 'Rust' },
            { id: 2, name: 'PostgreSQL' },
        ];
        const created = renderToStaticMarkup(
            <ChapterEditor
                selectedSubject={{ id: 1, name: 'Rust' }}
                subjects={subjects}
                initialObjective="Ownership"
            />,
        );
        expect(created).toContain('Write chapter');
        expect(created).toContain('Ownership');
        expect(created).toContain('Example 1 explanation');
        expect(created).toContain('Example 1 code (optional)');
        expect(created).toContain('Add example');
        expect(created).toContain('Save chapter');
        expect(created).toContain('PostgreSQL');
        expect(created).toContain('<option value="1" selected="">Rust</option>');

        const chapter: ChapterView = {
            id: 21,
            kind: 'lesson',
            objective: 'Borrow shared data',
            title: 'Owning values',
            content: {
                kind: 'lesson',
                explanation: 'Explain <b>this</b> clearly.',
                examples: [
                    { explanation: 'Example one.', code: '  let x = 1;\n' },
                    { explanation: 'Example two.', code: null },
                ],
                exercise: 'Try it.',
                solution: 'Done.',
            },
            authorship: 'edited_generated',
            model: 'knowledge-test',
            generated_at: '2026-12-20T12:00:00Z',
            edited_at: '2026-12-21T12:00:00Z',
            revision: 4,
        };
        const busy = renderToStaticMarkup(
            <ChapterEditor
                selectedSubject={{ id: 1, name: 'Rust' }}
                subjects={subjects}
                chapter={chapter}
                errors={{
                    title: 'Enter a title.',
                    'vault_lesson.explanation': 'Explain the lesson.',
                    'vault_lesson.examples.0.code': 'Code is too long.',
                    revision: 'The lesson changed. Refresh and try again.',
                }}
                processing
            />,
        );
        expect(busy).toContain('Edit chapter');
        expect(busy).toContain('readOnly=""');
        expect(busy).toContain('Enter a title.');
        expect(busy).toContain('Explain the lesson.');
        expect(busy).toContain('Code is too long.');
        expect(busy).toContain('The lesson changed. Refresh and try again.');
        expect(busy).toContain('Your unsaved draft is kept');
        expect(busy).toContain('latest revision is loaded');
        expect(busy).toContain('Saving…');
        expect(busy).toContain('disabled=""');
        expect(busy).toContain('Owning values');
        expect(busy).toContain('Borrow shared data');
        expect(busy).toContain('  let x = 1;');
        expect(busy).toContain('name="revision" value="4"');
        expect(busy).toContain('Edit chapter');
        expect(busy).toContain('Example 2');

        const payload = buildLessonPayload(
            {
                topic_id: '1',
                title: 'Vector spaces',
                objective: '  Vector embeddings  ',
                revision: 4,
                vault_lesson: {
                    explanation: ' Explain. ',
                    examples: [
                        { explanation: 'Example.', code: '    return x\n' },
                        { explanation: 'No code.', code: '   ' },
                    ],
                    exercise: 'Try.',
                    solution: 'Done.',
                },
            },
            21,
        );
        expect(payload).toEqual({
            topic_id: 1,
            title: 'Vector spaces',
            objective: 'Vector embeddings',
            revision: 4,
            vault_lesson: {
                explanation: ' Explain. ',
                examples: [{ explanation: 'Example.', code: '    return x\n' }, { explanation: 'No code.' }],
                exercise: 'Try.',
                solution: 'Done.',
            },
        });
        const createPayload = buildLessonPayload({
            topic_id: '1',
            title: 'Own manual',
            objective: '',
            revision: 0,
            vault_lesson: {
                explanation: 'Explain.',
                examples: [{ explanation: 'Example.', code: '' }],
                exercise: 'Try.',
                solution: 'Done.',
            },
        });
        expect(createPayload).toEqual({
            topic_id: 1,
            title: 'Own manual',
            vault_lesson: {
                explanation: 'Explain.',
                examples: [{ explanation: 'Example.' }],
                exercise: 'Try.',
                solution: 'Done.',
            },
        });
        expect('revision' in createPayload).toBe(false);
    });

    it('lists searchable chapters with source, state, revision and action links', () => {
        const rows: SettingsChapterRow[] = [
            {
                id: 21,
                topic_id: 1,
                subject: 'Rust',
                title: 'Owning values',
                objective: 'Borrow shared data',
                source: 'edited_generated',
                state: 'ready',
                revision: 4,
            },
            {
                id: 22,
                topic_id: 1,
                subject: 'Rust',
                title: 'Manual lesson',
                objective: 'Manual objective',
                source: 'manual',
                state: 'ready',
                revision: 1,
            },
            {
                id: 23,
                topic_id: 2,
                subject: 'PostgreSQL',
                title: 'Failed lesson',
                objective: 'Failed objective',
                source: 'generated',
                state: 'failed',
                revision: 2,
            },
            {
                id: 24,
                topic_id: 2,
                subject: 'PostgreSQL',
                title: 'Archived lesson',
                objective: 'Archived objective',
                source: 'generated',
                state: 'archived',
                revision: 3,
            },
        ];
        const html = renderToStaticMarkup(
            <ChapterSettings
                chapters={rows}
                pagination={{ page: 1, per_page: 25, total: 4, last_page: 1 }}
                selectedSubject={settingsSubject()}
                subjects={[
                    { id: 1, name: 'Rust' },
                    { id: 2, name: 'PostgreSQL' },
                ]}
                selectedChapter={null}
                initialObjective="Ownership"
                q=""
            />,
        );

        expect(html).toContain('Chapters');
        expect(html).toContain('Owning values');
        expect(html).toContain('AI-generated with manual edits');
        expect(html).toContain('Manually authored');
        expect(html).toContain('AI-generated');
        expect(html).toContain('Ready');
        expect(html).toContain('Failed');
        expect(html).toContain('Archived');
        expect(html).toContain('Revision 4');
        expect(html).toContain('name="section" value="chapters"');
        expect(html).toContain('name="q"');
        expect(html).toContain('Write chapter');
        expect(html).toContain('section=chapters&amp;chapter_id=21#chapter-editor-heading');
        expect(html).toContain('Move');
        expect(html).toContain('href="/admin/knowledge-vault/topics/1#handbook"');
        expect(html).toContain('Retry generation');
        expect(html).toContain('href="/admin/knowledge-vault/settings?section=archive&amp;chapter_id=24#chapter-24"');
        expect(html).toContain('Restore');
        expect(html).toContain('Archive');
    });

    it('does not send a stale retry cursor when the progress reload fails or the run is stale', async () => {
        const stale: SettingsReindex = { run_id: 3, after_id: 0, through_id: 120, remaining: 101, stale: false };
        let patched = false;
        const failedReload = await retryReindexWithServerCursor(
            stale,
            async () => null,
            async () => {
                patched = true;
                return { kind: 'validation' };
            },
        );
        expect(patched).toBe(false);
        expect(failedReload.refreshed).toBe(false);
        expect(failedReload.result).toBeNull();
        expect(failedReload.progress.after_id).toBe(0);

        const staleCatalog = await retryReindexWithServerCursor(
            stale,
            async () => ({ ...stale, after_id: 49, remaining: 52, stale: true }),
            async () => {
                patched = true;
                return { kind: 'validation' };
            },
        );
        expect(patched).toBe(false);
        expect(staleCatalog.refreshed).toBe(true);
        expect(staleCatalog.progress.stale).toBe(true);
        expect(staleCatalog.result).toBeNull();
    });
});

function settingsSubject(overrides: Partial<SettingsSubjectRow> = {}): SettingsSubjectRow {
    return {
        id: 1,
        name: 'Artificial Intelligence',
        category_id: 7,
        category: 'Other',
        status: 'accepted',
        archived: false,
        aliases: ['AI'],
        recognize_versions: false,
        case_sensitive: false,
        require_review: false,
        ...overrides,
    };
}
