import { describe, expect, it } from 'vite-plus/test';

import { realtimeOptions } from './realtime';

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

    it('falls back to the hosted Echo defaults without runtime config', () => {
        const document = fakeDocument([]);

        expect(realtimeOptions(document)).toEqual({ broadcaster: 'reverb', namespace: false });
    });
});
