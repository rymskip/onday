# fix(engine): find the newest unpacked WebKit build when no minidriver is given

- **Date:** 2026-12-09 21:26
- **Commit:** 16dcfb3
- **Area:** Engines, MCP

## Problem

On macOS, `browser_launch` with `engine: webkit` in `onday_mcp` failed with "webkit on macOS runs minidriver from a WebKit build: download one … and pass the path of its Release/minidriver", although a build was unpacked in onday's drivers directory. Passing that minidriver as `executable_path` failed the same way, since that parameter names the browser, which minidriver starts itself.

## Cause

A WebKit launch on macOS ran minidriver only from `DriverSource::Binary`; the managed source refused outright. `onday_mcp` passes a driver only from `--webkit-driver` or `ONDAY_WEBKIT_DRIVER` at startup, so a server started without either could never launch WebKit. A program that finds the build itself, rather than onday, had to copy the lookup.

## Introduced

389d281 (2026-12-09), "feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in", added minidriver with the managed source refusing on macOS.

## Fix

`cached_minidriver` returns the minidriver of the newest `webkit-<build>/Release` in the drivers directory, and the managed source uses it, failing with a message that names the directory when there is none. A directory that cannot be read is an error, not an absent build. The README, the MCP's `--webkit-driver` help and the browser tests' notes say where onday looks.

## Verified

`cargo test -p onday --lib install` passed both new tests: the newest unpacked build with a minidriver is chosen over an older one, one without a minidriver and names that are no build, and a missing directory is no build. `cargo test -p onday --test browser webkit_over_bidi -- --ignored` with `ONDAY_WEBKIT_DRIVER` unset passed, minidriver found in the drivers directory. `cargo clippy --workspace --all-targets -- -D warnings` finished clean.
