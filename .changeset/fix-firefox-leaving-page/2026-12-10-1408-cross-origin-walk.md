# fix(locator): stop the scroll guard at a cross-origin parent before WebKit logs it

- **Date:** 2026-12-10 14:08
- **Commit:** c83b2fd
- **Area:** Locator (WebKit)

## Problem

On WebKit, typing into or clicking an element in a cross-origin frame logged `Blocked a frame with origin "<frame>" from accessing a frame with origin "<page>"` once per action, as the page's own console error. A suite that fails a test on console errors failed every test that acted in a payment or embedded form's frame.

## Cause

Before a scroll, `lockedOffsets` climbs from the element through each frame by `view.frameElement`, relying on it being null across an origin boundary. It is, but WebKit runs the getter's security check with error reporting on, so the read itself logs the refusal.

## Introduced

d385bb4 (2026-12-10), "fix(locator): leave the page's clipped boxes alone when scrolling inside a frame", added the climb through frames.

## Fix

The climb stops when `location.ancestorOrigins` names a parent of another origin, before reading `frameElement`. Firefox, which has no `ancestorOrigins`, reads `frameElement` as before and logs nothing for it.

## Verified

The scenario now checks that acting in its cross-origin frame logs no "Blocked a frame" message. Before the fix `webkit_over_bidi` failed with three such messages; with it `chromium_over_bidi`, `firefox_over_bidi`, `webkit_over_bidi` and `safari_over_classic` pass. `cargo fmt --check` and `cargo test --workspace` passed.
