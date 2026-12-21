# fix(input): bring a Safari tab forward before clicks and keys

- **Date:** 2026-12-21 06:22
- **Commit:** 073b914
- **Area:** Input (Classic, Safari)

## Problem

With a tab from a popup or an extension in front of the page, clicks and keys in Safari did nothing, and onday reported success.

## Cause

Safari drops input to a tab behind another without an error. onday switched windows only when commands were going to a different one, so a page it had never left stayed behind.

## Introduced

e8050d3 (2026-09-12).

## Fix

Before a pointer action or a key press on Classic, a page whose document is hidden is brought to the front. `Page::bring_to_front` always tells the driver to switch, which is what shows the tab.

## Verified

`safari_reaches_a_page_behind_its_popup` opens a popup over the page, then clicks and types in the page behind it.
