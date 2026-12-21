# fix(input): end actions soon after their timeout when a browser hangs

- **Date:** 2026-12-21 13:05
- **Commit:** f2500a2
- **Area:** Input, Safari

## Problem

A click, fill or read on a browser that had stopped answering could hang for two minutes or more in Safari.

## Cause

BiDi commands have a 30 second budget. Classic commands, which Safari is driven by, had only the driver's own limit of two minutes, and an action sends several.

## Fix

- Classic commands other than page loads have the 30 second budget too.
- An action still looking for its element ends within 5 seconds of its timeout, as waits do.
- Input the browser left unanswered is not followed by more questions.
- Text is typed 500 characters to a command, since Safari takes about 10 ms for each.

## Verified

`*_gives_up_on_a_frozen_page` clicks, fills and reads on a page that has frozen, on Chrome, Firefox, WebKit and Safari. `safari_types_a_long_text` types 3600 characters.
