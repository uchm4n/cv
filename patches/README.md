# Pinned dependency patches

## aisdk 0.6.20 — refuse redirects (`patches/aisdk/`)

Vendored copy of the crates.io `aisdk` 0.6.20 package (MIT License, © lazy-hq;
see `patches/aisdk/LICENSE` and <https://github.com/lazy-hq/aisdk>), wired in
via `[patch.crates-io]` in the root `Cargo.toml`.

The only deviation from the published 0.6.20 sources is in
`src/core/client.rs`: both shared reqwest clients (`get_client` for ordinary
requests and `get_streaming_client` for SSE streaming, plus their
`test-access` variants) now set
`.redirect(reqwest::redirect::Policy::none())`.

Why: upstream 0.6.20 creates both clients with reqwest's default redirect
policy (follow up to 10 redirects). reqwest strips `Authorization`/`Cookie`
on cross-origin redirects but **not** the custom native credential headers
`x-api-key` (Anthropic) and `x-goog-api-key` (Google), so a 307/308 from a
configured endpoint would forward the API key — and the request body — to
another origin. Verified absent upstream as of 2026-12-13: crates.io latest
aisdk 0.6.23 and `main` still build both clients without a redirect policy
(<https://github.com/lazy-hq/aisdk/blob/main/src/core/client.rs>).

Upstream tracking: on every aisdk upgrade, re-diff `patches/aisdk/src`
against the new published sources, re-apply only the redirect policy, and
delete this patch (and the `[patch.crates-io]` entry) as soon as upstream
sets `Policy::none()` on both clients. Until then the adapter must not be
released against the unpatched crate.
