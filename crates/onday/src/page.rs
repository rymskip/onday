//! A page (tab): navigation, scripting, input, screenshots, events and dialogs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thirtyfour::bidi::modules::browser::{
    ClientWindowState, GetClientWindows, SetClientWindowState,
};
use thirtyfour::bidi::modules::browsing_context::{
    Activate, Close, GetTree, HandleUserPrompt, Navigate, ReadinessState, Reload, SetViewport,
    TraverseHistory, Viewport,
};
use thirtyfour::bidi::modules::network::{AddIntercept, InterceptPhase, RemoveIntercept};
use thirtyfour::bidi::modules::script::{GetRealms, Target};
use thirtyfour::bidi::{BidiError, BrowsingContextId, ClientWindowId, Empty};
use thirtyfour::error::{WebDriverError, WebDriverErrorInner};
use thirtyfour::{WebDriver, WebElement, WindowHandle};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::channel::{BidiChannel, classic, is_unanswered};
use crate::context::{BrowserContext, ContextInner};
use crate::cookie::Cookie;
use crate::engine::Engine;
use crate::events::{
    ConsoleMessage, Dialog, DialogPolicy, Header, LoadPhase, NavigationState, NetworkEntry,
    PageEvents,
};
use crate::frame::{Frame, FrameRegistry, FrameTarget};
use crate::hooks::AppHooks;
use crate::js;
use crate::keys::{Chord, key_value, parse_chord};
use crate::launch::{PageLoadStrategy, Protocol};
use crate::locator::Locator;
use crate::navigation::NavigationWatch;
use crate::poll::{Backoff, poll_until};
use crate::proto::{
    CallFunction, CallResult, CaptureScreenshot, CdpMethod, GetCdpSession, KeyAction, LocalValue,
    PerformActions, PointerAction, PointerKind, PointerParameters, RemoteValue, ScreenshotClip,
    SendCdpCommand, SetFiles, SharedRef, SourceActions, WheelAction,
};
use crate::route::RouteHandler;
use crate::shot::{PixelEdges, crop};

/// Default budget for actions and waits.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The window's outer size, its layout viewport, and how much of that
/// viewport sits inside the window on screen, all in CSS pixels.
#[derive(Deserialize)]
struct WindowFit {
    layout: (u32, u32),
    outer: (u32, u32),
    shown: (u32, u32),
}

impl WindowFit {
    /// How far the window falls short of showing its viewport on each axis.
    fn shortfall(&self) -> (u32, u32) {
        (
            self.layout.0.saturating_sub(self.shown.0),
            self.layout.1.saturating_sub(self.shown.1),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PageTarget {
    Bidi(BrowsingContextId),
    Classic(WindowHandle),
}

/// Where a pointer at an element's centre lands, and whether the element receives it.
#[derive(Debug, Deserialize)]
pub(crate) struct Hit {
    pub(crate) ok: bool,
    pub(crate) reason: String,
    #[serde(rename = "x")]
    pub(crate) horizontal: i64,
    #[serde(rename = "y")]
    pub(crate) vertical: i64,
    pub(crate) outside: bool,
}

/// An element and a point of it, in its frame's viewport and in the top-level one.
/// Drivers map a frame's coordinates unreliably: Classic ones disagree on which
/// viewport they mean, and Firefox over BiDi drops the transforms around an
/// in-process frame. So Classic moves are offset from this element, which the
/// spec pins down, and BiDi moves are carried into the top-level viewport.
#[derive(Clone, Copy)]
pub(crate) struct Anchor<'a> {
    pub(crate) element: &'a ElementRef,
    pub(crate) local: (i64, i64),
    pub(crate) top: (i64, i64),
}

/// What a pointer move's coordinates are measured in.
#[derive(Clone, Copy)]
pub(crate) enum PointerOrigin<'a> {
    /// The top-level viewport.
    Viewport,
    /// The viewport of the anchor's frame.
    Element(Anchor<'a>),
}

impl PointerOrigin<'_> {
    fn frame(&self) -> Frame {
        match self {
            PointerOrigin::Viewport => Frame::top(),
            PointerOrigin::Element(anchor) => anchor.element.frame.clone(),
        }
    }

    /// `actions`, measured from this origin, in the top-level viewport.
    fn to_top_level(self, actions: Vec<PointerAction>) -> Result<Vec<PointerAction>> {
        match self {
            PointerOrigin::Viewport => Ok(actions),
            PointerOrigin::Element(anchor) => actions
                .into_iter()
                .map(|action| to_top_level(action, anchor))
                .collect(),
        }
    }
}

/// Carry a move measured in `anchor`'s frame into the top-level viewport, by the
/// offset `anchor` places that frame at.
fn to_top_level(action: PointerAction, anchor: Anchor<'_>) -> Result<PointerAction> {
    let PointerAction::Move {
        horizontal,
        vertical,
        origin,
    } = action
    else {
        return Ok(action);
    };
    let shift = |local: i64, anchor_local: i64, anchor_top: i64| {
        anchor_top
            .checked_sub(anchor_local)
            .and_then(|offset| local.checked_add(offset))
            .ok_or_else(|| {
                anyhow!("pointer move ({horizontal}, {vertical}) overflows the viewport")
            })
    };
    Ok(PointerAction::Move {
        horizontal: shift(horizontal, anchor.local.0, anchor.top.0)?,
        vertical: shift(vertical, anchor.local.1, anchor.top.1)?,
        origin,
    })
}

/// Where a click lands: `(x, y)` measured from `origin`.
pub(crate) struct ClickPoint<'a> {
    pub(crate) origin: PointerOrigin<'a>,
    pub(crate) horizontal: i64,
    pub(crate) vertical: i64,
}

/// A DOM element and the frame whose scripts can use it.
#[derive(Debug, Clone)]
pub(crate) struct ElementRef {
    pub(crate) frame: Frame,
    handle: Handle,
}

/// An element handle in the page's protocol, valid in its own frame only.
#[derive(Debug, Clone)]
enum Handle {
    Bidi(String),
    Classic(WebElement),
}

/// The JavaScript world a BiDi call runs in. Node references cross between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum World {
    /// The page's own globals, for a caller's script.
    Page,
    /// onday's sandbox, which the page's scripts cannot see or disturb.
    Runtime,
}

const RUNTIME_SANDBOX: &str = "onday";

/// The name of onday's sandbox in a frame after `renewals` replacements.
fn runtime_sandbox(renewals: u32) -> String {
    match renewals {
        0 => RUNTIME_SANDBOX.to_string(),
        renewed => format!("{RUNTIME_SANDBOX}-{renewed}"),
    }
}

/// How long a frame may take to report its document again after a Runtime restart.
const FRAME_REPORT: Duration = Duration::from_secs(5);

/// Whether a BiDi call failed with the driver's error `code`.
fn driver_error(error: &anyhow::Error, code: &str) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<BidiError>()
            .is_some_and(|bidi| bidi.error == code)
    })
}

/// Whether a call failed because the driver lost the sandbox it was sent to.
/// chromedriver can come to answer every call into onday's sandbox in a frame
/// with an internal assertion (seen on Stripe's card fields) while a sandbox
/// under another name in the same frame works.
fn lost_sandbox(error: &anyhow::Error) -> bool {
    driver_error(error, "unknown error")
}

/// Where a selector resolved in one frame continues.
#[derive(Debug)]
pub(crate) enum Resolution {
    Elements(Vec<ElementRef>),
    /// The chain stepped into these frames; `rest` resolves inside them.
    Enter {
        frames: Vec<ElementRef>,
        rest: String,
    },
    /// A ref handed out by the frame with this prefix.
    Frame {
        prefix: String,
        rest: String,
    },
}

/// One entry of the tagged array the runtime's `resolve` returns.
enum Resolved {
    Text(String),
    Element(ElementRef),
}

impl Resolution {
    fn parse(items: Vec<Resolved>) -> Result<Resolution> {
        let mut items = items.into_iter();
        let mut text = |what: &str| match items.next() {
            Some(Resolved::Text(text)) => Ok(text),
            _ => Err(anyhow!("the page runtime's resolution lacks its {what}")),
        };
        let tag = text("tag")?;
        let resolution = match tag.as_str() {
            "elements" => Resolution::Elements(elements(items)?),
            "enter" => {
                let rest = text("remaining selector")?;
                Resolution::Enter {
                    frames: elements(items)?,
                    rest,
                }
            }
            "frame" => Resolution::Frame {
                prefix: text("frame prefix")?,
                rest: text("remaining selector")?,
            },
            other => bail!("unknown resolution {other:?} from the page runtime"),
        };
        Ok(resolution)
    }
}

fn elements(items: impl Iterator<Item = Resolved>) -> Result<Vec<ElementRef>> {
    items
        .map(|item| match item {
            Resolved::Element(element) => Ok(element),
            Resolved::Text(text) => Err(anyhow!("expected an element, got {text:?}")),
        })
        .collect()
}

/// An argument passed into page scripts.
#[derive(Debug, Clone)]
pub(crate) enum JsArg {
    Str(String),
    Bool(bool),
    Int(i64),
    Num(f64),
    Null,
    Strs(Vec<String>),
    El(ElementRef),
}

impl JsArg {
    fn to_local(&self) -> Result<LocalValue> {
        Ok(match self {
            JsArg::Str(value) => LocalValue::String {
                value: value.clone(),
            },
            JsArg::Bool(value) => LocalValue::Boolean { value: *value },
            JsArg::Int(value) => LocalValue::Number {
                value: serde_json::Number::from(*value),
            },
            JsArg::Num(value) => LocalValue::Number {
                value: finite(*value)?,
            },
            JsArg::Null => LocalValue::Null,
            JsArg::Strs(values) => LocalValue::Array {
                value: values
                    .iter()
                    .map(|value| LocalValue::String {
                        value: value.clone(),
                    })
                    .collect(),
            },
            JsArg::El(ElementRef {
                handle: Handle::Bidi(shared_id),
                ..
            }) => LocalValue::Shared(SharedRef {
                shared_id: shared_id.clone(),
            }),
            JsArg::El(ElementRef {
                handle: Handle::Classic(_),
                ..
            }) => {
                bail!("a Classic element handle cannot cross into a BiDi call")
            }
        })
    }

    fn to_classic(&self) -> Result<serde_json::Value> {
        match self {
            JsArg::Str(value) => serde_json::to_value(value).context("serialize script argument"),
            JsArg::Bool(value) => serde_json::to_value(value).context("serialize script argument"),
            JsArg::Int(value) => serde_json::to_value(value).context("serialize script argument"),
            JsArg::Num(value) => Ok(serde_json::Value::Number(finite(*value)?)),
            JsArg::Null => serde_json::to_value(()).context("serialize script argument"),
            JsArg::Strs(values) => {
                serde_json::to_value(values).context("serialize script argument")
            }
            JsArg::El(ElementRef {
                handle: Handle::Classic(element),
                ..
            }) => element.to_json().context("serialize element argument"),
            JsArg::El(ElementRef {
                handle: Handle::Bidi(_),
                ..
            }) => {
                bail!("a BiDi element handle cannot cross into a Classic call")
            }
        }
    }
}

/// When a navigation counts as finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaitUntil {
    /// The new document has been committed.
    Commit,
    /// `DOMContentLoaded` fired.
    DomContentLoaded,
    /// `load` fired.
    #[default]
    Load,
    /// The app's [`AppHooks::ready_script`] holds; falls back to `Load` without one.
    Ready,
}

/// Mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Middle,
    Right,
}

impl MouseButton {
    fn code(self) -> u8 {
        match self {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        }
    }
}

/// What to capture.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScreenshotOptions {
    /// The whole scrollable document rather than the viewport, where
    /// [`Coverage::full_page_screenshots`](crate::Coverage::full_page_screenshots) allows it.
    pub full_page: bool,
}

/// A tab's own state. Its context tracks this, never the [`Page`], so the two do
/// not keep each other alive.
pub(crate) struct PageInner {
    pub(crate) target: PageTarget,
    pub(crate) events: Arc<PageEvents>,
    frames: FrameRegistry,
    /// Per frame, how many times its sandbox was replaced (see [`lost_sandbox`]).
    sandboxes: Mutex<HashMap<BrowsingContextId, u32>>,
    /// Whether the driver answers `goog:cdp` commands, learned on first use.
    devtools: OnceLock<bool>,
    timeout: Mutex<Duration>,
    /// Where the mouse was last moved, in the top-level viewport.
    mouse: Mutex<(i64, i64)>,
    closed: AtomicBool,
    /// The task draining the page's capture to live receivers (see [`Page::pump_capture`]).
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl PageInner {
    fn lock_mouse(&self) -> std::sync::MutexGuard<'_, (i64, i64)> {
        self.mouse
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn lock_pump(&self) -> std::sync::MutexGuard<'_, Option<JoinHandle<()>>> {
        self.pump
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A tab in a [`BrowserContext`](crate::BrowserContext).
#[derive(Clone)]
pub struct Page {
    pub(crate) context: Arc<ContextInner>,
    pub(crate) inner: Arc<PageInner>,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("target", &self.inner.target)
            .finish()
    }
}

/// Two handles are equal when they are on the same tab.
impl PartialEq for Page {
    fn eq(&self, other: &Self) -> bool {
        self.inner.target == other.inner.target
    }
}

impl Eq for Page {}

#[derive(Debug, Deserialize)]
struct Drained {
    console: Vec<CapturedConsole>,
    network: Vec<CapturedRequest>,
}

#[derive(Debug, Deserialize)]
struct CapturedConsole {
    level: String,
    text: String,
    time: u64,
    #[serde(default)]
    leaving: bool,
    #[serde(default)]
    uncaught: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapturedRequest {
    method: String,
    url: String,
    status: Option<u16>,
    error: Option<String>,
    duration_ms: u64,
    time: u64,
    /// `fetch` or `xmlhttprequest`.
    initiator: String,
    /// The response's headers, as far as the page may read them.
    #[serde(default)]
    headers: Vec<Header>,
    #[serde(default)]
    leaving: bool,
}

impl Page {
    pub(crate) async fn attach(context: Arc<ContextInner>, target: PageTarget) -> Result<Page> {
        let events = PageEvents::new(context.options.dialog_policy);
        if let (PageTarget::Bidi(id), Some(hub)) = (&target, &context.session.hub) {
            hub.register(id.clone(), &events);
        }
        let page = Page {
            context,
            inner: Arc::new(PageInner {
                target,
                events,
                frames: FrameRegistry::default(),
                sandboxes: Mutex::new(HashMap::new()),
                devtools: OnceLock::new(),
                timeout: Mutex::new(DEFAULT_TIMEOUT),
                mouse: Mutex::new((0, 0)),
                closed: AtomicBool::new(false),
                pump: Mutex::new(None),
            }),
        };
        match page.context.options.viewport {
            Some((width, height)) => page.set_viewport(width, height).await?,
            None if page.context.browser.engine.hit_tests_input_at_the_window() => {
                page.fit_window_to_layout().await?;
            }
            None => {}
        }
        Ok(page)
    }

    // ── accessors ──────────────────────────────────────────────────────────

    pub fn protocol(&self) -> Protocol {
        self.context.session.protocol()
    }

    /// Whether the driver carries an HTML5 drag from pointer input to its drop.
    pub(crate) fn carries_native_drags(&self) -> bool {
        match self.context.browser.engine {
            Engine::Chromium => self.protocol() == Protocol::Bidi,
            Engine::Firefox | Engine::Webkit | Engine::Safari => false,
        }
    }

    /// The context this tab belongs to, which holds its sibling tabs and its
    /// cookies.
    pub fn context(&self) -> BrowserContext {
        BrowserContext {
            inner: self.context.clone(),
        }
    }

    pub fn hooks(&self) -> &Arc<dyn AppHooks> {
        &self.context.hooks
    }

    pub(crate) fn driver(&self) -> &WebDriver {
        &self.context.session.driver
    }

    /// The raw driver with the session's own window switched to this tab, for
    /// the Classic-only commands BiDi has no word for, such as WebAuthn's
    /// virtual authenticator. A tab's BiDi context id is its window handle.
    pub(crate) async fn driver_on_tab(&self) -> Result<&WebDriver> {
        let handle = match &self.inner.target {
            PageTarget::Classic(handle) => handle.clone(),
            PageTarget::Bidi(context) => WindowHandle::from(context.as_str()),
        };
        let mut current = self.context.session.classic_window.lock().await;
        if current.as_ref() != Some(&handle) {
            classic(self.driver().switch_to_window(handle.clone()))
                .await
                .context("switch the session's window to this tab")?;
            *current = Some(handle);
        }
        drop(current);
        Ok(self.driver())
    }

    /// Set `cookies` for this page's current host alone, as a server's cookie
    /// without a `Domain` attribute is: a subdomain does not get them. Each
    /// cookie leaves its domain unset; the page's host is its domain.
    pub async fn add_host_cookies(&self, cookies: Vec<Cookie>) -> Result<()> {
        if let Some(named) = cookies.iter().find(|cookie| cookie.domain.is_some()) {
            bail!(
                "cookie {} names a domain, but a host cookie takes the page's host",
                named.name
            );
        }
        if self.context.session.coverage.remote_host_cookies {
            let url = self.url().await?;
            let host = url
                .parse::<http::Uri>()
                .with_context(|| format!("read the host of {url}"))?
                .host()
                .map(String::from)
                .with_context(|| format!("{url} names no host to keep cookies to"))?;
            return self
                .context()
                .add_cookies(
                    cookies
                        .into_iter()
                        .map(|cookie| Cookie {
                            domain: Some(host.clone()),
                            ..cookie
                        })
                        .collect(),
                )
                .await;
        }
        // WebKit's driver keeps a Classic cookie to the page's host only when its
        // domain is empty, and refuses one that leaves the field out.
        let domain = match self.context.browser.engine {
            Engine::Webkit | Engine::Safari => Some(String::new()),
            Engine::Chromium | Engine::Firefox => None,
        };
        let driver = self.driver_on_tab().await?;
        for cookie in cookies {
            let name = cookie.name.clone();
            let mut host_cookie = thirtyfour::Cookie::from(cookie);
            host_cookie.domain = domain.clone();
            classic(driver.add_cookie(host_cookie))
                .await
                .with_context(|| format!("add cookie {name} for this page's host"))?;
        }
        Ok(())
    }

    /// Minimize the window this page's tab lives in.
    pub async fn minimize_window(&self) -> Result<()> {
        classic(self.driver_on_tab().await?.minimize_window())
            .await
            .context("minimize the window")
    }

    /// The BiDi browsing context id of this page; `None` over Classic.
    pub fn context_id(&self) -> Option<&str> {
        match &self.inner.target {
            PageTarget::Bidi(id) => Some(id.as_str()),
            PageTarget::Classic(_) => None,
        }
    }

    pub fn default_timeout(&self) -> Duration {
        *self
            .inner
            .timeout
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_default_timeout(&self, timeout: Duration) {
        *self
            .inner
            .timeout
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = timeout;
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    // ── locators ───────────────────────────────────────────────────────────

    /// A lazy locator for `selector` (CSS, or `text=`, `role=`, `testid=`, `ref=` … joined by `>>`).
    pub fn locator(&self, selector: impl Into<String>) -> Locator {
        Locator::new(self.clone(), selector.into())
    }

    pub fn get_by_test_id(&self, id: &str) -> Locator {
        self.locator(format!("testid={}", quote(id)))
    }

    pub fn get_by_text(&self, text: &str) -> Locator {
        self.locator(format!("text={text}"))
    }

    pub fn get_by_exact_text(&self, text: &str) -> Locator {
        self.locator(format!("text={}", quote(text)))
    }

    pub fn get_by_role(&self, role: &str, name: Option<&str>) -> Locator {
        match name {
            Some(name) => self.locator(format!("role={role}[name={}]", quote(name))),
            None => self.locator(format!("role={role}")),
        }
    }

    pub fn get_by_label(&self, text: &str) -> Locator {
        self.locator(format!("label={text}"))
    }

    pub fn get_by_placeholder(&self, text: &str) -> Locator {
        self.locator(format!("placeholder={text}"))
    }

    /// The element a snapshot labelled `[ref=…]`.
    pub fn get_by_ref(&self, reference: &str) -> Locator {
        self.locator(format!("ref={reference}"))
    }

    // ── navigation ─────────────────────────────────────────────────────────

    /// Navigate to `url` (relative URLs resolve against the context's `base_url`).
    pub async fn goto(&self, url: &str, wait: WaitUntil) -> Result<()> {
        let url = self.context.options.resolve(url);
        let ready = match wait {
            WaitUntil::Ready => self.hooks().ready_script(),
            WaitUntil::Commit | WaitUntil::DomContentLoaded | WaitUntil::Load => None,
        };
        let classic = matches!(self.inner.target, PageTarget::Classic(_));
        // The document being left, stamped so a readiness poll cannot read it and,
        // over Classic, so a navigation that never left it is told apart.
        let left = if ready.is_some() || classic {
            self.stamp_navigation().await
        } else {
            None
        };
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                let wanted = load_phase(wait, ready.is_some());
                let since = self.inner.events.navigation.borrow().started;
                let bidi = self.bidi_handle()?;
                let mut watch = NavigationWatch::new(bidi, context);
                // Navigate's own wait tracks only the navigation it started, which a
                // script redirect replaces; the settle below follows the replacement.
                let sent = bidi
                    .send_within(
                        Navigate {
                            context: context.clone(),
                            url: url.clone(),
                            wait: Some(ReadinessState::None),
                        },
                        self.default_timeout(),
                    )
                    .await;
                let reply = match sent {
                    Ok(reply) => reply,
                    Err(error) => {
                        let grace = if self.context.browser.engine.reports_interruptions_late() {
                            INTERRUPTION_GRACE
                        } else {
                            Duration::ZERO
                        };
                        let error = match watch.interruption(&url, grace).await {
                            Some(interrupted) => error.context(interrupted),
                            None => error,
                        };
                        return Err(error).with_context(|| format!("navigate to {url}"));
                    }
                };
                let ours = reply
                    .navigation
                    .with_context(|| format!("the browser named no navigation for {url}"))?;
                watch
                    .committed(&ours, self.default_timeout())
                    .await
                    .with_context(|| format!("navigate to {url}"))?;
                if let Some(wanted) = wanted {
                    self.settle_navigation(since, wanted)
                        .await
                        .with_context(|| format!("navigate to {url}"))?;
                }
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                self.driver()
                    .goto(url.as_str())
                    .await
                    .with_context(|| format!("navigate to {url}"))?;
                drop(window);
                // Safari answers "no such window" while a navigation the document
                // asked for during its load swaps it for the next one.
                let started = Instant::now();
                loop {
                    let outcome = match self.classic_navigation_outcome(left.as_deref(), &url).await
                    {
                        Ok(ClassicDeparture::Left) => {
                            self.classic_document_settled().await.map(|settled| {
                                if settled {
                                    ClassicArrival::Settled
                                } else {
                                    ClassicArrival::Loading
                                }
                            })
                        }
                        Ok(ClassicDeparture::Pending) => Ok(ClassicArrival::Leaving),
                        Err(error) => Err(error),
                    };
                    let waiting = started.elapsed() < self.default_timeout();
                    match outcome {
                        Ok(ClassicArrival::Settled) => break,
                        Ok(ClassicArrival::Loading | ClassicArrival::Leaving) if waiting => {}
                        Ok(ClassicArrival::Loading) => bail!(
                            "the navigation to {url} reached a document that never finished loading"
                        ),
                        Ok(ClassicArrival::Leaving) => bail!(
                            "the navigation to {url} never left {}",
                            left.as_deref().unwrap_or("the document it started on")
                        ),
                        Err(error) if waiting && window_between_documents(&error) => {
                            tracing::debug!(
                                "the window was between documents after navigating to {url}: {error:#}"
                            );
                        }
                        Err(error) => {
                            return Err(error).with_context(|| format!("navigate to {url}"));
                        }
                    }
                    tokio::time::sleep(Backoff::FAST.start).await;
                }
            }
        }
        if let Some(left) = &left
            && moves_within(left, &url)
        {
            self.unstamp_navigation()
                .await
                .with_context(|| format!("navigate to {url}"))?;
        }
        if let Some(script) = ready {
            self.wait_for_ready(&script, self.default_timeout()).await?;
        }
        Ok(())
    }

    /// Wait until the newest top-level navigation after `since` reaches `wanted`,
    /// following any navigation that replaces it, as a script redirect does.
    async fn settle_navigation(&self, since: u64, wanted: LoadPhase) -> Result<()> {
        let mut navigation = self.inner.events.navigation.subscribe();
        let timeout = self.default_timeout();
        let settled: Result<Result<NavigationState>, tokio::time::error::Elapsed> =
            tokio::time::timeout(timeout, async {
                let mut since = since;
                loop {
                    let state = navigation
                        .wait_for(|state| {
                            state.started > since
                                && (state.phase.reached(wanted) || state.phase == LoadPhase::Failed)
                        })
                        .await
                        .map(|state| state.clone())
                        .context("the page's navigation events stopped")?;
                    if state.phase == LoadPhase::Failed
                        || !self.context.browser.engine.defers_scheduled_navigations()
                    {
                        return Ok(state);
                    }
                    match self.leaving_for().await {
                        Ok(None) => return Ok(state),
                        Ok(Some(url)) => {
                            tracing::debug!(
                                "{} asked to navigate to {url} while loading",
                                state.url
                            );
                        }
                        // The document went away under the call: a newer navigation replaced it.
                        Err(error)
                            if self.inner.events.navigation.borrow().started > state.started =>
                        {
                            tracing::debug!(
                                "{} was replaced while asked where it goes: {error:#}",
                                state.url
                            );
                        }
                        Err(error) => return Err(error),
                    }
                    since = state.started;
                }
            })
            .await;
        let state = match settled {
            Ok(Ok(state)) => state,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                let state = self.inner.events.navigation.borrow();
                bail!(
                    "no navigation reached {wanted:?} within {timeout:?}; the newest is {} at {:?}",
                    state.url,
                    state.phase
                );
            }
        };
        if state.phase == LoadPhase::Failed {
            bail!("the navigation to {} failed", state.url);
        }
        Ok(())
    }

    /// Where the top document asked to navigate to, for a browser that starts
    /// such a navigation only after the document's load.
    async fn leaving_for(&self) -> Result<Option<String>> {
        self.evaluate_in(
            &Frame::top(),
            World::Page,
            &format!("window.{} ?? null", js::LEAVING_FOR),
            Vec::new(),
        )
        .await
        .context("ask the document where it navigates")
    }

    /// Whether a Classic navigation from the document at `left` to `url` has left
    /// it, or failed. A failed navigation can be reported as done while the
    /// document it never left is still current: WebKit's keeps it, Safari's
    /// replaces it with its error page a moment later. So that is checked before
    /// the error page, which may not be there yet. Under the `none` page-load
    /// strategy Navigate To answers before the browser leaves the document, so
    /// there a current one is still on its way out.
    async fn classic_navigation_outcome(
        &self,
        left: Option<&str>,
        url: &str,
    ) -> Result<ClassicDeparture> {
        if let Some(left) = left.filter(|left| !moves_within(left, url))
            && self.navigation_stamped().await?
        {
            return match self.context.browser.options.page_load_strategy {
                PageLoadStrategy::None => Ok(ClassicDeparture::Pending),
                PageLoadStrategy::Normal | PageLoadStrategy::Eager => {
                    bail!("the navigation to {url} never left {left}")
                }
            };
        }
        self.fail_on_error_page().await?;
        Ok(ClassicDeparture::Left)
    }

    /// Whether the document the window shows has reached what the page-load
    /// strategy promised. WebKit's Navigate To can return on a document that a
    /// navigation it asked for while parsing replaces before it loads.
    async fn classic_document_settled(&self) -> Result<bool> {
        if !self.context.browser.engine.defers_scheduled_navigations() {
            return Ok(true);
        }
        let states = match self.context.browser.options.page_load_strategy {
            PageLoadStrategy::Normal => "['complete']",
            PageLoadStrategy::Eager => "['interactive', 'complete']",
            PageLoadStrategy::None => return Ok(true),
        };
        self.inspect_with(
            &Frame::top(),
            &format!("{states}.includes(document.readyState)"),
            Vec::new(),
        )
        .await
        .context("read the document's ready state")
    }

    /// Chromium and Safari over Classic report a failed navigation as done and
    /// show their own error page instead, so a document on that page is the failure.
    async fn fail_on_error_page(&self) -> Result<()> {
        let code: Option<String> = self
            .inspect_with(
                &Frame::top(),
                "document.URL.startsWith('chrome-error://') \
                 ? ((document.querySelector('.error-code') || {}).textContent || 'no error code') \
                 : document.URL === 'safari-resource:/ErrorPage.html' \
                 ? ((document.querySelector('.error-container') || document.body).innerText.trim() || document.title) \
                 : null",
                Vec::new(),
            )
            .await
            .context("check for the browser's error page")?;
        match code {
            Some(code) => bail!("the browser showed its error page: {code}"),
            None => Ok(()),
        }
    }

    /// Mark the current document so a readiness poll cannot read it after navigation
    /// starts, and answer its URL.
    async fn stamp_navigation(&self) -> Option<String> {
        let stamped = self
            .evaluate::<String>(
                "(() => { window.__ondayNavPending = true; return location.href; })()",
            )
            .await;
        match stamped {
            Ok(url) => Some(url),
            Err(error) => {
                tracing::debug!("no document to stamp before navigating: {error:#}");
                None
            }
        }
    }

    async fn unstamp_navigation(&self) -> Result<()> {
        self.evaluate::<bool>("(() => { delete window.__ondayNavPending; return true; })()")
            .await
            .map(drop)
            .context("clear the stamp of a document navigated within")
    }

    async fn navigation_stamped(&self) -> Result<bool> {
        self.evaluate::<bool>("window.__ondayNavPending === true")
            .await
            .context("check whether the navigation left the document")
    }

    async fn wait_for_ready(&self, script: &str, timeout: Duration) -> Result<()> {
        let guarded =
            format!("() => {{ if (window.__ondayNavPending === true) return false; {script} }}");
        let start = Instant::now();
        let held = poll_until(
            || async { self.evaluate::<bool>(&guarded).await.unwrap_or(false) },
            timeout,
            Backoff::FAST,
        )
        .await;
        if !held {
            bail!("the app did not report ready within {:?}", start.elapsed());
        }
        Ok(())
    }

    pub async fn reload(&self) -> Result<()> {
        self.reload_until(WaitUntil::Load).await
    }

    /// Reload, returning once `wait` holds. Over Classic the session's page-load
    /// strategy decides when the driver returns.
    pub async fn reload_until(&self, wait: WaitUntil) -> Result<()> {
        let ready = match wait {
            WaitUntil::Ready => self.hooks().ready_script(),
            WaitUntil::Commit | WaitUntil::DomContentLoaded | WaitUntil::Load => None,
        };
        if ready.is_some() {
            self.stamp_navigation().await;
        }
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                let wanted = load_phase(wait, ready.is_some());
                let since = self.inner.events.navigation.borrow().started;
                self.bidi_handle()?
                    .send_within(
                        Reload {
                            context: context.clone(),
                            ignore_cache: None,
                            wait: Some(ReadinessState::None),
                        },
                        self.default_timeout(),
                    )
                    .await?;
                if let Some(wanted) = wanted {
                    self.settle_navigation(since, wanted)
                        .await
                        .context("reload")?;
                }
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                self.driver().refresh().await.context("reload")?;
                drop(window);
                self.fail_on_error_page().await.context("reload")?;
            }
        }
        if let Some(script) = ready {
            self.wait_for_ready(&script, self.default_timeout()).await?;
        }
        Ok(())
    }

    pub async fn go_back(&self) -> Result<()> {
        self.traverse(-1).await
    }

    pub async fn go_forward(&self) -> Result<()> {
        self.traverse(1).await
    }

    async fn traverse(&self, delta: i32) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                self.bidi_handle()?
                    .send_within(
                        TraverseHistory {
                            context: context.clone(),
                            delta,
                        },
                        self.default_timeout(),
                    )
                    .await?;
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                if delta < 0 {
                    self.driver().back().await.context("go back")?;
                } else {
                    self.driver().forward().await.context("go forward")?;
                }
                drop(window);
            }
        }
        Ok(())
    }

    pub async fn url(&self) -> Result<String> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                let tree = self
                    .bidi_handle()?
                    .send(GetTree {
                        max_depth: Some(0),
                        root: Some(context.clone()),
                    })
                    .await?;
                tree.contexts
                    .into_iter()
                    .next()
                    .map(|info| info.url)
                    .context("the page's browsing context is gone")
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                let url = classic(self.driver().current_url())
                    .await
                    .context("read the URL")?;
                drop(window);
                Ok(url.to_string())
            }
        }
    }

    pub async fn title(&self) -> Result<String> {
        self.inspect_with(&Frame::top(), "document.title", Vec::new())
            .await
    }

    /// The document's serialized HTML.
    pub async fn content(&self) -> Result<String> {
        self.inspect_with(
            &Frame::top(),
            "document.documentElement ? document.documentElement.outerHTML : ''",
            Vec::new(),
        )
        .await
    }

    /// Poll until the URL matches `glob` (see [`glob_matches`](crate::route::glob_matches)).
    pub async fn wait_for_url(&self, glob: &str, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let matched = poll_until(
            || async {
                self.url()
                    .await
                    .is_ok_and(|url| crate::route::glob_matches(glob, &url))
            },
            timeout,
            Backoff::FAST,
        )
        .await;
        if matched {
            return Ok(());
        }
        let url = self.url().await.unwrap_or_default();
        bail!(
            "URL {url} did not match {glob} within {:?}",
            start.elapsed()
        )
    }

    // ── scripting ──────────────────────────────────────────────────────────

    /// Evaluate an expression, or call a function, and deserialize its JSON-able result.
    pub async fn evaluate<T: DeserializeOwned>(&self, expression: &str) -> Result<T> {
        self.evaluate_with(&Frame::top(), expression, Vec::new())
            .await
    }

    /// Like [`Self::evaluate`], but in onday's own world: the script reads and
    /// changes the same document, under pristine globals the page cannot patch,
    /// and the page cannot see what it defines. Without such a world
    /// ([`Coverage::sandbox`](crate::Coverage::sandbox)) it runs in the page's.
    pub async fn inspect<T: DeserializeOwned>(&self, expression: &str) -> Result<T> {
        self.inspect_with(&Frame::top(), expression, Vec::new())
            .await
    }

    pub(crate) async fn evaluate_with<T: DeserializeOwned>(
        &self,
        frame: &Frame,
        expression: &str,
        args: Vec<JsArg>,
    ) -> Result<T> {
        self.evaluate_in(frame, World::Page, expression, args).await
    }

    /// Like [`Self::evaluate_with`], but out of the page's reach: for reading the
    /// document, which needs none of the page's own globals.
    pub(crate) async fn inspect_with<T: DeserializeOwned>(
        &self,
        frame: &Frame,
        expression: &str,
        args: Vec<JsArg>,
    ) -> Result<T> {
        self.evaluate_in(frame, World::Runtime, expression, args)
            .await
    }

    async fn evaluate_in<T: DeserializeOwned>(
        &self,
        frame: &Frame,
        world: World,
        expression: &str,
        args: Vec<JsArg>,
    ) -> Result<T> {
        let text = self
            .call_text(
                frame,
                world,
                |prelude| js::user_call(expression, prelude),
                args,
            )
            .await
            .with_context(|| format!("evaluate {}", abbreviate(expression)))?;
        serde_json::from_str(&text)
            .with_context(|| format!("decode the result of {}: {text}", abbreviate(expression)))
    }

    /// Poll until `expression` is truthy.
    pub async fn wait_for_function(&self, expression: &str, timeout: Duration) -> Result<()> {
        let check = format!(
            "(async () => {{ const v = await (\n{expression}\n); return !!(typeof v === 'function' ? await v() : v); }})()"
        );
        let start = Instant::now();
        let held = poll_until(
            || async { self.evaluate::<bool>(&check).await.unwrap_or(false) },
            timeout,
            Backoff::FAST,
        )
        .await;
        if !held {
            bail!(
                "{} stayed falsy for {:?}",
                abbreviate(expression),
                start.elapsed()
            );
        }
        Ok(())
    }

    /// Wait until no tracked write (see [`AppHooks::is_tracked_write_js`]) is in flight.
    pub async fn wait_for_writes(&self, timeout: Duration) -> Result<()> {
        self.wait_for_function("!window.__ondayWritesInFlight", timeout)
            .await
    }

    /// Call `func(lib, ...args)` in the frame's runtime and decode its JSON result.
    pub(crate) async fn call_json<T: DeserializeOwned>(
        &self,
        frame: &Frame,
        func: &str,
        args: Vec<JsArg>,
    ) -> Result<T> {
        let text = self
            .call_text(
                frame,
                World::Runtime,
                |prelude| js::json_call(func, prelude),
                args,
            )
            .await?;
        serde_json::from_str(&text).with_context(|| format!("decode page runtime result {text}"))
    }

    /// Call `func(lib, el, ...args)` in the element's own frame and decode its JSON result.
    pub(crate) async fn call_on<T: DeserializeOwned>(
        &self,
        element: &ElementRef,
        func: &str,
        args: Vec<JsArg>,
    ) -> Result<T> {
        let mut all = vec![JsArg::El(element.clone())];
        all.extend(args);
        self.call_json(&element.frame, func, all).await
    }

    async fn call_text(
        &self,
        frame: &Frame,
        world: World,
        declare: impl Fn(&str) -> String,
        args: Vec<JsArg>,
    ) -> Result<String> {
        check_frames(frame, &args)?;
        let text = match &self.inner.target {
            PageTarget::Bidi(_) => {
                let declaration = declare("");
                self.with_runtime(frame, || async {
                    let result = self
                        .bidi_call(frame, world, declaration.clone(), &args, Some(true))
                        .await?;
                    match result {
                        RemoteValue::String { value } => Ok(present(value)),
                        other @ (RemoteValue::Null
                        | RemoteValue::Undefined
                        | RemoteValue::Array { .. }
                        | RemoteValue::Node { .. }
                        | RemoteValue::Window { .. }
                        | RemoteValue::Other) => {
                            bail!("expected JSON text from the page, got {other:?}")
                        }
                    }
                })
                .await?
            }
            PageTarget::Classic(_) => {
                let arguments = args
                    .iter()
                    .map(JsArg::to_classic)
                    .collect::<Result<Vec<_>>>()?;
                let body = js::classic_body(&declare(&self.classic_prelude(frame)));
                self.with_runtime(frame, || async {
                    self.in_classic_frame(frame, || async {
                        self.driver()
                            .execute(body.clone(), arguments.clone())
                            .await
                            .context("execute script")?
                            .convert::<String>()
                            .context("read the script result")
                    })
                    .await
                    .map(present)
                })
                .await?
            }
        };
        Ok(text)
    }

    /// Run a runtime call; when its document lacks the runtime, install it and call again.
    async fn with_runtime<T, F, Fut>(&self, frame: &Frame, call: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Option<T>>>,
    {
        if let Some(value) = call().await? {
            return Ok(value);
        }
        self.install_runtime(frame).await?;
        call()
            .await?
            .context("the page runtime was gone again right after it was installed")
    }

    async fn install_runtime(&self, frame: &Frame) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(_) => {
                self.bidi_call(frame, World::Runtime, js::install_call(), &[], None)
                    .await
                    .context("install the page runtime")?;
            }
            PageTarget::Classic(_) => {
                self.in_classic_frame(frame, || async {
                    self.driver()
                        .execute(js::classic_body(&js::install_call()), Vec::new())
                        .await
                        .context("install the page runtime")
                })
                .await?;
            }
        }
        Ok(())
    }

    async fn bidi_call(
        &self,
        frame: &Frame,
        world: World,
        function_declaration: String,
        args: &[JsArg],
        user_activation: Option<bool>,
    ) -> Result<RemoteValue> {
        let context = self.frame_context(frame).await?;
        let call = || async {
            let arguments = args
                .iter()
                .map(JsArg::to_local)
                .collect::<Result<Vec<_>>>()?;
            let sandbox = match (world, self.context.session.coverage.sandbox) {
                (World::Runtime, true) => Some(runtime_sandbox(self.sandbox_renewals(&context))),
                (World::Page, _) | (World::Runtime, false) => None,
            };
            self.bidi_handle()?
                .send(CallFunction {
                    function_declaration: function_declaration.clone(),
                    await_promise: true,
                    target: Target::Context {
                        context: context.clone(),
                        sandbox,
                    },
                    arguments,
                    user_activation,
                })
                .await
        };
        // A fresh sandbox holds no runtime, which the runtime calls then install.
        let result = match call().await {
            Err(error)
                if world == World::Runtime
                    && self.context.session.coverage.sandbox
                    && lost_sandbox(&error) =>
            {
                tracing::debug!("the driver lost onday's sandbox in {context}; using a new one");
                self.renew_sandbox(&context);
                call().await?
            }
            settled => settled?,
        };
        match result {
            CallResult::Success { result } => Ok(result),
            CallResult::Exception { exception_details } => bail!(
                "page script threw at line {}: {}",
                exception_details.line_number.unwrap_or(0),
                exception_details.text
            ),
        }
    }

    /// The BiDi context of `frame`, once the driver knows the frame's document.
    ///
    /// A frame that starts blank in its page's process and then loads from another
    /// site moves to a process of its own. chromedriver's BiDi layer keeps its
    /// listeners on the page's process for that frame, and the page dropping the
    /// frame's blank document under a number the new process also gave the
    /// frame's real one drops the driver's record of the real one. From then on
    /// it never answers a script or input sent to the frame (Stripe's card fields
    /// in a fresh browser). Restarting DevTools' Runtime domain in the frame's own
    /// session makes the frame report its documents again, which restores it.
    async fn frame_context(&self, frame: &Frame) -> Result<BrowsingContextId> {
        let context = self.bidi_context(frame)?;
        if !matches!(frame.target, FrameTarget::Bidi(_)) || self.knows_document(&context).await? {
            return Ok(context);
        }
        let Some(session) = self.devtools_session(&context).await? else {
            return Ok(context);
        };
        tracing::debug!("the driver lost the document of frame {context}; asking it again");
        for method in [CdpMethod::RuntimeDisable, CdpMethod::RuntimeEnable] {
            self.bidi_handle()?
                .send(SendCdpCommand {
                    method,
                    params: Empty {},
                    session: session.clone(),
                })
                .await
                .with_context(|| format!("restart DevTools' Runtime domain in frame {context}"))?;
        }
        // A frame still loading reports its document when it arrives, which the
        // call itself then waits for.
        let started = Instant::now();
        let mut gap = Backoff::FAST.start;
        while started.elapsed() < FRAME_REPORT {
            if self.knows_document(&context).await? {
                return Ok(context);
            }
            tokio::time::sleep(gap).await;
            gap = Backoff::FAST.next_gap(gap);
        }
        tracing::debug!("frame {context} has not reported its document yet");
        Ok(context)
    }

    /// Whether the driver holds the page world of `context`'s document.
    async fn knows_document(&self, context: &BrowsingContextId) -> Result<bool> {
        let listed = self
            .bidi_handle()?
            .send(GetRealms {
                context: Some(context.clone()),
                r#type: Some("window".to_string()),
            })
            .await
            .context("list the frame's realms")?;
        Ok(listed
            .realms
            .iter()
            .any(|realm| !realm.extra.contains_key("sandbox")))
    }

    /// The DevTools session holding `context`, or `None` when the driver answers
    /// no `goog:cdp` commands, which only chromedriver does.
    async fn devtools_session(&self, context: &BrowsingContextId) -> Result<Option<String>> {
        if self.inner.devtools.get() == Some(&false) {
            return Ok(None);
        }
        match self
            .bidi_handle()?
            .send(GetCdpSession {
                context: context.clone(),
            })
            .await
        {
            Ok(found) => {
                self.inner.devtools.get_or_init(|| true);
                Ok(found.session)
            }
            Err(error) if driver_error(&error, "unknown command") => {
                self.inner.devtools.get_or_init(|| false);
                Ok(None)
            }
            Err(error) => Err(error.context("find the frame's DevTools session")),
        }
    }

    /// Resolve `selector` in one frame of the page.
    pub(crate) async fn resolve(&self, frame: &Frame, selector: &str) -> Result<Resolution> {
        let args = vec![
            JsArg::Str(selector.to_string()),
            JsArg::Str(self.hooks().test_id_attribute().to_string()),
            JsArg::Str(frame.prefix.clone()),
        ];
        let func = "(lib, selector, attr, prefix) => lib.resolve(selector, attr, prefix)";
        let items = match &self.inner.target {
            PageTarget::Bidi(_) => {
                let declaration = js::array_call(func, "");
                let value = self
                    .with_runtime(frame, || async {
                        match self
                            .bidi_call(frame, World::Runtime, declaration.clone(), &args, None)
                            .await?
                        {
                            RemoteValue::Array { value } => Ok(Some(value)),
                            RemoteValue::String { value } if value == js::RUNTIME_MISSING => {
                                Ok(None)
                            }
                            other @ (RemoteValue::String { .. }
                            | RemoteValue::Null
                            | RemoteValue::Undefined
                            | RemoteValue::Node { .. }
                            | RemoteValue::Window { .. }
                            | RemoteValue::Other) => {
                                bail!("expected a resolution array, got {other:?}")
                            }
                        }
                    })
                    .await?;
                value
                    .into_iter()
                    .map(|item| match item {
                        RemoteValue::String { value } => Ok(Resolved::Text(value)),
                        RemoteValue::Node {
                            shared_id: Some(shared_id),
                        } => Ok(Resolved::Element(ElementRef {
                            frame: frame.clone(),
                            handle: Handle::Bidi(shared_id),
                        })),
                        other @ (RemoteValue::Node { shared_id: None }
                        | RemoteValue::Null
                        | RemoteValue::Undefined
                        | RemoteValue::Array { .. }
                        | RemoteValue::Window { .. }
                        | RemoteValue::Other) => {
                            Err(anyhow!("unexpected {other:?} in a resolution"))
                        }
                    })
                    .collect::<Result<Vec<_>>>()?
            }
            PageTarget::Classic(_) => {
                let arguments = args
                    .iter()
                    .map(JsArg::to_classic)
                    .collect::<Result<Vec<_>>>()?;
                let body = js::classic_body(&js::array_call(func, &self.classic_prelude(frame)));
                let returned = self
                    .with_runtime(frame, || async {
                        let returned = self
                            .in_classic_frame(frame, || async {
                                self.driver()
                                    .execute(body.clone(), arguments.clone())
                                    .await
                                    .context("execute script")?
                                    .convert::<serde_json::Value>()
                                    .context("read the resolution")
                            })
                            .await?;
                        match returned {
                            serde_json::Value::Array(items) => Ok(Some(items)),
                            serde_json::Value::String(text) if text == js::RUNTIME_MISSING => {
                                Ok(None)
                            }
                            other => bail!("expected a resolution array, got {other}"),
                        }
                    })
                    .await?;
                returned
                    .into_iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => Ok(Resolved::Text(text)),
                        other => WebElement::from_json(other, Arc::clone(self.driver()))
                            .map(|element| {
                                Resolved::Element(ElementRef {
                                    frame: frame.clone(),
                                    handle: Handle::Classic(element),
                                })
                            })
                            .context("read an element of the resolution"),
                    })
                    .collect::<Result<Vec<_>>>()?
            }
        };
        Resolution::parse(items)
    }

    /// The frame showing the document of an `<iframe>` or `<frame>` element.
    pub(crate) async fn content_frame(&self, element: &ElementRef) -> Result<Frame> {
        let target = match &element.handle {
            Handle::Bidi(_) => {
                let result = self
                    .bidi_call(
                        &element.frame,
                        World::Runtime,
                        "(el) => el.contentWindow".to_string(),
                        &[JsArg::El(element.clone())],
                        None,
                    )
                    .await
                    .context("read the frame's window")?;
                let RemoteValue::Window { value } = result else {
                    bail!("expected the frame's window, got {result:?}");
                };
                FrameTarget::Bidi(value.context)
            }
            Handle::Classic(iframe) => {
                let mut path = match &element.frame.target {
                    FrameTarget::Classic(path) => path.clone(),
                    FrameTarget::Top => Vec::new(),
                    FrameTarget::Bidi(_) => bail!("a Classic element in a BiDi frame"),
                };
                path.push(iframe.clone());
                FrameTarget::Classic(path)
            }
        };
        Ok(self.inner.frames.register(target, element.clone()))
    }

    /// Carry `point`, in `frame`'s viewport, up to the top-level viewport. At each frame
    /// boundary the parent checks that its frame element receives the pointer there.
    pub(crate) async fn lift(&self, frame: &Frame, point: Hit) -> Result<Hit> {
        let mut lifted = point;
        let mut current = frame.clone();
        while let Some(host) = current.host.take() {
            let outer: Hit = self
                .call_on(
                    &host,
                    "(lib, el, x, y) => lib.frameHit(el, x, y)",
                    vec![JsArg::Int(lifted.horizontal), JsArg::Int(lifted.vertical)],
                )
                .await
                .context("place the point in the parent frame")?;
            lifted = Hit {
                ok: lifted.ok && outer.ok,
                // The innermost obstacle is the one to report.
                reason: if lifted.ok {
                    outer.reason
                } else {
                    lifted.reason
                },
                horizontal: outer.horizontal,
                vertical: outer.vertical,
                outside: lifted.outside || outer.outside,
            };
            current = host.frame;
        }
        Ok(lifted)
    }

    /// Scroll each ancestor document until `(x, y)` in `frame`'s viewport is on screen.
    pub(crate) async fn reveal(&self, frame: &Frame, horizontal: i64, vertical: i64) -> Result<()> {
        let (mut horizontal, mut vertical) = (horizontal, vertical);
        let mut current = frame.clone();
        while let Some(host) = current.host.take() {
            let outer: Hit = self
                .call_on(
                    &host,
                    "(lib, el, x, y) => lib.revealFrame(el, x, y)",
                    vec![JsArg::Int(horizontal), JsArg::Int(vertical)],
                )
                .await
                .context("scroll the frame into view")?;
            (horizontal, vertical) = (outer.horizontal, outer.vertical);
            current = host.frame;
        }
        Ok(())
    }

    /// Where `frame`'s viewport starts in the top-level viewport.
    async fn frame_origin(&self, frame: &Frame) -> Result<(f64, f64)> {
        let (mut horizontal, mut vertical) = (0.0, 0.0);
        let mut current = frame.clone();
        while let Some(host) = current.host.take() {
            let [dx, dy]: [f64; 2] = self
                .call_on(&host, "(lib, el) => lib.frameOffset(el)", Vec::new())
                .await
                .context("measure the frame")?;
            horizontal += dx;
            vertical += dy;
            current = host.frame;
        }
        Ok((horizontal, vertical))
    }

    /// The frame whose refs carry `prefix`.
    pub(crate) fn frame_by_prefix(&self, prefix: &str) -> Result<Frame> {
        self.inner.frames.by_prefix(prefix)
    }

    /// Classic has no preload scripts: every call first runs the init scripts and, in the
    /// top document, installs the capture hooks before the caller's script runs. Frames
    /// skip the capture because they share the top document's sessionStorage buffers.
    fn classic_prelude(&self, frame: &Frame) -> String {
        let init = js::init_prelude(&self.context.init_scripts());
        if frame.target == FrameTarget::Top {
            // A top document without the runtime answers that it is missing, so even a
            // call that needs none of it gets the runtime and the capture first.
            format!(
                "{check}\n{init}\nwindow.__onday.installCapture({{ console: true }});",
                check = js::runtime_check(),
            )
        } else {
            init
        }
    }

    // ── input ──────────────────────────────────────────────────────────────

    pub fn keyboard(&self) -> Keyboard<'_> {
        self.keyboard_in(Frame::top())
    }

    /// Keyboard input to one frame of the page.
    pub(crate) fn keyboard_in(&self, frame: Frame) -> Keyboard<'_> {
        Keyboard { page: self, frame }
    }

    pub fn mouse(&self) -> Mouse<'_> {
        Mouse { page: self }
    }

    pub fn touchscreen(&self) -> Touchscreen<'_> {
        Touchscreen { page: self }
    }

    /// Dispatch input over BiDi. A dialog opened by the input blocks the command
    /// until it is answered, so a dialog appearing also counts as completion.
    async fn perform(
        &self,
        context: &BrowsingContextId,
        source: SourceActions,
        what: &str,
    ) -> Result<()> {
        let mut dialogs = self.inner.events.dialog_tx.subscribe();
        if self.inner.events.dialog().is_some() {
            bail!("a dialog is open; answer it before sending {what}");
        }
        let command = self.bidi_handle()?.send(PerformActions {
            context: context.clone(),
            actions: vec![source],
        });
        tokio::select! {
            sent = command => {
                sent.with_context(|| format!("send {what}"))?;
                Ok(())
            }
            opened = dialogs.recv() => {
                if let Ok(dialog) = opened {
                    tracing::debug!("{what} opened a {} dialog", dialog.kind);
                }
                Ok(())
            }
        }
    }

    /// Show the page before input the window hit-tests, which reaches only the
    /// tab a visible window shows: a minimized window is restored and the tab
    /// brought forward. A window that is not minimized is not raised over a
    /// person's work.
    async fn front_for_window_input(&self) -> Result<()> {
        if !self.context.browser.engine.hit_tests_input_at_the_window() {
            return Ok(());
        }
        let (PageTarget::Bidi(context), Some(hub)) =
            (&self.inner.target, &self.context.session.hub)
        else {
            return Ok(());
        };
        self.restore_minimized_window(context)
            .await
            .context("restore the minimized window for input")?;
        if hub.in_front(context) {
            return Ok(());
        }
        self.bring_to_front()
            .await
            .context("bring the tab forward for input")
    }

    /// Show the tab before Classic input: Safari drops input to a tab behind
    /// another, as one a page or an extension opened leaves it, without an error.
    async fn front_for_classic_input(&self) -> Result<()> {
        let hidden: bool = self
            .call_json(
                &Frame::top(),
                "() => document.visibilityState === 'hidden'",
                Vec::new(),
            )
            .await
            .context("read whether the tab is shown")?;
        if hidden {
            self.bring_to_front()
                .await
                .context("bring the tab forward for input")?;
        }
        Ok(())
    }

    /// Workaround for a Firefox bug: an event synthesized at a minimized window
    /// may never be confirmed, and the input action waiting on it hangs.
    async fn restore_minimized_window(&self, context: &BrowsingContextId) -> Result<()> {
        let bidi = self.bidi_handle()?;
        let window = bidi
            .send(GetTree {
                max_depth: Some(0),
                root: Some(context.clone()),
            })
            .await?
            .contexts
            .into_iter()
            .find_map(|info| info.client_window)
            .map(ClientWindowId::from)
            .context("the driver named no window for the page")?;
        let minimized = bidi
            .send(GetClientWindows)
            .await?
            .client_windows
            .iter()
            .any(|info| info.client_window == window && info.state == ClientWindowState::Minimized);
        if minimized {
            bidi.send(SetClientWindowState {
                client_window: window,
                state: ClientWindowState::Normal,
                width: None,
                height: None,
                x: None,
                y: None,
            })
            .await?;
        }
        Ok(())
    }

    /// Mouse input measured from `origin`. Over BiDi it is sent to the top-level
    /// context, which every engine hit-tests into any frame (Firefox through its
    /// window-level mouse events); Classic sends it to the anchor's frame.
    pub(crate) async fn pointer(
        &self,
        origin: PointerOrigin<'_>,
        actions: Vec<PointerAction>,
    ) -> Result<()> {
        let landed = origin
            .to_top_level(actions.clone())?
            .into_iter()
            .rev()
            .find_map(|action| match action {
                PointerAction::Move {
                    horizontal,
                    vertical,
                    ..
                } => Some((horizontal, vertical)),
                PointerAction::Down { .. } | PointerAction::Up { .. } => None,
            });
        match &self.inner.target {
            PageTarget::Bidi(_) => {
                let actions = origin.to_top_level(actions)?;
                self.bidi_pointer(&Frame::top(), PointerKind::Mouse, actions)
                    .await?
            }
            PageTarget::Classic(_) => {
                self.front_for_classic_input().await?;
                let frame = origin.frame();
                let element = match origin {
                    PointerOrigin::Viewport => None,
                    PointerOrigin::Element(anchor) => {
                        Some(self.classic_origin(&frame, anchor).await?)
                    }
                };
                self.in_classic_frame(&frame, || self.classic_pointer(element, actions))
                    .await?
            }
        }
        if let Some(landed) = landed {
            *self.inner.lock_mouse() = landed;
        }
        Ok(())
    }

    /// Pointer input in `frame`'s own viewport.
    async fn bidi_pointer(
        &self,
        frame: &Frame,
        kind: PointerKind,
        actions: Vec<PointerAction>,
    ) -> Result<()> {
        self.front_for_window_input().await?;
        let id = match kind {
            PointerKind::Mouse => "onday-mouse",
            PointerKind::Touch => "onday-touch",
        };
        let source = SourceActions::Pointer {
            id: id.to_string(),
            parameters: PointerParameters { pointer_type: kind },
            actions,
        };
        self.perform(&self.frame_context(frame).await?, source, "pointer")
            .await
    }

    /// Touch `point` with one finger and lift it again.
    pub(crate) async fn tap_at(&self, point: ClickPoint<'_>) -> Result<()> {
        ensure!(
            self.context.session.coverage.touch,
            "{} over {} has no touch input",
            self.context.browser.engine,
            self.protocol()
        );
        let actions = vec![
            PointerAction::Move {
                horizontal: point.horizontal,
                vertical: point.vertical,
                origin: "viewport",
            },
            PointerAction::Down { button: 0 },
            PointerAction::Up { button: 0 },
        ];
        let (frame, actions) = if self.context.browser.engine.keeps_touch_in_its_process() {
            (point.origin.frame(), actions)
        } else {
            (Frame::top(), point.origin.to_top_level(actions)?)
        };
        self.bidi_pointer(&frame, PointerKind::Touch, actions).await
    }

    /// The element a Classic move is offset from, and its in-view centre: the
    /// nearest of the anchor and its ancestors that shows whole and holds the
    /// anchor's point. A driver may scroll an origin it finds partly hidden into
    /// view before it moves, as chromedriver does, even through a box that clips
    /// without scrolling, which no person can scroll.
    async fn classic_origin(
        &self,
        frame: &Frame,
        anchor: Anchor<'_>,
    ) -> Result<(WebElement, i64, i64)> {
        let args = [
            JsArg::El(anchor.element.clone()),
            JsArg::Int(anchor.local.0),
            JsArg::Int(anchor.local.1),
        ]
        .iter()
        .map(JsArg::to_classic)
        .collect::<Result<Vec<_>>>()?;
        let func = "(lib, el, x, y) => lib.classicOrigin(el, x, y)";
        let body = js::classic_body(&js::array_call(func, &self.classic_prelude(frame)));
        let returned = self
            .with_runtime(frame, || async {
                let returned = self
                    .in_classic_frame(frame, || async {
                        self.driver()
                            .execute(body.clone(), args.clone())
                            .await
                            .map_err(|failure| {
                                let replaced = matches!(
                                    failure.as_inner(),
                                    WebDriverErrorInner::StaleElementReference(_)
                                );
                                let failure = anyhow::Error::new(failure);
                                if replaced {
                                    failure.context(TargetReplaced)
                                } else {
                                    failure
                                }
                            })
                            .context("execute script")?
                            .convert::<serde_json::Value>()
                            .context("read the pointer origin")
                    })
                    .await?;
                match returned {
                    serde_json::Value::Array(items) => Ok(Some(items)),
                    serde_json::Value::String(text) if text == js::RUNTIME_MISSING => Ok(None),
                    other => bail!("expected a pointer origin, got {other}"),
                }
            })
            .await?;
        let [element, horizontal, vertical] = <[serde_json::Value; 3]>::try_from(returned)
            .map_err(|items| anyhow!("expected an element and a point, got {items:?}"))?;
        let element = WebElement::from_json(element, Arc::clone(self.driver()))
            .context("read the pointer origin's element")?;
        let coordinate = |value: serde_json::Value| {
            value
                .as_i64()
                .ok_or_else(|| anyhow!("expected a whole coordinate, got {value}"))
        };
        Ok((element, coordinate(horizontal)?, coordinate(vertical)?))
    }

    async fn classic_pointer(
        &self,
        anchor: Option<(WebElement, i64, i64)>,
        actions: Vec<PointerAction>,
    ) -> Result<()> {
        let mut chain = self.driver().action_chain();
        for action in actions {
            chain = match action {
                PointerAction::Move {
                    horizontal,
                    vertical,
                    ..
                } => match &anchor {
                    Some((element, anchor_horizontal, anchor_vertical)) => chain
                        .move_to_element_with_offset(
                            element,
                            horizontal.saturating_sub(*anchor_horizontal),
                            vertical.saturating_sub(*anchor_vertical),
                        ),
                    None => chain.move_to(horizontal, vertical),
                },
                PointerAction::Down { button: 0 } => chain.click_and_hold(),
                PointerAction::Up { button: 0 } => chain.release(),
                PointerAction::Down { button } | PointerAction::Up { button } => {
                    bail!("mouse button {button} needs a BiDi session")
                }
            };
        }
        chain.perform().await.context("perform pointer actions")
    }

    pub(crate) async fn click_at(
        &self,
        point: ClickPoint<'_>,
        button: MouseButton,
        count: u32,
        modifiers: &[String],
    ) -> Result<()> {
        let ClickPoint {
            origin,
            horizontal,
            vertical,
        } = point;
        let frame = &origin.frame();
        if let PageTarget::Classic(_) = &self.inner.target
            && button != MouseButton::Left
        {
            if button == MouseButton::Right && count == 1 && modifiers.is_empty() {
                let actions = vec![PointerAction::Move {
                    horizontal,
                    vertical,
                    origin: "viewport",
                }];
                self.pointer(origin, actions).await?;
                return self
                    .in_classic_frame(frame, || async {
                        self.driver()
                            .action_chain()
                            .context_click()
                            .perform()
                            .await
                            .context("right-click")
                    })
                    .await;
            }
            bail!("{button:?}-button clicks need a BiDi session");
        }
        self.keys(
            frame,
            modifiers
                .iter()
                .map(|key| KeyAction::KeyDown { value: key.clone() })
                .collect(),
        )
        .await?;
        let mut actions = vec![PointerAction::Move {
            horizontal,
            vertical,
            origin: "viewport",
        }];
        for _ in 0..count.max(1) {
            actions.push(PointerAction::Down {
                button: button.code(),
            });
            actions.push(PointerAction::Up {
                button: button.code(),
            });
        }
        let clicked = self.pointer(origin, actions).await;
        // A browser that left the click unanswered would leave the keys so too.
        if clicked.as_ref().is_err_and(is_unanswered) {
            return clicked;
        }
        self.keys(
            frame,
            modifiers
                .iter()
                .rev()
                .map(|key| KeyAction::KeyUp { value: key.clone() })
                .collect(),
        )
        .await?;
        clicked
    }

    /// Key input to `frame`, which should hold the focused element.
    pub(crate) async fn keys(&self, frame: &Frame, actions: Vec<KeyAction>) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        match &self.inner.target {
            PageTarget::Bidi(_) => {
                let source = SourceActions::Key {
                    id: "onday-keyboard".to_string(),
                    actions,
                };
                self.perform(&self.frame_context(frame).await?, source, "keys")
                    .await
            }
            PageTarget::Classic(_) => {
                if actions
                    .iter()
                    .any(|action| matches!(action, KeyAction::KeyDown { .. }))
                {
                    self.front_for_classic_input().await?;
                }
                self.in_classic_frame(frame, || async {
                    let mut chain = self.driver().action_chain();
                    for action in actions {
                        chain = match action {
                            KeyAction::KeyDown { value } => chain.key_down(single_char(&value)?),
                            KeyAction::KeyUp { value } => chain.key_up(single_char(&value)?),
                        };
                    }
                    chain.perform().await.context("perform key actions")
                })
                .await
            }
        }
    }

    pub(crate) async fn wheel(
        &self,
        horizontal: i64,
        vertical: i64,
        delta_x: i64,
        delta_y: i64,
    ) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                self.front_for_window_input().await?;
                let source = SourceActions::Wheel {
                    id: "onday-wheel".to_string(),
                    actions: vec![WheelAction::Scroll {
                        horizontal,
                        vertical,
                        delta_x,
                        delta_y,
                        origin: "viewport",
                    }],
                };
                self.perform(context, source, "wheel").await
            }
            // Classic has no wheel this session can send, so the scroller the
            // wheel would have reached is moved instead, on the axes a person's
            // wheel could move: never one that clips without scrolling, nor a
            // page an open modal has locked.
            PageTarget::Classic(_) => self
                .evaluate::<bool>(&format!(
                    "(() => {{ \
                     const dx = {delta_x}, dy = {delta_y}; \
                     const locked = (overflow) => overflow === 'hidden' || overflow === 'clip'; \
                     const scrolls = (el, axis) => {{ \
                       const style = getComputedStyle(el); \
                       const overflow = axis === 'x' ? style.overflowX : style.overflowY; \
                       const room = axis === 'x' ? el.scrollWidth > el.clientWidth \
                         : el.scrollHeight > el.clientHeight; \
                       return (overflow === 'auto' || overflow === 'scroll') && room; \
                     }}; \
                     const takes = (el) => (dx !== 0 && scrolls(el, 'x')) || (dy !== 0 && scrolls(el, 'y')); \
                     let el = document.elementFromPoint({horizontal}, {vertical}); \
                     while (el && el !== document.documentElement && !takes(el)) el = el.parentElement; \
                     if (el && el !== document.documentElement) {{ \
                       el.scrollBy(scrolls(el, 'x') ? dx : 0, scrolls(el, 'y') ? dy : 0); \
                       return true; \
                     }} \
                     const root = getComputedStyle(document.documentElement); \
                     const body = document.body ? getComputedStyle(document.body) : root; \
                     const page = root.overflowX === 'visible' && root.overflowY === 'visible' ? body : root; \
                     window.scrollBy(locked(page.overflowX) ? 0 : dx, locked(page.overflowY) ? 0 : dy); \
                     return true; }})()"
                ))
                .await
                .map(|_| ()),
        }
    }

    pub(crate) async fn set_files(&self, element: &ElementRef, files: Vec<String>) -> Result<()> {
        match &element.handle {
            Handle::Bidi(shared_id) => {
                self.bidi_handle()?
                    .send(SetFiles {
                        context: self.frame_context(&element.frame).await?,
                        element: SharedRef {
                            shared_id: shared_id.clone(),
                        },
                        files,
                    })
                    .await?;
                Ok(())
            }
            Handle::Classic(input) => {
                self.in_classic_frame(&element.frame, || async {
                    input
                        .send_keys(files.join("\n"))
                        .await
                        .context("send file paths to the input")
                })
                .await
            }
        }
    }

    // ── screenshots ────────────────────────────────────────────────────────

    /// PNG bytes of the viewport or, with `full_page`, the whole document.
    pub async fn screenshot(&self, options: ScreenshotOptions) -> Result<Vec<u8>> {
        if options.full_page && !self.context.session.coverage.full_page_screenshots {
            bail!(
                "{} over {} cannot capture the whole document, only the viewport",
                self.context.browser.engine,
                self.protocol()
            );
        }
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                let shot = self
                    .bidi_handle()?
                    .send(CaptureScreenshot {
                        context: context.clone(),
                        origin: if options.full_page {
                            "document"
                        } else {
                            "viewport"
                        },
                        clip: None,
                    })
                    .await?;
                decode_png(&shot.data)
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                let png = classic(self.driver().screenshot_as_png())
                    .await
                    .context("take a screenshot")?;
                drop(window);
                Ok(png)
            }
        }
    }

    /// The element's border box in its frame's viewport: x, y, width and height.
    async fn element_box(&self, element: &ElementRef) -> Result<[f64; 4]> {
        self.call_on(
            element,
            "(lib, el) => { const r = el.getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; }",
            Vec::new(),
        )
        .await
        .context("measure the element")
    }

    /// The element's box cut from a screenshot of the viewport, for a driver
    /// whose own screenshot of the element fails.
    async fn element_shot_from_viewport(&self, element: &ElementRef) -> Result<Vec<u8>> {
        let [horizontal, vertical, width, height] = self.element_box(element).await?;
        let (dx, dy) = self.frame_origin(&element.frame).await?;
        let edges: PixelEdges = self
            .inspect_with(
                &Frame::top(),
                "(x, y, width, height) => ({ \
                 left: Math.floor(x * devicePixelRatio), top: Math.floor(y * devicePixelRatio), \
                 right: Math.ceil((x + width) * devicePixelRatio), \
                 bottom: Math.ceil((y + height) * devicePixelRatio) })",
                vec![
                    JsArg::Num(horizontal + dx),
                    JsArg::Num(vertical + dy),
                    JsArg::Num(width),
                    JsArg::Num(height),
                ],
            )
            .await
            .context("measure the element in device pixels")?;
        let viewport = self.screenshot(ScreenshotOptions::default()).await?;
        crop(&viewport, edges).context("cut the element from the viewport")
    }

    pub(crate) async fn element_screenshot(&self, element: &ElementRef) -> Result<Vec<u8>> {
        match &element.handle {
            Handle::Bidi(_) => {
                // As Playwright does: the element's box moved by its frames and by
                // the page's scroll, captured as a box of the document. An element
                // clip lets Chromium place an element inside a fixed container that
                // scrolls on its own somewhere else entirely.
                let [horizontal, vertical, width, height] = self.element_box(element).await?;
                let (dx, dy) = self.frame_origin(&element.frame).await?;
                let [scroll_x, scroll_y]: [f64; 2] = self
                    .inspect_with(
                        &Frame::top(),
                        "[window.scrollX, window.scrollY]",
                        Vec::new(),
                    )
                    .await
                    .context("read the page's scroll")?;
                let shot = self
                    .bidi_handle()?
                    .send(CaptureScreenshot {
                        context: self.bidi_context(&Frame::top())?,
                        origin: "document",
                        clip: Some(ScreenshotClip::Box {
                            horizontal: horizontal + dx + scroll_x,
                            vertical: vertical + dy + scroll_y,
                            width,
                            height,
                        }),
                    })
                    .await
                    .context("capture the element")?;
                decode_png(&shot.data)
            }
            Handle::Classic(_)
                if element.frame.host.is_some()
                    && !self.context.browser.engine.shoots_framed_elements() =>
            {
                self.element_shot_from_viewport(element).await
            }
            Handle::Classic(target) => {
                self.in_classic_frame(&element.frame, || async {
                    target
                        .screenshot_as_png()
                        .await
                        .context("screenshot the element")
                })
                .await
            }
        }
    }

    // ── viewport and lifecycle ─────────────────────────────────────────────

    pub async fn set_viewport(&self, width: u32, height: u32) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                self.bidi_handle()?
                    .send(SetViewport {
                        context: context.clone(),
                        viewport: Some(Viewport { width, height }),
                        device_pixel_ratio: None,
                    })
                    .await?;
                if self.context.browser.engine.hit_tests_input_at_the_window() {
                    self.fit_window_to_layout().await?;
                }
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                classic(self.driver().set_window_rect(0, 0, width, height))
                    .await
                    .context("size the window")?;
                drop(window);
            }
        }
        Ok(())
    }

    /// Grow the window until it shows the whole layout viewport. A Firefox
    /// window can lay its page out taller than the part of it on screen, and
    /// input synthesized at the window past what it shows reaches nothing,
    /// dropped without an error.
    async fn fit_window_to_layout(&self) -> Result<()> {
        let before = self.window_fit().await?;
        let (short_width, short_height) = before.shortfall();
        if short_width == 0 && short_height == 0 {
            return Ok(());
        }
        let width = before
            .outer
            .0
            .checked_add(short_width)
            .context("window width overflows")?;
        let height = before
            .outer
            .1
            .checked_add(short_height)
            .context("window height overflows")?;
        classic(self.driver().set_window_rect(0, 0, width, height))
            .await
            .context("grow the window to show its whole viewport")?;
        let after = self.window_fit().await?;
        ensure!(
            after.shortfall() == (0, 0),
            "the window shows {:?} of its {:?} viewport after growing to {width}x{height}, likely \
             held back by the screen; input past what it shows would reach nothing",
            after.shown,
            after.layout
        );
        Ok(())
    }

    async fn window_fit(&self) -> Result<WindowFit> {
        self.inspect_with(
            &Frame::top(),
            "({ layout: [innerWidth, innerHeight], outer: [outerWidth, outerHeight], \
              shown: [Math.floor(screenX + outerWidth - mozInnerScreenX), \
                      Math.floor(screenY + outerHeight - mozInnerScreenY)] })",
            Vec::new(),
        )
        .await
        .context("measure what the window shows of its viewport")
    }

    /// The viewport's CSS size.
    pub async fn viewport(&self) -> Result<(u32, u32)> {
        self.inspect_with(
            &Frame::top(),
            "[window.innerWidth, window.innerHeight]",
            Vec::new(),
        )
        .await
    }

    pub async fn bring_to_front(&self) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                self.bidi_handle()?
                    .send(Activate {
                        context: context.clone(),
                    })
                    .await?;
                if let Some(hub) = &self.context.session.hub {
                    hub.brought_forward(context);
                }
            }
            PageTarget::Classic(_) => {
                // Forgotten, so that the driver is told to switch, which shows the
                // tab, even when it is already the one commands go to.
                *self.context.session.classic_window.lock().await = None;
                let window = self.classic_window().await?;
                drop(window);
            }
        }
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                self.bidi_handle()?
                    .send(Close {
                        context: context.clone(),
                        prompt_unload: None,
                    })
                    .await?;
            }
            PageTarget::Classic(handle) => {
                let mut current = self.classic_window().await?;
                classic(self.driver().close_window())
                    .await
                    .context("close the window")?;
                *current = None;
                drop(current);
                if let Some(next) = classic(self.driver().windows())
                    .await
                    .context("list windows")?
                    .into_iter()
                    .find(|other| other != handle)
                {
                    classic(self.driver().switch_to_window(next))
                        .await
                        .context("switch to a remaining window")?;
                }
            }
        }
        self.inner.closed.store(true, Ordering::SeqCst);
        Ok(())
    }

    // ── dialogs ────────────────────────────────────────────────────────────

    pub fn set_dialog_policy(&self, policy: DialogPolicy) {
        *self
            .inner
            .events
            .policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
    }

    /// The dialog waiting for an answer, if any.
    pub async fn dialog(&self) -> Result<Option<Dialog>> {
        match &self.inner.target {
            PageTarget::Bidi(_) => Ok(self.inner.events.dialog()),
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                let text = classic(self.driver().get_alert_text()).await;
                drop(window);
                match text {
                    Ok(message) => Ok(Some(Dialog {
                        kind: "unknown".to_string(),
                        message,
                        default_value: None,
                    })),
                    Err(error) if is_unanswered(&error) => {
                        Err(error).context("look for an open dialog")
                    }
                    Err(error) => {
                        tracing::trace!("no dialog to read: {error:#}");
                        Ok(None)
                    }
                }
            }
        }
    }

    /// Accept or dismiss the open dialog, typing `prompt_text` into a prompt first.
    pub async fn handle_dialog(&self, accept: bool, prompt_text: Option<String>) -> Result<()> {
        match &self.inner.target {
            PageTarget::Bidi(context) => {
                // Off the record before the answer is sent, as Playwright's dialog
                // manager does: an answer that fails leaves no dialog to wait on.
                self.inner.events.set_dialog(None);
                self.bidi_handle()?
                    .send(HandleUserPrompt {
                        context: context.clone(),
                        accept: Some(accept),
                        user_text: prompt_text,
                    })
                    .await?;
            }
            PageTarget::Classic(_) => {
                let window = self.classic_window().await?;
                if let Some(text) = prompt_text {
                    classic(self.driver().send_alert_text(text))
                        .await
                        .context("type into the prompt")?;
                }
                if accept {
                    classic(self.driver().accept_alert())
                        .await
                        .context("accept the dialog")?;
                } else {
                    classic(self.driver().dismiss_alert())
                        .await
                        .context("dismiss the dialog")?;
                }
                drop(window);
            }
        }
        Ok(())
    }

    pub fn on_dialog(&self) -> broadcast::Receiver<Dialog> {
        self.inner.events.dialog_tx.subscribe()
    }

    // ── console and network ────────────────────────────────────────────────

    /// Console messages newer than `seq` (0 for all retained).
    pub async fn console_messages(&self, after: u64) -> Result<Vec<ConsoleMessage>> {
        self.sync_capture().await?;
        Ok(self.inner.events.console_after(after))
    }

    /// Requests newer than `seq` (0 for all retained).
    pub async fn network_requests(&self, after: u64) -> Result<Vec<NetworkEntry>> {
        self.sync_capture().await?;
        Ok(self.inner.events.network_after(after))
    }

    /// Live console messages. Where the driver sends no network events the page
    /// captures them itself: a BiDi page is drained every 200ms while anyone
    /// listens, and a Classic page delivers on each history read.
    pub fn on_console(&self) -> broadcast::Receiver<ConsoleMessage> {
        let receiver = self.inner.events.console_tx.subscribe();
        self.pump_capture();
        receiver
    }

    /// Live settled requests, delivered as [`Page::on_console`] delivers messages.
    pub fn on_network(&self) -> broadcast::Receiver<NetworkEntry> {
        let receiver = self.inner.events.network_tx.subscribe();
        self.pump_capture();
        receiver
    }

    pub(crate) async fn sync_capture(&self) -> Result<()> {
        if self.context.session.coverage.live_network {
            return Ok(());
        }
        let drained: Drained = self
            .call_json(&Frame::top(), "(lib) => lib.drainCapture()", Vec::new())
            .await
            .context("drain the page's console and network capture")?;
        for message in drained.console {
            self.inner.events.push_console_message(ConsoleMessage {
                seq: 0,
                level: message.level,
                text: message.text,
                timestamp: message.time,
                location: None,
                stack: Vec::new(),
                leaving: message.leaving,
                uncaught: message.uncaught,
            });
        }
        for request in drained.network {
            self.inner.events.push_network(NetworkEntry {
                seq: 0,
                id: format!("capture-{}", request.time),
                method: request.method,
                url: request.url,
                status: request.status,
                status_text: None,
                mime_type: None,
                error: request.error,
                started: request.time,
                settled_at: Some(request.time.saturating_add(request.duration_ms)),
                duration_ms: Some(request.duration_ms),
                request_headers: Vec::new(),
                response_headers: request.headers,
                initiator_type: Some(request.initiator),
                leaving: request.leaving,
            });
        }
        Ok(())
    }

    /// Wait until no fetch or XHR request has been in flight for `quiet`, as
    /// Playwright's `networkidle`. Past `deadline` it fails, naming the requests
    /// still open. Without [`Coverage::live_network`](crate::Coverage::live_network) only finished requests are
    /// seen, so it waits for `quiet` alone.
    pub async fn wait_for_network_idle(&self, quiet: Duration, deadline: Duration) -> Result<()> {
        let give_up = tokio::time::Instant::now()
            .checked_add(deadline)
            .context("the network-idle deadline overflows the clock")?;
        let mut activity = self.inner.events.activity.subscribe();
        loop {
            self.sync_capture().await?;
            activity.borrow_and_update();
            let open = self.inner.events.open_fetches();
            let woke = if open.is_empty() {
                match tokio::time::timeout(quiet, activity.changed()).await {
                    Err(_) => return Ok(()),
                    Ok(woke) => woke,
                }
            } else {
                match tokio::time::timeout_at(give_up, activity.changed()).await {
                    Err(_) => bail!(
                        "the page still had {} request(s) in flight after {deadline:?}: {}",
                        open.len(),
                        open.join(", ")
                    ),
                    Ok(woke) => woke,
                }
            };
            woke.context("the page's event stream ended")?;
        }
    }

    // ── routing ────────────────────────────────────────────────────────────

    /// Intercept requests whose URL matches `glob` (BiDi only).
    pub async fn route(&self, glob: &str, handler: RouteHandler) -> Result<()> {
        let (PageTarget::Bidi(context), true) = (
            &self.inner.target,
            self.context.session.coverage.interception,
        ) else {
            bail!(
                "{} over {} cannot intercept requests",
                self.context.browser.engine,
                self.protocol()
            );
        };
        if self.inner.events.routes.add(glob.to_string(), handler) {
            let intercept = self
                .bidi_handle()?
                .send(AddIntercept {
                    phases: vec![InterceptPhase::BeforeRequestSent],
                    contexts: vec![context.clone()],
                    url_patterns: None,
                })
                .await?;
            self.inner.events.routes.set_intercept(intercept.intercept);
        }
        Ok(())
    }

    pub async fn unroute(&self, glob: &str) -> Result<()> {
        if let Some(intercept) = self.inner.events.routes.remove(glob) {
            self.bidi_handle()?
                .send(RemoveIntercept { intercept })
                .await?;
        }
        Ok(())
    }

    pub fn routes(&self) -> Vec<String> {
        self.inner.events.routes.patterns()
    }

    // ── plumbing ───────────────────────────────────────────────────────────

    fn bidi_handle(&self) -> Result<&BidiChannel> {
        self.context
            .session
            .bidi
            .as_ref()
            .context("this page's session has no BiDi connection")
    }

    /// How many times onday's sandbox in `context` was replaced.
    fn sandbox_renewals(&self, context: &BrowsingContextId) -> u32 {
        self.inner
            .sandboxes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(context)
            .copied()
            .unwrap_or(0)
    }

    fn renew_sandbox(&self, context: &BrowsingContextId) {
        let mut sandboxes = self
            .inner
            .sandboxes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let renewals = sandboxes.entry(context.clone()).or_insert(0);
        *renewals = renewals.saturating_add(1);
    }

    /// The BiDi browsing context holding `frame`'s document.
    fn bidi_context(&self, frame: &Frame) -> Result<BrowsingContextId> {
        match (&frame.target, &self.inner.target) {
            (FrameTarget::Top, PageTarget::Bidi(context)) => Ok(context.clone()),
            (FrameTarget::Bidi(context), PageTarget::Bidi(_)) => Ok(context.clone()),
            _ => bail!("frame {:?} does not belong to a BiDi page", frame.prefix),
        }
    }

    /// Run `op` with the Classic session switched into `frame`, then back to the top
    /// document, which every other Classic command assumes.
    async fn in_classic_frame<T, F, Fut>(&self, frame: &Frame, op: F) -> Result<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let path = match &frame.target {
            FrameTarget::Top => &[][..],
            FrameTarget::Classic(path) => path.as_slice(),
            FrameTarget::Bidi(_) => {
                bail!("frame {} does not belong to a Classic page", frame.prefix)
            }
        };
        let mut window = self.classic_window().await?;
        // Unknown while inside a frame, so that after a call dropped there the next
        // one switches to the window again, which also leaves the frame.
        let shown = if path.is_empty() { None } else { window.take() };
        let result = classic(async {
            for iframe in path {
                iframe
                    .clone()
                    .enter_frame()
                    .await
                    .with_context(|| format!("enter frame {}", frame.prefix))?;
            }
            op().await
        })
        .await;
        if result.as_ref().is_err_and(is_unanswered) {
            return result;
        }
        if !path.is_empty() {
            let reset = classic(self.driver().enter_default_frame())
                .await
                .context("return to the top document");
            if let Err(error) = reset {
                return match result {
                    Ok(_) => Err(error),
                    Err(failure) => {
                        tracing::warn!("{error:#}");
                        Err(failure)
                    }
                };
            }
            *window = shown;
        }
        drop(window);
        result
    }

    /// Switch the Classic session to this page's window; held for one command.
    pub(crate) async fn classic_window(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<WindowHandle>>> {
        let PageTarget::Classic(handle) = &self.inner.target else {
            bail!("not a Classic page");
        };
        let mut current = self.context.session.classic_window.lock().await;
        if current.as_ref() != Some(handle) {
            *current = None;
            classic(self.driver().switch_to_window(handle.clone()))
                .await
                .context("switch to the page's window")?;
            *current = Some(handle.clone());
        }
        Ok(current)
    }
}

/// How many characters one command types. Safari takes about 10 ms for each, and
/// every command has to be answered within its budget.
const TYPED_PER_COMMAND: usize = 500;

/// Keyboard input to the focused element.
pub struct Keyboard<'a> {
    page: &'a Page,
    frame: Frame,
}

impl Keyboard<'_> {
    /// Press a key or chord such as `Enter` or `Control+A`.
    pub async fn press(&self, combo: &str) -> Result<()> {
        let Chord { modifiers, key } = parse_chord(combo)?;
        let mut actions: Vec<KeyAction> = modifiers
            .iter()
            .map(|value| KeyAction::KeyDown {
                value: value.clone(),
            })
            .collect();
        actions.push(KeyAction::KeyDown { value: key.clone() });
        actions.push(KeyAction::KeyUp { value: key });
        actions.extend(modifiers.iter().rev().map(|value| KeyAction::KeyUp {
            value: value.clone(),
        }));
        self.page.keys(&self.frame, actions).await
    }

    /// Type text a character at a time.
    pub async fn type_text(&self, text: &str) -> Result<()> {
        let characters: Vec<char> = text.chars().collect();
        for part in characters.chunks(TYPED_PER_COMMAND) {
            let actions = part
                .iter()
                .flat_map(|character| {
                    [
                        KeyAction::KeyDown {
                            value: character.to_string(),
                        },
                        KeyAction::KeyUp {
                            value: character.to_string(),
                        },
                    ]
                })
                .collect();
            self.page.keys(&self.frame, actions).await?;
        }
        Ok(())
    }

    pub async fn down(&self, key: &str) -> Result<()> {
        self.page
            .keys(
                &self.frame,
                vec![KeyAction::KeyDown {
                    value: key_value(key)?,
                }],
            )
            .await
    }

    pub async fn up(&self, key: &str) -> Result<()> {
        self.page
            .keys(
                &self.frame,
                vec![KeyAction::KeyUp {
                    value: key_value(key)?,
                }],
            )
            .await
    }
}

/// Pointer input in viewport coordinates.
pub struct Mouse<'a> {
    page: &'a Page,
}

impl Mouse<'_> {
    pub async fn click(&self, horizontal: i64, vertical: i64, button: MouseButton) -> Result<()> {
        self.page
            .click_at(
                ClickPoint {
                    origin: PointerOrigin::Viewport,
                    horizontal,
                    vertical,
                },
                button,
                1,
                &[],
            )
            .await
    }

    pub async fn move_to(&self, horizontal: i64, vertical: i64) -> Result<()> {
        self.page
            .pointer(
                PointerOrigin::Viewport,
                vec![PointerAction::Move {
                    horizontal,
                    vertical,
                    origin: "viewport",
                }],
            )
            .await
    }

    /// Press the left button at the first of `points`, pass through the rest
    /// and release at the last: a drag, or a stroke on a canvas.
    pub async fn stroke(&self, points: &[(i64, i64)]) -> Result<()> {
        let mut actions = Vec::new();
        for (index, (horizontal, vertical)) in points.iter().copied().enumerate() {
            actions.push(PointerAction::Move {
                horizontal,
                vertical,
                origin: "viewport",
            });
            if index == 0 {
                actions.push(PointerAction::Down { button: 0 });
            }
        }
        if actions.is_empty() {
            bail!("a stroke needs a point to start at");
        }
        actions.push(PointerAction::Up { button: 0 });
        self.page.pointer(PointerOrigin::Viewport, actions).await
    }

    /// Turn the wheel where the mouse was last moved, or at the viewport's top
    /// left corner before it was.
    pub async fn wheel(&self, delta_x: i64, delta_y: i64) -> Result<()> {
        let (horizontal, vertical) = *self.page.inner.lock_mouse();
        self.page
            .wheel(horizontal, vertical, delta_x, delta_y)
            .await
    }

    /// Turn the wheel with the pointer at a viewport point: where the pointer
    /// is decides which scroller moves.
    pub async fn wheel_at(
        &self,
        horizontal: i64,
        vertical: i64,
        delta_x: i64,
        delta_y: i64,
    ) -> Result<()> {
        self.page
            .wheel(horizontal, vertical, delta_x, delta_y)
            .await
    }
}

/// Touch input in viewport coordinates, where
/// [`Coverage::touch`](crate::Coverage::touch) allows it.
pub struct Touchscreen<'a> {
    page: &'a Page,
}

impl Touchscreen<'_> {
    /// Tap a point of the page. In Firefox a point over a frame from another
    /// site reaches nothing: tap an element of the frame with
    /// [`Locator::tap`](crate::Locator::tap) instead.
    pub async fn tap(&self, horizontal: i64, vertical: i64) -> Result<()> {
        self.page
            .tap_at(ClickPoint {
                origin: PointerOrigin::Viewport,
                horizontal,
                vertical,
            })
            .await
    }
}

/// `None` when a runtime call found its document without the runtime.
fn present(text: String) -> Option<String> {
    (text != js::RUNTIME_MISSING).then_some(text)
}

/// Element handles only mean something inside their own frame.
fn check_frames(frame: &Frame, args: &[JsArg]) -> Result<()> {
    for arg in args {
        if let JsArg::El(element) = arg
            && element.frame != *frame
        {
            bail!(
                "an element of frame {:?} cannot be used in frame {:?}",
                element.frame.prefix,
                frame.prefix
            );
        }
    }
    Ok(())
}

fn single_char(value: &str) -> Result<char> {
    let mut chars = value.chars();
    match (chars.next(), chars.next()) {
        (Some(character), None) => Ok(character),
        _ => bail!("{value:?} is not a single key"),
    }
}

fn finite(value: f64) -> Result<serde_json::Number> {
    serde_json::Number::from_f64(value)
        .with_context(|| format!("script argument {value} is not a finite number"))
}

fn decode_png(data: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .context("decode the screenshot")
}

pub(crate) fn quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub(crate) fn abbreviate(script: &str) -> String {
    let flat = script.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 80 {
        format!("{}…", flat.chars().take(80).collect::<String>())
    } else {
        flat
    }
}

/// The load phase a BiDi navigation waits for; `None` returns at commit, which
/// is also where a ready-script wait starts.
/// How long a driver that reports an interrupting navigation after answering
/// the navigate command it interrupted gets to report it.
const INTERRUPTION_GRACE: Duration = Duration::from_secs(1);

/// Whether a Classic command failed because the window was between two documents.
fn window_between_documents(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<WebDriverError>()
            .is_some_and(|error| matches!(error.as_inner(), WebDriverErrorInner::NoSuchWindow(_)))
    })
}

/// Where a Classic navigation stands against the document it started on.
enum ClassicDeparture {
    /// The browser has left it.
    Left,
    /// Still current, as it is under the `none` page-load strategy until the
    /// browser starts on the next document.
    Pending,
}

/// Where a Classic navigation stands against what its page-load strategy promised.
enum ClassicArrival {
    Settled,
    /// On the new document, which has not loaded as far as promised.
    Loading,
    /// Not yet off the document it started on.
    Leaving,
}

/// Whether navigating from `from` to `to` only moves to a fragment of the same
/// document, which keeps the document.
fn moves_within(from: &str, to: &str) -> bool {
    let document = |url: &str| {
        url.split_once('#')
            .map_or(url, |(document, _)| document)
            .to_string()
    };
    to.contains('#') && document(from) == document(to)
}

fn load_phase(wait: WaitUntil, has_ready_script: bool) -> Option<LoadPhase> {
    match wait {
        WaitUntil::Commit => None,
        WaitUntil::Ready if has_ready_script => None,
        WaitUntil::DomContentLoaded => Some(LoadPhase::DomContentLoaded),
        WaitUntil::Load | WaitUntil::Ready => Some(LoadPhase::Loaded),
    }
}

/// The pointer's target was replaced before any input was sent, as an element
/// is when its frame restarts its document, so the action can aim again.
#[derive(Debug)]
pub(crate) struct TargetReplaced;

impl std::fmt::Display for TargetReplaced {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the target element was replaced before the pointer reached it")
    }
}

impl std::error::Error for TargetReplaced {}

#[cfg(test)]
mod tests {
    use super::moves_within;

    #[test]
    fn only_a_fragment_of_the_same_document_moves_within_it() {
        assert!(moves_within(
            "http://host/second",
            "http://host/second#below"
        ));
        assert!(moves_within(
            "http://host/second#top",
            "http://host/second#below"
        ));
        assert!(!moves_within("http://host/second", "http://host/second"));
        assert!(!moves_within("http://host/", "http://host/second#below"));
        assert!(!moves_within(
            "http://host/second#top",
            "http://host/second"
        ));
    }
}
