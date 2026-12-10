# refactor(launch)!: drop the option that forced Chromium onto WebDriver Classic

- **Date:** 2026-12-10 08:24
- **Commit:** 2b2c1bd
- **Area:** Launch, MCP server

## Problem

`ProtocolPreference::Classic`, the MCP's `classic` launch setting and `ONDAY_CLASSIC` existed only to force Chromium onto WebDriver Classic, and nothing needs that. Safari falls back to Classic by itself, since safaridriver offers no BiDi, and Firefox and WebKit refused the option. Four browser tests ran Chromium over Classic on top of the BiDi run, so every change had to hold on a pairing no caller uses.

## Cause

The option was written into the first release, so the Classic fallback could be exercised on Chromium.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", added `ProtocolPreference`, `LaunchOptions::protocol` and the MCP's `classic` setting.

## Fix

`ProtocolPreference`, `LaunchOptions::protocol`, the MCP's `classic` parameter and `--classic`/`ONDAY_CLASSIC` are gone. Every session asks for BiDi and speaks Classic only where the driver offers no BiDi, which `page.protocol()` still reports. The four `chromium_*_over_classic` tests and the unit test of the refusals are removed. Breaking: callers of `LaunchOptions::protocol` and MCP clients passing `classic` must drop it.

## Verified

`cargo clippy --workspace --all-targets -- -D warnings` finished clean. `cargo test --workspace` passed (33, 13 and 1 tests across the crates). `cargo test -p onday --test browser -- --ignored chromium_over_bidi firefox_over_bidi webkit_over_bidi safari_over_classic --test-threads=1` passed on all four, Safari negotiating Classic and the others BiDi.
