import type { ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import GroupTitle from './GroupTitle';

function render(overrides: Partial<ComponentProps<typeof GroupTitle>> = {}) {
    return renderToStaticMarkup(
        <GroupTitle
            sourceId={7}
            name={null}
            domain="example.com"
            onEditingChange={() => {}}
            onCommitByBlur={() => {}}
            onSaved={() => {}}
            onError={() => {}}
            {...overrides}
        />,
    );
}

describe('GroupTitle', () => {
    it('shows the domain as the default title', () => {
        const html = render();

        expect(html).toContain('>example.com</button>');
        expect(html).toContain('title="Rename group"');
        expect(html).not.toContain('<input');
    });

    it('shows a custom name and keeps the domain in the tooltip', () => {
        const html = render({ name: 'Rust jobs' });

        expect(html).toContain('>Rust jobs</button>');
        expect(html).toContain('title="Rename group · example.com"');
    });
});
