# fix(input): restore a minimized Firefox window before pointer input

- **Date:** 2026-12-10 18:12
- **Commit:** e1d276d
- **Area:** Input (Firefox over BiDi)

## Problem

On Linux CI, a click in a minimized Firefox window sometimes hung until `input.performActions` timed out after 30s. `firefox_clicks_in_a_hidden_window_over_bidi` failed in two of three runs.

## Cause

A Firefox bug. With `remote.events.async.mouse.enabled`, Firefox synthesizes the event at the window and waits for content to confirm it. A minimized X11 window is unmapped and may never confirm the event, so the action waits with no timeout of its own.

## Introduced

9650854 (2026-12-09), "fix(input)!: land pointer input in a Firefox frame where a person's would, over BiDi only", turned on window-level mouse input.

## Fix

As a workaround, before pointer input the window hit-tests, onday asks the driver for the page's window and restores it if it is minimized. A window that is not minimized is not raised.

## Verified

`firefox_clicks_in_a_hidden_window_over_bidi` now also requires the clicked page to be visible, and passes with `firefox_clicks_in_a_tab_behind_over_bidi` and `firefox_over_bidi`. `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
