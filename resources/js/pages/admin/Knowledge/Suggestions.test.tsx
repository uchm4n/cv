import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vite-plus/test';

import { cleanupMessage, ExpiryBadge, expiryLabel } from './Suggestions';

describe('expiryLabel', () => {
    it('formats expiry boundaries', () => {
        expect(expiryLabel(300)).toEqual({ text: 'Expires in 05:00', tone: 'amber' });
        expect(expiryLabel(60)?.tone).toBe('red');
        expect(expiryLabel(0)).toBeNull();

        expect(expiryLabel(172800)).toEqual({ text: 'Expires in 2 days', tone: 'neutral' });
        expect(expiryLabel(21600)).toEqual({ text: 'Expires in 6 hours', tone: 'neutral' });
        expect(expiryLabel(3600)).toEqual({ text: 'Expires in 1 hour', tone: 'neutral' });
        expect(expiryLabel(2100)).toEqual({ text: 'Expires in 35 minutes', tone: 'neutral' });
        expect(expiryLabel(301)).toEqual({ text: 'Expires in 6 minutes', tone: 'neutral' });
        expect(expiryLabel(61)).toEqual({ text: 'Expires in 01:01', tone: 'amber' });
        expect(expiryLabel(1)).toEqual({ text: 'Expires in 00:01', tone: 'red' });
        expect(expiryLabel(-5)).toBeNull();
    });

    it('rounds neutral minutes up and never shows a negative timer', () => {
        expect(expiryLabel(3599)?.text).toBe('Expires in 60 minutes');
        expect(expiryLabel(302)?.text).toBe('Expires in 6 minutes');
        expect(expiryLabel(86400 * 3)?.text).toBe('Expires in 3 days');
    });
});

describe('ExpiryBadge', () => {
    it('renders the countdown text with an accessible machine-readable deadline', () => {
        const html = renderToStaticMarkup(<ExpiryBadge expiresAt={1000} now={700} />);

        expect(html).toContain('Expires in 05:00');
        expect(html).toContain('dateTime="1970-01-01T00:16:40.000Z"');
    });

    it('renders nothing once the deadline has passed', () => {
        expect(renderToStaticMarkup(<ExpiryBadge expiresAt={1000} now={1000} />)).toBe('');
    });
});

describe('cleanupMessage', () => {
    it('uses singular and plural labels for both lists', () => {
        expect(cleanupMessage(1, 26)).toContain('1 pending subject and 26 unresolved matches');
        expect(cleanupMessage(2, 1)).toContain('2 pending subjects and 1 unresolved match');
        expect(cleanupMessage(98, 26)).toContain('98 pending subjects and 26 unresolved matches');
    });
});
