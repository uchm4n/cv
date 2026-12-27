# Pinned dependency patches

## aisdk 0.6.20 — local deviations (`patches/aisdk/`)

Vendored copy of the crates.io `aisdk` 0.6.20 package (MIT License, © lazy-hq;
see `patches/aisdk/LICENSE` and <https://github.com/lazy-hq/aisdk>), wired in
via `[patch.crates-io]` in the root `Cargo.toml`.

Local deviations from the published 0.6.20 sources:

1. **Refuse HTTP redirects** — `src/core/client.rs`: both shared reqwest
   clients (`get_client`, `get_streaming_client`, plus their `test-access`
   variants) set `.redirect(reqwest::redirect::Policy::none())`.
   Upstream 0.6.20 follows up to 10 redirects; reqwest strips
   `Authorization`/`Cookie` on cross-origin redirects but not the native
   `x-api-key` (Anthropic) or `x-goog-api-key` (Google) headers, so a
   307/308 would forward the API key and request body to another origin.

2. **Don't replay streamed tool calls** — `src/providers/openai_chat_completions/language_model.rs`:
   `accumulated_tool_calls` is cleared after emitting `Done(ToolCall)` on
   `finish_reason: "tool_calls" | "function_call"`. OpenRouter repeats the
   finish event; without clearing, every accumulated call is emitted again
   and its tool closure executes twice. Upstream tracking:
   <https://github.com/lazy-hq/aisdk/issues/114>.

3. **Honor `LanguageModelOptions::max_retries`** — the unary client retry
   config, the SSE `EventSource` retry policy, and the Anthropic/Google/OpenAI
   streaming 429 loops now apply the request's `max_retries` instead of
   always using the defaults. The probe sets 0 so a limit error is reported
   immediately rather than retried until the timeout.

4. **Structured HTTP errors** — `Error::ApiError` carries optional
   `retry_after_seconds`, and `send_and_stream` reads non-200 SSE response
   bodies (preserving status, provider body, and `Retry-After`) instead of
   reducing them to an error string. The non-streaming HTTP client logs only
   the status and attempt number on an HTTP failure because error bodies can
   contain private prompt data.

5. **Preserve parallel tool-call responses and reasoning** — the core stream
   loop records a response's assistant tool calls before executing any tools,
   and the Chat Completions adapter groups calls from one step back into one
   assistant message with its text, `reasoning_content`, and ordered
   `tool_calls`. All tool arguments are validated as JSON objects before any
   tool runs; malformed or non-object arguments and duplicate call IDs fail the
   stream without side effects, and failed/incomplete responses discard buffered
   tools. This fixes DeepSeek thinking-mode HTTP 400s on parallel tool calls and
   keeps historical reasoning when replaying conversations.

Upstream tracking: on every aisdk upgrade, re-diff `patches/aisdk/src`
against the new published sources and re-apply only deviations still
missing upstream. Delete each deviation (or the whole patch and the
`[patch.crates-io]` entry) once upstream covers it. Until then the adapter
must not be released against the unpatched crate.

## ironpress 1.7.0 — local deviation (`patches/ironpress/`)

Vendored copy of the crates.io `ironpress` 1.7.0 package (MIT License; see
`patches/ironpress/LICENSE` and <https://github.com/gastongouron/ironpress>),
wired in via `[patch.crates-io]` in the root `Cargo.toml`. Only the library
sources and manifest are included; tests, benches, and bin targets are omitted.

Local deviations from the published 1.7.0 sources:

1. **Emit link annotations in nested text paths** — the published crate only
   calls `text_run_link_annotation` for top-level `TextBlock`s, top-level
   `FlexRow` cells, and table cells. Text painted inside block containers
   (`src/render/pdf/container/text.rs`), nested flex cells
   (`src/render/pdf/container/flex.rs`), and grid cells
   (`src/render/pdf/nested_rows/grid.rs`) never records a `/Subtype /Link`
   annotation, so CV job/project/header links inside padded, bordered, or
   grid layout containers became unclickable in the PDF. The three nested loops
   now push link annotations with the same run-rect math as the top-level flex
   path.

2. **Keep the `href` on blockified anchors** — `src/layout/block.rs`,
   `src/layout/flex.rs`, and `src/layout/grid.rs`: when an `<a>` is laid out
   as a block, flex item, or grid item (e.g. a direct child of a flex
   container), its inline content was collected with no `link_url`, so the PDF
   had no URI annotation. Those inline collections now pass the anchor's
   `href` the same way inline collection already does.

Upstream tracking: on every ironpress upgrade, re-check whether nested
container, flex, and grid text paths emit link annotations; delete the
patch and `[patch.crates-io]` entry once upstream includes the fix.
