//! Console, network and dialog history per page, fed by BiDi event streams or,
//! on WebDriver Classic, by the in-page capture script.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thirtyfour::bidi::events::{
    ContextCreated, ContextDestroyed, DomContentLoaded, FragmentNavigated, Load, NavigationAborted,
    NavigationCommitted, NavigationFailed, UserPromptClosed, UserPromptOpened,
};
use thirtyfour::bidi::{BidiEvent, BrowsingContextId, NavigationId, RawEvent, RawEventStream};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::channel::BidiChannel;
use crate::launch::Coverage;
use crate::logged::with_contents;
use crate::proto::{
    BeforeRequestSentEvent, FetchErrorEvent, LogEntryEvent, NavigationStartedEvent,
    ResponseCompletedEvent, WireHeader,
};
use crate::route::RouteTable;

const CONSOLE_CAP: usize = 5000;
const NETWORK_CAP: usize = 5000;

/// One console message or uncaught error.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsoleMessage {
    /// Monotonic per page, so callers can ask for "everything after N".
    pub seq: u64,
    /// `debug`, `info`, `warn` or `error`.
    pub level: String,
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub timestamp: u64,
    /// `url:line:column` of the call site, when the browser reports one.
    pub location: Option<String>,
    /// Every frame of the call, innermost first, as `url:line:column`. The
    /// first frame can be a wrapper the page put around `console`, so the
    /// caller is often further down.
    #[serde(default)]
    pub stack: Vec<String>,
    /// Logged by a document the page had already begun to navigate away from.
    /// Firefox cancels such a document's requests and still runs the handlers
    /// that report them; nobody sees that document again.
    #[serde(default)]
    pub leaving: bool,
    /// An error the page threw and did not catch, or a promise it left rejected,
    /// rather than a call to `console`.
    #[serde(default)]
    pub uncaught: bool,
}

/// An HTTP header.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl From<&WireHeader> for Header {
    fn from(header: &WireHeader) -> Self {
        Header {
            name: header.name.clone(),
            value: header.value.as_text(),
        }
    }
}

/// One request and, once it settles, its response or failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkEntry {
    pub seq: u64,
    pub id: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub status_text: Option<String>,
    pub mime_type: Option<String>,
    pub error: Option<String>,
    /// When the browser started the request: milliseconds since the Unix epoch.
    pub started: u64,
    /// When onday learned the request finished or failed, by its own clock:
    /// milliseconds since the Unix epoch. Chromium stamps every event of a
    /// request with its start, so the protocol's own timestamps cannot say.
    pub settled_at: Option<u64>,
    pub duration_ms: Option<u64>,
    pub request_headers: Vec<Header>,
    pub response_headers: Vec<Header>,
    /// What started the request, as the browser names it (`fetch`,
    /// `xmlhttprequest`, `script`, `img`, ...); `None` when it does not say.
    pub initiator_type: Option<String>,
    /// Ended with the document that made it. WebKit cancels such requests with
    /// the message it gives any failure, so only the in-page capture can tell,
    /// and Chromium can report no end at all. Where a live event does report
    /// the cancellation, `error` names it instead (`net::ERR_ABORTED`,
    /// `NS_BINDING_ABORTED`).
    #[serde(default)]
    pub leaving: bool,
}

impl NetworkEntry {
    pub fn is_settled(&self) -> bool {
        self.status.is_some() || self.error.is_some()
    }

    /// Whether the page's own code made the request with `fetch` or XHR.
    pub fn is_fetch(&self) -> bool {
        matches!(
            self.initiator_type.as_deref(),
            Some("fetch" | "xmlhttprequest")
        )
    }
}

impl From<&BeforeRequestSentEvent> for NetworkEntry {
    fn from(event: &BeforeRequestSentEvent) -> Self {
        NetworkEntry {
            seq: 0,
            id: event.request.request.as_str().to_string(),
            method: event.request.method.clone(),
            url: event.request.url.clone(),
            status: None,
            status_text: None,
            mime_type: None,
            error: None,
            started: event.timestamp,
            settled_at: None,
            duration_ms: None,
            request_headers: event.request.headers.iter().map(Header::from).collect(),
            response_headers: Vec::new(),
            initiator_type: event.request.initiator_type.clone(),
            leaving: false,
        }
    }
}

/// A JavaScript dialog waiting for an answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Dialog {
    /// `alert`, `confirm`, `prompt`, `beforeunload`, or `unknown` on Classic.
    pub kind: String,
    pub message: String,
    pub default_value: Option<String>,
}

/// What a page does with a dialog nobody is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DialogPolicy {
    /// Dismiss it, as Playwright does.
    #[default]
    Dismiss,
    /// Accept it.
    Accept,
    /// Leave it open until answered through [`Page::handle_dialog`](crate::Page::handle_dialog).
    Leave,
}

/// How far the page's newest top-level navigation has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) enum LoadPhase {
    Started,
    /// The new document exists.
    Committed,
    DomContentLoaded,
    #[default]
    Loaded,
    /// Failed or aborted before committing, so no document of its own exists.
    Failed,
}

impl LoadPhase {
    /// Whether a navigation at this phase has loaded at least as far as `wanted`.
    pub(crate) fn reached(self, wanted: LoadPhase) -> bool {
        self != LoadPhase::Failed && self >= wanted
    }
}

/// What one navigation event does to the page's newest navigation.
enum Step {
    Started,
    /// A same-document navigation, which starts and completes in one event.
    InPlace,
    Reached(LoadPhase),
}

/// The page's newest top-level navigation, as the browser's navigation events report it.
#[derive(Debug, Clone, Default)]
pub(crate) struct NavigationState {
    /// Top-level navigations started so far, so a waiter can ignore ones from before its own.
    pub(crate) started: u64,
    pub(crate) id: Option<NavigationId>,
    pub(crate) url: String,
    pub(crate) phase: LoadPhase,
}

#[derive(Debug, Default)]
struct History {
    console: VecDeque<ConsoleMessage>,
    network: VecDeque<NetworkEntry>,
    next_console: u64,
    next_network: u64,
    /// When a fetch or XHR last started or settled.
    last_fetch: Option<Instant>,
    /// The frame that made each request still in flight, by the request's id.
    makers: HashMap<String, BrowsingContextId>,
}

impl History {
    fn note_fetch(&mut self, entry: &NetworkEntry) {
        if entry.is_fetch() {
            self.last_fetch = Some(Instant::now());
        }
    }
}

/// The event history and live channels of one page.
#[derive(Debug)]
pub(crate) struct PageEvents {
    history: Mutex<History>,
    dialog: Mutex<Option<Dialog>>,
    pub(crate) policy: Mutex<DialogPolicy>,
    pub(crate) console_tx: broadcast::Sender<ConsoleMessage>,
    pub(crate) network_tx: broadcast::Sender<NetworkEntry>,
    pub(crate) dialog_tx: broadcast::Sender<Dialog>,
    pub(crate) navigation: watch::Sender<NavigationState>,
    /// Bumped whenever a request starts or settles, so a waiter can wake on either.
    pub(crate) activity: watch::Sender<u64>,
    pub(crate) routes: RouteTable,
}

impl PageEvents {
    pub(crate) fn new(policy: DialogPolicy) -> Arc<Self> {
        Arc::new(PageEvents {
            history: Mutex::new(History::default()),
            dialog: Mutex::new(None),
            policy: Mutex::new(policy),
            console_tx: broadcast::channel(1024).0,
            network_tx: broadcast::channel(1024).0,
            dialog_tx: broadcast::channel(16).0,
            navigation: watch::channel(NavigationState::default()).0,
            activity: watch::channel(0).0,
            routes: RouteTable::default(),
        })
    }

    fn lock_history(&self) -> std::sync::MutexGuard<'_, History> {
        self.history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn push_console(
        &self,
        level: String,
        text: String,
        timestamp: u64,
        stack: Vec<String>,
        uncaught: bool,
    ) {
        let leaving = self.navigation.borrow().phase == LoadPhase::Started;
        self.push_console_message(ConsoleMessage {
            seq: 0,
            level,
            text,
            timestamp,
            location: stack.first().cloned(),
            stack,
            leaving,
            uncaught,
        });
    }

    /// Record `message` as the page's next, whose `leaving` its source decided:
    /// the capture script knows it from the document that logged it.
    pub(crate) fn push_console_message(&self, mut message: ConsoleMessage) {
        let message = {
            let mut history = self.lock_history();
            history.next_console = history.next_console.saturating_add(1);
            message.seq = history.next_console;
            history.console.push_back(message.clone());
            if history.console.len() > CONSOLE_CAP {
                history.console.pop_front();
            }
            message
        };
        publish(&self.console_tx, message);
    }

    /// Record `entry`, which `context` asked for, as the page's next request.
    pub(crate) fn request_started(&self, context: BrowsingContextId, mut entry: NetworkEntry) {
        let mut history = self.lock_history();
        if history
            .network
            .iter()
            .any(|known| known.id == entry.id && !known.is_settled())
        {
            return;
        }
        history.next_network = history.next_network.saturating_add(1);
        entry.seq = history.next_network;
        history.note_fetch(&entry);
        history.makers.insert(entry.id.clone(), context);
        history.network.push_back(entry);
        if history.network.len() > NETWORK_CAP
            && let Some(dropped) = history.network.pop_front()
        {
            history.makers.remove(&dropped.id);
        }
        drop(history);
        self.bump_activity();
    }

    /// Settle the fetches and XHRs whose document in `context` is gone, as
    /// Chromium reports no end for one it dropped with its document. `successor`
    /// is when the next document there began, if one did: what started since is
    /// that document's.
    pub(crate) fn document_gone(&self, context: &BrowsingContextId, successor: Option<u64>) {
        let dropped: Vec<String> = {
            let history = self.lock_history();
            history
                .network
                .iter()
                .filter(|entry| entry.is_fetch() && !entry.is_settled())
                .filter(|entry| successor.is_none_or(|began| entry.started < began))
                .filter(|entry| history.makers.get(&entry.id) == Some(context))
                .map(|entry| entry.id.clone())
                .collect()
        };
        for id in dropped {
            self.request_settled(&id, |entry| {
                entry.error = Some("the document that made the request is gone".to_owned());
                entry.leaving = true;
            });
        }
    }

    fn bump_activity(&self) {
        self.activity
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    pub(crate) fn last_fetch(&self) -> Option<Instant> {
        self.lock_history().last_fetch
    }

    /// URLs of the fetch and XHR requests still in flight.
    pub(crate) fn open_fetches(&self) -> Vec<String> {
        self.lock_history()
            .network
            .iter()
            .filter(|entry| entry.is_fetch() && !entry.is_settled())
            .map(|entry| entry.url.clone())
            .collect()
    }

    pub(crate) fn request_settled(&self, id: &str, settle: impl FnOnce(&mut NetworkEntry)) {
        let finished = now_ms();
        let settled = {
            let mut history = self.lock_history();
            let entry = history
                .network
                .iter_mut()
                .rev()
                .find(|entry| entry.id == id && !entry.is_settled());
            let settled = entry.map(|entry| {
                settle(entry);
                entry.settled_at = finished;
                entry.duration_ms = finished.map(|at| at.saturating_sub(entry.started));
                entry.clone()
            });
            if let Some(entry) = &settled {
                history.note_fetch(entry);
                history.makers.remove(&entry.id);
            }
            settled
        };
        if let Some(entry) = settled {
            self.bump_activity();
            publish(&self.network_tx, entry);
        }
    }

    /// Record a request the capture script saw complete in one piece.
    pub(crate) fn push_network(&self, mut entry: NetworkEntry) {
        let mut history = self.lock_history();
        history.next_network = history.next_network.saturating_add(1);
        entry.seq = history.next_network;
        history.note_fetch(&entry);
        history.network.push_back(entry.clone());
        if history.network.len() > NETWORK_CAP {
            history.network.pop_front();
        }
        drop(history);
        self.bump_activity();
        publish(&self.network_tx, entry);
    }

    pub(crate) fn console_after(&self, seq: u64) -> Vec<ConsoleMessage> {
        self.lock_history()
            .console
            .iter()
            .filter(|message| message.seq > seq)
            .cloned()
            .collect()
    }

    pub(crate) fn network_after(&self, seq: u64) -> Vec<NetworkEntry> {
        self.lock_history()
            .network
            .iter()
            .filter(|entry| entry.seq > seq)
            .cloned()
            .collect()
    }

    pub(crate) fn set_dialog(&self, dialog: Option<Dialog>) {
        let opened = dialog.clone();
        *self
            .dialog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = dialog;
        if let Some(dialog) = opened {
            publish(&self.dialog_tx, dialog);
        }
    }

    /// Whether anyone holds a console or network receiver.
    pub(crate) fn has_live_listeners(&self) -> bool {
        self.console_tx.receiver_count() > 0 || self.network_tx.receiver_count() > 0
    }

    pub(crate) fn dialog(&self) -> Option<Dialog> {
        self.dialog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// A new top-level navigation; a same-document one starts already `Loaded`.
    pub(crate) fn navigation_started(
        &self,
        id: Option<NavigationId>,
        url: String,
        phase: LoadPhase,
    ) {
        self.navigation.send_modify(|state| {
            state.started = state.started.saturating_add(1);
            state.id = id;
            state.url = url;
            state.phase = phase;
        });
    }

    /// Advance the newest navigation. Events for a navigation it replaced are stale,
    /// and a navigation never moves back to an earlier phase. A failure after commit
    /// means a script on the new document replaced it, so the replacement, not a
    /// failure, is what follows.
    pub(crate) fn navigation_reached(
        &self,
        id: Option<&NavigationId>,
        url: String,
        phase: LoadPhase,
    ) {
        self.navigation.send_if_modified(|state| {
            // WebKit aborts the document a scheduled navigation replaces without
            // naming a navigation, after the replacement has started.
            let newest = match (id, phase) {
                (Some(id), _) => state.id.as_ref() == Some(id),
                (None, LoadPhase::Failed) => state.url == url,
                (
                    None,
                    LoadPhase::Started
                    | LoadPhase::Committed
                    | LoadPhase::DomContentLoaded
                    | LoadPhase::Loaded,
                ) => true,
            };
            let advances = match phase {
                LoadPhase::Failed => state.phase == LoadPhase::Started,
                // Firefox labels the replaced document's events with its successor's id,
                // so a load only counts once the navigation has committed.
                LoadPhase::DomContentLoaded | LoadPhase::Loaded => {
                    state.phase >= LoadPhase::Committed
                        && state.phase != LoadPhase::Failed
                        && phase > state.phase
                }
                LoadPhase::Started | LoadPhase::Committed => {
                    state.phase != LoadPhase::Failed && phase > state.phase
                }
            };
            if !newest || !advances {
                return false;
            }
            state.url = url;
            state.phase = phase;
            true
        });
    }

    pub(crate) fn policy(&self) -> DialogPolicy {
        *self
            .policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Routes session-wide BiDi events to the page (top-level context) they belong to.
pub(crate) struct EventHub {
    bidi: BidiChannel,
    state: Mutex<HubState>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) created_tx: broadcast::Sender<ContextCreated>,
}

#[derive(Default)]
struct HubState {
    pages: HashMap<BrowsingContextId, Weak<PageEvents>>,
    parents: HashMap<BrowsingContextId, BrowsingContextId>,
    /// The tab onday knows its window shows: the first, then each one opened or
    /// brought forward since. Unknown once that tab closes, as the browser
    /// picks which shows next.
    front: Option<BrowsingContextId>,
}

impl EventHub {
    pub(crate) async fn start(
        channel: BidiChannel,
        coverage: Coverage,
    ) -> anyhow::Result<Arc<EventHub>> {
        use anyhow::Context as _;
        let bidi = channel.raw().clone();
        let hub = Arc::new(EventHub {
            bidi: channel,
            state: Mutex::new(HubState::default()),
            tasks: Mutex::new(Vec::new()),
            created_tx: broadcast::channel(64).0,
        });
        let mut tasks = Vec::new();
        // One ordered stream, so a replaced navigation's failure cannot overtake its
        // successor's start, and a message the page logs is read against the
        // navigation it was logged during.
        tasks.push(spawn_raw_stream(
            &hub,
            bidi.subscribe_raw(),
            |hub, event| {
                hub.on_document(event);
            },
        ));
        bidi.session()
            .subscribe_many(
                [
                    LogEntryEvent::METHOD,
                    NavigationStartedEvent::METHOD,
                    NavigationCommitted::METHOD,
                    FragmentNavigated::METHOD,
                    DomContentLoaded::METHOD,
                    Load::METHOD,
                    NavigationFailed::METHOD,
                ]
                .map(String::from),
            )
            .await
            .context("subscribe log and browsingContext navigation events")?;
        if let Err(error) = bidi.session().subscribe(NavigationAborted::METHOD).await {
            // Firefox has no such event; it reports a replaced navigation as navigationFailed.
            tracing::debug!("the browser has no {}: {error}", NavigationAborted::METHOD);
        }
        if coverage.live_network {
            // One ordered stream, so a response cannot be handled before the request it answers.
            tasks.push(spawn_raw_stream(
                &hub,
                bidi.subscribe_raw(),
                |hub, event| {
                    hub.on_network(event);
                },
            ));
            bidi.session()
                .subscribe_many(
                    [
                        BeforeRequestSentEvent::METHOD,
                        ResponseCompletedEvent::METHOD,
                        FetchErrorEvent::METHOD,
                    ]
                    .map(String::from),
                )
                .await
                .context("subscribe network events")?;
        }
        // One ordered stream, so a dialog's closing cannot be handled before its
        // opening and leave a closed dialog on record.
        tasks.push(spawn_raw_stream(
            &hub,
            bidi.subscribe_raw(),
            |hub, event| {
                hub.on_prompt(event);
            },
        ));
        bidi.session()
            .subscribe_many([UserPromptOpened::METHOD, UserPromptClosed::METHOD].map(String::from))
            .await
            .context("subscribe browsingContext prompt events")?;
        tasks.push(spawn_stream::<ContextCreated>(
            &hub,
            bidi.subscribe()
                .await
                .context("subscribe browsingContext.contextCreated")?,
            |hub, event| hub.on_context_created(event),
        ));
        tasks.push(spawn_stream::<ContextDestroyed>(
            &hub,
            bidi.subscribe()
                .await
                .context("subscribe browsingContext.contextDestroyed")?,
            |hub, event| hub.on_context_destroyed(event),
        ));
        *hub.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = tasks;
        Ok(hub)
    }

    pub(crate) fn register(&self, context: BrowsingContextId, events: &Arc<PageEvents>) {
        let mut state = self.lock();
        if state.pages.is_empty() && state.front.is_none() {
            state.front = Some(context.clone());
        }
        state.pages.insert(context, Arc::downgrade(events));
    }

    /// Whether `context` is the tab onday knows its window shows.
    pub(crate) fn in_front(&self, context: &BrowsingContextId) -> bool {
        self.lock().front.as_ref() == Some(context)
    }

    pub(crate) fn brought_forward(&self, context: &BrowsingContextId) {
        self.lock().front = Some(context.clone());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn page_for(
        &self,
        context: Option<&BrowsingContextId>,
    ) -> Option<(BrowsingContextId, Arc<PageEvents>)> {
        let state = self.lock();
        let mut current = context?.clone();
        for _ in 0..32 {
            if let Some(events) = state.pages.get(&current).and_then(Weak::upgrade) {
                return Some((current, events));
            }
            current = state.parents.get(&current)?.clone();
        }
        None
    }

    fn on_log(self: &Arc<Self>, event: LogEntryEvent) {
        let Some((_, page)) = self.page_for(event.source.context.as_ref()) else {
            return;
        };
        let stack = event
            .stack_trace
            .as_ref()
            .map(|trace| {
                trace
                    .call_frames
                    .iter()
                    .map(|frame| {
                        format!(
                            "{}:{}:{}",
                            frame.url,
                            frame.line_number.saturating_add(1),
                            frame.column_number.saturating_add(1)
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut text = with_contents(event.text.unwrap_or_default(), &event.args);
        // Firefox also reports what its parser warns of as `javascript`.
        let uncaught = event.kind == "javascript" && event.level == "error";
        if uncaught && !text.starts_with("Uncaught") {
            text = format!("Uncaught {text}");
        }
        page.push_console(event.level, text, event.timestamp, stack, uncaught);
    }

    fn on_network(self: &Arc<Self>, event: RawEvent) {
        let method = event.method.as_str();
        let handled = match method {
            BeforeRequestSentEvent::METHOD => {
                decode(event.params).map(|started| self.on_request(started))
            }
            ResponseCompletedEvent::METHOD => {
                decode(event.params).map(|completed| self.on_response(completed))
            }
            FetchErrorEvent::METHOD => {
                decode(event.params).map(|failed| self.on_fetch_error(failed))
            }
            // Read here as well as with the navigations, so that a request and the
            // end of its document are handled in the order they happened.
            NavigationCommitted::METHOD => {
                decode::<NavigationCommitted>(event.params).map(|committed| {
                    self.on_document_gone(&committed.context, Some(committed.timestamp));
                })
            }
            ContextDestroyed::METHOD => decode::<ContextDestroyed>(event.params)
                .map(|destroyed| self.on_document_gone(&destroyed.0.context, None)),
            _ => return,
        };
        if let Err(error) = handled {
            tracing::warn!("undecodable {method} event: {error}");
        }
    }

    fn on_request(self: &Arc<Self>, event: BeforeRequestSentEvent) {
        let Some((context, page)) = self.page_for(event.context.as_ref()) else {
            return;
        };
        if let Some(maker) = event.context.clone() {
            page.request_started(maker, NetworkEntry::from(&event));
        }
        if event.is_blocked {
            crate::route::dispatch(self.bidi.clone(), context, page, event);
        }
    }

    /// Every page is asked, as a removed frame may already be off the record of
    /// which page it was in.
    fn on_document_gone(&self, context: &BrowsingContextId, successor: Option<u64>) {
        let pages: Vec<Arc<PageEvents>> = self
            .lock()
            .pages
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for page in pages {
            page.document_gone(context, successor);
        }
    }

    fn on_response(self: &Arc<Self>, event: ResponseCompletedEvent) {
        let Some((_, page)) = self.page_for(event.context.as_ref()) else {
            return;
        };
        let response = event.response;
        page.request_settled(event.request.request.as_str(), |entry| {
            entry.status = Some(response.status);
            entry.status_text = Some(response.status_text);
            entry.mime_type = response.mime_type;
            entry.response_headers = response.headers.iter().map(Header::from).collect();
        });
    }

    fn on_fetch_error(self: &Arc<Self>, event: FetchErrorEvent) {
        let Some((_, page)) = self.page_for(event.context.as_ref()) else {
            return;
        };
        let error = event.error_text;
        page.request_settled(event.request.request.as_str(), |entry| {
            entry.error = Some(error);
        });
    }

    fn on_prompt(self: &Arc<Self>, event: RawEvent) {
        let method = event.method.as_str();
        let handled = match method {
            UserPromptOpened::METHOD => {
                decode(event.params).map(|opened| self.on_prompt_opened(opened))
            }
            UserPromptClosed::METHOD => {
                decode(event.params).map(|closed| self.on_prompt_closed(closed))
            }
            _ => return,
        };
        if let Err(error) = handled {
            tracing::warn!("undecodable {method} event: {error}");
        }
    }

    fn on_prompt_opened(self: &Arc<Self>, event: UserPromptOpened) {
        let Some((_, page)) = self.page_for(Some(&event.context)) else {
            return;
        };
        page.set_dialog(Some(Dialog {
            kind: event.prompt_type.clone(),
            message: event.message.clone(),
            default_value: event.default_value.clone(),
        }));
        let accept = match page.policy() {
            DialogPolicy::Leave => return,
            DialogPolicy::Accept => true,
            DialogPolicy::Dismiss => false,
        };
        let bidi = self.bidi.clone();
        tokio::spawn(async move {
            let answered = bidi
                .send(
                    thirtyfour::bidi::modules::browsing_context::HandleUserPrompt {
                        context: event.context,
                        accept: Some(accept),
                        user_text: None,
                    },
                )
                .await;
            if let Err(error) = answered {
                tracing::debug!("auto-answering a dialog failed: {error:#}");
            }
        });
    }

    fn on_prompt_closed(self: &Arc<Self>, event: UserPromptClosed) {
        if let Some((_, page)) = self.page_for(Some(&event.context)) {
            page.set_dialog(None);
        }
    }

    fn on_document(self: &Arc<Self>, event: RawEvent) {
        let method = event.method.as_str();
        let decoded = match method {
            LogEntryEvent::METHOD => {
                match decode::<LogEntryEvent>(event.params) {
                    Ok(entry) => self.on_log(entry),
                    Err(error) => tracing::warn!("undecodable {method} event: {error}"),
                }
                return;
            }
            NavigationStartedEvent::METHOD => {
                decode::<NavigationStartedEvent>(event.params).map(|started| {
                    (
                        started.context,
                        started.navigation,
                        started.url.unwrap_or_default(),
                        Step::Started,
                    )
                })
            }
            NavigationCommitted::METHOD => {
                decode::<NavigationCommitted>(event.params).map(|committed| {
                    let step = Step::Reached(LoadPhase::Committed);
                    (committed.context, committed.navigation, committed.url, step)
                })
            }
            FragmentNavigated::METHOD => decode::<FragmentNavigated>(event.params)
                .map(|moved| (moved.context, moved.navigation, moved.url, Step::InPlace)),
            DomContentLoaded::METHOD => decode::<DomContentLoaded>(event.params).map(|loaded| {
                let step = Step::Reached(LoadPhase::DomContentLoaded);
                (loaded.context, loaded.navigation, loaded.url, step)
            }),
            Load::METHOD => decode::<Load>(event.params).map(|loaded| {
                let step = Step::Reached(LoadPhase::Loaded);
                (loaded.context, loaded.navigation, loaded.url, step)
            }),
            NavigationFailed::METHOD => decode::<NavigationFailed>(event.params).map(|failed| {
                let step = Step::Reached(LoadPhase::Failed);
                (failed.context, failed.navigation, failed.url, step)
            }),
            NavigationAborted::METHOD => decode::<NavigationAborted>(event.params).map(|aborted| {
                let step = Step::Reached(LoadPhase::Failed);
                (aborted.context, aborted.navigation, aborted.url, step)
            }),
            _ => return,
        };
        let (context, navigation, url, step) = match decoded {
            Ok(decoded) => decoded,
            Err(error) => {
                tracing::warn!("undecodable {method} event: {error}");
                return;
            }
        };
        let Some((top, page)) = self.page_for(Some(&context)) else {
            return;
        };
        // A frame's navigation is not the page's.
        if top != context {
            return;
        }
        tracing::debug!("{method} {navigation:?} {url}");
        match step {
            Step::Started => page.navigation_started(navigation, url, LoadPhase::Started),
            Step::InPlace => page.navigation_started(navigation, url, LoadPhase::Loaded),
            Step::Reached(phase) => page.navigation_reached(navigation.as_ref(), url, phase),
        }
    }

    fn on_context_created(self: &Arc<Self>, event: ContextCreated) {
        {
            let mut state = self.lock();
            match &event.0.parent {
                Some(parent) => {
                    state
                        .parents
                        .insert(event.0.context.clone(), parent.clone());
                }
                // A new tab opens in front, whoever opened it.
                None => state.front = Some(event.0.context.clone()),
            }
        }
        publish(&self.created_tx, event);
    }

    fn on_context_destroyed(self: &Arc<Self>, event: ContextDestroyed) {
        let mut state = self.lock();
        state.parents.remove(&event.0.context);
        state.pages.remove(&event.0.context);
        if state.front.as_ref() == Some(&event.0.context) {
            state.front = None;
        }
    }
}

impl Drop for EventHub {
    fn drop(&mut self) {
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
        {
            task.abort();
        }
    }
}

/// Hand `event` to whoever subscribed. Nobody having subscribed is the common
/// case, and no failure: the event is still in the page's history.
fn publish<Event>(channel: &broadcast::Sender<Event>, event: Event) {
    if channel.receiver_count() > 0 && channel.send(event).is_err() {
        tracing::trace!("the last subscriber left before an event reached it");
    }
}

fn decode<E: DeserializeOwned>(params: serde_json::Value) -> serde_json::Result<E> {
    serde_json::from_value(params)
}

fn spawn_raw_stream(
    hub: &Arc<EventHub>,
    mut stream: RawEventStream,
    handle: fn(&Arc<EventHub>, RawEvent),
) -> JoinHandle<()> {
    let weak = Arc::downgrade(hub);
    tokio::spawn(async move {
        while let Some(event) = stream.next().await {
            let Some(hub) = weak.upgrade() else {
                return;
            };
            handle(&hub, event);
        }
    })
}

fn spawn_stream<E: BidiEvent>(
    hub: &Arc<EventHub>,
    mut stream: thirtyfour::bidi::EventStream<E>,
    handle: fn(&Arc<EventHub>, E),
) -> JoinHandle<()> {
    let weak = Arc::downgrade(hub);
    tokio::spawn(async move {
        while let Some(event) = stream.next().await {
            let Some(hub) = weak.upgrade() else {
                return;
            };
            handle(&hub, event);
        }
    })
}

/// Milliseconds since the Unix epoch, by this machine's clock; none when the
/// clock reads before the epoch, so no time is made up.
fn now_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
}

#[cfg(test)]
mod tests {
    use super::{DialogPolicy, PageEvents, decode, now_ms};
    use crate::proto::{BeforeRequestSentEvent, NavigationStartedEvent};
    use std::sync::Arc;
    use thirtyfour::bidi::BrowsingContextId;

    /// Record a request for `path`, which is also its id, made by `context`.
    fn start(
        events: &Arc<PageEvents>,
        context: &str,
        path: &str,
        started: u64,
        initiator: Option<&str>,
    ) {
        let event: BeforeRequestSentEvent = decode(serde_json::json!({
            "context": context,
            "timestamp": started,
            "request": {
                "request": path,
                "method": "GET",
                "url": format!("http://127.0.0.1/{path}"),
                "headers": [],
                "initiatorType": initiator,
            },
        }))
        .expect("a request as BiDi sends it");
        events.request_started(BrowsingContextId::from(context), (&event).into());
    }

    /// Chromium never reports the end of a fetch it dropped with its document.
    #[test]
    fn a_document_takes_its_open_fetches_with_it() {
        let events = PageEvents::new(DialogPolicy::default());
        let fetch = Some("fetch");
        start(&events, "tab-1", "left", 10, fetch);
        start(&events, "tab-1", "page", 10, None);
        start(&events, "frame-1", "framed", 10, fetch);
        start(&events, "tab-1", "fresh", 20, fetch);

        events.document_gone(&BrowsingContextId::from("tab-1"), Some(20));
        assert_eq!(
            events.open_fetches(),
            ["http://127.0.0.1/framed", "http://127.0.0.1/fresh"]
        );
        let entries = events.network_after(0);
        let left = entries.first().expect("the dropped fetch is on record");
        assert!(left.leaving && left.error.is_some(), "{left:?}");
        assert!(
            entries.get(1).is_some_and(|page| !page.is_settled()),
            "the new document's own request still has its response to come"
        );

        events.document_gone(&BrowsingContextId::from("frame-1"), None);
        assert_eq!(events.open_fetches(), ["http://127.0.0.1/fresh"]);
    }

    /// Firefox starts a history traversal without the URL the spec requires.
    #[test]
    fn a_navigation_start_without_a_url_still_decodes() {
        let started: NavigationStartedEvent = decode(serde_json::json!({
            "context": "tab-1",
            "navigation": "nav-1",
            "timestamp": 1,
        }))
        .expect("a start without a URL decodes");
        assert_eq!(started.context.as_str(), "tab-1");
        assert_eq!(started.url, None);
    }

    #[test]
    fn a_settled_request_carries_when_it_settled() {
        let events = PageEvents::new(DialogPolicy::default());
        let started = now_ms().expect("the clock reads after the epoch");
        start(&events, "tab-1", "api/thing", started, Some("fetch"));
        assert_eq!(events.open_fetches(), ["http://127.0.0.1/api/thing"]);
        let open = events.network_after(0);
        assert_eq!(open.first().and_then(|entry| entry.settled_at), None);

        events.request_settled("api/thing", |entry| {
            entry.error = Some("net::ERR_ABORTED".to_string());
        });
        let settled = events.network_after(0);
        let entry = settled.first().expect("the request is on record");
        let at = entry.settled_at.expect("a settled request says when");
        assert!(
            at >= started,
            "settled at {at}, before it started at {started}"
        );
        assert_eq!(entry.duration_ms, Some(at.saturating_sub(started)));
        assert!(events.open_fetches().is_empty());
    }

    #[test]
    fn only_fetch_and_xhr_count_as_open() {
        let events = PageEvents::new(DialogPolicy::default());
        for (id, initiator) in [
            ("script", Some("script")),
            ("unknown", None),
            ("xhr", Some("xmlhttprequest")),
        ] {
            start(&events, "tab-1", id, 0, initiator);
        }
        assert_eq!(events.open_fetches(), ["http://127.0.0.1/xhr"]);
        assert_eq!(*events.activity.borrow(), 3);
    }
}
