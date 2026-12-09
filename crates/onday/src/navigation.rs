//! Follow one BiDi navigation from the command that starts it to its commit.

use std::time::Duration;

use anyhow::{Result, bail};
use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use thirtyfour::bidi::events::{
    FragmentNavigated, NavigationAborted, NavigationCommitted, NavigationFailed,
};
use thirtyfour::bidi::{BidiEvent, BrowsingContextId, NavigationId, RawEvent, RawEventStream};

use crate::channel::BidiChannel;
use crate::proto::NavigationStartedEvent;

/// Another top-level navigation replaced this one before its document existed,
/// as a page being left does when it navigates itself.
#[derive(Debug)]
pub(crate) struct NavigationInterrupted {
    by: Option<String>,
}

impl std::fmt::Display for NavigationInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.by {
            Some(url) => write!(formatter, "interrupted by another navigation to {url}"),
            None => formatter.write_str("interrupted by another navigation"),
        }
    }
}

impl std::error::Error for NavigationInterrupted {}

enum Step {
    Started,
    Committed,
    Aborted,
    Failed,
}

struct Observed {
    context: BrowsingContextId,
    navigation: Option<NavigationId>,
    url: Option<String>,
    step: Step,
}

/// The navigation events of one top-level browsing context, from before a
/// navigate command is sent, so none of its own can be missed.
pub(crate) struct NavigationWatch {
    events: RawEventStream,
    context: BrowsingContextId,
}

impl NavigationWatch {
    pub(crate) fn new(bidi: &BidiChannel, context: &BrowsingContextId) -> NavigationWatch {
        NavigationWatch {
            events: bidi.raw().subscribe_raw(),
            context: context.clone(),
        }
    }

    /// After a navigate command to `url` failed: the navigation that started
    /// while it was in flight, which is what aborted it, if one did. A driver
    /// that answers the command before it reports that navigation gets `grace`
    /// to report it.
    pub(crate) async fn interruption(
        &mut self,
        url: &str,
        grace: Duration,
    ) -> Option<NavigationInterrupted> {
        // Nothing reported within the grace is no interruption.
        tokio::time::timeout(grace, async {
            while let Some(event) = self.events.next().await {
                let Some(observed) = self.observe(event) else {
                    continue;
                };
                if let (Step::Started, Some(started)) = (&observed.step, &observed.url)
                    && started != url
                {
                    return Some(NavigationInterrupted {
                        by: Some(started.clone()),
                    });
                }
            }
            None
        })
        .await
        .unwrap_or_default()
    }

    /// Wait until navigation `ours` commits its document, or moves within the
    /// one it is on. Another top-level navigation starting first interrupts it.
    pub(crate) async fn committed(mut self, ours: &NavigationId, timeout: Duration) -> Result<()> {
        let followed = tokio::time::timeout(timeout, async {
            while let Some(event) = self.events.next().await {
                let Some(observed) = self.observe(event) else {
                    continue;
                };
                let mine = observed.navigation.as_ref() == Some(ours);
                match (observed.step, mine) {
                    (Step::Committed, true) => return Ok(()),
                    (Step::Started, true)
                    | (Step::Committed | Step::Aborted | Step::Failed, false) => {}
                    (Step::Started, false) => {
                        return Err(NavigationInterrupted { by: observed.url }.into());
                    }
                    (Step::Aborted, true) => return Err(NavigationInterrupted { by: None }.into()),
                    (Step::Failed, true) => {
                        bail!(
                            "the navigation to {} failed",
                            observed.url.unwrap_or_default()
                        )
                    }
                }
            }
            bail!("the browser's navigation events stopped")
        })
        .await;
        match followed {
            Ok(outcome) => outcome,
            Err(_) => bail!("the navigation did not commit within {timeout:?}"),
        }
    }

    /// The navigation step `event` reports for this context's top level, if any.
    fn observe(&self, event: RawEvent) -> Option<Observed> {
        let method = event.method.clone();
        let observed = match method.as_str() {
            NavigationStartedEvent::METHOD => {
                decode::<NavigationStartedEvent>(event.params).map(|started| Observed {
                    context: started.context,
                    navigation: started.navigation,
                    url: started.url,
                    step: Step::Started,
                })
            }
            NavigationCommitted::METHOD => {
                decode::<NavigationCommitted>(event.params).map(|committed| Observed {
                    context: committed.context,
                    navigation: committed.navigation,
                    url: Some(committed.url),
                    step: Step::Committed,
                })
            }
            FragmentNavigated::METHOD => {
                decode::<FragmentNavigated>(event.params).map(|moved| Observed {
                    context: moved.context,
                    navigation: moved.navigation,
                    url: Some(moved.url),
                    step: Step::Committed,
                })
            }
            NavigationAborted::METHOD => {
                decode::<NavigationAborted>(event.params).map(|aborted| Observed {
                    context: aborted.context,
                    navigation: aborted.navigation,
                    url: Some(aborted.url),
                    step: Step::Aborted,
                })
            }
            NavigationFailed::METHOD => {
                decode::<NavigationFailed>(event.params).map(|failed| Observed {
                    context: failed.context,
                    navigation: failed.navigation,
                    url: Some(failed.url),
                    step: Step::Failed,
                })
            }
            _ => return None,
        };
        match observed {
            Ok(observed) if observed.context == self.context => Some(observed),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!("undecodable {method} event: {error}");
                None
            }
        }
    }
}

fn decode<E: DeserializeOwned>(params: serde_json::Value) -> serde_json::Result<E> {
    serde_json::from_value(params)
}
