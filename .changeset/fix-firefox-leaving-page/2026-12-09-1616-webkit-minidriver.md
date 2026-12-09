# feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in

- **Date:** 2026-12-09 16:16
- **Commit:** 389d281
- **Area:** Engines

## Problem

The webkit engine meant Safari on macOS. safaridriver allows one automation session per machine, drives the installed Safari rather than a fresh browser, and offers no BiDi, so a WebKit session could not run beside another one, kept the user's state, and had none of BiDi's events.

## Cause

WebKit's open-source WebDriver server, minidriver, which starts its own MiniBrowser per session and speaks BiDi on macOS 26, was not an option. WebKit's BiDi also covers only part of the protocol, which onday had no way to express: it assumed every BiDi session had sandboxes, network events, interception and user contexts.

## Introduced

none

## Fix

On macOS the webkit engine runs a minidriver from a WebKit build (`DriverSource::Binary`; builds are at webkit.org/build-archives). Each session gets a fresh MiniBrowser with in-memory storage, so any number run side by side. `Engine::Safari` drives the installed Safari over Classic as an explicit choice.

`Browser::coverage()` reports what the session can do. Without sandboxes the runtime runs in the page's globals; without network events the page records its own fetch and XHR calls, installed by a preload script. Interception, a downloads directory, full-page screenshots over Classic, virtual authenticators on WebKit, and a second context on Safari are errors naming the engine and protocol. WebKit and Safari refuse a profile, Safari refuses headless, an executable and arguments, and WebKit refuses a forced Classic session.

WebKit's timing needed four changes:

- WebKit starts a navigation a document asks for while parsing only after that document's load. Over BiDi, a Navigation API preload records it and `goto` waits for its document; over Classic, `goto` waits for the ready state the page-load strategy promised, which a replaced document never reaches.
- WebKit aborts the replaced document without naming a navigation. That abort no longer marks the newer navigation failed.
- minidriver answers a navigate that another navigation interrupted before it reports the interrupting navigation, so it gets a second to report it.
- Safari's Navigate To can answer "no such window" while it swaps documents, and is retried.

Over Classic, a navigation reported done that never left its document fails, which minidriver does for an unreachable address. So does reaching Safari's error page (`safari-resource:/ErrorPage.html`), which Safari can show after answering. Safari's own screenshot of an element inside a frame fails once the page has scrolled, so that element is cut from a viewport screenshot.

The MCP server takes `engine: safari`, creates no profile for WebKit or Safari and refuses `profile_from` for them.

## Verified

Against minidriver and MiniBrowser from WebKit build 329306@main on macOS 26, `webkit_over_bidi` runs the full scenario. Before these fixes it failed on the script redirect and on the virtual authenticator, and over Classic on an unreachable address. `webkit_runs_side_by_side` runs two WebKit browsers at once with separate localStorage, and `webkit_refuses_a_downloads_directory` passes. `safari_over_classic` runs the full scenario. Before these fixes it failed on the unreachable address, the error page race, the frame element screenshot and the second context. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` (46 passed), the browser suite without Safari (19 passed), `safari_over_classic` on its own, and the flood tests (2 passed) passed. Safari's input went astray in runs where other apps' windows came to the front.
