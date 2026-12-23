import type { EchoOptions } from 'laravel-echo';

const base: EchoOptions<'reverb'> = { broadcaster: 'reverb', namespace: false };

export type RealtimeChannelKind = 'scan-runs' | 'apply-runs' | 'assistant';

/**
 * Server mode scopes private channels to the login's realtime audience and
 * only when both the mode flag and audience are present; hosted and desktop
 * keep the existing per-user channel names.
 */
export function realtimeChannel(
    kind: RealtimeChannelKind,
    userId: number,
    serverMode: boolean,
    audience?: string | null,
): string {
    if (serverMode && audience) {
        return `server.${kind}.${audience}`;
    }

    return `${kind}.${userId}`;
}

function metaContent(root: Document, name: string): string {
    return root.querySelector(`meta[name="cv-reverb-${name}"]`)?.getAttribute('content')?.trim() ?? '';
}

/**
 * Echo options for this page load. When the root view carries the standalone
 * runtime config (public key, host, port, scheme as `cv-reverb-*` metas),
 * those escaped scalar values win and the metas are consumed so no config
 * lingers in the DOM; without them the plain base options let Echo's own
 * hosted/dev `VITE_*` defaults apply unchanged. The app secret is never
 * part of this config.
 */
export function realtimeOptions(root: Document): EchoOptions<'reverb'> {
    const key = metaContent(root, 'key');
    const wsHost = metaContent(root, 'host');
    const scheme = metaContent(root, 'scheme');
    const wsPort = Number(metaContent(root, 'port'));

    root.querySelectorAll('meta[name^="cv-reverb-"]').forEach((element) => element.remove());

    if (!key || !wsHost || !Number.isInteger(wsPort) || wsPort <= 0) {
        return base;
    }

    return {
        ...base,
        key,
        wsHost,
        wsPort,
        wssPort: wsPort,
        forceTLS: scheme === 'https',
        enabledTransports: ['ws', 'wss'],
    };
}
