# build(deps): move serde off the yanked 1.0.229

- **Date:** 2026-12-09 12:06
- **Commit:** 1fa1e34
- **Area:** Dependencies

## Problem

`Cargo.lock` held serde, serde_core and serde_derive 1.0.229, which were yanked on crates.io.

## Cause

They were yanked after the lockfile resolved them.

## Introduced

none

## Fix

`cargo update -p serde -p serde_core -p serde_derive` moves all three to 1.0.230.

## Verified

`cargo update` resolved all three to 1.0.230, and `cargo test --workspace --all-features` passed against them.
