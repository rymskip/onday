# feat(events)!: mark what a page logs while it is being left

- **Date:** 2026-12-09 11:38
- **Commit:** d6d54b8
- **Area:** Events

## Problem

An application's e2e, which fails a page on any console error, failed in Firefox on errors that page never showed anyone: NetworkErrors, "error loading dynamically imported module", and the application's own lines about loads that failed, all logged as a test navigated away.

## Cause

Firefox cancels a document's requests once a navigation away from it starts, and the document still runs its JavaScript until the navigation commits, so the handlers reporting those failures log. Chromium does not run them. A `ConsoleMessage` carried nothing that told such a message from one the landed page logged, and log entries came through a stream of their own, unordered against the navigation events.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", which added console capture on its own stream.

## Fix

`ConsoleMessage` gains `leaving`, set when the page's newest top-level navigation had started and not committed as the message arrived. Log entries are subscribed with the navigation events, so each is read in order against them. The new field breaks struct literals, so the release is 0.7.0.

## Verified

`cargo clippy --workspace --all-targets --all-features -- -D warnings` passed. The new `/leaving` fixture, a page that logs an error for a fetch its own navigation cancels, ran in `firefox_marks_what_a_leaving_page_logs` and `chromium_marks_what_a_leaving_page_logs`: Firefox marked the leaving page's message and not the landed page's in 7 of 7 runs, and Chromium passed.
