import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import CvThemePicker from './CvThemePicker';

const themes = [
    {
        key: 'classic',
        name: 'Classic',
        description: 'Brick red on warm cream.',
        tokens: { accent: '#b85045', paper: '#ffffff', ink: '#1f1f22' },
    },
    {
        key: 'column',
        name: 'Column',
        description: 'Ink-blue two-column layout.',
        tokens: { accent: '#345d7d', paper: '#ffffff', ink: '#1c2430' },
    },
];

describe('CvThemePicker', () => {
    it('shows the active theme on the trigger', () => {
        const markup = renderToStaticMarkup(<CvThemePicker theme="column" themes={themes} />);
        expect(markup).toContain('Column');
        expect(markup).toContain('aria-label="CV theme: Column"');
    });
});
