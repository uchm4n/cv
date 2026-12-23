import { describe, expect, it } from 'vite-plus/test';

import { realtimeChannel, realtimeOptions } from './realtime';

type MetaEntry = { name: string; content: string };

function fakeElement(entry: MetaEntry, remaining: MetaEntry[]) {
    return {
        getAttribute: (attribute: string) => (attribute === 'content' ? entry.content : null),
        remove: () => {
            const index = remaining.indexOf(entry);
            if (index >= 0) {
                remaining.splice(index, 1);
            }
        },
    };
}

/** Minimal Document stand-in: meta lookup, one-time consumption, live innerHTML. */
function fakeDocument(metas: MetaEntry[]): Document {
    const remaining = [...metas];
    const byName = (name: string) => remaining.find((entry) => entry.name === name);

    return {
        querySelector: (selector: string) => {
            const match = /meta\[name="([^"]+)"\]/.exec(selector);
            const entry = match ? byName(match[1]) : undefined;
            return entry ? fakeElement(entry, remaining) : null;
        },
        querySelectorAll: (selector: string) => {
            const prefix = /meta\[name\^="([^"]+)"\]/.exec(selector)?.[1] ?? '';
            return remaining
                .filter((entry) => entry.name.startsWith(prefix))
                .map((entry) => fakeElement(entry, remaining));
        },
        documentElement: {
            get innerHTML() {
                return remaining.map((entry) => `<meta name="${entry.name}" content="${entry.content}">`).join('');
            },
        },
    } as unknown as Document;
}

describe('realtimeOptions', () => {
    it('runtime_reverb_precedes_subscriptions', () => {
        const document = fakeDocument([
            { name: 'cv-reverb-key', content: 'public-key' },
            { name: 'cv-reverb-host', content: '127.0.0.1' },
            { name: 'cv-reverb-port', content: '7012' },
            { name: 'cv-reverb-scheme', content: 'http' },
            { name: 'cv-reverb-secret', content: 'secret-canary' },
        ]);

        expect(realtimeOptions(document)).toMatchObject({ wsHost: '127.0.0.1', wsPort: 7012, forceTLS: false });
        expect(document.documentElement.innerHTML).not.toContain('secret-canary');

        // A full reload renders fresh metas and reads the same config again.
        const reloaded = fakeDocument([
            { name: 'cv-reverb-key', content: 'public-key' },
            { name: 'cv-reverb-host', content: '127.0.0.1' },
            { name: 'cv-reverb-port', content: '7012' },
            { name: 'cv-reverb-scheme', content: 'http' },
        ]);
        expect(realtimeOptions(reloaded)).toMatchObject({ key: 'public-key', wssPort: 7012 });
    });

    it('maps the server https runtime config to wss port 443', () => {
        const document = fakeDocument([
            { name: 'cv-reverb-key', content: 'public-key' },
            { name: 'cv-reverb-host', content: 'cv.example.com' },
            { name: 'cv-reverb-port', content: '443' },
            { name: 'cv-reverb-scheme', content: 'https' },
        ]);

        expect(realtimeOptions(document)).toMatchObject({
            key: 'public-key',
            wsHost: 'cv.example.com',
            wsPort: 443,
            wssPort: 443,
            forceTLS: true,
        });
    });

    it('falls back to the hosted Echo defaults without runtime config', () => {
        const document = fakeDocument([]);

        expect(realtimeOptions(document)).toEqual({ broadcaster: 'reverb', namespace: false });
    });
});

describe('realtimeChannel', () => {
    const audience = '0123456789abcdef0123456789abcdef';

    it('uses server-scoped channel names only in server mode with an audience', () => {
        expect(realtimeChannel('scan-runs', 7, true, audience)).toBe(`server.scan-runs.${audience}`);
        expect(realtimeChannel('apply-runs', 7, true, audience)).toBe(`server.apply-runs.${audience}`);
        expect(realtimeChannel('assistant', 7, true, audience)).toBe(`server.assistant.${audience}`);
    });

    it('keeps existing user channels outside server mode or without an audience', () => {
        expect(realtimeChannel('scan-runs', 7, false, audience)).toBe('scan-runs.7');
        expect(realtimeChannel('apply-runs', 7, true, null)).toBe('apply-runs.7');
        expect(realtimeChannel('assistant', 7, true, undefined)).toBe('assistant.7');
    });
});
