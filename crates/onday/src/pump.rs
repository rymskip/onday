//! Delivery of a page's own capture to live listeners where the driver sends no
//! network events: while anyone holds a console or network receiver, a task
//! drains the in-page capture on a short interval.

use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::context::ContextInner;
use crate::page::{Page, PageInner, PageTarget};

/// How often a listened-to page has its capture drained.
const DRAIN_EVERY: Duration = Duration::from_millis(200);

impl Page {
    /// Keep the capture flowing to live receivers. Only a BiDi page is pumped:
    /// its calls name their browsing context, while a Classic call moves the
    /// session's one window and frame cursor under whatever the caller is doing.
    pub(crate) fn pump_capture(&self) {
        if self.context.session.coverage.live_network {
            return;
        }
        match self.inner.target {
            PageTarget::Bidi(_) => {}
            PageTarget::Classic(_) => return,
        }
        let mut slot = self.inner.lock_pump();
        if slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        *slot = Some(tokio::spawn(drain_while_listened(
            self.context.clone(),
            Arc::downgrade(&self.inner),
        )));
    }
}

async fn drain_while_listened(context: Arc<ContextInner>, inner: Weak<PageInner>) {
    loop {
        tokio::time::sleep(DRAIN_EVERY).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        {
            // Checked under the slot's lock, so a receiver taken while this task
            // winds down finds the slot empty and starts another.
            let mut slot = inner.lock_pump();
            if !inner.events.has_live_listeners() {
                *slot = None;
                return;
            }
        }
        let page = Page {
            context: context.clone(),
            inner,
        };
        if page.is_closed() {
            return;
        }
        // An open dialog blocks the page's scripts; its closing resumes the pump.
        if page.inner.events.dialog().is_some() {
            continue;
        }
        if let Err(error) = page.sync_capture().await {
            // A navigation replaces the document mid-call; the next tick reads the new one.
            tracing::debug!("draining the page's capture: {error:#}");
        }
    }
}
