# fix(capture): record the response headers of the requests a page captures itself

- **Date:** 2026-12-10 08:17
- **Commit:** 03615a2
- **Area:** Network capture

## Problem

On WebKit, and on any session without live network events, every `NetworkEntry` came back with empty `response_headers`. A caller that ties a server's log records to the page's requests by a response header, such as a request id, could not tie any of them, and counted a refusal the page itself had made as someone else's.

## Cause

The in-page capture, which stands in for live network events, recorded each request's method, URL, status and timing and nothing of the response's headers, and `drain_capture` filled `response_headers` with an empty list.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", wrote the in-page capture without headers. 389d281 (2026-12-09), "feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in", sent every WebKit session through it.

## Fix

The fetch wrapper records `res.headers` and the XHR wrapper parses `getAllResponseHeaders()`, so the page captures each header it may read: all of a same-origin response's, and the CORS-exposed ones of a cross-origin one. `drain_capture` carries them into `response_headers`. The fixture server now sends an `x-fixture` header, and the scenario requires it on the `/api/data` entry.

## Verified

`cargo test -p onday --test browser -- chromium_over_bidi chromium_over_classic firefox_over_bidi webkit_over_bidi safari_over_classic --test-threads=1 --ignored` passed the new `x-fixture` check on all five sessions. Chromium over BiDi, Firefox and WebKit then passed the whole scenario; Chromium over Classic and Safari failed later, in the sealed-frame step, which is fixed separately. A rerun after that fix passed `safari_over_classic`, `webkit_over_bidi`, `chromium_over_classic` and `chromium_over_bidi`.
