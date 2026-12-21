//! End-to-end scenario against a local fixture server, per engine and protocol.
//!
//! Needs real browsers, so the tests are ignored by default:
//! `cargo test -p onday --test browser -- --ignored`. Browser binaries come from
//! `ONDAY_CHROMIUM_EXECUTABLE` / `ONDAY_FIREFOX_EXECUTABLE` when the driver cannot
//! discover them. WebKit on macOS needs a WebKit build archive's minidriver, from
//! `ONDAY_WEBKIT_DRIVER` or the newest build unpacked in the drivers directory.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use onday::prelude::*;
use onday::{
    AppHooks, BrowserGone, Cookie, DialogPolicy, DriverSource, Fulfill, Health, PageLoadStrategy,
    Protocol, RouteAction, SameSite, ScreenshotOptions, StrictModeViolation,
    VirtualAuthenticatorOptions,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const INDEX: &str = include_str!("fixture/index.html");
const SECOND: &str = include_str!("fixture/second.html");
const FRAME: &str = include_str!("fixture/frame.html");
const SHOT: &str = include_str!("fixture/shot.html");
const TALL: &str = include_str!("fixture/tall.html");
const FAR: &str = include_str!("fixture/far.html");
const DEEP: &str = include_str!("fixture/deep.html");
const DEEP_FRAME: &str = include_str!("fixture/deep-frame.html");
const COVER: &str = include_str!("fixture/cover.html");
const DIALOG: &str = include_str!("fixture/dialog.html");
const RESTART: &str = include_str!("fixture/restart.html");
const REVEAL: &str = include_str!("fixture/reveal.html");
const LOCKED: &str = include_str!("fixture/locked.html");
const LOCKED_SHELL: &str = include_str!("fixture/locked-shell.html");
const LOCKED_SHELL_FRAME: &str = include_str!("fixture/locked-shell-frame.html");
const RESTART_FRAME: &str = include_str!("fixture/restart-frame.html");
const TOUCH: &str = include_str!("fixture/touch.html");
const CARDS: &str = include_str!("fixture/cards.html");
const CARD_FRAME: &str = include_str!("fixture/card-frame.html");
const FREEZE: &str = include_str!("fixture/freeze.html");

/// The fixture served from `127.0.0.1`, embedding a frame served from `localhost`: a
/// different site, so the browser treats that frame as cross-origin.
async fn serve() -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the fixture server")?;
    let remote = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the cross-origin fixture server")?;
    let remote_origin = format!(
        "http://localhost:{}",
        remote.local_addr().context("cross-origin address")?.port()
    );
    let address = listener.local_addr().context("fixture address")?;
    let index = Arc::new(INDEX.replace("__CROSS_ORIGIN__", &remote_origin));
    let remote_origin = Arc::new(remote_origin);
    tokio::spawn(accept(listener, index.clone(), remote_origin.clone()));
    tokio::spawn(accept(remote, index, remote_origin));
    Ok(format!("http://{address}"))
}

async fn accept(listener: tokio::net::TcpListener, index: Arc<String>, remote_origin: Arc<String>) {
    loop {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let index = index.clone();
        let remote_origin = remote_origin.clone();
        tokio::spawn(async move {
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend(buffer.iter().take(read)),
                }
            }
            let head = String::from_utf8_lossy(&request);
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let location = match path.as_str() {
                "/redirect" => Some("/second".to_string()),
                "/redirect-remote" => Some(format!("{remote_origin}/second")),
                _ => None,
            };
            if let Some(location) = location {
                let response = format!(
                    "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                if let Err(error) = stream.write_all(response.as_bytes()).await {
                    eprintln!("fixture write failed: {error}");
                }
                return;
            }
            // The restarting frame carries how many restarts are left in its query.
            let page = path.split('?').next().unwrap_or("/");
            if page == "/api/slow" || page == "/slow-page" {
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            let (status, kind, body) = match page {
                "/" => ("200 OK", "text/html; charset=utf-8", index.to_string()),
                "/restart" => ("200 OK", "text/html; charset=utf-8", RESTART.to_string()),
                "/freeze" => ("200 OK", "text/html; charset=utf-8", FREEZE.to_string()),
                "/reveal" => ("200 OK", "text/html; charset=utf-8", REVEAL.to_string()),
                "/locked" => ("200 OK", "text/html; charset=utf-8", LOCKED.to_string()),
                "/locked-shell" => ("200 OK", "text/html; charset=utf-8", LOCKED_SHELL.to_string()),
                "/locked-shell-frame" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    LOCKED_SHELL_FRAME.to_string(),
                ),
                "/bottom" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<!doctype html><title>Bottom</title><body style=\"margin: 0\">\
                     <button id=\"bottom\" style=\"position: fixed; left: 20px; bottom: 2px; \
                     height: 24px\" onclick=\"this.textContent = 'pressed'\">Bottom</button>\
                     <script>window.__appReady = true;</script>"
                        .to_string(),
                ),
                // Its fields load from a site no other fixture uses, so their frames
                // start a process of their own, as a payment form's do.
                "/cards" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    CARDS.replace(
                        "__CARD_ORIGIN__",
                        &remote_origin.replace("://localhost", "://cards.localhost"),
                    ),
                ),
                "/card-frame" => ("200 OK", "text/html; charset=utf-8", CARD_FRAME.to_string()),
                "/restart-frame" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    RESTART_FRAME.to_string(),
                ),
                "/second" | "/slow-page" => ("200 OK", "text/html; charset=utf-8", SECOND.to_string()),
                "/touch" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    TOUCH.replace("__TOUCH_ORIGIN__", &remote_origin),
                ),
                "/frame" => ("200 OK", "text/html; charset=utf-8", FRAME.to_string()),
                "/shot" => ("200 OK", "text/html; charset=utf-8", SHOT.to_string()),
                "/tall" => ("200 OK", "text/html; charset=utf-8", TALL.to_string()),
                "/far" => ("200 OK", "text/html; charset=utf-8", FAR.to_string()),
                "/deep" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    DEEP.replace("__DEEP_ORIGIN__", &remote_origin),
                ),
                "/deep-same" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    DEEP.replace("__DEEP_ORIGIN__", ""),
                ),
                "/deep-frame" => ("200 OK", "text/html; charset=utf-8", DEEP_FRAME.to_string()),
                "/cover" => ("200 OK", "text/html; charset=utf-8", COVER.to_string()),
                "/dialog" => ("200 OK", "text/html; charset=utf-8", DIALOG.to_string()),
                "/passkey" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<!doctype html><title>Passkey</title>\
                     <button id=\"enroll\">Enroll</button><p id=\"outcome\">idle</p><script>\
                     document.getElementById('enroll').addEventListener('click', async () => {\
                       const outcome = document.getElementById('outcome');\
                       try {\
                         const credential = await navigator.credentials.create({ publicKey: {\
                           challenge: new Uint8Array(32), rp: { name: 'fixture' },\
                           user: { id: new Uint8Array(16), name: 'person', displayName: 'Person' },\
                           pubKeyCredParams: [{ type: 'public-key', alg: -7 }],\
                           authenticatorSelection: { residentKey: 'required', userVerification: 'required' },\
                           timeout: 10000 } });\
                         outcome.textContent = credential === null ? 'none' : 'enrolled';\
                       } catch (error) { outcome.textContent = 'refused: ' + error.name; }\
                     });\
                     window.__appReady = true;</script>"
                        .to_string(),
                ),
                "/leaving" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<!doctype html><title>Leaving</title><script>\
                     fetch('/api/slow').catch((error) => console.error('left before the answer', String(error)));\
                     window.__appReady = true;</script>"
                        .to_string(),
                ),
                // A frame that may run no script, as an email preview is.
                "/sealed" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<!doctype html><title>Sealed</title>\
                     <iframe id=\"sealed\" sandbox srcdoc=\"<p>sealed</p>\"></iframe><script>\
                     document.getElementById('sealed').addEventListener('load', () => { window.sealedLoaded = true; });\
                     </script>"
                        .to_string(),
                ),
                "/script-redirect" => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<!doctype html><title>Leaving</title><script>location.replace('/second')</script>"
                        .to_string(),
                ),
                "/api/data" | "/api/slow" => (
                    "200 OK",
                    "application/json",
                    r#"{"value":"real"}"#.to_string(),
                ),
                _ => ("404 Not Found", "text/plain", "missing".to_string()),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nx-fixture: served\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            if let Err(error) = stream.write_all(response.as_bytes()).await {
                eprintln!("fixture write failed: {error}");
            }
        });
    }
}

struct FixtureHooks;

impl AppHooks for FixtureHooks {
    fn ready_script(&self) -> Option<Cow<'static, str>> {
        Some(Cow::Borrowed("return window.__appReady === true;"))
    }

    fn hover_reveal_ancestor(&self) -> Option<&str> {
        Some(".group")
    }
}

fn launch_options(engine: Engine) -> LaunchOptions {
    // MiniBrowser on macOS and Safari always open a window.
    let headless = match engine {
        Engine::Chromium | Engine::Firefox => true,
        Engine::Webkit => !cfg!(target_os = "macos"),
        Engine::Safari => false,
    };
    let mut options = LaunchOptions::new(engine)
        .headless(headless)
        .no_sandbox()
        .window_size(1280, 900);
    let (executable, driver) = match engine {
        Engine::Chromium => (Some("ONDAY_CHROMIUM_EXECUTABLE"), None),
        Engine::Firefox => (Some("ONDAY_FIREFOX_EXECUTABLE"), None),
        Engine::Webkit => (Some("ONDAY_WEBKIT_EXECUTABLE"), Some("ONDAY_WEBKIT_DRIVER")),
        Engine::Safari => (None, None),
    };
    if let Some(Ok(path)) = executable.map(std::env::var) {
        options = options.executable(path);
    }
    if let Some(Ok(path)) = driver.map(std::env::var) {
        options = options.driver(DriverSource::Binary(path.into()));
    }
    options
}

fn ref_of(snapshot: &str, needle: &str) -> Result<String> {
    let line = snapshot
        .lines()
        .find(|line| line.contains(needle))
        .with_context(|| format!("no snapshot line contains {needle}:\n{snapshot}"))?;
    let (_, after) = line.split_once("[ref=").context("line has no ref")?;
    let (reference, _) = after.split_once(']').context("unterminated ref")?;
    Ok(reference.to_string())
}

/// The ref of the first line containing `needle` below the line containing `anchor`.
fn ref_after(snapshot: &str, anchor: &str, needle: &str) -> Result<String> {
    let (_, below) = snapshot
        .split_once(anchor)
        .with_context(|| format!("no snapshot line contains {anchor}:\n{snapshot}"))?;
    ref_of(below, needle)
}

fn mock_data(request: &onday::InterceptedRequest) -> RouteAction {
    if request.method == "GET" {
        RouteAction::Fulfill(Fulfill::json(200, r#"{"value":"mocked"}"#))
    } else {
        RouteAction::Continue
    }
}

async fn status_is(page: &Page, expected: &str) -> Result<()> {
    expect(&page.locator("#status"))
        .to_have_text(expected)
        .await
}

fn install_tracing() {
    let installed = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    if let Err(error) = installed {
        eprintln!("tracing already installed: {error}");
    }
}

async fn scenario(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    // safaridriver opens no BiDi connection unless started with --bidi.
    let expected = match engine {
        Engine::Safari => Protocol::Classic,
        Engine::Chromium | Engine::Firefox | Engine::Webkit => Protocol::Bidi,
    };
    ensure!(
        browser.protocol() == expected,
        "negotiated {} instead of {expected}",
        browser.protocol()
    );
    let result = exercise(&browser, &base).await;
    let closed = browser.close().await;
    result?;
    closed
}

async fn exercise(browser: &Browser, base: &str) -> Result<()> {
    let bidi = browser.protocol() == Protocol::Bidi;
    let coverage = browser.coverage();
    let context = browser
        .default_context(ContextOptions {
            hooks: Some(Arc::new(FixtureHooks)),
            dialog_policy: DialogPolicy::Leave,
            ..ContextOptions::default()
        })
        .await?;
    context
        .add_init_script("window.__initRan = (window.__initRan || 0) + 1;")
        .await?;
    let page = context.page().await?;
    page.set_default_timeout(Duration::from_secs(10));
    redirects(&page, base).await?;
    sealed_frame(&page, base, browser.engine()).await?;
    warming(&page, base, coverage.navigation_events).await?;
    page.goto(base, WaitUntil::Load).await?;
    expect_page(&page).to_have_title("Onday fixture").await?;
    ensure!(
        page.evaluate::<u32>("window.__initRan").await? >= 1,
        "init script did not run"
    );

    // Evaluation takes expressions, async IIFEs and statement one-liners.
    let title: String = page.evaluate("document.title").await?;
    ensure!(title == "Onday fixture", "document.title gave {title:?}");
    let awaited: Option<String> = page
        .evaluate(
            "(async () => { await new Promise(r => setTimeout(r, 10)); return 'awaited'; })()",
        )
        .await?;
    ensure!(
        awaited.as_deref() == Some("awaited"),
        "async IIFE gave {awaited:?}"
    );
    let defined: String = page
        .evaluate("Object.defineProperty(window, '__ondayProbe', { value: 1 });\n")
        .await?;
    ensure!(
        defined == "[object Window]",
        "unserializable results fall back to String(): {defined:?}"
    );
    let probe: u32 = page.evaluate("window.__ondayProbe").await?;
    ensure!(probe == 1, "the statement did not run");
    let nothing: Option<String> = page.evaluate("null").await?;
    ensure!(nothing.is_none(), "null should decode as None");

    // Where the driver has sandboxes the runtime lives in its own, out of reach of
    // whatever the page does to its globals.
    if coverage.sandbox {
        page.evaluate::<Option<String>>(
            "(() => { setTimeout(() => { JSON.stringify = () => { throw new Error('page broke JSON'); }; \
             Array.isArray = () => false; document.title = 'sabotaged'; }, 0); return null; })()",
        )
        .await?;
        expect_page(&page).to_have_title("sabotaged").await?;
        page.get_by_test_id("increment").click().await?;
        expect(&page.get_by_test_id("count"))
            .to_have_text("1")
            .await?;
        page.goto(base, WaitUntil::Load).await?;
        expect_page(&page).to_have_title("Onday fixture").await?;
    }

    // Clicks, auto-waiting and strictness.
    page.get_by_test_id("increment").click().await?;
    page.get_by_role("button", Some("Increment"))
        .click()
        .await?;
    expect(&page.get_by_test_id("count"))
        .to_have_text("2")
        .await?;
    match page.get_by_test_id("dup").click().await {
        Err(error) if error.downcast_ref::<StrictModeViolation>().is_some() => {}
        other => bail!("expected a strict-mode violation, got {other:?}"),
    }
    page.get_by_test_id("dup").first().click().await?;
    page.locator("#late-btn").click().await?;
    status_is(&page, "late").await?;
    page.locator("#fade").click().await?;
    status_is(&page, "faded-click").await?;
    page.locator("#slider").click().await?;
    status_is(&page, "slid").await?;
    page.locator(".reveal").click().await?;
    status_is(&page, "revealed").await?;
    page.get_by_text("Bottom button").click().await?;
    status_is(&page, "bottom").await?;

    // Forms.
    page.get_by_label("Email").fill("ada@example.com").await?;
    expect(&page.locator("#email"))
        .to_have_value("ada@example.com")
        .await?;
    page.get_by_placeholder("you@example.com")
        .fill("grace@example.com")
        .await?;
    expect(&page.locator("#email"))
        .to_have_value("grace@example.com")
        .await?;
    page.locator("#agree").check().await?;
    expect(&page.locator("#agree")).to_be_checked().await?;
    let consent = page.get_by_role("checkbox", Some("Consent"));
    ensure!(!consent.is_checked().await?, "consent starts checked");
    consent.check().await?;
    expect(&consent).to_be_checked().await?;
    ensure!(
        consent.is_checked().await?,
        "consent reads unchecked after check()"
    );
    consent.uncheck().await?;
    expect(&consent).negated().to_be_checked().await?;
    // A native checkbox reads its own state over aria-checked, as in Playwright.
    ensure!(
        !page.locator("#contradicted").is_checked().await?,
        "a native checkbox read its aria-checked"
    );
    // A label stands for the control it names.
    page.locator("#newsletter-label").check().await?;
    expect(&page.locator("#newsletter")).to_be_checked().await?;
    expect(&page.locator("#size-small")).to_be_checked().await?;
    let refusal = page
        .locator("#plan-a")
        .uncheck()
        .await
        .err()
        .context("unchecking a radio button succeeded")?;
    ensure!(
        format!("{refusal:#}").contains("Cannot uncheck radio button"),
        "unchecking a radio failed with {refusal:#}"
    );
    let plain = page.locator("#plain");
    for (action, failure) in [
        ("is_checked", plain.is_checked().await.err()),
        ("check", plain.check().await.err()),
        (
            "not to_be_checked",
            expect(&plain).negated().to_be_checked().await.err(),
        ),
    ] {
        let failure = failure.with_context(|| format!("{action} on a plain element succeeded"))?;
        ensure!(
            format!("{failure:#}").contains("Not a checkbox or radio button"),
            "{action} on a plain element failed with {failure:#}"
        );
    }
    let chosen = page
        .get_by_label("Flavor")
        .select_option(&["Chocolate"])
        .await?;
    ensure!(chosen == vec!["choc".to_string()], "selected {chosen:?}");
    page.locator("#when").fill("2026-09-11").await?;
    expect(&page.locator("#when"))
        .to_have_value("2026-09-11")
        .await?;
    page.get_by_role("textbox", Some("Editor"))
        .fill("hello")
        .await?;
    expect(&page.locator("#editor"))
        .to_have_text("hello")
        .await?;
    page.locator("#email").press("ControlOrMeta+A").await?;
    page.keyboard().press("Backspace").await?;
    expect(&page.locator("#email")).to_have_value("").await?;
    // A wait takes its budget from the locator, or from the page when the
    // locator names none.
    page.locator("#email")
        .wait_for(onday::ElementState::Visible)
        .await?;
    let started = std::time::Instant::now();
    let absent = page
        .locator("#never-rendered")
        .with_timeout(Duration::from_millis(300))
        .first()
        .wait_for(onday::ElementState::Attached)
        .await
        .err()
        .context("waiting for an element that never renders should fail")?;
    ensure!(
        started.elapsed() < Duration::from_secs(3),
        "a 300 ms wait took {:?}: {absent:#}",
        started.elapsed()
    );
    // A stroke presses once, moves while held and releases once.
    let pad = page.locator("#pad").bounding_box().await?;
    let (across, down) = (pad.left.saturating_add(20), pad.top.saturating_add(20));
    page.mouse()
        .stroke(&[
            (across, down),
            (across.saturating_add(60), down.saturating_add(20)),
            (across.saturating_add(120), down.saturating_add(10)),
        ])
        .await?;
    let stroke: Vec<String> = page.evaluate("window.__stroke ?? []").await?;
    ensure!(
        stroke.first().map(String::as_str) == Some("down")
            && stroke.last().map(String::as_str) == Some("up")
            && stroke.iter().filter(|event| *event == "move").count() >= 2,
        "the pad saw {stroke:?} for a three-point stroke"
    );
    // A page reaches its sibling tabs through its own context.
    // Extensions open tabs of their own in Safari, so the page may not be alone.
    let before = page.context().pages().await?.len();
    let sibling = page.context().new_page().await?;
    let open = page.context().pages().await?;
    ensure!(
        open.len().checked_sub(before) == Some(1)
            && open.contains(&page)
            && open.contains(&sibling),
        "a tab opened from the page's context is not listed beside it"
    );
    // Each tab takes a virtual authenticator of its own.
    if coverage.virtual_authenticators {
        let on_sibling = sibling
            .add_virtual_authenticator(VirtualAuthenticatorOptions::default())
            .await?;
        let on_page = page
            .add_virtual_authenticator(VirtualAuthenticatorOptions::default())
            .await?;
        ensure!(
            on_sibling != on_page,
            "two tabs were handed the same authenticator {on_page:?}"
        );
        sibling.remove_virtual_authenticator(&on_sibling).await?;
        page.remove_virtual_authenticator(&on_page).await?;
    } else {
        ensure!(
            page.add_virtual_authenticator(VirtualAuthenticatorOptions::default())
                .await
                .is_err(),
            "a driver without virtual authenticators attached one"
        );
    }
    sibling.close().await?;
    // Every match gets a locator of its own.
    let duplicates = page.get_by_test_id("dup").all().await?;
    ensure!(
        duplicates.len() == 2,
        "two buttons share the testid, {} locators came back",
        duplicates.len()
    );
    for duplicate in &duplicates {
        expect(duplicate).to_have_text("Duplicate").await?;
    }
    // The wheel moves the scroller under the pointer and leaves the page be.
    page.locator("#scroller").scroll_into_view().await?;
    let scroller = page.locator("#scroller").bounding_box().await?;
    let page_scroll: i64 = page.evaluate("Math.round(window.scrollY)").await?;
    page.mouse()
        .wheel_at(
            scroller.left.saturating_add(scroller.width / 2),
            scroller.top.saturating_add(scroller.height / 2),
            0,
            120,
        )
        .await?;
    page.wait_for_function(
        "document.getElementById('scroller').scrollTop > 0",
        Duration::from_secs(5),
    )
    .await
    .context("the wheel over the scroller did not scroll it")?;
    let page_scroll_after: i64 = page.evaluate("Math.round(window.scrollY)").await?;
    ensure!(
        page_scroll_after == page_scroll,
        "the wheel over the scroller moved the page from {page_scroll} to {page_scroll_after}"
    );
    // Without a point of its own the wheel turns where the mouse was last moved.
    let scrolled: i64 = page
        .evaluate("(() => { const box = document.getElementById('scroller'); box.scrollTop = 0; return box.scrollTop; })()")
        .await?;
    ensure!(scrolled == 0, "the scroller did not go back to its top");
    page.locator("#scroller").hover().await?;
    page.mouse().wheel(0, 120).await?;
    page.wait_for_function(
        "document.getElementById('scroller').scrollTop > 0",
        Duration::from_secs(5),
    )
    .await
    .context("the wheel did not turn over the hovered scroller")?;
    typing(&page).await?;

    // Snapshot refs.
    let snapshot = page.snapshot().await?;
    ensure!(
        snapshot.contains("heading \"Fixture heading\" [level=1]"),
        "snapshot:\n{snapshot}"
    );
    let increment = ref_of(&snapshot, "button \"Increment\"")?;
    page.get_by_ref(&increment).click().await?;
    expect(&page.get_by_test_id("count"))
        .to_have_text("3")
        .await?;

    // Same-origin frames: snapshot refs and selectors reach inside, and only on request.
    let canvas = page.locator(r#"iframe[title="Canvas"]"#);
    let frame_status = canvas.locator("#frame-status");
    expect(&frame_status).to_have_text("frame idle").await?;
    let snapshot = page.snapshot().await?;
    let action = ref_of(&snapshot, "button \"Frame action\"")?;
    ensure!(
        action.starts_with('f'),
        "frame ref {action} lacks its frame prefix:\n{snapshot}"
    );
    page.get_by_ref(&action).click().await?;
    expect(&frame_status).to_have_text("component 1").await?;
    canvas.get_by_test_id("component-link").click().await?;
    expect(&frame_status).to_have_text("component 2").await?;
    canvas.get_by_label("Frame input").fill("inside").await?;
    expect(&canvas.locator("#frame-input"))
        .to_have_value("inside")
        .await?;
    page.get_by_test_id("component-link").click().await?;
    status_is(&page, "parent-component").await?;
    expect(&frame_status).to_have_text("component 2").await?;
    match page
        .locator("iframe >> testid=component-link")
        .click()
        .await
    {
        Err(error) if error.downcast_ref::<StrictModeViolation>().is_some() => {}
        other => bail!("entering two frames should be a strict-mode violation, got {other:?}"),
    }
    let framed = ref_of(&snapshot, "iframe \"Canvas\"")?;
    let inner = page.get_by_ref(&framed).snapshot().await?;
    ensure!(
        inner.contains("button \"Frame action\""),
        "iframe subtree snapshot:\n{inner}"
    );
    // Cross-origin frames work the same way.
    let remote = page.locator(r#"iframe[title="Remote"]"#);
    let remote_status = remote.locator("#frame-status");
    expect(&remote_status).to_have_text("frame idle").await?;
    let snapshot = page.snapshot().await?;
    let remote_action = ref_after(&snapshot, "iframe \"Remote\"", "button \"Frame action\"")?;
    page.get_by_ref(&remote_action).click().await?;
    expect(&remote_status).to_have_text("component 1").await?;
    remote.get_by_test_id("component-link").click().await?;
    expect(&remote_status).to_have_text("component 2").await?;
    remote.get_by_label("Frame input").fill("across").await?;
    expect(&remote.locator("#frame-input"))
        .to_have_value("across")
        .await?;
    let remote_shot = remote
        .get_by_test_id("component-link")
        .screenshot()
        .await
        .context("screenshot an element in the cross-origin frame")?;
    ensure!(
        remote_shot.starts_with(b"\x89PNG"),
        "cross-origin element shot is not a PNG"
    );
    // Acting in a cross-origin frame leaves the page around it alone; WebKit
    // logs any reach for it as the page's error.
    let reached: Vec<String> = page
        .console_messages(0)
        .await?
        .into_iter()
        .filter(|message| message.text.starts_with("Blocked a frame"))
        .map(|message| message.text)
        .collect();
    ensure!(
        reached.is_empty(),
        "acting in the cross-origin frame reached for the page: {reached:?}"
    );
    expect(&frame_status).to_have_text("component 2").await?;

    let shot = canvas
        .get_by_test_id("component-link")
        .screenshot()
        .await
        .context("screenshot an element in the same-origin frame")?;
    ensure!(
        shot.starts_with(b"\x89PNG"),
        "framed element shot is not a PNG"
    );

    // Drag and drop within the page and into frames of either origin.
    let source = page.get_by_test_id("drag-source");
    source.drag_to(&page.locator("#drop-zone")).await?;
    expect(&page.locator("#drop-zone"))
        .to_have_text("dropped payload")
        .await?;
    source.drag_to(&canvas.locator("#frame-drop")).await?;
    expect(&frame_status)
        .to_have_text("dropped payload")
        .await?;
    source.drag_to(&remote.locator("#frame-drop")).await?;
    expect(&remote_status)
        .to_have_text("dropped payload")
        .await?;

    // Dialogs.
    page.locator("#alert-btn").click().await?;
    let dialog = onday::poll_until_ok(
        || async { page.dialog().await },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await
    .map_err(|last| anyhow::anyhow!("no dialog opened: {last:?}"))?;
    ensure!(
        dialog.message == "Proceed?",
        "dialog said {:?}",
        dialog.message
    );
    page.handle_dialog(true, None).await?;
    status_is(&page, "confirmed").await?;

    // Routing, network and console.
    if coverage.interception {
        page.route("**/api/data", Arc::new(mock_data)).await?;
        page.locator("#fetch-btn").click().await?;
        status_is(&page, "data:mocked").await?;
        page.unroute("**/api/data").await?;
    } else {
        let refused = page.route("**/api/data", Arc::new(mock_data)).await;
        ensure!(
            refused.is_err(),
            "a session without interception routed a request"
        );
    }
    // A live receiver hears the request with no history read to drain it; a
    // Classic page delivers only on reads.
    let mut requests = page.on_network();
    page.locator("#fetch-btn").click().await?;
    status_is(&page, "data:real").await?;
    if bidi {
        let heard = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match requests.recv().await {
                    Ok(entry) if entry.url.ends_with("/api/data") => return Ok(entry),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        bail!("the page stopped reporting its requests")
                    }
                }
            }
        })
        .await
        .map_err(|elapsed| anyhow::anyhow!("no live receiver heard /api/data: {elapsed}"))??;
        ensure!(
            heard.status == Some(200),
            "the receiver heard /api/data answer {:?}",
            heard.status
        );
    }
    // Through a wrapper, as a dev server's console forwarding does: the first
    // frame is the wrapper and the caller is further down the stack.
    page.evaluate::<bool>(
        "(() => { const forward = (...args) => console.warn(...args); \
         function report() { forward('late warning', { field: 'name', tries: [2] }); } report(); return true; })()",
    )
    .await?;
    let settled = onday::poll_until(
        || async {
            page.network_requests(0).await.is_ok_and(|entries| {
                entries.iter().any(|entry| {
                    entry.url.ends_with("/api/data")
                        && entry.status == Some(200)
                        && entry.response_headers.iter().any(|header| {
                            header.name.eq_ignore_ascii_case("x-fixture")
                                && header.value == "served"
                        })
                })
            })
        },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await;
    ensure!(
        settled,
        "network history: {:?}",
        page.network_requests(0).await?
    );
    // Console events arrive asynchronously, so wait for the one just logged.
    let logged = onday::poll_until(
        || async {
            page.console_messages(0).await.is_ok_and(|messages| {
                messages
                    .iter()
                    .any(|message| message.text.contains("late warning"))
            })
        },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await;
    let console = page.console_messages(0).await?;
    ensure!(logged, "console: {console:?}");
    if bidi {
        ensure!(
            console
                .iter()
                .any(|message| message.text.contains("fixture loaded")),
            "console: {console:?}"
        );
        let late = console
            .iter()
            .find(|message| message.text.contains("late warning"))
            .context("the late warning is in the console")?;
        ensure!(
            late.text.ends_with(r#"{"field":"name","tries":[2]}"#),
            "the warning says what the object it was given holds: {late:?}"
        );
        // Firefox sends only the top-most frame for a console warning
        // (Bugzilla 1944136); Chromium sends the whole stack.
        let frames = if browser.engine() == Engine::Firefox {
            1
        } else {
            3
        };
        ensure!(
            late.stack.len() >= frames && late.location.as_ref() == late.stack.first(),
            "the warning keeps every frame the browser sends, the wrapper first: {late:?}"
        );
    }

    // Screenshots.
    let full = page
        .screenshot(ScreenshotOptions {
            full_page: coverage.full_page_screenshots,
        })
        .await?;
    if !coverage.full_page_screenshots {
        ensure!(
            page.screenshot(ScreenshotOptions { full_page: true })
                .await
                .is_err(),
            "a session without full-page shots took one"
        );
    }
    ensure!(full.starts_with(b"\x89PNG"), "not a PNG");
    let element = page
        .locator("h1")
        .screenshot()
        .await
        .context("screenshot a top-level element")?;
    ensure!(element.starts_with(b"\x89PNG"), "element shot is not a PNG");
    element_shot_is_the_element(&page, base).await?;
    drop_onto_a_target_taller_than_its_box(&page, base).await?;
    drag_onto_a_target_the_page_scrolls_to(&page, base).await?;
    click_retried_when_its_press_lands_on_a_cover(&page, base).await?;
    click_into_a_frame_that_restarts_its_document(&page, base).await?;
    click_an_item_of_a_menu_scrolling_closes(&page, base).await?;
    clicks_never_shift_what_a_person_cannot_scroll(&page, base).await?;
    frame_clicks_leave_the_page_clip_alone(&page, base).await?;
    clicks_reach_the_viewport_bottom(browser, base).await?;
    type_into_an_input_low_in_a_fixed_dialog(&page, base).await?;
    if coverage.sandbox {
        inspect_runs_under_pristine_globals(&page, base).await?;
    }

    // Navigation with the ready hook, history. The page asks before it is left,
    // which the driver answers itself, so no dialog may stay on record after.
    page.evaluate::<bool>(
        "(() => { addEventListener('beforeunload', (event) => { event.preventDefault(); event.returnValue = ''; }); return true; })()",
    )
    .await?;
    page.goto(&format!("{base}/second"), WaitUntil::Ready)
        .await?;
    expect(&page.locator("h1"))
        .to_have_text("Second page")
        .await?;
    ensure!(
        page.dialog().await?.is_none(),
        "the left page's beforeunload prompt is still on record"
    );
    page.go_back().await?;
    expect_page(&page).to_have_url(&format!("{base}/")).await?;

    network_idle(browser, &page, base).await?;

    // Isolation.
    context
        .add_cookies(vec![
            Cookie::new("flavor", "choc")
                .domain("127.0.0.1")
                .path("/")
                .http_only(true)
                .same_site(SameSite::Lax),
        ])
        .await?;
    let cookies = context.cookies().await?;
    let flavor = cookies
        .iter()
        .find(|cookie| cookie.name == "flavor")
        .context("cookie missing")?;
    ensure!(
        flavor.value == "choc"
            && flavor.path.as_deref() == Some("/")
            && flavor.http_only == Some(true)
            && flavor.same_site == Some(SameSite::Lax),
        "the cookie came back as {flavor:?}"
    );
    if !browser.coverage().extra_contexts {
        let refused = browser
            .new_context(ContextOptions::default())
            .await
            .err()
            .context("a second context opened where the driver allows one session")?;
        ensure!(
            format!("{refused:#}").contains("one automation session"),
            "unexpected refusal of a second context: {refused:#}"
        );
        return Ok(());
    }
    let other = browser.new_context(ContextOptions::default()).await?;
    let other_page = other.page().await?;
    other_page.goto(base, WaitUntil::Load).await?;
    ensure!(
        !other
            .cookies()
            .await?
            .iter()
            .any(|cookie| cookie.name == "flavor"),
        "cookie leaked across contexts"
    );
    other.close().await?;
    Ok(())
}

/// Network idle waits out a fetch the page left open, and names it when the
/// deadline passes first. Without live network events no request is seen until
/// it finishes.
async fn network_idle(browser: &Browser, page: &Page, base: &str) -> Result<()> {
    page.goto(base, WaitUntil::Load)
        .await
        .context("open the page whose fetch is left open")?;
    page.evaluate::<bool>("(() => { window.__slow = fetch('/api/slow'); return true; })()")
        .await?;
    if browser.coverage().live_network {
        let held = page
            .wait_for_network_idle(Duration::from_millis(200), Duration::from_millis(300))
            .await
            .err()
            .context("network idle passed over a fetch still in flight")?;
        ensure!(
            format!("{held:#}").contains("/api/slow"),
            "the idle failure should name the open fetch: {held:#}"
        );
    }
    page.wait_for_network_idle(Duration::from_millis(200), Duration::from_secs(5))
        .await
        .context("the page never went idle after its fetch answered")?;
    Ok(())
}

/// A tap reaches the element as touch input and activates it, in the page and
/// in frames of either origin; a session without touch refuses.
async fn taps(page: &Page, base: &str, touch: bool) -> Result<()> {
    page.goto(&format!("{base}/touch"), WaitUntil::Load).await?;
    if !touch {
        let refused = page
            .locator("#target")
            .tap()
            .await
            .err()
            .context("a session without touch input tapped")?;
        ensure!(
            format!("{refused:#}").contains("has no touch input"),
            "unexpected refusal of a tap: {refused:#}"
        );
        return Ok(());
    }
    for prefix in ["", "iframe[title=Same] >> ", "iframe[title=Remote] >> "] {
        let tapped = async {
            page.locator(format!("{prefix}#target")).tap().await?;
            expect(&page.locator(format!("{prefix}#log")))
                .to_have_text("pointerdown:touch touchstart pointerup:touch touchend click")
                .await
        }
        .await;
        tapped.with_context(|| format!("tap {prefix}#target"))?;
    }
    let target = page.locator("#second").bounding_box().await?;
    page.touchscreen()
        .tap(
            target.left.saturating_add(target.width / 2),
            target.top.saturating_add(target.height / 2),
        )
        .await?;
    expect(&page.locator("#second"))
        .to_have_text("clicked")
        .await?;
    // Something lying over the target would take the touch, so the tap waits
    // until the page has removed it.
    page.locator("#covered").tap().await?;
    expect(&page.locator("#covered"))
        .to_have_text("clicked")
        .await
}

/// `goto` settles on wherever a redirect lands, not on the URL it was given.
async fn warming(page: &Page, base: &str, navigation_events: bool) -> Result<()> {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind a port to close")?
        .local_addr()
        .context("closed port address")?;
    let refused = onday::warm::warm_route(
        page,
        &format!("http://{closed}/"),
        "return true;",
        Duration::from_secs(10),
        Duration::from_secs(5),
        |_| {},
    )
    .await
    .err()
    .context("warming a refused address succeeded")?;
    ensure!(
        format!("{refused:#}").contains("after 1 attempt(s)"),
        "warming a refused address failed with {refused:#}"
    );
    // Without navigation events an interruption cannot be told.
    if !navigation_events {
        return Ok(());
    }
    // The page being left starts a navigation of its own while the warm's is in
    // flight, which aborts the warm's: it navigates again.
    page.goto(&format!("{base}/second"), WaitUntil::Load)
        .await?;
    page.evaluate::<bool>(
        "(() => { setTimeout(() => location.assign('/second?left'), 300); return true; })()",
    )
    .await?;
    step(
        "warming past an interrupting navigation",
        onday::warm::warm_route(
            page,
            &format!("{base}/slow-page"),
            "return true;",
            Duration::from_secs(20),
            Duration::from_secs(10),
            |_| {},
        ),
    )
    .await?;
    let landed = page.url().await?;
    ensure!(
        landed.ends_with("/slow-page"),
        "the interrupted warm landed on {landed}"
    );
    Ok(())
}

async fn redirects(page: &Page, base: &str) -> Result<()> {
    for path in ["/redirect", "/redirect-remote", "/script-redirect"] {
        let started = std::time::Instant::now();
        step(
            &format!("following {path}"),
            page.goto(&format!("{base}{path}"), WaitUntil::Load),
        )
        .await?;
        let landed = page.url().await?;
        tracing::info!("{path} landed on {landed} after {:?}", started.elapsed());
        ensure!(landed.ends_with("/second"), "{path} landed on {landed}");
    }
    step(
        "following /script-redirect to DOMContentLoaded",
        page.goto(
            &format!("{base}/script-redirect"),
            WaitUntil::DomContentLoaded,
        ),
    )
    .await?;
    let landed = page.url().await?;
    ensure!(
        landed.ends_with("/second"),
        "/script-redirect to DOMContentLoaded landed on {landed}"
    );
    // A same-document navigation has no load event of its own.
    step(
        "following a fragment",
        page.goto(&format!("{base}/second#below"), WaitUntil::Load),
    )
    .await?;
    let landed = page.url().await?;
    ensure!(
        landed.ends_with("#below"),
        "the fragment landed on {landed}"
    );
    // A navigation that never commits fails at once instead of waiting out the timeout,
    // both refused by the server and blocked by the browser, which Chromium over
    // Classic reports as done while showing its error page.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind a port to release")?
        .local_addr()
        .context("released port address")?;
    for unreachable in [
        format!("http://{closed}/"),
        "http://127.0.0.1:1/".to_string(),
    ] {
        let started = std::time::Instant::now();
        let navigated = page.goto(&unreachable, WaitUntil::Load).await;
        ensure!(navigated.is_err(), "navigating to {unreachable} succeeded");
        ensure!(
            started.elapsed() < Duration::from_secs(5),
            "navigating to {unreachable} took {:?} to fail",
            started.elapsed()
        );
    }
    Ok(())
}

const SEALED_LOADED: &str = "window.sealedLoaded === true";

/// A frame that may run no script holds none of the page's, so whatever it
/// reports is the browser refusing onday's preload scripts: WebKit logs that
/// refusal as the page's console error, in the words it uses for the page's
/// own, and the other engines say nothing.
async fn sealed_frame(page: &Page, base: &str, engine: Engine) -> Result<()> {
    page.goto(&format!("{base}/sealed"), WaitUntil::Load)
        .await?;
    let loaded = onday::poll_until(
        || async {
            page.evaluate::<bool>(SEALED_LOADED)
                .await
                .is_ok_and(|loaded| loaded)
        },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await;
    ensure!(
        loaded,
        "the sealed frame never loaded: {:?}",
        page.evaluate::<bool>(SEALED_LOADED).await
    );
    let refusal_seen = || async {
        page.console_messages(0).await.is_ok_and(|messages| {
            messages
                .iter()
                .any(|message| message.text.contains("sandboxed"))
        })
    };
    match engine {
        Engine::Webkit => ensure!(
            onday::poll_until(refusal_seen, Duration::from_secs(5), onday::Backoff::FAST).await,
            "WebKit no longer reports refusing onday's preload scripts in a sealed frame: {:?}",
            page.console_messages(0).await?
        ),
        Engine::Chromium | Engine::Firefox | Engine::Safari => ensure!(
            !refusal_seen().await,
            "the sealed frame logged {:?}",
            page.console_messages(0).await?
        ),
    }
    Ok(())
}

/// A locator types like a person and checks what the field holds.
async fn typing(page: &Page) -> Result<()> {
    // A label covering the input forwards the pointer click's focus to it.
    page.locator("#float").type_into("new").await?;
    expect(&page.locator("#float")).to_have_value("new").await?;
    page.locator("#wrapped").type_into("Grace").await?;
    expect(&page.locator("#wrapped"))
        .to_have_value("Grace")
        .await?;
    // A mask reformats both the prefill and the typed digits.
    page.locator("#phone").type_into("5551234567").await?;
    expect(&page.locator("#phone"))
        .to_have_value("(555) 123-4567")
        .await?;
    // One input event for the clear, one per typed key.
    let inputs_before: u32 = page.evaluate("window.__searchInputs || 0").await?;
    page.locator("#search").type_into("ab").await?;
    expect(&page.locator("#search")).to_have_value("ab").await?;
    let inputs: u32 = page.evaluate("window.__searchInputs").await?;
    let typed = inputs.saturating_sub(inputs_before);
    ensure!(typed == 3, "#search saw {typed} input events, expected 3");
    page.locator("#qty").type_into("40").await?;
    expect(&page.locator("#qty")).to_have_value("40").await?;
    page.locator("#notes").type_into("only line").await?;
    expect(&page.locator("#notes"))
        .to_have_value("only line")
        .await?;
    // A page that takes focus back as the field opens gets a second click.
    page.locator("#stolen").type_into("kept").await?;
    expect(&page.locator("#stolen"))
        .to_have_value("kept")
        .await?;
    page.locator("#editor").type_into("typed").await?;
    expect(&page.locator("#editor"))
        .to_have_text("typed")
        .await?;
    let covered = page
        .locator("#covered")
        .type_into("x")
        .await
        .err()
        .context("typing into a field under a toast should fail")?;
    ensure!(
        format!("{covered:#}").contains(r#"id="toast""#),
        "the focus error should name the toast: {covered:#}"
    );
    // A box that clips its overflow, which no scrollbar reaches, shows only a
    // strip of the field and leaves what lies beneath the box under its centre.
    // The locator aims at the strip a person sees and never scrolls the box.
    // Typing then scrolls the box itself, as it does for a person: the browser
    // keeps the caret in view. So the box is checked after the press.
    page.locator("#clipped")
        .click()
        .await
        .context("click the strip of #clipped a person sees")?;
    let scrolled: i64 = page
        .evaluate("Math.round(document.getElementById('clip-box').scrollTop)")
        .await?;
    ensure!(
        scrolled == 0,
        "pressing #clipped scrolled its clipping box {scrolled}px, which no person can scroll"
    );
    page.locator("#clipped").type_into("seen").await?;
    expect(&page.locator("#clipped"))
        .to_have_value("seen")
        .await?;
    let dated = page
        .locator("#when")
        .type_into("10012026")
        .await
        .err()
        .context("typing into a date input should fail")?;
    ensure!(
        format!("{dated:#}").contains("text typing does not apply"),
        "the date refusal should say typing does not apply: {dated:#}"
    );
    Ok(())
}

/// Run one step of a test, failing with its name instead of hanging.
async fn step<T>(what: &str, future: impl Future<Output = Result<T>>) -> Result<T> {
    let started = std::time::Instant::now();
    tracing::info!("step: {what}");
    let outcome = tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .with_context(|| format!("{what} hung"))?
        .with_context(|| format!("{what} failed"));
    match &outcome {
        Ok(_) => tracing::info!("step: {what} done in {:?}", started.elapsed()),
        Err(error) => tracing::error!("step: {error:#} after {:?}", started.elapsed()),
    }
    outcome
}

/// One plain HTTP GET, returning the body once `Content-Length` bytes arrived.
async fn http_get(address: &str, path: &str) -> Result<String> {
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .with_context(|| format!("connect to {address}"))?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .with_context(|| format!("send GET {path}"))?;
    let mut response = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = stream
            .read(&mut buffer)
            .await
            .with_context(|| format!("read GET {path}"))?;
        response.extend(buffer.iter().take(read));
        let text = String::from_utf8_lossy(&response);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            });
            if read == 0 || length.is_some_and(|length| body.len() >= length) {
                return Ok(body.to_string());
            }
        } else if read == 0 {
            bail!("GET {path} closed before its headers: {text:?}");
        }
    }
}

#[derive(serde::Deserialize)]
struct DevToolsTarget {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

/// What disappears behind onday's back.
#[derive(Debug, Clone, Copy)]
enum Vanish {
    /// The tabs, as when a person closes the window.
    Tabs,
    /// Every DevTools target, the driver's own BiDi tab included, as in a crash.
    Everything,
}

/// Close DevTools targets through the browser's own debugging endpoint.
async fn close_targets(browser: &Browser, vanish: Vanish) -> Result<()> {
    let address = browser
        .debugger_address()
        .context("chromedriver reported no debuggerAddress")?;
    let listing = http_get(&address, "/json/list").await?;
    let targets: Vec<DevToolsTarget> =
        serde_json::from_str(&listing).with_context(|| format!("parse /json/list: {listing}"))?;
    for target in &targets {
        let chosen = match vanish {
            Vanish::Tabs => target.kind == "page",
            Vanish::Everything => true,
        };
        if !chosen {
            continue;
        }
        match (
            http_get(&address, &format!("/json/close/{}", target.id)).await,
            vanish,
        ) {
            (Ok(answer), _) => {
                tracing::info!("closed {} {}: {}", target.kind, target.id, answer.trim())
            }
            // Closing the browser's own UI takes the whole process down with it.
            (Err(error), Vanish::Everything) => {
                tracing::info!(
                    "the browser exited while closing {}: {error:#}",
                    target.kind
                );
                return Ok(());
            }
            (Err(error), Vanish::Tabs) => return Err(error),
        }
    }
    Ok(())
}

async fn vanishing(vanish: Vanish) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = step(
        "launching chromium",
        Browser::launch(launch_options(Engine::Chromium)),
    )
    .await?;
    let page = step("opening a page", async {
        browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await
    })
    .await?;
    step("the first navigation", page.goto(&base, WaitUntil::Load)).await?;
    step(
        &format!("closing {vanish:?}"),
        close_targets(&browser, vanish),
    )
    .await?;
    let started = std::time::Instant::now();
    let navigated = tokio::time::timeout(
        Duration::from_secs(20),
        page.goto(&format!("{base}/second"), WaitUntil::Load),
    )
    .await;
    let took = started.elapsed();
    tracing::info!("the navigation ended after {took:?}: {navigated:?}");
    let health = browser.health().await;
    tracing::info!("health after vanishing: {health}");
    let closed = step("closing the vanished browser", browser.close()).await;
    let navigated = navigated.context("navigating a vanished browser hung")?;
    match navigated {
        Err(error) if error.downcast_ref::<BrowserGone>().is_some() => {}
        other => bail!("expected BrowserGone, got {other:?}"),
    }
    ensure!(
        took < Duration::from_secs(10),
        "noticing the vanished browser took {took:?}"
    );
    ensure!(
        matches!(health, Health::Gone(_)),
        "health after vanishing: {health}"
    );
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_reports_closed_tabs() -> Result<()> {
    vanishing(Vanish::Tabs).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_reports_a_vanished_browser() -> Result<()> {
    vanishing(Vanish::Everything).await
}

/// Frames that start blank in the page's process and then load from another site
/// move to a process of their own. In a fresh browser that process numbers its
/// documents from where the page's process did, and chromedriver's BiDi layer then
/// mistakes the page dropping the frames' blank documents for the frames losing
/// their new ones, after which it never answers a call addressed to the frame.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_types_into_frames_that_moved_process() -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(Engine::Chromium)).await?;
    let typed = async {
        let page = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        page.goto(&format!("{base}/cards"), WaitUntil::Ready)
            .await?;
        for index in 0..8 {
            let field = format!("card-{index}");
            let input = page.locator(format!("iframe#{field} >> #field"));
            input
                .type_into("4242")
                .await
                .with_context(|| format!("type into the {field} frame"))?;
            expect(&input).to_have_value("4242").await?;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let closed = browser.close().await;
    typed?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_over_bidi() -> Result<()> {
    scenario(Engine::Chromium).await
}

/// A headed browser whose window is minimized stops rendering frames, so any wait
/// paced by animation frames never ends. Clicks must still go through. Firefox
/// restores the window first, working around its own bug with minimized windows.
async fn click_in_a_hidden_window(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine).headed()).await?;
    let clicked = async {
        let page = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        page.goto(&base, WaitUntil::Load).await?;
        page.minimize_window().await?;
        let visibility: String = page.evaluate("document.visibilityState").await?;
        ensure!(
            visibility == "hidden",
            "the minimized page reports {visibility:?}, so the test hides nothing"
        );
        page.get_by_test_id("increment").click().await?;
        expect(&page.get_by_test_id("count"))
            .to_have_text("1")
            .await?;
        if engine == Engine::Firefox {
            let visibility: String = page.evaluate("document.visibilityState").await?;
            ensure!(
                visibility == "visible",
                "the clicked page still reports {visibility:?}"
            );
        }
        Ok(())
    }
    .await;
    let closed = browser.close().await;
    clicked?;
    closed
}

/// A click on a page another tab has since covered reaches that page, not the
/// tab in front.
async fn click_in_a_tab_behind(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let clicked = async {
        let context = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?;
        let behind = context.page().await?;
        behind.set_default_timeout(Duration::from_secs(10));
        behind.goto(&base, WaitUntil::Load).await?;
        let front = context.new_page().await?;
        front.goto(&base, WaitUntil::Load).await?;
        behind.get_by_test_id("increment").click().await?;
        expect(&behind.get_by_test_id("count"))
            .to_have_text("1")
            .await?;
        expect(&front.get_by_test_id("count"))
            .to_have_text("0")
            .await
    }
    .await;
    let closed = browser.close().await;
    clicked?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_clicks_in_a_tab_behind_over_bidi() -> Result<()> {
    click_in_a_tab_behind(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_clicks_in_a_tab_behind_over_bidi() -> Result<()> {
    click_in_a_tab_behind(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs WebKit's minidriver; run with --ignored"]
async fn webkit_clicks_in_a_tab_behind_over_bidi() -> Result<()> {
    click_in_a_tab_behind(Engine::Webkit).await
}

/// A tab the page opens comes to the front without onday choosing it, and
/// clicks and keys still reach the page behind it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_reaches_a_page_behind_its_popup() -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(Engine::Safari)).await?;
    let reached = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        page.goto(&base, WaitUntil::Load).await?;
        page.evaluate::<bool>(
            "(() => { document.body.insertAdjacentHTML('afterbegin', \
             '<button id=opens>Open</button><input id=typed>'); \
             document.getElementById('opens').onclick = () => window.open('/touch'); return true; })()",
        )
        .await?;
        let popup = async || -> Result<()> {
            page.locator("#opens").click().await?;
            page.wait_for_function(
                "document.visibilityState === 'hidden'",
                Duration::from_secs(5),
            )
            .await
            .context("the popup did not come to the front")
        };
        popup().await?;
        page.get_by_test_id("increment").click().await?;
        popup().await?;
        page.evaluate::<bool>("(document.getElementById('typed').focus(), true)")
            .await?;
        page.keyboard().type_text("ab").await?;
        expect(&page.locator("#typed")).to_have_value("ab").await?;
        expect(&page.get_by_test_id("count"))
            .to_have_text("1")
            .await
    }
    .await;
    let closed = browser.close().await;
    reached?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome and a display; run with --ignored"]
async fn chromium_clicks_in_a_hidden_window_over_bidi() -> Result<()> {
    click_in_a_hidden_window(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox and a display; run with --ignored"]
async fn firefox_clicks_in_a_hidden_window_over_bidi() -> Result<()> {
    click_in_a_hidden_window(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_over_bidi() -> Result<()> {
    scenario(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_over_bidi() -> Result<()> {
    scenario(Engine::Webkit).await
}

/// Each WebKit session launches a browser of its own, so two run side by side
/// and neither sees the other's storage.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_runs_side_by_side() -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let options = launch_options(Engine::Webkit);
    let (first, second) =
        tokio::try_join!(Browser::launch(options.clone()), Browser::launch(options))?;
    let checked = async {
        let first_page = first
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        let second_page = second
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        first_page.goto(base.as_str(), WaitUntil::Load).await?;
        second_page.goto(base.as_str(), WaitUntil::Load).await?;
        first_page
            .evaluate::<bool>("(() => { localStorage.setItem('owner', 'first'); return true; })()")
            .await?;
        let seen: Option<String> = second_page
            .evaluate("localStorage.getItem('owner')")
            .await?;
        ensure!(seen.is_none(), "the second browser saw {seen:?}");
        expect_page(&second_page)
            .to_have_title("Onday fixture")
            .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let (closed_first, closed_second) = tokio::join!(first.close(), second.close());
    checked?;
    closed_first?;
    closed_second
}

/// The engine's driver keeps downloads where it chooses, so a context asking
/// for a downloads directory is refused rather than silently ignored.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_refuses_a_downloads_directory() -> Result<()> {
    install_tracing();
    let browser = Browser::launch(launch_options(Engine::Webkit)).await?;
    let opened = browser
        .default_context(ContextOptions {
            downloads_dir: Some(std::env::temp_dir().join("onday-webkit-downloads")),
            ..ContextOptions::default()
        })
        .await;
    let closed = browser.close().await;
    let refusal = opened
        .err()
        .context("a WebKit context took a downloads directory")?;
    ensure!(
        format!("{refusal:#}").contains("keeps downloads where its driver puts them"),
        "the refusal said {refusal:#}"
    );
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_over_classic() -> Result<()> {
    scenario(Engine::Safari).await
}

/// Under the `none` page-load strategy a Classic Navigate To answers before the
/// browser leaves the document it was on, so `goto` waits for it to leave
/// rather than reading the old document as a navigation that went nowhere.
async fn navigate_without_waiting_for_load(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser =
        Browser::launch(launch_options(engine).page_load_strategy(PageLoadStrategy::None)).await?;
    let navigated = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.goto(&format!("{base}/"), WaitUntil::Commit).await?;
        page.goto(&format!("{base}/slow-page"), WaitUntil::Commit)
            .await
            .context("navigate to a page that answers slowly")?;
        let landed = page.url().await?;
        ensure!(
            landed.ends_with("/slow-page"),
            "goto returned on {landed}, not the slow page"
        );
        anyhow::Ok(())
    }
    .await;
    let closed = browser.close().await;
    navigated.and(closed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_navigates_without_waiting_for_load() -> Result<()> {
    navigate_without_waiting_for_load(Engine::Safari).await
}

/// What a page logs once a navigation away from it has begun is marked as the
/// leaving page's, and what the page it lands on logs is not. Firefox cancels the
/// leaving page's fetch and runs its handler; Chromium may never run it. Where
/// capture misses what a page does while it loads, the scenario does it once the
/// page has loaded.
async fn messages_of_a_leaving_page(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let marked = async {
        let page = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        page.goto(&format!("{base}/leaving"), WaitUntil::Ready)
            .await?;
        if !browser.coverage().load_capture {
            page.evaluate::<bool>(
                "(() => { fetch('/api/slow').catch((error) => console.error('left before the answer', String(error))); return true; })()",
            )
            .await?;
        }
        page.goto(&format!("{base}/second"), WaitUntil::Ready)
            .await?;
        if !browser.coverage().load_capture {
            page.evaluate::<bool>("(() => { console.error('second page error'); return true; })()")
                .await?;
        }
        let arrived = onday::poll_until(
            || async {
                page.console_messages(0).await.is_ok_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message.text.contains("second page error"))
                })
            },
            Duration::from_secs(5),
            onday::Backoff::FAST,
        )
        .await;
        let console = page.console_messages(0).await?;
        ensure!(arrived, "console: {console:?}");
        let landed = console
            .iter()
            .find(|message| message.text.contains("second page error"))
            .context("the second page's error is in the console")?;
        ensure!(
            !landed.leaving,
            "the landed page's message is its own: {landed:?}"
        );
        let left = console
            .iter()
            .find(|message| message.text.contains("left before the answer"));
        match (engine, left) {
            (_, Some(left)) => ensure!(left.leaving, "the leaving page's message: {left:?}"),
            (Engine::Firefox, None) => {
                bail!("Firefox ran no handler for the cancelled fetch: {console:?}")
            }
            (Engine::Chromium | Engine::Webkit | Engine::Safari, None) => {}
        }
        // A port just released refuses the connection; a low one such as 9 is
        // blocked by Firefox before any request exists.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .context("bind a port to release")?
            .local_addr()
            .context("released port")?
            .port();
        page.evaluate::<bool>(&format!(
            "fetch('http://127.0.0.1:{closed}/refused').then(() => true, () => true)"
        ))
        .await?;
        let settled = onday::poll_until(
            || async {
                page.network_requests(0).await.is_ok_and(|requests| {
                    requests
                        .iter()
                        .any(|entry| entry.url.ends_with("/refused") && entry.error.is_some())
                })
            },
            Duration::from_secs(5),
            onday::Backoff::FAST,
        )
        .await;
        let requests = page.network_requests(0).await?;
        ensure!(settled, "the refused request never settled: {requests:?}");
        let refused = requests
            .iter()
            .find(|entry| entry.url.ends_with("/refused"))
            .context("the refused request is recorded")?;
        ensure!(
            !refused.leaving,
            "a request the landed page made failed on its own: {refused:?}"
        );
        if !browser.coverage().live_network {
            let cancelled = requests
                .iter()
                .find(|entry| entry.url.ends_with("/api/slow"))
                .with_context(|| format!("the cancelled request is recorded: {requests:?}"))?;
            ensure!(
                cancelled.error.is_some() && cancelled.leaving,
                "the leaving page's cancelled request: {cancelled:?}"
            );
        }
        Ok(())
    }
    .await;
    let closed = browser.close().await;
    marked?;
    closed
}

/// A press aimed deep inside a frame that sits away from the page's corner lands
/// on its target, not on the backdrop beside the frame.
async fn press_deep_in_a_frame(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let pressed = async {
        let page = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        // The frame from another site, from another origin of the same site,
        // and from the page's own origin, then inside a box a transform moves
        // away from its layout position.
        let same_site = base.replace("127.0.0.1", "localhost");
        for url in [
            format!("{base}/deep"),
            format!("{same_site}/deep"),
            format!("{base}/deep-same"),
            format!("{base}/deep?centred"),
            format!("{base}/deep-same?centred"),
        ] {
            page.goto(&url, WaitUntil::Ready).await?;
            let frame = page.locator("#deep-frame");
            frame
                .locator("#deep-action")
                .click()
                .await
                .with_context(|| format!("press in {url}"))?;
            expect(&page.locator("#deep-status"))
                .to_have_text("waiting")
                .await
                .with_context(|| format!("the press in {url} missed the frame"))?;
            expect(&frame.locator("#deep-frame-status"))
                .to_have_text("pressed")
                .await
                .with_context(|| format!("the press in {url}"))?;
            frame.locator("#deep-input").fill("typed").await?;
            expect(&frame.locator("#deep-input"))
                .to_have_value("typed")
                .await
                .with_context(|| format!("typing in {url}"))?;
            expect(&page.locator("#deep-status"))
                .to_have_text("waiting")
                .await
                .with_context(|| format!("the backdrop in {url}"))?;
        }
        anyhow::Ok(())
    }
    .await;
    let closed = browser.close().await;
    pressed?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_presses_deep_in_a_frame_over_bidi() -> Result<()> {
    press_deep_in_a_frame(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_presses_deep_in_a_frame_over_bidi() -> Result<()> {
    press_deep_in_a_frame(Engine::Chromium).await
}

/// A ceremony on a tab with a virtual authenticator is answered by it.
async fn passkey_ceremony(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let enrolled = async {
        let page = browser
            .default_context(ContextOptions {
                hooks: Some(Arc::new(FixtureHooks)),
                ..ContextOptions::default()
            })
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(15));
        // WebAuthn refuses an IP address as the relying party.
        let host = base.replace("127.0.0.1", "localhost");
        page.goto(&format!("{host}/passkey"), WaitUntil::Ready)
            .await?;
        let authenticator = page
            .add_virtual_authenticator(VirtualAuthenticatorOptions::default())
            .await?;
        page.locator("#enroll").click().await?;
        expect(&page.locator("#outcome"))
            .to_have_text("enrolled")
            .await?;
        page.remove_virtual_authenticator(&authenticator).await
    }
    .await;
    let closed = browser.close().await;
    enrolled?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_answers_a_passkey_ceremony() -> Result<()> {
    passkey_ceremony(Engine::Firefox).await
}

/// Ending a Safari session leaves the Safari safaridriver launched running and
/// paired with it, so closing the browser quits that Safari too.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_quits_when_closed() -> Result<()> {
    install_tracing();
    let browser = Browser::launch(launch_options(Engine::Safari)).await?;
    ensure!(
        automation_safari_running()?,
        "no Safari running for automation while the session is open"
    );
    browser.close().await?;
    ensure!(
        !automation_safari_running()?,
        "the Safari launched for automation was still running after close"
    );
    Ok(())
}

fn automation_safari_running() -> Result<bool> {
    let listing = std::process::Command::new("ps")
        .args(["-axo", "args="])
        .output()
        .context("list processes")?;
    ensure!(listing.status.success(), "ps failed: {}", listing.status);
    Ok(String::from_utf8(listing.stdout)
        .context("read the process list")?
        .lines()
        .any(|args| {
            let mut words = args.split_whitespace();
            words
                .next()
                .is_some_and(|executable| executable.ends_with("/Safari.app/Contents/MacOS/Safari"))
                && words.any(|word| word == "--automation")
        }))
}

/// Safari's driver takes a virtual authenticator and then lets every ceremony
/// time out, so attaching one is refused rather than left to hang.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_refuses_a_virtual_authenticator() -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(Engine::Safari)).await?;
    let refused = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.goto(&format!("{base}/"), WaitUntil::Commit).await?;
        let refusal = page
            .add_virtual_authenticator(VirtualAuthenticatorOptions::default())
            .await
            .err()
            .context("Safari took a virtual authenticator")?;
        ensure!(
            format!("{refusal:#}").contains("cannot answer a ceremony"),
            "the refusal said {refusal:#}"
        );
        anyhow::Ok(())
    }
    .await;
    let closed = browser.close().await;
    refused.and(closed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_answers_a_passkey_ceremony() -> Result<()> {
    passkey_ceremony(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_marks_what_a_leaving_page_logs() -> Result<()> {
    messages_of_a_leaving_page(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_marks_what_a_leaving_page_logs() -> Result<()> {
    messages_of_a_leaving_page(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_marks_what_a_leaving_page_cancelled() -> Result<()> {
    messages_of_a_leaving_page(Engine::Webkit).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_marks_what_a_leaving_page_cancelled() -> Result<()> {
    messages_of_a_leaving_page(Engine::Safari).await
}

/// A drop zone taller than the box that scrolls it settles once scrolled into
/// view: aligning one edge must not push the other out and scroll it back, or
/// the target never holds still and the drag times out.
async fn drop_onto_a_target_taller_than_its_box(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/tall"), WaitUntil::Ready).await?;
    page.locator("#tall-source")
        .drag_to(
            &page
                .locator("#tall-drop")
                .with_timeout(Duration::from_secs(10)),
        )
        .await
        .context("drag onto a drop zone taller than its scroll box")?;
    expect(&page.locator("#tall-status"))
        .to_have_text("dropped")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A drop zone far down the page, reached by scrolling it: the press lands on the
/// source, not on whatever the scroll brings under the point the source held.
async fn drag_onto_a_target_the_page_scrolls_to(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/far"), WaitUntil::Ready).await?;
    page.locator("#far-source")
        .drag_to(&page.locator("#far-drop"))
        .await
        .context("drag onto a drop zone the page scrolls to")?;
    expect(&page.locator("#far-status"))
        .to_have_text("dropped")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A click whose press is taken by something the page put over the target is
/// blocked and retried once the target is clear, as Playwright's hit-target
/// guard does: the target is clicked once and the cover never.
async fn click_retried_when_its_press_lands_on_a_cover(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/cover"), WaitUntil::Ready)
        .await?;
    page.locator("#cover-target")
        .click()
        .await
        .context("click a target the page covers on the first press")?;
    expect(&page.locator("#cover-status"))
        .to_have_text("clicked 1")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// An item of a menu that closes when the page scrolls takes a click while it
/// is in view: a target already visible is not scrolled first, as Playwright
/// does on Chromium, which would close the menu out from under the click.
async fn click_an_item_of_a_menu_scrolling_closes(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/reveal"), WaitUntil::Ready)
        .await?;
    page.locator("#reveal-action")
        .click()
        .await
        .context("click an item of a menu any scroll closes")?;
    expect(&page.locator("#reveal-status"))
        .to_have_text("clicked 1")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A click inside a frame leaves the page's clipped boxes where a person left
/// them. A browser carries a frame's scroll out into the page around it, so a
/// shell that scrolls for nobody would otherwise keep its toolbar shifted out
/// of sight, out of every later action's reach.
async fn frame_clicks_leave_the_page_clip_alone(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/locked-shell"), WaitUntil::Ready)
        .await?;
    let frame = page.locator("#shell-frame");
    frame.locator("#shell-node").click().await?;
    expect(&frame.locator("#shell-node"))
        .to_have_text("pressed")
        .await?;
    let shifted: i64 = page
        .evaluate("Math.round(document.getElementById('shell').scrollTop)")
        .await?;
    ensure!(
        shifted == 0,
        "a click inside the frame scrolled the clipped shell {shifted}px"
    );
    page.locator("#shell-tool")
        .click_with(ClickOptions {
            timeout: Some(Duration::from_secs(5)),
            ..ClickOptions::default()
        })
        .await
        .context("the shell's toolbar after a click inside its frame")?;
    expect(&page.locator("#shell-status"))
        .to_have_text("tool")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A click scrolls only what a person could scroll. A drawer that clips
/// sideways keeps its offset through every retry's forced alignment, and a
/// target only a sideways shift of it would reveal is out of reach, so the
/// click fails rather than land on a screen no person could see.
async fn clicks_never_shift_what_a_person_cannot_scroll(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/locked"), WaitUntil::Ready)
        .await?;
    let drawer_left = "window.__lockedMaxLeft";
    page.locator("#locked-target")
        .click()
        .await
        .context("click a target low in a drawer, through a cover its first press raises")?;
    expect(&page.locator("#locked-status"))
        .to_have_text("clicked 1")
        .await?;
    let shifted: i64 = page.evaluate(drawer_left).await?;
    let scrolls: i64 = page.evaluate("window.__lockedScrolls").await?;
    ensure!(
        shifted == 0,
        "a click shifted the drawer up to {shifted}px sideways over {scrolls} scrolls, \
         which no person can scroll"
    );
    let unreachable = page
        .locator("#clipped-target")
        .click_with(ClickOptions {
            timeout: Some(Duration::from_secs(2)),
            ..ClickOptions::default()
        })
        .await;
    ensure!(
        unreachable.is_err(),
        "a target past the drawer's clipped edge took a click no person could make"
    );
    let shifted: i64 = page.evaluate(drawer_left).await?;
    ensure!(
        shifted == 0,
        "reaching for the clipped target shifted the drawer {shifted}px sideways"
    );
    expect(&page.locator("#locked-status"))
        .to_have_text("clicked 1")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A click reaches the bottom edge of a viewport the context emulates at the
/// window's own size. The window's size counts its toolbars, so Firefox lays
/// that viewport out taller than the window shows, and input past what the
/// window shows is dropped without an error.
async fn clicks_reach_the_viewport_bottom(browser: &Browser, base: &str) -> Result<()> {
    if !browser.coverage().extra_contexts {
        return Ok(());
    }
    let context = browser
        .new_context(ContextOptions {
            viewport: Some((1280, 900)),
            ..ContextOptions::default()
        })
        .await?;
    let page = context.page().await?;
    page.goto(&format!("{base}/bottom"), WaitUntil::Ready)
        .await?;
    page.locator("#bottom")
        .click_with(ClickOptions {
            timeout: Some(Duration::from_secs(5)),
            ..ClickOptions::default()
        })
        .await?;
    expect(&page.locator("#bottom"))
        .with_timeout(Duration::from_secs(2))
        .to_have_text("pressed")
        .await
        .context("a click on the viewport's bottom edge reached nothing")?;
    context.close().await?;
    Ok(())
}

/// A click into a frame that replaces its document while the click resolves
/// into it, as a payment field's frame does while it starts, waits the
/// restarts out rather than failing on the document that went away.
async fn click_into_a_frame_that_restarts_its_document(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/restart"), WaitUntil::Ready)
        .await?;
    let input = page.locator("iframe#restart >> #restart-input");
    input
        .click()
        .await
        .context("click into a frame that keeps restarting its document")?;
    expect(&page.locator("iframe#restart >> #restart-status"))
        .to_have_text("settled")
        .await?;
    input
        .type_into("4242")
        .await
        .context("type into the settled frame")?;
    expect(&input).to_have_value("4242").await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// An input far down a fixed dialog's own scroll, under its floating label,
/// takes typing: the dialog is the box it scrolls in, not a bar covering it, so
/// scrolling it into view must not push it back out.
async fn type_into_an_input_low_in_a_fixed_dialog(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/dialog"), WaitUntil::Ready)
        .await?;
    page.locator("#dialog-input")
        .with_timeout(Duration::from_secs(10))
        .type_into("123-45-6789")
        .await
        .context("type into an input low in a fixed dialog")?;
    expect(&page.locator("#dialog-input"))
        .to_have_value("123-45-6789")
        .await?;
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// An element far down a fixed dialog's own scroll, with the document behind it
/// scrolled too, is captured from where it is drawn: its middle is its own color,
/// not the dialog's or the page's.
async fn element_shot_is_the_element(page: &Page, base: &str) -> Result<()> {
    page.goto(&format!("{base}/shot"), WaitUntil::Ready).await?;
    page.evaluate::<bool>("(() => { scrollTo(0, 500); return true; })()")
        .await?;
    let shot = page.locator("#shot-target").screenshot().await?;
    let mut reader = png::Decoder::new(std::io::Cursor::new(shot))
        .read_info()
        .context("read the element shot")?;
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .context("size the element shot")?
    ];
    let info = reader
        .next_frame(&mut pixels)
        .context("decode the element shot")?;
    let row = usize::try_from(info.height / 2).context("the middle row")?;
    let column = usize::try_from(info.width / 2).context("the middle column")?;
    let start = row
        .checked_mul(info.line_size)
        .and_then(|offset| offset.checked_add(column.checked_mul(info.color_type.samples())?))
        .context("locate the middle pixel")?;
    let middle = pixels
        .get(start..start.saturating_add(3))
        .context("the middle pixel lies outside the shot")?;
    ensure!(
        middle == [0, 128, 255],
        "the element shot's middle is {middle:?}, not the element's rgb(0, 128, 255)"
    );
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A page that patches a builtin, as Svelte's dev build does to `indexOf`,
/// leaves `inspect` with the original while it still reads the same document.
async fn inspect_runs_under_pristine_globals(page: &Page, base: &str) -> Result<()> {
    page.goto(base, WaitUntil::Load).await?;
    page.evaluate::<bool>(
        "(() => { Array.prototype.indexOf = () => { throw new Error('page patched indexOf'); }; \
         window.__pageOnly = 1; return true; })()",
    )
    .await?;
    let patched: bool = page
        .evaluate("(() => { try { [1].indexOf(1); return false; } catch { return true; } })()")
        .await?;
    ensure!(patched, "the page's own world should see its patch");
    let index: i64 = page.inspect("[1, 2].indexOf(2)").await?;
    ensure!(index == 1, "inspect saw the page's indexOf: {index}");
    let title: String = page.inspect("document.title").await?;
    ensure!(
        title == "Onday fixture",
        "inspect read the title as {title:?}"
    );
    let leaked: bool = page.inspect("'__pageOnly' in window").await?;
    ensure!(!leaked, "inspect sees a global the page defined");
    page.goto(base, WaitUntil::Load).await?;
    Ok(())
}

/// A host cookie stays on its host, as a server's cookie without a `Domain`
/// attribute does: a subdomain does not get it. A browser that would keep a
/// cookie set for a bare host on every subdomain refuses one.
async fn host_cookies_stay_on_their_host(engine: Engine) -> Result<()> {
    let base = serve().await?;
    let port = base
        .rsplit(':')
        .next()
        .context("the fixture server's address names no port")?
        .to_string();
    let browser = Browser::launch(launch_options(engine)).await?;
    let checked = async {
        let context = browser.default_context(ContextOptions::default()).await?;
        let page = context.page().await?;
        page.goto(&format!("http://localhost:{port}/"), WaitUntil::Load)
            .await?;
        page.add_host_cookies(vec![Cookie::new("kept", "here").path("/")])
            .await?;
        if browser.protocol() == Protocol::Bidi && !browser.coverage().remote_host_cookies {
            let refused = context
                .add_cookies(vec![
                    Cookie::new("spread", "everywhere")
                        .domain("localhost")
                        .path("/"),
                ])
                .await
                .err()
                .context("a cookie for a bare host was taken and kept for every subdomain")?;
            ensure!(
                format!("{refused:#}").contains("Page::add_host_cookies"),
                "the refusal said {refused:#}"
            );
        }
        let on_host: String = page.evaluate("document.cookie").await?;
        page.goto(
            &format!("http://sub.localhost:{port}/second"),
            WaitUntil::Load,
        )
        .await?;
        let on_subdomain: String = page.evaluate("document.cookie").await?;
        ensure!(
            on_host.contains("kept=here") && !on_subdomain.contains("kept"),
            "localhost read {on_host:?} and sub.localhost read {on_subdomain:?}"
        );
        anyhow::Ok(())
    }
    .await;
    let closed = browser.close().await;
    checked.and(closed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local browser; run with --ignored"]
async fn chromium_keeps_host_cookies_over_bidi() -> Result<()> {
    host_cookies_stay_on_their_host(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local browser; run with --ignored"]
async fn firefox_keeps_host_cookies_over_bidi() -> Result<()> {
    host_cookies_stay_on_their_host(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local browser; run with --ignored"]
async fn webkit_keeps_host_cookies_over_bidi() -> Result<()> {
    host_cookies_stay_on_their_host(Engine::Webkit).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_keeps_host_cookies_over_classic() -> Result<()> {
    host_cookies_stay_on_their_host(Engine::Safari).await
}

async fn tap_everywhere(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let tapped = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.set_default_timeout(Duration::from_secs(10));
        taps(&page, &base, browser.coverage().touch).await
    }
    .await;
    let closed = browser.close().await;
    tapped?;
    closed
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_taps_over_bidi() -> Result<()> {
    tap_everywhere(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_taps_over_bidi() -> Result<()> {
    tap_everywhere(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_refuses_a_tap() -> Result<()> {
    tap_everywhere(Engine::Webkit).await
}

/// An action on a page too busy to answer ends soon after its timeout without
/// touching the page, and one that froze it mid-click ends with that click.
async fn actions_on_a_frozen_page(engine: Engine) -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(engine)).await?;
    let gave_up = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.goto(&format!("{base}/freeze"), WaitUntil::Load)
            .await?;
        page.set_default_timeout(Duration::from_secs(1));
        page.evaluate::<bool>("window.freeze(24000)").await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let press = page.locator("#press");
        let name = page.locator("#name");
        unanswered("click", Duration::from_secs(8), press.click()).await?;
        unanswered("fill", Duration::from_secs(8), name.fill("Ada")).await?;
        unanswered("read", Duration::from_secs(8), press.inner_text()).await?;

        page.set_default_timeout(Duration::from_secs(20));
        press.click().await.context("click once the page answers")?;
        let presses = page.locator("#presses").inner_text().await?;
        ensure!(presses == "1", "{presses} presses landed instead of 1");
        ensure!(
            name.input_value().await?.is_empty(),
            "the abandoned fill was typed"
        );

        let stall = page.locator("#stall");
        unanswered("stall", Duration::from_secs(36), stall.click()).await
    }
    .await;
    let closed = browser.close().await;
    gave_up?;
    closed
}

/// Require `action` to fail within `limit` because the browser did not answer.
async fn unanswered<Outcome>(
    what: &str,
    limit: Duration,
    action: impl Future<Output = Result<Outcome>>,
) -> Result<()> {
    let started = std::time::Instant::now();
    let error = action
        .await
        .err()
        .with_context(|| format!("{what} succeeded on a frozen page"))?;
    let took = started.elapsed();
    eprintln!("{what} gave up after {took:?}: {error:#}");
    ensure!(
        format!("{error:#}").contains("the browser did not answer") && took < limit,
        "{what} ended after {took:?}: {error:#}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_gives_up_on_a_frozen_page() -> Result<()> {
    actions_on_a_frozen_page(Engine::Chromium).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_gives_up_on_a_frozen_page() -> Result<()> {
    actions_on_a_frozen_page(Engine::Firefox).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_gives_up_on_a_frozen_page() -> Result<()> {
    actions_on_a_frozen_page(Engine::Webkit).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_gives_up_on_a_frozen_page() -> Result<()> {
    actions_on_a_frozen_page(Engine::Safari).await
}

/// Text that takes Safari longer to type than one command may take.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_types_a_long_text() -> Result<()> {
    install_tracing();
    let base = serve().await?;
    let browser = Browser::launch(launch_options(Engine::Safari)).await?;
    let typed = async {
        let page = browser
            .default_context(ContextOptions::default())
            .await?
            .page()
            .await?;
        page.goto(&format!("{base}/freeze"), WaitUntil::Load)
            .await?;
        let text = "onday ".repeat(600);
        let name = page.locator("#name");
        name.fill(&text).await?;
        let held = name.input_value().await?;
        ensure!(
            held == text,
            "{} of {} characters landed",
            held.len(),
            text.len()
        );
        Ok(())
    }
    .await;
    let closed = browser.close().await;
    typed?;
    closed
}
