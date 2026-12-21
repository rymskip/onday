//! How a browser is started: engine, flags, and where its WebDriver server comes from.

use std::path::PathBuf;

use crate::engine::Engine;

/// The protocol a session ended up speaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Bidi,
    Classic,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Protocol::Bidi => "bidi",
            Protocol::Classic => "classic",
        })
    }
}

/// What a session can do beyond what every driver offers. A BiDi driver may
/// implement only part of the protocol, so the protocol alone does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Coverage {
    /// onday's runtime runs in a sandbox the page's scripts cannot reach or
    /// disturb; otherwise it shares the page's globals.
    pub sandbox: bool,
    /// Live events report navigations as they start, commit or fail.
    pub navigation_events: bool,
    /// Requests arrive as live events, in flight included. Otherwise the page
    /// records its own fetch and XHR calls and reports each once it settles.
    pub live_network: bool,
    /// The console and the page's own requests are captured from the document's
    /// first script. Otherwise capture starts at onday's first call into the
    /// document, and what the page does while it loads is missed.
    pub load_capture: bool,
    /// `Page::route` can intercept requests.
    pub interception: bool,
    /// `Browser::new_context` isolates a context inside the one browser rather
    /// than launching another.
    pub user_contexts: bool,
    /// `Browser::new_context` can open another context at all. Without user
    /// contexts it launches another browser, which Safari, allowing one
    /// automation session per machine, cannot.
    pub extra_contexts: bool,
    /// `ContextOptions::downloads_dir` decides where downloads go.
    pub directed_downloads: bool,
    /// A screenshot can take the whole scrollable document.
    pub full_page_screenshots: bool,
    /// `Locator::tap` and `Touchscreen::tap` can send touch input.
    pub touch: bool,
    /// `Page::add_virtual_authenticator` can attach a WebAuthn authenticator.
    pub virtual_authenticators: bool,
    /// `BrowserContext::add_cookies` keeps a cookie whose domain has no leading
    /// dot to that one host, so a host no page is on can be given one. Without
    /// it a domain covers its subdomains too, and only `Page::add_host_cookies`
    /// keeps a cookie to one host.
    pub remote_host_cookies: bool,
}

impl Coverage {
    pub(crate) fn of(engine: Engine, protocol: Protocol) -> Coverage {
        // WebKit's BiDi has no sandboxes, network events or interception, no user
        // contexts and no download behaviour. Its driver accepts a subscription to
        // network events and then sends none.
        let full_bidi = match (protocol, engine) {
            (Protocol::Bidi, Engine::Chromium | Engine::Firefox) => true,
            (Protocol::Bidi, Engine::Webkit | Engine::Safari) | (Protocol::Classic, _) => false,
        };
        Coverage {
            sandbox: full_bidi,
            navigation_events: protocol == Protocol::Bidi,
            live_network: full_bidi,
            // Classic has no preload scripts to install the capture before the page runs.
            load_capture: protocol == Protocol::Bidi,
            interception: full_bidi,
            user_contexts: full_bidi,
            extra_contexts: match engine {
                Engine::Chromium | Engine::Firefox | Engine::Webkit => true,
                Engine::Safari => false,
            },
            directed_downloads: full_bidi,
            full_page_screenshots: protocol == Protocol::Bidi,
            touch: full_bidi,
            // Safari's driver takes an authenticator and then answers no ceremony
            // with it; minidriver has no such command.
            virtual_authenticators: match engine {
                Engine::Chromium | Engine::Firefox => true,
                Engine::Webkit | Engine::Safari => false,
            },
            remote_host_cookies: full_bidi,
        }
    }
}

/// What the driver does with a dialog no command expected (W3C `unhandledPromptBehavior`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptBehavior {
    /// Leave it open so it can be observed and answered; commands fail until then.
    #[default]
    Ignore,
    Accept,
    Dismiss,
    AcceptAndNotify,
    DismissAndNotify,
}

impl PromptBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            PromptBehavior::Ignore => "ignore",
            PromptBehavior::Accept => "accept",
            PromptBehavior::Dismiss => "dismiss",
            PromptBehavior::AcceptAndNotify => "accept and notify",
            PromptBehavior::DismissAndNotify => "dismiss and notify",
        }
    }
}

/// When a navigation command returns (W3C `pageLoadStrategy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageLoadStrategy {
    /// Once the `load` event fires.
    #[default]
    Normal,
    /// Once `DOMContentLoaded` fires.
    Eager,
    /// As soon as the new document commits; readiness is the caller's to wait for.
    None,
}

impl PageLoadStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            PageLoadStrategy::Normal => "normal",
            PageLoadStrategy::Eager => "eager",
            PageLoadStrategy::None => "none",
        }
    }
}

/// Where the WebDriver server comes from.
#[derive(Debug, Clone, Default)]
pub enum DriverSource {
    /// Resolve (downloading if needed) and spawn the engine's driver.
    #[default]
    Managed,
    /// Spawn this driver binary.
    Binary(PathBuf),
    /// Connect to a driver or grid already listening at this URL.
    Remote(String),
}

/// Everything needed to start a browser.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub engine: Engine,
    pub headless: bool,
    /// Browser binary; the driver's discovery is used when unset.
    pub executable: Option<PathBuf>,
    /// Extra browser command-line arguments.
    pub args: Vec<String>,
    /// Persistent profile directory; a throwaway profile when unset.
    pub user_data_dir: Option<PathBuf>,
    pub window_size: Option<(u32, u32)>,
    pub no_sandbox: bool,
    pub accept_insecure_certs: bool,
    pub page_load_strategy: PageLoadStrategy,
    pub prompt_behavior: PromptBehavior,
    pub driver: DriverSource,
    /// File that receives the driver's stdout and stderr.
    pub driver_log: Option<PathBuf>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        LaunchOptions {
            engine: Engine::default(),
            headless: true,
            executable: None,
            args: Vec::new(),
            user_data_dir: None,
            window_size: None,
            no_sandbox: false,
            accept_insecure_certs: false,
            page_load_strategy: PageLoadStrategy::Normal,
            prompt_behavior: PromptBehavior::Ignore,
            driver: DriverSource::Managed,
            driver_log: None,
        }
    }
}

impl LaunchOptions {
    pub fn new(engine: Engine) -> Self {
        LaunchOptions {
            engine,
            ..LaunchOptions::default()
        }
    }

    pub fn headed(mut self) -> Self {
        self.headless = false;
        self
    }

    pub fn headless(mut self, headless: bool) -> Self {
        self.headless = headless;
        self
    }

    pub fn executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = Some(path.into());
        self
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn user_data_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.user_data_dir = Some(path.into());
        self
    }

    pub fn window_size(mut self, width: u32, height: u32) -> Self {
        self.window_size = Some((width, height));
        self
    }

    pub fn no_sandbox(mut self) -> Self {
        self.no_sandbox = true;
        self
    }

    pub fn accept_insecure_certs(mut self) -> Self {
        self.accept_insecure_certs = true;
        self
    }

    pub fn page_load_strategy(mut self, strategy: PageLoadStrategy) -> Self {
        self.page_load_strategy = strategy;
        self
    }

    pub fn prompt_behavior(mut self, behavior: PromptBehavior) -> Self {
        self.prompt_behavior = behavior;
        self
    }

    pub fn driver(mut self, source: DriverSource) -> Self {
        self.driver = source;
        self
    }

    pub fn driver_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.driver_log = Some(path.into());
        self
    }
}
