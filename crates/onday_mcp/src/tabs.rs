//! The browser's tabs: those in its default context, and those in named
//! containers, each a context of its own with separate cookies and storage.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use onday::{Browser, BrowserContext, ContextOptions, Page};

/// One tab as listed, with the named container it is in, if any.
pub(crate) struct Tab {
    pub(crate) container: Option<String>,
    pub(crate) page: Page,
}

pub(crate) struct Tabs {
    default: BrowserContext,
    containers: BTreeMap<String, BrowserContext>,
    options: ContextOptions,
    /// Kept as the tab itself: browsers list tabs in any order, and pages and
    /// extensions open and close them too, so its place in the list can change.
    current: Tab,
}

impl Tabs {
    /// Starts on `page`, a tab of `default`. `options` is what a container is
    /// opened with, as the default context was.
    pub(crate) fn new(default: BrowserContext, options: ContextOptions, page: Page) -> Self {
        Tabs {
            default,
            containers: BTreeMap::new(),
            options,
            current: Tab {
                container: None,
                page,
            },
        }
    }

    pub(crate) fn is_current(&self, tab: &Tab) -> bool {
        self.current.page == tab.page
    }

    fn context(&self, container: Option<&str>) -> Result<&BrowserContext> {
        match container {
            None => Ok(&self.default),
            Some(name) => self
                .containers
                .get(name)
                .with_context(|| format!("no container {name:?}")),
        }
    }

    /// Every tab: the default context's first, then each container's by name.
    pub(crate) async fn list(&self) -> Result<Vec<Tab>> {
        let mut tabs = Vec::new();
        let contexts = std::iter::once((None, &self.default)).chain(
            self.containers
                .iter()
                .map(|(name, context)| (Some(name.clone()), context)),
        );
        for (container, context) in contexts {
            for page in context.pages().await? {
                tabs.push(Tab {
                    container: container.clone(),
                    page,
                });
            }
        }
        Ok(tabs)
    }

    /// The current tab. A closed one gives way to the last tab of its
    /// context, then to the default context's; `None` when that has none.
    pub(crate) async fn current_page(&mut self) -> Result<Option<Page>> {
        let pages = self
            .context(self.current.container.as_deref())?
            .pages()
            .await?;
        if pages.contains(&self.current.page) {
            return Ok(Some(self.current.page.clone()));
        }
        if let Some(last) = pages.last() {
            self.current.page = last.clone();
            return Ok(Some(last.clone()));
        }
        let Some(last) = self.default.pages().await?.pop() else {
            return Ok(None);
        };
        self.current = Tab {
            container: None,
            page: last.clone(),
        };
        Ok(Some(last))
    }

    /// A new tab in `container`, or the default context, made current. A
    /// container is created the first time it is named.
    pub(crate) async fn new_page(
        &mut self,
        browser: &Browser,
        container: Option<&str>,
    ) -> Result<Page> {
        if let Some(name) = container
            && !self.containers.contains_key(name)
        {
            let context = browser
                .new_context(self.options.clone())
                .await
                .with_context(|| format!("create container {name:?}"))?;
            self.containers.insert(name.to_string(), context);
        }
        let page = self.context(container)?.new_page().await?;
        self.current = Tab {
            container: container.map(str::to_string),
            page: page.clone(),
        };
        Ok(page)
    }

    /// The tab listed at `position`, made current.
    pub(crate) async fn select(&mut self, position: usize) -> Result<Page> {
        self.current = self.at(position).await?;
        Ok(self.current.page.clone())
    }

    /// Close the tab listed at `position`, or the current one. The tab listed
    /// before a closed current one in its context, or else after it, is current next.
    pub(crate) async fn close(&mut self, position: Option<usize>) -> Result<()> {
        let page = match position {
            Some(position) => self.at(position).await?.page,
            None => self.current.page.clone(),
        };
        let mut neighbour = None;
        if page == self.current.page {
            let pages = self
                .context(self.current.container.as_deref())?
                .pages()
                .await?;
            let place = pages.iter().position(|open| *open == page);
            neighbour = place.and_then(|place| {
                let next = place.checked_sub(1).or_else(|| place.checked_add(1))?;
                pages.get(next).cloned()
            });
        }
        page.close().await?;
        if let Some(neighbour) = neighbour {
            self.current.page = neighbour;
        }
        Ok(())
    }

    async fn at(&self, position: usize) -> Result<Tab> {
        self.list()
            .await?
            .into_iter()
            .nth(position)
            .with_context(|| format!("no tab {position}"))
    }
}

/// One listing line: the marker for the current tab, its position, its
/// container when it has one, and its URL.
pub(crate) fn line(current: bool, position: usize, container: Option<&str>, url: &str) -> String {
    let marker = if current { "*" } else { " " };
    match container {
        Some(name) => format!("{marker} {position} [{name}]: {url}"),
        None => format!("{marker} {position}: {url}"),
    }
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn a_tab_in_a_container_is_listed_with_its_name() {
        assert_eq!(
            line(true, 2, Some("karen"), "https://a.test/"),
            "* 2 [karen]: https://a.test/"
        );
    }

    #[test]
    fn a_default_tab_is_listed_without_a_name() {
        assert_eq!(line(false, 1, None, "about:blank"), "  1: about:blank");
    }
}
