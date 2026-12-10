# fix/firefox-leaving-page changes

In commit order.

| Date | Commit | Change | Introduced |
| --- | --- | --- | --- |
| 2026-12-09 11:38 | d6d54b8 | [feat(events)!: mark what a page logs while it is being left](2026-12-09-1138-leaving-page-messages.md) | e8050d3 (2026-09-12) |
| 2026-12-09 11:47 | 1101a09 | [fix(page): take a goto URL that names its scheme as absolute](2026-12-09-1147-goto-absolute-schemes.md) | e8050d3 (2026-09-12) |
| 2026-12-09 12:06 | 2b7ce92 | [fix(engine): let Firefox's virtual authenticators answer passkey ceremonies](2026-12-09-1206-firefox-virtual-authenticators.md) | e8050d3 (2026-09-12) |
| 2026-12-09 12:06 | 1fa1e34 | [build(deps): move serde off the yanked 1.0.229](2026-12-09-1206-serde-off-yanked.md) | none |
| 2026-12-09 14:36 | 9650854 | [fix(input)!: land pointer input in a Firefox frame where a person's would, over BiDi only](2026-12-09-1436-firefox-frame-input.md) | 1f060d1 (2026-09-17) |
| 2026-12-09 16:16 | 389d281 | [feat(engine)!: drive WebKit through minidriver over its BiDi, with Safari opt-in](2026-12-09-1616-webkit-minidriver.md) | none |
| 2026-12-09 17:54 | 5648e8f | [fix(page): wait out a Classic navigation's departure under the none page-load strategy](2026-12-09-1754-classic-none-departure.md) | 389d281 (2026-12-09) |
| 2026-12-09 18:51 | 6383bca | [fix(webauthn): refuse a virtual authenticator on Safari, which answers no ceremony with one](2026-12-09-1851-safari-refuses-authenticators.md) | 389d281 (2026-12-09) |
| 2026-12-09 19:07 | fd51281 | [fix(capture): mark the requests and messages a leaving document captured](2026-12-09-1907-captured-leaving-requests.md) | d6d54b8 (2026-12-09) |
| 2026-12-09 21:26 | 16dcfb3 | [fix(engine): find the newest unpacked WebKit build when no minidriver is given](2026-12-09-2126-cached-minidriver.md) | 389d281 (2026-12-09) |
| 2026-12-10 07:17 | 235a309 | [fix(locator): click a field again when the page takes its focus back](2026-12-10-0717-stolen-focus.md) | 4f4099b (2026-10-21) |
| 2026-12-10 07:18 | 8b1f09d | [test(browser): show WebKit refusing preload scripts in a frame sandboxed without scripts](2026-12-10-0718-sealed-frame.md) | 389d281 (2026-12-09) |
| 2026-12-10 07:18 | 39d5f06 | [fix(page): grow a Firefox window that shows less than its viewport](2026-12-10-0718-window-fit.md) | 9650854 (2026-12-09) |
| 2026-12-10 07:43 | d385bb4 | [fix(locator): leave the page's clipped boxes alone when scrolling inside a frame](2026-12-10-0743-frame-clip.md) | 0101a06 (2026-11-19) |
| 2026-12-10 08:17 | 03615a2 | [fix(capture): record the response headers of the requests a page captures itself](2026-12-10-0817-captured-headers.md) | e8050d3 (2026-09-12) |
| 2026-12-10 08:24 | 2b2c1bd | [refactor(launch)!: drop the option that forced Chromium onto WebDriver Classic](2026-12-10-0824-no-forced-classic.md) | e8050d3 (2026-09-12) |
| 2026-12-10 13:53 | 14e4294 | [fix(events): deliver a page's console and network to live receivers on WebKit](2026-12-10-1353-live-receivers.md) | 389d281 (2026-12-09) |
| 2026-12-10 14:02 | c0e4d3e | [fix(input): bring a Firefox tab forward before pointer input it would miss](2026-12-10-1402-tab-in-front.md) | 9650854 (2026-12-09) |
| 2026-12-10 14:08 | c83b2fd | [fix(locator): stop the scroll guard at a cross-origin parent before WebKit logs it](2026-12-10-1408-cross-origin-walk.md) | d385bb4 (2026-12-10) |
| 2026-12-10 14:31 | 592aa9c | [fix(cookie): keep a cookie to one host on WebKit, where a set domain covers subdomains](2026-12-10-1431-host-cookies.md) | e8050d3 (2026-09-12) |
| 2026-12-10 17:12 | 4ec93b4 | [fix(capture): install the capture before a Classic call's own script runs](2026-12-10-1712-classic-capture-first.md) | 1f060d1 (2026-09-17) |
| 2026-12-10 17:24 | 8741bf7 | [fix(safari): quit the Safari safaridriver launched when the browser closes](2026-12-10-1724-safari-quits.md) | 389d281 (2026-12-09) |
| 2026-12-10 17:35 | ff2ecc2 | [build(crates): name the GitHub repository in the crates' metadata](2026-12-10-1735-github-repository.md) | none |
