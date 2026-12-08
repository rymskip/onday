# fix(warm): navigate again when the page being left interrupts the warm

- **Date:** 2026-12-07 21:17
- **Commit:** 74f41d6
- **Area:** warm

## Problem

Warming a list of routes failed on one whose predecessor redirected itself after it was ready. A signed-out page that sends the browser to sign in once it hydrates did this: the next route's `goto` came back `net::ERR_ABORTED` and `warm_route` failed the route.

## Cause

`warm_route` made one `goto` and failed on any error from it. A navigation the outgoing document starts while the warm's own is in flight aborts the warm's, which says nothing about the route being warmed.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", which added `warm_route` with its single navigation.

## Fix

`warm_route` navigates again when its `goto` fails while another top-level navigation started during it, up to three attempts while the route's budget lasts, stamping the outgoing document before each so a redirected page's readiness is not read as the route's. That is how Playwright tells a navigation interrupted by another from one that failed, and it holds across engines, which word the abort differently (`net::ERR_ABORTED` in Chromium, `NS_BINDING_ABORTED` in Firefox). Any other failure, such as a refused connection, fails the route at once. Each retried failure is logged at debug; the last one is returned with the number of attempts.

## Verified

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` and `cargo test -p onday --test browser -- --ignored` (10 passed), Chromium and Firefox over BiDi and Classic. The fixture now holds a warm's navigation in flight on a page served after 1.5s while the page being left navigates itself: over BiDi the warm logged the interruption (`net::ERR_ABORTED` in Chromium, `NS_BINDING_ABORTED` in Firefox), navigated again and landed on the route. Warming a closed port fails after one attempt on every engine and protocol. An application's e2e suite built against this checkout warmed through a signed-out page's sign-in redirect and passed.
