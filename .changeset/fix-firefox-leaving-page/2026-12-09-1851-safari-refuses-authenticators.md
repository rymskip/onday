# fix(webauthn): refuse a virtual authenticator on Safari, which answers no ceremony with one

- **Date:** 2026-12-09 18:51
- **Commit:** 6383bca
- **Area:** WebAuthn

## Problem

On Safari, `Page::add_virtual_authenticator` succeeded, and the page's `navigator.credentials.create()` then waited out its whole timeout and failed with `NotAllowedError: Operation timed out.` A passkey test hung there instead of failing at the step that cannot work.

## Cause

safaridriver accepts Add Virtual Authenticator and returns an id, but the authenticator is never handed a ceremony. Safari 27.2 ships the automation commands and the virtual authenticator manager, and the ceremony still timed out over the `internal` and `usb` transports, over http and https, from a click and from a script, and with the `webauthn:virtualAuthenticators` capability requested. The wpt.fyi runs of Safari show the same timeout for an `internal` authenticator on every stable release since 26.0. The coverage table said Safari had virtual authenticators.

## Introduced

389d281 (2026-12-09), "feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in", which added the Safari engine with virtual authenticators in its coverage.

## Fix

Safari's coverage has no virtual authenticators, so attaching one is refused with the same error minidriver gets, now worded as what it is: the engine cannot answer a ceremony through one. The README's coverage table says Chrome only for Classic.

## Verified

`safari_refuses_a_virtual_authenticator` passes: attaching an authenticator on Safari is refused with that error. Before the change, the passkey ceremony scenario run on Safari 27.2 failed with the timeout over `internal` and `usb`, over http and over https with insecure certificates accepted, from a click and from a script, and with the capability requested. `cargo fmt --all`, `cargo clippy -p onday --all-targets --all-features -- -D warnings` and the Safari scenarios `safari_over_classic` and `safari_navigates_without_waiting_for_load` passed.
