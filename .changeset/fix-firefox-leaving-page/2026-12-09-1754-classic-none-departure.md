# fix(page): wait out a Classic navigation's departure under the none page-load strategy

- **Date:** 2026-12-09 17:54
- **Commit:** 5648e8f
- **Area:** Navigation

## Problem

In Safari, with the `none` page-load strategy, the first `goto` of a session failed at once with "the navigation to … never left about:blank", though the page then loaded normally.

## Cause

Under `none`, Navigate To answers as soon as the browser takes the request, before it leaves the document it is on. Safari answers that early. The check that tells a Classic navigation that went nowhere apart from one that arrived found the starting document still current and failed the navigation on its first look.

## Introduced

389d281 (2026-12-09), "feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in", which added the check for a Classic navigation that never left its document. The `none` strategy it misreads came earlier, with a69792b (2026-11-24).

## Fix

Under `none`, a starting document that is still current counts as a navigation on its way out, and `goto` keeps waiting for it to leave within the page's timeout. The `normal` and `eager` strategies, where Navigate To answers only after the browser has left the document, still fail on it at once.

## Verified

A new scenario launches under `none`, opens a page and then navigates to one that answers after 1.5 seconds, and requires `goto` to return on the slow page. Safari failed it before the fix with "the navigation to http://127.0.0.1:52843/ never left about:blank" and passed after; Chromium over Classic passed both. `cargo fmt --all`, `cargo clippy -p onday --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` (46 passed) and the Safari scenarios `safari_over_classic` and `safari_navigates_without_waiting_for_load` passed.
