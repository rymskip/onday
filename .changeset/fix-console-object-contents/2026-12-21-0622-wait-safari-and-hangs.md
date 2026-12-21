# fix(wait): allow for requests Safari hides, and end when a browser hangs

- **Date:** 2026-12-21 06:22
- **Commit:** 33c29fb
- **Area:** Waiting

## Problem

- In Safari, a wait could report that nothing was in flight while the page's first fetch was still open.
- A 30 second wait ran for 4 minutes after Safari stopped answering.

## Cause

- Safari has no preload scripts, so onday's request capture is installed after the page has loaded and misses what it asked for before that.
- A wait checked its timeout only between commands, and the driver client gives each command two minutes.

## Introduced

63a2690 (2026-12-21) for the first, e8050d3 (2026-09-12) for the second.

## Fix

- A document whose capture was not there from the start settles no sooner than 10 seconds after its navigation began. Its load-time requests stay unseen, so their failure does not end a wait.
- `Locator::wait_for` and `Locator::wait_for_settled` end at most 5 seconds past their timeout and say that the browser did not answer. A Classic call dropped inside a frame makes the next one select the window again.

## Verified

`chromium_waits_until_settled`, `firefox_waits_until_settled`, `webkit_waits_until_settled` and `safari_waits_until_settled` include a page frozen for 20 seconds and a wait on it with a 2 second timeout. The Safari one also waits for content from a fetch the page makes while loading.
