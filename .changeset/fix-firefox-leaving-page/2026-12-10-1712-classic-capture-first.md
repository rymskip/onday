# fix(capture): install the capture before a Classic call's own script runs

- **Date:** 2026-12-10 17:12
- **Commit:** 4ec93b4
- **Area:** Capture (Classic, Safari)

## Problem

On Safari, `safari_marks_what_a_leaving_page_cancelled` failed with an empty console. A message logged through `Page::evaluate` in a document onday had not yet called into was never recorded, and nothing said that what a page logs or requests while it loads is missed over Classic.

## Cause

Classic has no preload scripts, so the capture is installed by the prelude of each call into the top document. The prelude installed it only `if (window.__onday)`, where the runtime was already present. Runtime calls answer that the runtime is missing and are retried after installing it, but the body `evaluate` sends checks for no runtime, so in a fresh document the caller's script ran without the capture.

## Introduced

1f060d1 (2026-09-17, "Frames, lazy session directory, and headed-by-default MCP") replaced the runtime guard that opened every Classic call, which installed the runtime inline, with install-and-retry for runtime calls, and made the capture conditional on the runtime being there. The user call body was left without a check, so it lost the capture.

## Fix

The top document's prelude opens with the runtime check, so any call into a document without the runtime installs it and the capture first and runs again. `Coverage::load_capture` says whether the capture starts at the document's first script; over Classic it starts at onday's first call into the document. The README's coverage table says so, and the leaving-page scenario makes its request and its log after load where `load_capture` is false.

## Verified

With only the scenario change, `safari_marks_what_a_leaving_page_cancelled` failed with "console: []" and `webkit_marks_what_a_leaving_page_cancelled` passed. With the prelude fix, `safari_marks_what_a_leaving_page_cancelled` and `safari_over_classic` passed.
