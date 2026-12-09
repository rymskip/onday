# fix(input)!: land pointer input in a Firefox frame where a person's would, over BiDi only

- **Date:** 2026-12-09 14:36
- **Commit:** 9650854
- **Area:** Input

## Problem

In Firefox, a click into an iframe inside a box a CSS transform moves, as a centred modal is (`left: 50%; top: 50%; transform: translate(-50%, -50%)`), landed outside the frame by exactly the transform's offset. Against an application's dialog that frames a same-site page, the press went to the dialog's backdrop and closed it, and the next step found nothing to type into.

## Cause

Pointer input into a frame was sent to the frame's own context. Firefox's default path synthesizes such input in the frame's window and places it by the frame's layout offset, which leaves out the transforms of the frame's ancestors when the frame shares the page's process, as a same-site frame does. A frame in another process is placed correctly, and top-level input never reaches one. Firefox's `remote.events.async.mouse.enabled` instead synthesizes the event at the browser window, where it is hit-tested into any frame. Those real events also start Firefox's native HTML5 drag, which it ends with a dragend and no drop; the drag guard took that dragend as a delivered drag.

## Introduced

1f060d1 (2026-09-17), "Frames, lazy session directory, and headed-by-default MCP", which first sent input into a frame's context.

## Fix

Over BiDi, pointer input goes to the top-level context, each move carried there by the frame offset onday measured with `getBoundingClientRect`, and Firefox launches with window-level mouse events. Where the driver cannot carry a native drag, every engine but Chromium over BiDi, the drag guard cancels the browser's dragstart before the page sees it and the drag runs by events. Firefox over Classic, which no session needed, is refused: forcing Classic and a geckodriver without BiDi are both errors.

## Verified

A new scenario presses a button deep inside a frame from another site, another origin of the same site and the page's own origin, then in the last and first inside a transform-centred box, and requires the backdrop untouched, the press received and typing taken. Firefox over BiDi failed it on the centred same-origin frame before the fix, pressing the backdrop, and passed after; Chromium passed both protocols. Without the drag guard change, Firefox's drag scenario failed with the drop zone unchanged. `firefox_refuses_classic` passes. `cargo fmt --all`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` (38 passed) and `cargo test -p onday --test browser -- --ignored` (16 passed) passed. Against a dev stack, the account app's add-email dialog, which frames the identity provider's step-up page, took the code in Firefox over BiDi after the fix and closed on the backdrop before it.
