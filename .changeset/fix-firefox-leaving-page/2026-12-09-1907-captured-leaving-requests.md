# fix(capture): mark the requests and messages a leaving document captured

- **Date:** 2026-12-09 19:07
- **Commit:** fd51281
- **Area:** Events

## Problem

An application's e2e, which fails a page on any failed request, failed on WebKit with `GET /api/customers -> FAILED TypeError: Load failed`. The page had started that read, a 401 sent it to sign-in, and the read was cancelled as the document left. On Chromium and Firefox the same request carries `net::ERR_ABORTED` or `NS_BINDING_ABORTED`, which the application excuses.

## Cause

WebKit and Safari send no live network events, so the in-page capture records each fetch and XHR. WebKit rejects a cancelled request with the message it gives any network failure, so the entry cannot be told from a real failure, and `NetworkEntry` had nothing else to say. Captured console messages had the same gap: `sync_capture` set `leaving` from the navigation phase at drain time, which says nothing about when the message was logged.

## Introduced

d6d54b8 (2026-12-09), "feat(events)!: mark what a page logs while it is being left", added `leaving` for live console events only. The capture has recorded failures with no such mark since e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server". 389d281 (2026-12-09) made it WebKit's only source of network events.

## Fix

`NetworkEntry` has a `leaving` field. The capture script notes when `beforeunload` fires and, at `pagehide`, marks every console message and failed request recorded since then. WebKit fails a leaving document's requests between those two events. A navigation the page cancels never reaches `pagehide`, so it marks nothing. `sync_capture` carries the script's mark onto both kinds of entry. Live events leave the field false: a failed navigation request lands in the same window, and their errors already name a cancellation.

## Verified

`cargo test -p onday --test browser -- --ignored --exact webkit_marks_what_a_leaving_page_cancelled chromium_marks_what_a_leaving_page_logs firefox_marks_what_a_leaving_page_logs` passed. With the `pagehide` marking disabled, the WebKit test failed on `error: Some("TypeError: Load failed")` with `leaving: false`. A probe on MiniBrowser recorded `beforeunload`, then the XHR and fetch failures, then `pagehide`, when a page navigated with both in flight.
