//! Browser automation over WebDriver BiDi, falling back to WebDriver Classic.
//!
//! ```no_run
//! # async fn run() -> anyhow::Result<()> {
//! use onday::prelude::*;
//!
//! let browser = Browser::launch(LaunchOptions::new(Engine::Firefox)).await?;
//! let page = browser.default_context(ContextOptions::default()).await?.page().await?;
//! page.goto("https://example.com", WaitUntil::Load).await?;
//! page.get_by_role("link", Some("More information")).click().await?;
//! expect_page(&page).to_have_url("**/iana.org/**").await?;
//! browser.close().await?;
//! # Ok(()) }
//! ```

pub mod browser;
pub mod channel;
pub mod context;
pub mod cookie;
pub mod dom;
pub mod engine;
pub mod events;
pub mod expect;
pub mod hooks;
pub mod install;
pub mod js;
pub mod keys;
pub mod launch;
pub mod locator;
pub mod page;
pub mod poll;
pub mod route;
pub mod settle;
pub mod warm;
pub mod webauthn;

mod frame;
mod logged;
mod mapper;
mod navigation;
mod proto;
mod pump;
mod safari;
mod shot;
mod snapshot;
mod typing;

pub use browser::Browser;
pub use channel::{BrowserGone, Health};
pub use context::{BrowserContext, ContextOptions};
pub use cookie::{Cookie, SameSite};
pub use dom::{escape_attr, testid_selector};
pub use engine::Engine;
pub use events::{ConsoleMessage, Dialog, DialogPolicy, Header, NetworkEntry};
pub use expect::{LocatorAssertions, PageAssertions, expect, expect_page};
pub use hooks::{AppHooks, DefaultHooks};
pub use install::{cached_drivers, cached_minidriver, drivers_dir, install_driver};
pub use launch::{
    Coverage, DriverSource, LaunchOptions, PageLoadStrategy, PromptBehavior, Protocol,
};
pub use locator::{
    BoundingBox, ClickOptions, ElementInfo, ElementState, Locator, StrictModeViolation,
};
pub use page::{Keyboard, Mouse, MouseButton, Page, ScreenshotOptions, Touchscreen, WaitUntil};
pub use poll::{Backoff, poll_until, poll_until_blocking, poll_until_ok, poll_until_reporting};
pub use route::{Fulfill, InterceptedRequest, RouteAction, RouteHandler};
pub use settle::{Absence, CutShort, Settled};
pub use webauthn::{Authenticator, VirtualAuthenticatorOptions};

/// Common imports.
pub mod prelude {
    pub use crate::{
        Browser, BrowserContext, ClickOptions, ContextOptions, DialogPolicy, Engine, LaunchOptions,
        Locator, Page, WaitUntil, escape_attr, expect, expect_page, testid_selector,
    };
}
