# fix(page): take a goto URL that names its scheme as absolute

- **Date:** 2026-12-09 11:47
- **Commit:** 1101a09
- **Area:** Page, Context

## Problem

`page.goto("about:blank", ..)` on a context with a base URL navigated to a path under the base URL instead of the blank page.

## Cause

`goto` treated any URL without `://` as relative and joined it onto the base URL, so `about:` and `data:` URLs, which name a scheme without an authority, were joined too.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", which wrote the `://` check.

## Fix

`ContextOptions::resolve` takes a URL that opens with a scheme, as RFC 3986 spells one, as absolute, as Playwright resolves it, and joins the rest onto the base URL.

## Verified

`cargo test --workspace --all-features` passed, its new unit test `a_url_naming_its_scheme_ignores_the_base` included: `about:blank` and a `data:` URL stay as given and a path still joins the base URL.
