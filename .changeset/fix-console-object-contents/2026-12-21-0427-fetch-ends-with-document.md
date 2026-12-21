# fix(events): settle a fetch that ends with its document

- **Date:** 2026-12-21 04:27
- **Commit:** a3dd1c9
- **Area:** Events (network over BiDi)

## Problem

In Chromium, a fetch still open when its page navigated away counted as in flight for the rest of the page's life, so `wait_for_network_idle` always ran into its deadline.

## Cause

Chromium sends neither `network.responseCompleted` nor `network.fetchError` for a request it drops with its document, and onday settled a request only on one of those.

## Introduced

a69792b (2026-11-24), which began counting open requests.

## Fix

The history keeps which frame made each open request. When a new document commits in a frame, or the frame is removed, the fetches and XHRs its old document left open are settled with an error and `leaving` set. The network stream reads those events itself, so they are handled in order with the requests.

## Verified

`a_document_takes_its_open_fetches_with_it` covers a navigation, a frame's removal and a fetch the new document has already made. `chromium_waits_until_settled` navigates away during a fetch in Chrome and needs the page to count as settled afterwards.
