# onday

Browser automation for Rust over WebDriver BiDi, with a WebDriver Classic fallback,
plus an MCP server built on it.

- **`onday`**: a library with a Playwright-style API. `Browser`, `BrowserContext`,
  `Page`, `Locator` and `expect` drive stock Chrome, Firefox and Safari/WebKitGTK through
  their own WebDriver servers.
- **`onday_mcp`**: an MCP server for coding agents. You can switch the engine at runtime,
  and each server process is one isolated session, so any number of them can share a
  working directory.

## Protocols

Every session asks for BiDi (`webSocketUrl: true`). If the driver doesn't offer it
(Safari and WebKitGTK today), the session uses WebDriver Classic. The API is the same
either way; `page.protocol()` tells you which one you got. Chromium can be forced onto
Classic with `ProtocolPreference::Classic`; Firefox is driven over BiDi only, and refuses it.

| | BiDi (Chrome, Firefox) | Classic fallback |
|---|---|---|
| Contexts | isolated user contexts in one browser | one WebDriver session each |
| Console, network | live event streams | in-page capture, read on demand |
| Init scripts | preload scripts at document start | replayed before each command |
| Request interception | `page.route` | not available |
| Screenshots | viewport, full page, element | viewport, element |

## Library

```rust
use onday::prelude::*;

let browser = Browser::launch(LaunchOptions::new(Engine::Firefox)).await?;
let page = browser.default_context(ContextOptions::default()).await?.page().await?;
page.goto("https://example.com", WaitUntil::Load).await?;
page.get_by_role("link", Some("More information")).click().await?;
expect_page(&page).to_have_url("**/iana.org/**").await?;
browser.close().await?;
```

Every action waits until its element is actionable before acting:

1. The element is resolved fresh.
2. It is scrolled into view, moving only what a person could scroll: a box that clips
   with `overflow: hidden` or `clip`, and a page an open modal has locked, keep their
   offsets, so a target only such a scroll would reveal is reported out of reach.
3. The action waits for the element to be sized, visible, opaque and enabled, and to
   hold still across two probes.
4. It checks that nothing else would receive the pointer at the click point.
5. It sends real pointer and key input.

HTML5 drag-and-drop is the exception. Only Chromium's BiDi driver finishes a native drag
from WebDriver input, and none carries one across frames. When the native drag does not
end, `drag_to` fires `dragstart` through `dragend` in the pages itself, copying the
`DataTransfer` data into the target's frame.

Selectors are CSS by default. There are also `text=`, `role=button[name="Save"]`,
`testid=`, `label=`, `placeholder=`, `ref=` (from an aria snapshot) and `nth=`, and any
of them can be chained with `>>`.

Frames are part of the page, whatever their origin. An aria snapshot nests each frame's
tree under its `iframe` entry, with refs such as `f1e3` that lead back into that frame. A
chain enters a frame when a step follows one, as in `iframe[title="Editor"] >> testid=save`,
and the rest of the chain resolves inside the frame. Matching more than one frame is a
strict-mode violation. Without an entering step, a selector searches only the top
document.

`AppHooks` lets an application supply its own conventions: the test-id attribute, init
scripts, a readiness predicate for `WaitUntil::Ready`, hover-reveal containers, and which
fetches count as in-flight writes.

The API exposes no WebDriver client type: cookies (`Cookie`), the page-load strategy, WebAuthn
virtual authenticators (`Page::add_virtual_authenticator`), network idle
(`Page::wait_for_network_idle`) and route warming (`onday::warm`) are all onday's own.
`onday::install_driver` resolves the driver matching a local browser, downloading it into
`$ONDAY_DRIVERS_DIR` (default `<user cache>/onday/drivers`) when it is missing, and
`onday::cached_drivers` lists the ones already there.

## MCP server

```sh
cargo install --path crates/onday_mcp
onday_mcp --help
```

Each process owns `.onday/<session>/`, created by its first browser tool, so starting
the server leaves nothing behind in the working directory:

- `session.json`
- `lock`: an OS file lock, released when the process dies.
- `profile-<engine>/`
- `logs/{console,network,driver,mcp}.log`
- `screenshots/`, `downloads/`, `snapshots/`

The browser window is visible by default; `--headless` (or `ONDAY_HEADLESS`) hides it.

`--session` (or `ONDAY_SESSION`) names the session; otherwise the name is generated. A
session another live process holds is reported by the first browser tool. Until the
directory exists, the server logs to stderr.

The tools follow playwright-mcp's names, plus:

- `browser_launch` switches engine at runtime. With `profile_from`, it replaces this
  session's profile for that engine with a copy of another session's: installed
  extensions with their own storage, cookies, saved logins and site storage carry
  over, and the other session keeps its original. That session must not be open in
  another process.
- `browser_route` and `browser_unroute` intercept requests.
- `browser_status` reports the session and the browser's health, without waiting on
  the browser.

A browser closed or crashed outside onday fails the next tool call quickly instead of
hanging it. onday then releases that browser and stops its driver; the session, its
directory and its profile stay. The following browser tool launches a new browser with
the settings `browser_launch` last chose.

Tools that target an element accept a snapshot `ref` or a `selector`.

## Tests

```sh
cargo test                       # unit tests
ONDAY_CHROMIUM_EXECUTABLE=/path/to/chrome ONDAY_FIREFOX_EXECUTABLE=/path/to/firefox \
  cargo test -p onday --test browser -- --ignored   # real browsers, BiDi and Classic
```
