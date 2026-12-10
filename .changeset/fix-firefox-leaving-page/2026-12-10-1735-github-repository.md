# build(crates): name the GitHub repository in the crates' metadata

- **Date:** 2026-12-10 17:35
- **Commit:** ff2ecc2
- **Area:** Crate metadata

## Problem

The crates' `repository` named the GitLab project, so crates.io linked there although the repository's origin is GitHub.

## Cause

The workspace `repository` was set while the project's origin was GitLab.

## Introduced

none

## Fix

The workspace `repository` names `https://github.com/rymskip/onday`, which both crates inherit.

## Verified

`cargo metadata --no-deps --locked` reports the GitHub URL for `onday` and `onday_mcp`.
