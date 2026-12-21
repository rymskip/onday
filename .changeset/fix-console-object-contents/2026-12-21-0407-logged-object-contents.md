# feat(events): say what the objects a page logs hold

- **Date:** 2026-12-21 04:07
- **Commit:** e731266
- **Area:** Events (console over BiDi)

## Problem

`console.error('save failed', { field: 'name' })` reached `ConsoleMessage::text` as `save failed Object(1)`. What the object held was lost.

## Cause

`log.entryAdded` carries a `text` the driver composed, which gives a collection as its size, and an `args` list with the values themselves. onday read only `text`.

## Introduced

e8050d3 (2026-09-12), the first version of the event history.

## Fix

`LogEntryEvent` decodes `args`, and the message's text is followed by each array, set, object and map among them as JSON, in the page's own key order. A value JSON cannot write, or one the driver cut off at its depth limit, shows as `…`. A collection used as a `Map` key also shows as `…`. The contents stop being written once they have added 8192 bytes to a message.

## Verified

`chromium_over_bidi`, `firefox_over_bidi` and `webkit_over_bidi` require a logged object's contents at the end of the message. Unit tests cover the other value kinds and the cut.
