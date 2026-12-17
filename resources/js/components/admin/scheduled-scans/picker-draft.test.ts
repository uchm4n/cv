import { expect, it } from 'vite-plus/test';

import type { SourceMapping } from '@/types';

import { buildMapping, restoreDraft } from './picker-draft';

const saved: SourceMapping = {
    version: 3,
    kind: 'html',
    list: '.job',
    fields: {
        url: { select: 'a', attr: 'href', many: false, index: 1, children: false, display: 'comma' },
        company: { select: '.org', attr: null, many: false, index: 0, children: false, display: 'comma' },
    },
    metadata: {
        codes: { select: 'i', attr: 'data-id', many: true, index: 2, children: false, display: 'pipe' },
        tags: { select: 'ul', attr: null, many: false, index: 1, children: true, display: 'badges' },
    },
};

it('round trips all saved picks', () => {
    expect(buildMapping(restoreDraft(saved), saved.kind)).toEqual(saved);
    expect(restoreDraft(saved).picks['meta:tags']).toMatchObject({ selector: 'ul', text: '' });
});

it('defaults legacy picks to single value and comma', () => {
    const legacy = { ...saved, metadata: { tags: { select: 'ul', attr: null, many: false } } };
    expect(restoreDraft(legacy).picks['meta:tags']).toMatchObject({
        many: false,
        children: false,
        display: 'comma',
        index: 0,
    });
});

it('unpicked keys block save', () => {
    const incomplete = restoreDraft(saved);
    incomplete.metaKeys.push('missing');
    expect(buildMapping(incomplete, 'html')).toBeNull();
    incomplete.metaKeys.pop();
    expect(buildMapping(incomplete, 'html')).toEqual(saved);
});
