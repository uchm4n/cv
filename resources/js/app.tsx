import '../css/app.css';
import { createInertiaApp, router } from '@inertiajs/react';
import { configureEcho } from '@laravel/echo-react';

import { realtimeOptions } from './lib/realtime';

if (typeof document !== 'undefined') {
    configureEcho(realtimeOptions(document));

    // Lock handling for tabs the lock instruction cannot reach live
    // (sleeping, backgrounded, or restored from the back/forward cache):
    // sibling tabs announce locks over BroadcastChannel, and waking
    // tabs re-check their session against the server, whose epoch
    // comparison redirects revoked sessions to the login page.
    const lockChannel = typeof BroadcastChannel !== 'undefined' ? new BroadcastChannel('cv-local-lock') : null;
    lockChannel?.addEventListener('message', () => {
        window.location.replace('/admin/login');
    });

    let lastSessionCheck = 0;
    const checkSession = () => {
        const now = Date.now();
        if (now - lastSessionCheck < 3000) {
            return;
        }
        lastSessionCheck = now;
        void fetch(window.location.href, { credentials: 'same-origin', headers: { accept: 'text/html' } })
            .then((response) => {
                if (response.redirected && new URL(response.url).pathname === '/admin/login') {
                    window.location.replace('/admin/login');
                }
            })
            .catch(() => {
                // Offline wake: the next navigation still hits the
                // server-side epoch check before rendering anything.
            });
    };
    window.addEventListener('pageshow', (event) => {
        if (event.persisted) {
            checkSession();
        }
    });
    document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'visible') {
            checkSession();
        }
    });
} else {
    configureEcho({ broadcaster: 'reverb', namespace: false });
}

void createInertiaApp({
    serverHead: true,
    progress: {
        color: '#F53003',
    },
});

if (import.meta.env.DEV && typeof document !== 'undefined') {
    document.addEventListener('laravel:restarted', (event) => {
        event.preventDefault();
        router.reload();
    });
}
