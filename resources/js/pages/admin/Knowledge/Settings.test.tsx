import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { SettingsCategoryRow, SettingsSubjectRow } from '@/types';

import { CategorySettings, reclaimFormKey, SubjectEditor, SubjectSettings } from './Settings';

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

    it('remounts dismissed reclaim forms when the catalog revision changes', () => {
        expect(reclaimFormKey(9, 4)).toBe('reclaim-9-4');
        expect(reclaimFormKey(9, 5)).not.toBe(reclaimFormKey(9, 4));
        expect(reclaimFormKey(10, 5)).not.toBe(reclaimFormKey(9, 5));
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
