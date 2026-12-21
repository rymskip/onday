//! The tools as an agent calls them: the built `onday_mcp` spoken to over stdio,
//! driving a real browser against a local fixture server.
//!
//! Needs real browsers, so the tests are ignored by default:
//! `cargo test -p onday_mcp --test tools -- --ignored`. The server reads
//! `ONDAY_CHROMIUM_EXECUTABLE`, `ONDAY_FIREFOX_EXECUTABLE` and `ONDAY_WEBKIT_DRIVER`
//! from the environment, as it does for an agent.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

const PLAIN: &str = "<!doctype html><title>Plain</title><h1>Plain page</h1>\
    <script>console.log('plain page loaded')</script>";

/// Two scrollers, one of each direction, and a button that says what clicked it.
const POINTER: &str = "<!doctype html><title>Pointer</title><style>\
    .scroller { width: 200px; height: 100px; overflow: auto }\
    .inside { width: 1000px; height: 1000px }</style>\
    <button id=tapped>Not tapped</button>\
    <div id=over class=scroller><div class=inside></div></div>\
    <div id=other class=scroller><div class=inside></div></div>\
    <script>tapped.addEventListener('pointerup', (event) => {\
    tapped.textContent = 'By ' + event.pointerType })</script>";

/// A page that is done as soon as it loads.
const STILL: &str = "<!doctype html><title>Still</title><h1>Order complete</h1>\
    <button data-testid=order-submit>Place order</button>\
    <p id=secret hidden>Members only</p>";

/// Content that comes 3 seconds in, twice the time a page takes to count as settled.
const LATE: &str = "<!doctype html><title>Late</title><p id=out>Loading</p>\
    <p id=waiting hidden>Shown at last</p>\
    <script>fetch('/slow').then((answer) => answer.text())\
    .then((text) => { out.textContent = text });\
    setTimeout(() => { waiting.hidden = false }, 5000)</script>";

/// Content a socket brings to a page that has been quiet for 4 seconds.
const PUSHED: &str = "<!doctype html><title>Pushed</title><p id=out>Connected</p>\
    <script>new WebSocket('ws://__SOCKET__').onmessage = (message) => {\
    out.textContent = message.data }</script>";

const BROKEN: &str = "<!doctype html><title>Broken</title><p id=out>Loading</p>\
    <script>fetch('/broken').then((answer) => {\
    if (!answer.ok) out.textContent = 'Could not load your orders' })</script>";

const THROWING: &str = "<!doctype html><title>Throwing</title>\
    <script>fetch('/slow').then(() => setTimeout(() => {\
    throw new Error('the cart is missing') }))</script>";

const LEAVING: &str = "<!doctype html><title>Leaving</title>\
    <script>fetch('/slow').then(() => { location.href = '__ELSEWHERE__/plain' })</script>";

/// Opens a tab that closes when it is told to.
const OPENER: &str = "<!doctype html><title>Opener</title>\
    <button id=open onclick=\"window.open('/popup')\">Open</button>";

const POPUP: &str = "<!doctype html><title>Popup</title>\
    <script>new BroadcastChannel('popup').onmessage = () => window.close()</script>";

/// Serve the fixture pages; answers the server's origin.
async fn serve() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the fixture server")?;
    let address = listener.local_addr().context("fixture address")?;
    let elsewhere = format!("http://localhost:{}", address.port());
    let socket = push_late().await?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (elsewhere, socket) = (elsewhere.clone(), socket.clone());
            tokio::spawn(async move {
                if let Err(error) = answer(stream, &elsewhere, &socket).await {
                    eprintln!("fixture request failed: {error:#}");
                }
            });
        }
    });
    Ok(format!("http://{address}"))
}

/// A WebSocket server that sends one message, 4 seconds after a page connects;
/// answers its address.
async fn push_late() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the socket server")?;
    let address = listener.local_addr().context("socket address")?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let pushed = async {
                    let mut socket = tokio_tungstenite::accept_async(stream).await?;
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    socket.send(Message::text("Pushed over a socket")).await?;
                    // Held open until the page goes.
                    while socket.next().await.transpose()?.is_some() {}
                    anyhow::Ok(())
                };
                if let Err(error) = pushed.await {
                    eprintln!("fixture socket ended: {error:#}");
                }
            });
        }
    });
    Ok(address.to_string())
}

async fn answer(mut stream: TcpStream, elsewhere: &str, socket: &str) -> Result<()> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = stream.read(&mut buffer).await.context("read a request")?;
        if read == 0 {
            return Ok(());
        }
        request.extend(buffer.iter().take(read));
    }
    let head = String::from_utf8_lossy(&request);
    let path = head.split_whitespace().nth(1).unwrap_or_default();
    if matches!(path, "/slow" | "/broken") {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    let html = "text/html; charset=utf-8";
    let (status, kind, body) = match path {
        "/plain" => ("200 OK", html, PLAIN.to_owned()),
        "/pointer" => ("200 OK", html, POINTER.to_owned()),
        "/opener" => ("200 OK", html, OPENER.to_owned()),
        "/popup" => ("200 OK", html, POPUP.to_owned()),
        "/still" => ("200 OK", html, STILL.to_owned()),
        "/late" => ("200 OK", html, LATE.to_owned()),
        "/pushed" => ("200 OK", html, PUSHED.replace("__SOCKET__", socket)),
        "/orders" => ("200 OK", html, BROKEN.to_owned()),
        "/throwing" => ("200 OK", html, THROWING.to_owned()),
        "/leaving" => ("200 OK", html, LEAVING.replace("__ELSEWHERE__", elsewhere)),
        "/slow" => ("200 OK", "text/plain", "Loaded late".to_owned()),
        "/broken" => (
            "500 Internal Server Error",
            "text/plain",
            "broken".to_owned(),
        ),
        _ => ("404 Not Found", "text/plain", "missing".to_owned()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .context("write a response")
}

/// What a tool answered.
#[derive(Debug)]
struct Answer {
    text: String,
    failed: bool,
}

impl Answer {
    /// The text of a call that must have succeeded.
    fn ok(self) -> Result<String> {
        ensure!(!self.failed, "the tool failed: {}", self.text);
        Ok(self.text)
    }
}

/// A running `onday_mcp` with a session directory of its own.
struct Server {
    client: RunningService<RoleClient, ()>,
    output: PathBuf,
}

impl Server {
    async fn start(name: &str, engine: &str) -> Result<Server> {
        let output = std::env::temp_dir().join(format!(
            "onday-tools-{name}-{engine}-{}",
            std::process::id()
        ));
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_onday_mcp"));
        command
            .args(["--session", "tools", "--engine", engine])
            .arg("--no-sandbox")
            .arg("--output-dir")
            .arg(&output);
        // Safari and MiniBrowser on macOS always open a window.
        if !(matches!(engine, "webkit" | "safari") && cfg!(target_os = "macos")) {
            command.arg("--headless");
        }
        let client =
            ().serve(TokioChildProcess::new(command).context("spawn onday_mcp")?)
                .await
                .context("open the MCP session")?;
        Ok(Server { client, output })
    }

    fn session_dir(&self) -> PathBuf {
        self.output.join("tools")
    }

    async fn call(&self, tool: &'static str, arguments: serde_json::Value) -> Result<Answer> {
        let arguments = arguments
            .as_object()
            .cloned()
            .context("tool arguments are an object")?;
        let result = self
            .client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
            .await
            .with_context(|| format!("call {tool}"))?;
        let text = result
            .content
            .iter()
            .filter_map(ContentBlock::as_text)
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Answer {
            text,
            failed: result.is_error == Some(true),
        })
    }

    /// Close the browser and the server, and delete the session directory.
    async fn stop(self) -> Result<()> {
        self.call("browser_close", serde_json::json!({}))
            .await?
            .ok()?;
        self.client.cancel().await.context("stop onday_mcp")?;
        std::fs::remove_dir_all(&self.output)
            .with_context(|| format!("delete {}", self.output.display()))
    }
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

/// Moving the session directory away leaves a session that works and logs to a
/// new directory at the old path.
async fn outlive_the_directory(server: &Server, base: &str) -> Result<()> {
    let plain = serde_json::json!({ "url": format!("{base}/plain") });
    server.call("browser_navigate", plain.clone()).await?.ok()?;
    let directory = server.session_dir();
    std::fs::rename(&directory, server.output.join("away")).context("move the directory away")?;

    let status = server
        .call("browser_status", serde_json::json!({}))
        .await?
        .ok()?;
    ensure!(
        status.contains("moved or deleted") && status.contains("Health: alive"),
        "status over a missing directory: {status}"
    );
    ensure!(!directory.exists(), "browser_status created the directory");

    let report = server.call("browser_navigate", plain).await?.ok()?;
    ensure!(report.contains("Plain page"), "report: {report}");
    ensure!(
        read(&directory.join("snapshots/latest.yml"))?.contains("Plain page"),
        "the snapshot was not saved"
    );
    let logged = onday::poll_until(
        || async {
            ["console.log", "network.log"].iter().all(|name| {
                read(&directory.join("logs").join(name)).is_ok_and(|log| log.contains("plain"))
            })
        },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await;
    ensure!(
        logged,
        "the page's console and requests did not reach the new logs"
    );
    let status = server
        .call("browser_status", serde_json::json!({}))
        .await?
        .ok()?;
    ensure!(
        !status.contains("moved or deleted") && status.contains("Lock holder pid"),
        "status over the new directory: {status}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn a_session_outlives_its_directory() -> Result<()> {
    let base = serve().await?;
    let server = Server::start("directory", "chromium").await?;
    let outcome = outlive_the_directory(&server, &base).await;
    let stopped = server.stop().await;
    outcome?;
    stopped
}

/// Wait until the page's `#over` and `#other` are scrolled as `expected`.
async fn scrolled(server: &Server, expected: &str) -> Result<()> {
    let holds = onday::poll_until(
        || async {
            let positions = serde_json::json!({ "function":
                "[over.scrollLeft, over.scrollTop, other.scrollLeft, other.scrollTop].map(Boolean).join()" });
            match server.call("browser_evaluate", positions).await {
                Ok(answer) => answer.text.contains(expected),
                Err(_) => false,
            }
        },
        Duration::from_secs(5),
        onday::Backoff::FAST,
    )
    .await;
    ensure!(holds, "the page never scrolled to {expected}");
    Ok(())
}

async fn scroll_and_tap(server: &Server, base: &str, touch: bool) -> Result<()> {
    let page = serde_json::json!({ "url": format!("{base}/pointer") });
    server.call("browser_navigate", page).await?.ok()?;

    let still = server
        .call(
            "browser_mouse_wheel",
            serde_json::json!({ "selector": "#over" }),
        )
        .await?;
    ensure!(
        still.failed && still.text.contains("delta_x or delta_y"),
        "a wheel turned by nothing: {still:?}"
    );
    let down = serde_json::json!({ "delta_y": 120, "selector": "#over" });
    server.call("browser_mouse_wheel", down).await?.ok()?;
    scrolled(server, "false,true,false,false").await?;
    // Without a target the pointer is still over the first scroller.
    let right = serde_json::json!({ "delta_x": 120 });
    server.call("browser_mouse_wheel", right).await?.ok()?;
    scrolled(server, "true,true,false,false").await?;

    let tap = serde_json::json!({ "selector": "#tapped" });
    let tapped = server.call("browser_tap", tap).await?;
    if touch {
        let report = tapped.ok()?;
        ensure!(report.contains("By touch"), "after a tap: {report}");
    } else {
        ensure!(
            tapped.failed && tapped.text.contains("has no touch input"),
            "a tap without touch input: {tapped:?}"
        );
    }
    Ok(())
}

async fn scrolls_and_taps(engine: &str, touch: bool) -> Result<()> {
    let base = serve().await?;
    let server = Server::start("pointer", engine).await?;
    let outcome = scroll_and_tap(&server, &base, touch).await;
    let stopped = server.stop().await;
    outcome?;
    stopped
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_scrolls_and_taps() -> Result<()> {
    scrolls_and_taps("chromium", true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_scrolls_and_taps() -> Result<()> {
    scrolls_and_taps("firefox", true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_scrolls_and_refuses_a_tap() -> Result<()> {
    scrolls_and_taps("webkit", false).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_scrolls_and_refuses_a_tap() -> Result<()> {
    scrolls_and_taps("safari", false).await
}

/// Open `path`, then wait on it; answers what the wait said and how long it took.
async fn wait_on(
    server: &Server,
    base: &str,
    path: &str,
    wait: serde_json::Value,
) -> Result<(Answer, Duration)> {
    let page = serde_json::json!({ "url": format!("{base}{path}") });
    server.call("browser_navigate", page).await?.ok()?;
    let started = Instant::now();
    let answer = server.call("browser_wait_for", wait).await?;
    Ok((answer, started.elapsed()))
}

/// `sees_loading` is whether the session sees the requests a page makes while it
/// loads. Where it does not, their failure cannot end a wait.
async fn wait_until_settled(server: &Server, base: &str, sees_loading: bool) -> Result<()> {
    // The timeout is 30 seconds, so an answer within this came early.
    let early = Duration::from_secs(if sees_loading { 10 } else { 20 });

    let (answer, took) = wait_on(
        server,
        base,
        "/still",
        serde_json::json!({ "text": "Order completed" }),
    )
    .await?;
    let report = answer.ok()?;
    ensure!(
        report.contains("is not on the page")
            && report.contains("text=\"Order complete\"")
            && report.contains("Title: Still")
            && report.contains("until_settled"),
        "text that never comes: {report}"
    );
    ensure!(took < early, "text that never comes took {took:?}");

    let submit = serde_json::json!({ "selector": "testid=submit-order" });
    let report = server.call("browser_wait_for", submit).await?.ok()?;
    ensure!(
        report.contains("testid=\"order-submit\""),
        "a testid that never comes: {report}"
    );

    // What is there but hidden may still be shown, so only the timeout ends it.
    let hidden = serde_json::json!({ "text": "Members only", "timeout": 4 });
    let answer = server.call("browser_wait_for", hidden).await?;
    ensure!(
        answer.failed && answer.text.contains("matches but is not visible"),
        "hidden text: {answer:?}"
    );

    for text in ["Loaded late", "Shown at last"] {
        let wait = serde_json::json!({ "text": text });
        let (answer, _) = wait_on(server, base, "/late", wait).await?;
        let report = answer.ok()?;
        ensure!(report.starts_with("Waited"), "{text}: {report}");
    }

    let pushed = serde_json::json!({ "text": "Pushed over a socket", "until_settled": false });
    let (answer, _) = wait_on(server, base, "/pushed", pushed).await?;
    let report = answer.ok()?;
    ensure!(report.starts_with("Waited"), "pushed text: {report}");

    let shown = serde_json::json!({ "text": "Could not load your orders" });
    let (answer, _) = wait_on(server, base, "/orders", shown).await?;
    let report = answer.ok()?;
    ensure!(report.starts_with("Waited"), "an awaited error: {report}");

    let still = serde_json::json!({ "url": format!("{base}/still") });
    server.call("browser_navigate", still).await?.ok()?;
    let fetch = serde_json::json!({ "function": "(fetch('/broken'), true)" });
    server.call("browser_evaluate", fetch).await?.ok()?;
    let total = serde_json::json!({ "text": "Total: 40" });
    let answer = server.call("browser_wait_for", total.clone()).await?;
    ensure!(
        answer.failed && answer.text.contains("/broken answered 500"),
        "a request that failed during the wait: {answer:?}"
    );

    let (answer, took) = wait_on(server, base, "/orders", total).await?;
    let told = if sees_loading {
        answer.failed && answer.text.contains("/broken answered 500")
    } else {
        !answer.failed && answer.text.contains("Could not load your orders")
    };
    ensure!(
        told && took < early,
        "a request made while loading failed: {answer:?} after {took:?}"
    );

    for (path, reason) in [
        ("/throwing", "the cart is missing"),
        ("/leaving", "http://localhost"),
    ] {
        let wait = serde_json::json!({ "text": "Total: 40" });
        let (answer, took) = wait_on(server, base, path, wait).await?;
        ensure!(
            answer.failed && answer.text.contains(reason) && answer.text.contains("### Page"),
            "{path}: {answer:?}"
        );
        ensure!(took < early, "{path} took {took:?}");
    }

    // A page too busy to answer does not hold a wait past its timeout.
    let still = serde_json::json!({ "url": format!("{base}/still") });
    server.call("browser_navigate", still).await?.ok()?;
    let freeze = serde_json::json!({ "function": "(setTimeout(() => {\
        const end = Date.now() + 20000; while (Date.now() < end) {} }, 200), true)" });
    server.call("browser_evaluate", freeze).await?.ok()?;
    let started = Instant::now();
    let wait = serde_json::json!({ "text": "Total: 40", "timeout": 2 });
    let answer = server.call("browser_wait_for", wait).await?;
    let took = started.elapsed();
    ensure!(
        answer.failed
            && answer.text.contains("the browser did not answer")
            && took < Duration::from_secs(15),
        "a frozen page: {answer:?} after {took:?}"
    );
    Ok(())
}

async fn waits_until_settled(engine: &str, sees_loading: bool) -> Result<()> {
    let base = serve().await?;
    let server = Server::start("settled", engine).await?;
    let outcome = wait_until_settled(&server, &base, sees_loading).await;
    let stopped = server.stop().await;
    outcome?;
    stopped
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_waits_until_settled() -> Result<()> {
    waits_until_settled("chromium", true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_waits_until_settled() -> Result<()> {
    waits_until_settled("firefox", true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a WebKit build's minidriver or WebKitGTK; run with --ignored"]
async fn webkit_waits_until_settled() -> Result<()> {
    waits_until_settled("webkit", true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_waits_until_settled() -> Result<()> {
    waits_until_settled("safari", false).await
}

/// The tab listing, once `holds` is true of it.
async fn tabs_when(server: &Server, holds: fn(&str) -> bool) -> Result<String> {
    let started = Instant::now();
    loop {
        let list = serde_json::json!({ "action": "list" });
        let listing = server.call("browser_tabs", list).await?.ok()?;
        if holds(&listing) {
            return Ok(listing);
        }
        ensure!(
            started.elapsed() < Duration::from_secs(10),
            "the tabs stayed: {listing}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A tab the page closes moves the ones listed after it, and the current tab
/// stays the one that was selected.
async fn keep_the_tab(server: &Server, base: &str) -> Result<()> {
    let opener = serde_json::json!({ "url": format!("{base}/opener") });
    server.call("browser_navigate", opener).await?.ok()?;
    let open = serde_json::json!({ "selector": "#open" });
    server.call("browser_click", open).await?.ok()?;
    tabs_when(server, |listing| listing.contains("/popup")).await?;
    for path in ["/still", "/plain"] {
        let tab = serde_json::json!({ "action": "new", "url": format!("{base}{path}") });
        server.call("browser_tabs", tab).await?.ok()?;
    }
    let listing = tabs_when(server, |_| true).await?;
    let still = listing
        .lines()
        .position(|tab| tab.ends_with("/still"))
        .context("no tab on /still")?;
    let select = serde_json::json!({ "action": "select", "index": still });
    server.call("browser_tabs", select).await?.ok()?;

    let close = serde_json::json!({ "function": "new BroadcastChannel('popup').postMessage('')" });
    server.call("browser_evaluate", close).await?;
    let listing = tabs_when(server, |listing| !listing.contains("/popup")).await?;
    ensure!(
        listing
            .lines()
            .any(|tab| tab.starts_with('*') && tab.ends_with("/still")),
        "the current tab moved: {listing}"
    );
    let snapshot = server
        .call("browser_snapshot", serde_json::json!({}))
        .await?
        .ok()?;
    ensure!(
        snapshot.contains("Order complete"),
        "the tools moved to another tab: {snapshot}"
    );
    Ok(())
}

async fn keeps_its_tab(engine: &str) -> Result<()> {
    let base = serve().await?;
    let server = Server::start("tabs", engine).await?;
    let outcome = keep_the_tab(&server, &base).await;
    let stopped = server.stop().await;
    outcome?;
    stopped
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Chrome; run with --ignored"]
async fn chromium_keeps_its_tab() -> Result<()> {
    keeps_its_tab("chromium").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Firefox; run with --ignored"]
async fn firefox_keeps_its_tab() -> Result<()> {
    keeps_its_tab("firefox").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Safari with Allow Remote Automation on; run with --ignored"]
async fn safari_keeps_its_tab() -> Result<()> {
    keeps_its_tab("safari").await
}
