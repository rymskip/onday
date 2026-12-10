# fix(events): deliver a page's console and network to live receivers on WebKit

- **Date:** 2026-12-10 13:53
- **Commit:** 14e4294
- **Area:** Events (WebKit over BiDi)

## Problem

On WebKit, `Page::on_console` and `Page::on_network` receivers heard nothing while the page ran: a test waiting on one for a request the page had already made waited until its deadline, though the request was in the page's history.

## Cause

WebKit's BiDi does not stream network events, so onday captures requests and console messages in the page and drains that capture into the history and the receivers only when the history is read (`sync_capture`). A caller that only listens never reads the history, so nothing was drained for it.

## Introduced

389d281 (2026-12-09), "feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in", put WebKit on the in-page capture without a drain for listeners. The receivers themselves date from e8050d3 (2026-09-12), when every BiDi engine streamed these events.

## Fix

Subscribing to either receiver on a page without live network events starts one task per page that drains the capture every 200ms while any receiver is alive, skipping a turn while a dialog is open, and ends when the last receiver drops or the page closes. A Classic page (Safari) still delivers on each history read: Classic switches the session's window per command, so a background drain could act on another page's window.

## Verified

The scenario now waits on a live `on_network` receiver for `/api/data` on BiDi engines. With the drain switched off, `webkit_over_bidi` failed with "no live receiver heard /api/data: deadline has elapsed". With it on, `chromium_over_bidi`, `firefox_over_bidi` and `webkit_over_bidi` passed; `safari_over_classic` failed once in that run on its first clicks (count stayed 0), a path the drain does not touch on Classic, and passed when rerun alone. `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check` and `cargo test --workspace` passed.
