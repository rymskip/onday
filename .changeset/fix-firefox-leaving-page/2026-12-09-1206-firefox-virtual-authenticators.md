# fix(engine): let Firefox's virtual authenticators answer passkey ceremonies

- **Date:** 2026-12-09 12:06
- **Commit:** 2b7ce92
- **Area:** Engine

## Problem

In Firefox, a passkey ceremony on a page with a virtual authenticator never reached it. On macOS `navigator.credentials.create()` rejected with a ConstraintError, whatever the authenticator's transport, resident-key or verification options, and an application's passkey e2e waited out its timeout.

## Cause

A virtual authenticator added over WebDriver lives in Firefox's soft token, which `security.webauth.webauthn_enable_softtoken` turns on and which is off by default. On macOS Firefox sends a ceremony to the system's passkeys while `security.webauthn.enable_macos_passkeys` is on, and maps the system's refusal to a ConstraintError. With that off, the ceremony went to USB tokens, `security.webauth.webauthn_enable_usbtoken`, and waited for a key that never answers.

## Introduced

e8050d3 (2026-09-12), "feat(onday): WebDriver BiDi browser automation and an MCP server", which added `add_virtual_authenticator` and launched Firefox without these prefs.

## Fix

Firefox launches with macOS passkeys and USB tokens off and the soft token on.

## Verified

The new `/passkey` fixture, served from `localhost` since WebAuthn refuses an IP address as the relying party, enrolls a resident, verified credential. `firefox_answers_a_passkey_ceremony` failed with ConstraintError before the fix and waited without an answer with only macOS passkeys off; with all three prefs it and `chromium_answers_a_passkey_ceremony` passed. `cargo fmt --all` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` passed.
