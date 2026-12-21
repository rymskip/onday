//! The tools as an agent calls them: the built `onday_mcp` spoken to over stdio,
//! driving a real browser against a local fixture server.
//!
//! Needs real browsers, so the tests are ignored by default:
//! `cargo test -p onday_mcp --test tools -- --ignored`. The server reads
//! `ONDAY_CHROMIUM_EXECUTABLE`, `ONDAY_FIREFOX_EXECUTABLE` and `ONDAY_WEBKIT_DRIVER`
//! from the environment, as it does for an agent.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PLAIN: &str = "<!doctype html><title>Plain</title><h1>Plain page</h1>\
    <script>console.log('plain page loaded')</script>";

/// Serve the fixture pages; answers the server's origin.
async fn serve() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the fixture server")?;
    let address = listener.local_addr().context("fixture address")?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                if let Err(error) = answer(stream).await {
                    eprintln!("fixture request failed: {error:#}");
                }
            });
        }
    });
    Ok(format!("http://{address}"))
}

async fn answer(mut stream: TcpStream) -> Result<()> {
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
    let (status, kind, body) = match head.split_whitespace().nth(1) {
        Some("/plain") => ("200 OK", "text/html; charset=utf-8", PLAIN),
        _ => ("404 Not Found", "text/plain", "missing"),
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
            .args(["--session", "tools", "--engine", engine, "--headless"])
            .arg("--no-sandbox")
            .arg("--output-dir")
            .arg(&output);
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
        std::time::Duration::from_secs(5),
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
