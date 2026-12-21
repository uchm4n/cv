import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import type { SettingsCategoryRow } from '@/types';

import { CategorySettings } from './Settings';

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
});
