import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { SettingsArchiveRow, SettingsCategoryRow, SettingsReindex, SettingsSubjectRow } from '@/types';

import {
    ArchiveSettings,
    CategorySettings,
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
        const html = renderToStaticMarkup(<ArchiveSettings rows={rows} />);

        expect(html).toContain('Restore');
        expect(html).toContain('Permanently delete');
        expect(html).toContain('Artificial Intelligence');
        expect(html).toContain('Vector embeddings');
        expect(html).toContain('4 links');
        expect(html).toContain('2 lessons');
        expect(html).toContain('Restore the parent subject first');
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

    it('remounts dismissed reclaim forms when the catalog revision changes', () => {
        expect(reclaimFormKey(9, 4)).toBe('reclaim-9-4');
        expect(reclaimFormKey(9, 5)).not.toBe(reclaimFormKey(9, 4));
        expect(reclaimFormKey(10, 5)).not.toBe(reclaimFormKey(9, 5));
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
