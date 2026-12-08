# fix(ci): run a window manager on the browser suite's display

- **Date:** 2026-12-08 16:31
- **Commit:** f82bee5
- **Area:** ci

## Problem

Under the virtual display the hidden-window tests launched their browsers and then failed to hide them. Chromium answered the minimize with `failed to change window state to 'minimized', current state is 'normal'` over BiDi and Classic, and Firefox's page still reported `document.visibilityState` as `"visible"` after it.

## Cause

Minimizing asks the window manager to iconify the window, and Xvfb runs none, so the request goes unanswered.

## Introduced

df3b325 (2026-12-08), "fix(ci): run the browser suite under a virtual display", which started Xvfb without a window manager.

## Fix

The browser job installs fluxbox and starts it on the virtual display before the suite, on a 1920x1080 screen.

## Verified

The failing run is the CI run on 97a9a5e (7 passed, 3 failed with the errors above). The fix is verified by the CI run on f82bee5.
