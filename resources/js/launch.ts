// Standalone launcher: the one-use ticket arrives in the URL fragment.
// Read it and erase it from the address bar synchronously, before any
// network call, then exchange it for an owner session. The server picks
// the destination; this page only ever navigates to a fixed allowlist.
const ticket = window.location.hash.slice(1);
window.history.replaceState(null, '', window.location.pathname);

const message = document.getElementById('launch-message');
const destinations = new Set(['/admin', '/admin/onboarding', '/', '/admin/settings']);

async function redeem(): Promise<void> {
    if (!ticket) {
        throw new Error('missing ticket');
    }
    const token = document.querySelector<HTMLMetaElement>('meta[name="csrf-token"]')?.content;
    const response = await fetch('/local/session', {
        method: 'POST',
        credentials: 'same-origin',
        headers: {
            'Content-Type': 'application/json',
            'X-CSRF-TOKEN': token ?? '',
        },
        body: JSON.stringify({ ticket }),
    });
    if (!response.ok) {
        throw new Error('exchange refused');
    }
    const body = (await response.json()) as { to?: string };
    if (!body.to || !destinations.has(body.to)) {
        throw new Error('unknown destination');
    }
    window.location.replace(body.to);
}

redeem().catch(() => {
    // Expired, used, or missing ticket: fall back to the app root,
    // which routes signed-in owners to their landing page and
    // everyone else to sign-in. The tray can always mint a fresh
    // ticket from the desktop app.
    if (message) {
        message.textContent = 'Opening CV…';
    }
    window.location.replace('/');
});
