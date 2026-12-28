import type { ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import ApplyStatusActions from './ApplyStatusActions';

function render(overrides: Partial<ComponentProps<typeof ApplyStatusActions>> = {}) {
    return renderToStaticMarkup(
        <ApplyStatusActions
            showApply
            applied={false}
            applying={false}
            applyBlocked={false}
            activeRun={false}
            marking={false}
            onApply={() => {}}
            onMarkApplied={() => {}}
            {...overrides}
        />,
    );
}

describe('ApplyStatusActions', () => {
    it('keeps Applied enabled when Apply is blocked', () => {
        const html = render({ applyBlocked: true });

        expect(html).toContain('>Apply<');
        expect(html).toContain('>Applied<');
        expect(html).toContain('Finish setup or configure AI first');
        expect(html.match(/disabled=""/g)).toHaveLength(1);
        expect(html).toContain('aria-pressed="false"');
    });

    it('marks Applied selected and disables both buttons once applied', () => {
        const html = render({ applied: true });

        expect(html).toContain('aria-pressed="true"');
        expect(html.match(/disabled=""/g)).toHaveLength(2);
        expect(html).not.toContain('>Applying…<');
    });

    it('shows only a disabled Applied button while an apply run is active', () => {
        const html = render({ showApply: false, activeRun: true });

        expect(html).not.toContain('>Apply<');
        expect(html.match(/<button/g)).toHaveLength(1);
        expect(html).toContain('disabled=""');
        expect(html).toContain('An application is already running');
    });
});
