//! Waiting for an element only while the page could still bring it. Once the page
//! has settled without it, the wait says so and names what the page shows instead.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::sync::broadcast;

use crate::events::{ConsoleMessage, LoadPhase, NetworkEntry};
use crate::frame::Frame;
use crate::locator::{Locator, Search, is_browser_gone};
use crate::page::{JsArg, Page};
use crate::poll::Backoff;

/// How long a page must hold still before it counts as settled.
const QUIET: Duration = Duration::from_millis(1500);

/// How long the page has to show what a failed request or an uncaught error led
/// to, before either ends the wait: the awaited text can be the error message.
const AFTERMATH: Duration = Duration::from_millis(300);

/// The longest gap between looks at the page during [`AFTERMATH`].
const AFTERMATH_GAP: Duration = Duration::from_millis(100);

/// How many near matches an absence names.
const NEAREST: i64 = 5;

/// How [`Locator::wait_for_settled`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Visible,
    /// The page settled and nothing on it matches, hidden or not.
    Absent(Absence),
}

/// A page that settled without the awaited element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Absence {
    /// How long the page has been quiet.
    pub quiet: Duration,
    /// Selectors of the visible elements whose text, name or id comes closest to
    /// the awaited one's, closest first; empty when none comes close.
    pub nearest: Vec<String>,
}

/// Why a wait ended before its element, its timeout or a settled page: the page
/// did something after which the element is not expected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutShort {
    RequestFailed {
        method: String,
        url: String,
        status: u16,
    },
    Uncaught {
        text: String,
    },
    LeftOrigin {
        from: String,
        to: String,
    },
}

impl std::fmt::Display for CutShort {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RequestFailed {
                method,
                url,
                status,
            } => write!(formatter, "{method} {url} answered {status}"),
            Self::Uncaught { text } => write!(formatter, "the page threw an error: {text}"),
            Self::LeftOrigin { from, to } => {
                write!(formatter, "the page went from {from} to {to}")
            }
        }
    }
}

impl std::error::Error for CutShort {}

/// What one document reports about its own stillness.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentState {
    quiet_ms: u64,
    complete: bool,
    origin: String,
    /// Whether requests made before the page's own capture was in place may still
    /// be open, where the driver reports none.
    unseen_requests: bool,
    /// Requests the page's own capture has in flight, where the driver reports none.
    open_requests: Vec<String>,
}

/// One look at the page.
enum Look {
    Visible,
    Missing {
        search: Search,
        documents: Vec<DocumentState>,
        /// Why the selector could not be resolved, when it could not.
        trouble: Option<anyhow::Error>,
    },
}

/// The page's failures since the wait began.
struct Failures {
    console: broadcast::Receiver<ConsoleMessage>,
    network: broadcast::Receiver<NetworkEntry>,
}

impl Failures {
    fn since_now(page: &Page) -> Failures {
        Failures {
            console: page.on_console(),
            network: page.on_network(),
        }
    }

    /// The next failure that speaks against the element coming.
    fn next(&mut self) -> Option<CutShort> {
        while let Some(entry) = received(&mut self.network) {
            if let Some(status) = entry.status
                && status >= 400
                && entry.is_fetch()
                && !entry.leaving
            {
                return Some(CutShort::RequestFailed {
                    method: entry.method,
                    url: entry.url,
                    status,
                });
            }
        }
        while let Some(message) = received(&mut self.console) {
            // Browsers report a ResizeObserver that needs another frame as an
            // error, and deliver what it missed in that frame.
            if message.uncaught && !message.leaving && !message.text.contains("ResizeObserver loop")
            {
                return Some(CutShort::Uncaught { text: message.text });
            }
        }
        None
    }
}

/// The next event waiting in `receiver`, past any it dropped.
fn received<Event: Clone>(receiver: &mut broadcast::Receiver<Event>) -> Option<Event> {
    loop {
        match receiver.try_recv() {
            Ok(event) => return Some(event),
            Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                tracing::debug!("a wait missed {missed} of the page's events");
            }
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                return None;
            }
        }
    }
}

impl Locator {
    /// Wait for the first match to be visible, but no longer than the page could
    /// still bring it. A page is settled once its documents are loaded and, for
    /// 1.5 seconds, no fetch or XHR was in flight, no navigation was pending and
    /// nothing changed in the documents the selector is searched in. A match that
    /// exists without being visible is still on its way, so it keeps the wait
    /// going until the timeout, as does a page that never settles.
    ///
    /// Fails early with [`CutShort`] when a fetch or XHR answers 4xx or 5xx, when
    /// the page throws an uncaught error, or when it settles on another origin.
    ///
    /// Classic sessions cannot see the requests a page makes while it loads, nor
    /// how they end, so there a page is not settled until 10 seconds after its
    /// navigation began.
    ///
    /// Content pushed to a settled page, as over a WebSocket, is not waited for:
    /// use [`Locator::wait_for`].
    pub async fn wait_for_settled(&self) -> Result<Settled> {
        let timeout = self.timeout(None);
        self.bounded(timeout, self.watch_until_settled(timeout))
            .await
    }

    async fn watch_until_settled(&self, timeout: Duration) -> Result<Settled> {
        let wanted = self.first();
        let page = self.page();
        let started = Instant::now();
        // A page that captures its own requests may still hold earlier ones,
        // which are not failures of this wait.
        if let Err(error) = page.sync_capture().await {
            tracing::debug!("draining the page's capture before a wait: {error:#}");
        }
        let mut failures = Failures::since_now(page);
        let mut failed: Option<(Instant, CutShort)> = None;
        let mut origin: Option<String> = None;
        let mut busy_at = started;
        let mut gap = Backoff::FAST.start;
        loop {
            let holding = if page.inner.events.dialog().is_some() {
                busy_at = Instant::now();
                "a dialog is open".to_string()
            } else {
                match wanted.look().await {
                    Err(error) if is_browser_gone(&error) => return Err(error),
                    Err(error) => {
                        busy_at = Instant::now();
                        format!("{error:#}")
                    }
                    Ok(Look::Visible) => return Ok(Settled::Visible),
                    Ok(Look::Missing {
                        search,
                        documents,
                        trouble,
                    }) => {
                        let landed = documents
                            .first()
                            .map(|top| top.origin.clone())
                            .filter(|landed| landed != "null");
                        let from = origin.clone().or_else(|| landed.clone());
                        origin.clone_from(&from);
                        match page.unsettled(&documents, &mut busy_at) {
                            Err(busy) => busy,
                            Ok(quiet) => {
                                if let Some(trouble) = trouble {
                                    return Err(trouble);
                                }
                                match wanted.hidden_match(&search).await? {
                                    Some(hidden) => {
                                        format!("{hidden} matches but is not visible")
                                    }
                                    None => {
                                        if let (Some(from), Some(to)) = (from, landed)
                                            && from != to
                                        {
                                            return Err(CutShort::LeftOrigin { from, to })
                                                .with_context(|| self.gave_up());
                                        }
                                        let nearest = wanted.nearest(&search).await?;
                                        return Ok(Settled::Absent(Absence { quiet, nearest }));
                                    }
                                }
                            }
                        }
                    }
                }
            };
            if let Err(error) = page.sync_capture().await {
                tracing::debug!("draining the page's capture during a wait: {error:#}");
            }
            if failed.is_none() {
                failed = failures.next().map(|failure| (Instant::now(), failure));
            }
            if let Some((since, failure)) = &failed
                && since.elapsed() > AFTERMATH
            {
                return Err(failure.clone()).with_context(|| self.gave_up());
            }
            if started.elapsed() > timeout {
                bail!(
                    "{} did not become visible within {:?}: {holding}",
                    self.selector(),
                    started.elapsed()
                );
            }
            let nap = if failed.is_some() {
                gap.min(AFTERMATH_GAP)
            } else {
                gap
            };
            tokio::time::sleep(nap).await;
            gap = Backoff::FAST.next_gap(gap);
        }
    }

    fn gave_up(&self) -> String {
        format!("gave up waiting for {}", self.selector())
    }

    async fn look(&self) -> Result<Look> {
        let (search, trouble) = match self.search().await {
            Ok(search) => (search, None),
            Err(error) if is_browser_gone(&error) => return Err(error),
            Err(error) => (
                Search {
                    frames: vec![Frame::top()],
                    rest: self.selector().to_string(),
                    elements: Vec::new(),
                },
                Some(error),
            ),
        };
        if let Some(element) = search.elements.first()
            && self
                .page()
                .call_on(element, "(lib, el) => lib.isVisible(el)", Vec::new())
                .await?
        {
            return Ok(Look::Visible);
        }
        let mut documents = Vec::new();
        for frame in &search.frames {
            documents.push(
                self.page()
                    .call_json(frame, "(lib) => lib.documentState()", Vec::new())
                    .await
                    .context("read whether the page has settled")?,
            );
        }
        Ok(Look::Missing {
            search,
            documents,
            trouble,
        })
    }

    /// The first match counting ones nobody sees, described.
    async fn hidden_match(&self, search: &Search) -> Result<Option<String>> {
        self.ask_last_frame(
            search,
            "(lib, selector, attr, prefix) => lib.hiddenMatch(selector, attr, prefix)",
            Vec::new(),
        )
        .await
        .with_context(|| format!("look for a hidden {}", self.selector()))
    }

    async fn nearest(&self, search: &Search) -> Result<Vec<String>> {
        self.ask_last_frame(
            search,
            "(lib, selector, attr, prefix, limit) => lib.nearest(selector, attr, prefix, limit)",
            vec![JsArg::Int(NEAREST)],
        )
        .await
        .with_context(|| format!("look for what is close to {}", self.selector()))
    }

    /// Ask the last document searched about the part of the selector left for it.
    async fn ask_last_frame<Answer: serde::de::DeserializeOwned>(
        &self,
        search: &Search,
        func: &str,
        extra: Vec<JsArg>,
    ) -> Result<Answer> {
        let frame = search
            .frames
            .last()
            .context("the selector was searched in no document")?;
        let mut args = vec![
            JsArg::Str(search.rest.clone()),
            JsArg::Str(self.page().hooks().test_id_attribute().to_string()),
            JsArg::Str(frame.prefix.clone()),
        ];
        args.extend(extra);
        self.page().call_json(frame, func, args).await
    }
}

impl Page {
    /// How long the page has been settled, or what keeps it from being so.
    /// `busy_at` is when it was last seen busy.
    fn unsettled(
        &self,
        documents: &[DocumentState],
        busy_at: &mut Instant,
    ) -> std::result::Result<Duration, String> {
        let events = &self.inner.events;
        let open = if self.context.session.coverage.live_network {
            events.open_fetches()
        } else {
            documents
                .iter()
                .flat_map(|document| document.open_requests.iter().cloned())
                .collect()
        };
        if !open.is_empty() {
            *busy_at = Instant::now();
            return Err(format!(
                "{} request(s) in flight: {}",
                open.len(),
                open.join(", ")
            ));
        }
        let leaving = events.navigation.borrow().phase == LoadPhase::Started;
        if leaving || documents.iter().any(|document| !document.complete) {
            *busy_at = Instant::now();
            return Err("the page is still loading".to_string());
        }
        if !self.context.session.coverage.live_network
            && documents.iter().any(|document| document.unseen_requests)
        {
            return Err("requests the page made while loading may still be in flight".to_string());
        }
        let unchanged = documents
            .iter()
            .map(|document| Duration::from_millis(document.quiet_ms))
            .min()
            .unwrap_or_default();
        let quiet = events
            .last_fetch()
            .map_or(unchanged, |at| unchanged.min(at.elapsed()))
            .min(busy_at.elapsed());
        if quiet < QUIET {
            return Err(format!("the page last changed {quiet:?} ago"));
        }
        Ok(quiet)
    }
}
