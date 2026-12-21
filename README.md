# onday

Browser automation for Rust over WebDriver BiDi, with a WebDriver Classic fallback,
plus an MCP server built on it.

- **`onday`**: a library with a Playwright-style API. `Browser`, `BrowserContext`,
  `Page`, `Locator` and `expect` drive Chrome, Firefox, WebKit and Safari through
  their own WebDriver servers.
- **`onday_mcp`**: an MCP server for coding agents. You can switch the engine at runtime,
  and each server process is one isolated session, so any number of them can share a
  working directory.

## Protocols

Every session asks for BiDi (`webSocketUrl: true`). If the driver doesn't offer it
(Safari, and a WebKitGTK built without it), the session uses WebDriver Classic. The API
is the same either way; `page.protocol()` tells you which one you got.

WebKit's BiDi covers less than Chrome's and Firefox's, so `browser.coverage()` says what
the session can do. A feature the session lacks is an error when asked for, never
silently skipped.

| | BiDi (Chrome, Firefox) | BiDi (WebKit) | Classic (Chrome, Safari) |
|---|---|---|---|
| Contexts | user contexts in one browser | one browser each | one browser each; Safari has one in all |
| Console | live events | live events | in-page capture from onday's first call into a document, read on demand |
| Network | live events | in-page capture from document start, read on demand | in-page capture from onday's first call into a document, read on demand |
| Init scripts | preload scripts at document start | preload scripts at document start | replayed before each command |
| Runtime | in its own sandbox | in the page's globals | in the page's globals |
| Request interception | `page.route` | not available | not available |
| Downloads directory | `ContextOptions::downloads_dir` | not available | not available |
| Screenshots | viewport, full page, element | viewport, full page, element | viewport, element |
| WebAuthn authenticators | yes | no | Chrome only |

## Engines

- `Engine::Chromium` and `Engine::Firefox` run a local Chrome or Firefox through a
  chromedriver or geckodriver onday downloads to match it.
- `Engine::Webkit` runs on macOS through `minidriver`, the WebDriver server in WebKit's
  own tree. It starts a fresh MiniBrowser per session, with storage kept in memory, so any
  number of them run side by side. Download a build from
  <https://webkit.org/build-archives/> and unpack it in onday's drivers directory as
  `webkit-<build>`, where onday finds the newest, or pass its `Release/minidriver` as
  `DriverSource::Binary`; its BiDi needs macOS 26. Elsewhere it runs WebKitGTK's
  `WebKitWebDriver` and `MiniBrowser`. Its preload scripts run in the page's globals, so in
  a frame sandboxed without `allow-scripts` WebKit refuses them and logs "Blocked script
  execution in ..." as the page's console error, in the words it uses for the page's own
  scripts.
- `Engine::Safari` drives the installed Safari through `/usr/bin/safaridriver`, over
  Classic, after "Allow remote automation" is turned on in Safari's Develop settings.
  Safari allows one automation session per machine, so a second browser or context is
  refused. Closing the browser quits the Safari safaridriver launched for automation,
  which ending the session alone leaves running and paired; a Safari of your own is left
  open. It takes no headless mode, executable, arguments or profile. Its input can
  go astray while another app takes the foreground.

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
- `profile-<engine>/`, for Chromium and Firefox; WebKit and Safari keep none.
- `logs/{console,network,driver,mcp}.log`
- `screenshots/`, `downloads/`, `snapshots/`

Whatever is moved or deleted from the directory while the server runs, all of it
included, the next browser tool creates again, and the console, network and MCP logs
carry on there. `driver.log` and the profile come back when the browser is next launched.

The browser window is visible by default; `--headless` (or `ONDAY_HEADLESS`) hides it.

`--session` (or `ONDAY_SESSION`) names the session; otherwise the name is generated. A
session another live process holds is reported by the first browser tool. Until the
directory exists, the server logs to stderr.

`browser_wait_for` answers as soon as the outcome is clear. When the page has settled
without the text or selector it waits for, with nothing in flight and nothing changing
for 1.5 seconds, it answers without an error that the target is not there and names the
closest matches. When a fetch or XHR answers 4xx or 5xx, a script throws, or the page
moves to another origin, it fails and says which. Content a server pushes to a quiet
page, as over a WebSocket, needs `until_settled: false`, which waits until the timeout.
Safari hides the requests a page makes while loading, so there a page counts as settled
only 10 seconds after its navigation began, and the failure of such a request goes unseen.
In Rust these are `Locator::wait_for_settled` and `Locator::wait_for`.

The tools follow playwright-mcp's names, plus:

- `browser_launch` switches engine at runtime. With `profile_from`, it replaces this
  session's profile for that engine with a copy of another session's: installed
  extensions with their own storage, cookies, saved logins and site storage carry
  over, and the other session keeps its original. That session must not be open in
  another process.
- `browser_route` and `browser_unroute` intercept requests.
- `browser_mouse_wheel` scrolls by `delta_x` and `delta_y`. With a `ref` or `selector`
  the pointer goes over that element first, so the scroller under it moves.
- `browser_tap` taps an element with one finger, in Chromium and Firefox. WebKit and
  Safari take no touch input from their drivers, and the tool says so.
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
cargo deny check advisories      # vulnerable, unsound or yanked dependencies
ONDAY_CHROMIUM_EXECUTABLE=/path/to/chrome ONDAY_FIREFOX_EXECUTABLE=/path/to/firefox \
ONDAY_WEBKIT_DRIVER=/path/to/Release/minidriver \
  cargo test -p onday --test browser -- --ignored   # real browsers, BiDi and Classic
cargo test -p onday_mcp --test tools -- --ignored    # the MCP server's tools, same variables
```

The `webkit_` tests need a WebKit build in the drivers directory, `ONDAY_WEBKIT_DRIVER` or WebKitGTK, and `safari_over_classic`
needs Safari's remote automation turned on; skip them with `--skip webkit_ --skip safari_`.
Run `safari_over_classic` on its own, as the other tests' windows take the foreground.
