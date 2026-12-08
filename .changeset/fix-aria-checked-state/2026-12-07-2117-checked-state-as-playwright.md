# fix(locator): read checked state as Playwright does

- **Date:** 2026-12-07 21:17
- **Commit:** 892f818
- **Area:** Locator, expect

## Problem

A checkbox made of a `<button role="checkbox" aria-checked="…">`, as headless component libraries render one, always read as unchecked. `is_checked` returned `false` after a click had checked it, `to_be_checked` timed out, and `check()` clicked it and then failed because the state it read back never changed.

## Cause

The element info behind those calls took `checked` from the element's native `checked` property, which only an `<input>` has. The accessibility snapshot already read `aria-checked` for every checkable role, through `checkedState`, but the locator never used it. An element that was no checkbox at all read as unchecked rather than failing, so `is_checked` answered `false` and a negated `to_be_checked` passed on the wrong element.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", which wrote the element info with the native property.

## Fix

The element info reads checked state the way Playwright's `getChecked` and `elementState` do. A native checkbox or radio reads its own `checked`, ignoring `aria-checked`; any other element reads `aria-checked` on a role that can be checked (checkbox, radio, switch, option, treeitem, menuitemcheckbox, menuitemradio); a mixed state counts as unchecked; a label stands for the control it names. The accessibility snapshot reads the same function, with mixed kept. An element that is no checkbox or radio now fails `is_checked`, `check`, `uncheck` and `to_be_checked`, negated or not, with Playwright's `Not a checkbox or radio button`, where before `is_checked` answered `false` and a negated assertion passed. `uncheck` refuses a radio button, and `check` and `uncheck` read the state once after their click and fail if it did not change, each with Playwright's message: a checkbox that changes only after a round trip is clicked and asserted with `to_be_checked`, which retries.

## Verified

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace --all-features` and `cargo test -p onday --test browser -- --ignored`, Chromium and Firefox over BiDi and Classic. The fixture's `#consent` button checkbox is read unchecked, checked by `check()`, read checked by `is_checked` and `to_be_checked`, and unchecked by `uncheck()`; a native checkbox with a contradicting `aria-checked` reads its own state; checking a label checks its input; an `option` with `aria-checked` reads checked; unchecking a radio is refused; and `is_checked`, `check` and a negated `to_be_checked` on a plain `<div>` each fail. An application's e2e suite, built against this checkout, drove its own button checkbox through `is_checked` and `check`, which flips at once and rolls back on a failed save, and its warm-up through `warm_route`: passed.
