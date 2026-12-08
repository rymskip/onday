# fix(ci): run the browser suite under a virtual display

- **Date:** 2026-12-08 16:25
- **Commit:** df3b325
- **Area:** ci

## Problem

The CI browser suite failed on `main` at 0.6.0: `chromium_clicks_in_a_hidden_window_over_bidi`, `chromium_clicks_in_a_hidden_window_over_classic` and `firefox_clicks_in_a_hidden_window_over_bidi` each ended with the browser process exiting with status 1 at launch. The publish job needs the browser suite, so a release tag published nothing.

## Cause

The three tests launch a headed browser and hide its window, and say so (`needs Chrome and a display`). The runner has no display, so a headed browser cannot start there. The other seven tests run headless and passed.

## Introduced

a69792b (2026-11-24), "refactor(api)!: expose no WebDriver client type (#1)", which added the hidden-window tests. CI had not run on it before 0.6.0.

## Fix

The browser step runs under `xvfb-run -a`, which starts a virtual display for the suite. The runner image ships Xvfb.

## Verified

The failing run is the CI run on 7e9768e, whose browser suite reported 7 passed and 3 failed with the launch error above. The CI run on 97a9a5e launched every browser under the virtual display, and the same three tests then failed to minimize the window (7 passed, 3 failed), fixed by f82bee5.
