//! A running browser: its driver, its WebDriver session and the protocol it speaks.

use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use thirtyfour::bidi::modules::browser::CreateUserContext;
use thirtyfour::manager::{BrowserKind, WebDriverManager};
use thirtyfour::{Capabilities, WebDriver, WindowHandle};
use tokio::process::Child;

use crate::channel::{BidiChannel, Health, Liveness};
use crate::context::{BrowserContext, ContextOptions};
use crate::engine::Engine;
use crate::events::EventHub;
use crate::launch::{Coverage, DriverSource, LaunchOptions, Protocol};
use crate::page::DEFAULT_TIMEOUT;
use crate::poll::{Backoff, poll_until};

/// One WebDriver session and, when negotiated, its BiDi connection.
pub(crate) struct Session {
    pub(crate) driver: WebDriver,
    pub(crate) bidi: Option<BidiChannel>,
    pub(crate) hub: Option<Arc<EventHub>>,
    pub(crate) coverage: Coverage,
    liveness: Arc<Liveness>,
    /// The Classic window commands currently target; held for a page operation.
    pub(crate) classic_window: tokio::sync::Mutex<Option<WindowHandle>>,
    /// The window the driver opened the session on.
    pub(crate) first_window: WindowHandle,
    endpoint: Endpoint,
    after_quit: AfterQuit,
}

/// What is left running once the driver has ended the session.
enum AfterQuit {
    /// The driver quits the browser with the session.
    Nothing,
    /// safaridriver closes the session's windows and leaves its Safari running.
    AutomationSafari,
}

impl Session {
    async fn open(endpoint: Endpoint, engine: Engine, caps: &Capabilities) -> Result<Session> {
        let driver = match &endpoint {
            Endpoint::Managed(manager) => manager
                .launch(caps.clone())
                .await
                .context("start a session through the driver manager")?,
            Endpoint::Url(url) => WebDriver::new(url.as_str(), caps.clone())
                .await
                .with_context(|| format!("start a session at {url}"))?,
            Endpoint::Spawned(process) => WebDriver::new(process.url.as_str(), caps.clone())
                .await
                .with_context(|| format!("start a session at {}", process.url))?,
        };
        let after_quit = match (engine, &endpoint) {
            (Engine::Safari, Endpoint::Managed(_) | Endpoint::Spawned(_)) => {
                AfterQuit::AutomationSafari
            }
            (Engine::Safari, Endpoint::Url(_))
            | (Engine::Chromium | Engine::Firefox | Engine::Webkit, _) => AfterQuit::Nothing,
        };
        let liveness = Liveness::new(driver.clone());
        let offered = driver
            .handle()
            .capabilities()
            .get("webSocketUrl")
            .is_some_and(|url| url.is_string());
        let bidi = if offered {
            match driver.bidi().await {
                Ok(bidi) => Some(BidiChannel::new(bidi, liveness.clone())),
                Err(error) => {
                    tracing::warn!(
                        "the driver offered BiDi but the connection failed; using Classic: {error}"
                    );
                    None
                }
            }
        } else {
            None
        };
        if bidi.is_none() && engine == Engine::Firefox {
            if let Err(error) = driver.quit().await {
                tracing::warn!("closing the Firefox that offered no BiDi failed: {error}");
            }
            bail!(
                "geckodriver offered no WebDriver BiDi connection; onday drives Firefox over BiDi only"
            );
        }
        if bidi.is_some() && engine == Engine::Chromium {
            // A driver that keeps its mapper somewhere else has no log to remove.
            if let Err(error) = crate::mapper::silence_log(&driver).await {
                tracing::warn!("the BiDi mapper tab keeps its log: {error:#}");
            }
        }
        let coverage = Coverage::of(
            engine,
            if bidi.is_some() {
                Protocol::Bidi
            } else {
                Protocol::Classic
            },
        );
        let hub = match &bidi {
            Some(bidi) => Some(
                EventHub::start(bidi.clone(), coverage)
                    .await
                    .context("start BiDi event routing")?,
            ),
            None => None,
        };
        let window = driver
            .window()
            .await
            .context("read the initial window handle")?;
        Ok(Session {
            driver,
            bidi,
            hub,
            coverage,
            liveness,
            classic_window: tokio::sync::Mutex::new(Some(window.clone())),
            first_window: window,
            endpoint,
            after_quit,
        })
    }

    pub(crate) fn protocol(&self) -> Protocol {
        if self.bidi.is_some() {
            Protocol::Bidi
        } else {
            Protocol::Classic
        }
    }

    /// End the session, then stop a driver process onday spawned for it and a
    /// Safari the driver left running. A browser that is already gone only has
    /// its driver released.
    pub(crate) async fn quit(&self) -> Result<()> {
        let quit = match self.liveness.gone() {
            Some(reason) => self.release(&reason),
            None => match self.end_session().await {
                Ok(()) => Ok(()),
                Err(error) => match self.liveness.probe().await {
                    Health::Gone(reason) => {
                        tracing::warn!(
                            "ending the session of a vanished browser failed: {error:#}"
                        );
                        self.release(&reason)
                    }
                    Health::Alive | Health::Unresponsive => Err(error),
                },
            },
        };
        if let Endpoint::Spawned(process) = &self.endpoint {
            let child = process
                .child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(mut child) = child {
                child.start_kill().context("stop the driver process")?;
                child.wait().await.context("reap the driver process")?;
            }
        }
        let left = match self.after_quit {
            AfterQuit::Nothing => Ok(()),
            AfterQuit::AutomationSafari => crate::safari::quit_automation_instance().await,
        };
        match (quit, left) {
            (Err(error), Err(left)) => {
                tracing::warn!("quitting the automation Safari failed too: {left:#}");
                Err(error)
            }
            (quit, left) => quit.and(left),
        }
    }

    async fn end_session(&self) -> Result<()> {
        tracing::debug!("ending the WebDriver session");
        match tokio::time::timeout(DEFAULT_TIMEOUT, self.driver.clone().quit()).await {
            Ok(ended) => ended.context("end the WebDriver session"),
            Err(_) => Err(anyhow!(
                "the driver did not end the session within {DEFAULT_TIMEOUT:?}"
            )),
        }
    }

    /// Give up a session whose browser is gone without asking the driver to end it.
    /// The driver process stops once the last handle to the session drops.
    fn release(&self, reason: &str) -> Result<()> {
        tracing::info!("releasing the session of a vanished browser: {reason}");
        self.driver
            .clone()
            .leak()
            .context("release the vanished browser's session")
    }
}

/// A driver process onday spawned itself.
pub(crate) struct SpawnedDriver {
    url: String,
    child: Mutex<Option<Child>>,
}

pub(crate) enum Endpoint {
    Managed(Arc<WebDriverManager>),
    Url(String),
    Spawned(SpawnedDriver),
}

pub(crate) struct BrowserInner {
    pub(crate) engine: Engine,
    pub(crate) options: LaunchOptions,
    pub(crate) caps: Capabilities,
    pub(crate) primary: Arc<Session>,
}

impl BrowserInner {
    /// Another session with its own driver: some drivers (geckodriver) hold one session each.
    pub(crate) async fn open_session(&self) -> Result<Session> {
        let endpoint = endpoint_for(&self.options).await?;
        Session::open(endpoint, self.engine, &self.caps).await
    }
}

/// A launched browser.
#[derive(Clone)]
pub struct Browser {
    pub(crate) inner: Arc<BrowserInner>,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Browser")
            .field("engine", &self.inner.engine)
            .field("protocol", &self.protocol())
            .finish()
    }
}

impl Browser {
    /// Start a browser as described by `options`.
    pub async fn launch(options: LaunchOptions) -> Result<Browser> {
        let engine = options.engine;
        let caps = engine.capabilities(&options)?;
        let endpoint = endpoint_for(&options).await?;
        let primary = Session::open(endpoint, engine, &caps)
            .await
            .with_context(|| format!("launch {engine}"))?;
        if let (Some((width, height)), true) = (options.window_size, engine != Engine::Chromium) {
            primary
                .driver
                .set_window_rect(0, 0, width, height)
                .await
                .context("size the browser window")?;
        }
        Ok(Browser {
            inner: Arc::new(BrowserInner {
                engine,
                options,
                caps,
                primary: Arc::new(primary),
            }),
        })
    }

    pub fn engine(&self) -> Engine {
        self.inner.engine
    }

    pub fn protocol(&self) -> Protocol {
        self.inner.primary.protocol()
    }

    /// What this browser's sessions can do beyond what every driver offers.
    pub fn coverage(&self) -> Coverage {
        self.inner.primary.coverage
    }

    pub fn options(&self) -> &LaunchOptions {
        &self.inner.options
    }

    pub(crate) fn driver(&self) -> &WebDriver {
        &self.inner.primary.driver
    }

    /// Chromium's remote-debugging address (`host:port`), for a tool that attaches
    /// over the DevTools protocol; `None` for other engines.
    pub fn debugger_address(&self) -> Option<String> {
        self.driver()
            .handle()
            .capabilities()
            .get("goog:chromeOptions")
            .and_then(|options| options.get("debuggerAddress"))
            .and_then(|address| address.as_str())
            .map(str::to_string)
    }

    /// Whether the browser still answers, probed over WebDriver Classic within
    /// [`PROBE_TIMEOUT`](crate::channel::PROBE_TIMEOUT).
    pub async fn health(&self) -> Health {
        self.inner.primary.liveness.probe().await
    }

    /// Why the browser is gone, if a command or probe already found out. Never
    /// contacts the browser.
    pub fn gone(&self) -> Option<String> {
        self.inner.primary.liveness.gone()
    }

    /// The context the browser started with (its default profile).
    pub async fn default_context(&self, options: ContextOptions) -> Result<BrowserContext> {
        BrowserContext::open(
            self.inner.clone(),
            self.inner.primary.clone(),
            None,
            false,
            options,
        )
        .await
    }

    /// A fresh, isolated context: a BiDi user context where the driver has them,
    /// otherwise a new session, with a browser of its own where the driver
    /// launches one per session.
    pub async fn new_context(&self, options: ContextOptions) -> Result<BrowserContext> {
        match &self.inner.primary.bidi {
            Some(bidi) if self.inner.primary.coverage.user_contexts => {
                let user_context = bidi.send(CreateUserContext::default()).await?.user_context;
                BrowserContext::open(
                    self.inner.clone(),
                    self.inner.primary.clone(),
                    Some(user_context),
                    false,
                    options,
                )
                .await
            }
            _ if !self.inner.primary.coverage.extra_contexts => bail!(
                "{} allows one automation session per machine, so this browser has no room for \
                 another context",
                self.inner.engine
            ),
            _ => {
                let session = Arc::new(self.inner.open_session().await?);
                BrowserContext::open(self.inner.clone(), session, None, true, options).await
            }
        }
    }

    /// End the session and stop any driver onday started, and the Safari a local
    /// safaridriver launched for it.
    pub async fn close(&self) -> Result<()> {
        self.inner.primary.quit().await
    }
}

async fn endpoint_for(options: &LaunchOptions) -> Result<Endpoint> {
    if let DriverSource::Remote(url) = &options.driver {
        return Ok(Endpoint::Url(url.clone()));
    }
    let kind = match options.engine {
        Engine::Chromium => BrowserKind::Chrome,
        Engine::Firefox => BrowserKind::Firefox,
        Engine::Safari => BrowserKind::Safari,
        Engine::Webkit => {
            let binary = match &options.driver {
                DriverSource::Binary(path) => path.clone(),
                DriverSource::Managed | DriverSource::Remote(_) if cfg!(target_os = "macos") => {
                    crate::install::cached_minidriver()?.with_context(|| {
                        format!(
                            "webkit on macOS runs minidriver from a WebKit build: download one from \
                             https://webkit.org/build-archives/ and unpack it in {} as webkit-<build>, \
                             pass the path of its Release/minidriver, or use the safari engine",
                            crate::install::drivers_dir().display()
                        )
                    })?
                }
                DriverSource::Managed | DriverSource::Remote(_) => find_on_path("WebKitWebDriver").context(
                    "webkit needs WebKitWebDriver (install WebKitGTK's webdriver package or pass a driver path)",
                )?,
            };
            return Ok(Endpoint::Spawned(
                spawn_driver(&binary, options.driver_log.as_deref()).await?,
            ));
        }
    };
    let mut builder = crate::install::manager_for(options.engine)
        .on_status(|status| tracing::debug!("driver manager: {status:?}"));
    if let DriverSource::Binary(path) = &options.driver {
        builder = builder.driver_binary(kind, path.clone());
    }
    if let Some(path) = &options.driver_log {
        let file = open_log(path)?;
        builder = builder.on_driver_log(move |line| {
            let mut file = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Err(error) = writeln!(file, "[{}] {}", line.stream, line.line) {
                tracing::debug!("writing the driver log failed: {error}");
            }
        });
    }
    Ok(Endpoint::Managed(builder.build()))
}

fn open_log(path: &Path) -> Result<Arc<Mutex<std::fs::File>>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open driver log {}", path.display()))?;
    Ok(Arc::new(Mutex::new(file)))
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

async fn spawn_driver(binary: &Path, log: Option<&Path>) -> Result<SpawnedDriver> {
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .context("pick a free port for the driver")?
        .port();
    let (stdout, stderr) = match log {
        Some(path) => {
            let file = open_log(path)?;
            let file = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let out = file.try_clone().context("share the driver log")?;
            let err = file.try_clone().context("share the driver log")?;
            (Stdio::from(out), Stdio::from(err))
        }
        None => (Stdio::null(), Stdio::null()),
    };
    let child = tokio::process::Command::new(binary)
        .arg(format!("--port={port}"))
        .stdout(stdout)
        .stderr(stderr)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawn {}", binary.display()))?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listening = poll_until(
        || async { tokio::net::TcpStream::connect(address).await.is_ok() },
        Duration::from_secs(15),
        Backoff::SERVICE,
    )
    .await;
    if !listening {
        bail!(
            "{} did not start listening on port {port}",
            binary.display()
        );
    }
    Ok(SpawnedDriver {
        url: format!("http://127.0.0.1:{port}"),
        child: Mutex::new(Some(child)),
    })
}
