//! Browser contexts: isolated cookie jars and storage, each holding pages.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use thirtyfour::bidi::UserContextId;
use thirtyfour::bidi::modules::browser::{
    DownloadBehavior, RemoveUserContext, SetDownloadBehavior,
};
use thirtyfour::bidi::modules::browsing_context::{CreateType, GetTree};

use crate::browser::{Browser, BrowserInner, Session};
use crate::cookie::{Cookie, SameSite};
use crate::events::DialogPolicy;
use crate::hooks::{self, AppHooks};
use crate::js;
use crate::page::{Page, PageInner, PageTarget};
use crate::proto::{
    AddPreloadScript, BytesValue, DeleteCookies, GetCookies, PartialCookie, Partition, SetCookie,
};

/// Options for a browser context.
#[derive(Clone)]
pub struct ContextOptions {
    /// Viewport applied to every page.
    pub viewport: Option<(u32, u32)>,
    /// App conventions; the global hooks when unset.
    pub hooks: Option<Arc<dyn AppHooks>>,
    /// What pages do with dialogs nobody handles.
    pub dialog_policy: DialogPolicy,
    /// Where downloads land (BiDi only).
    pub downloads_dir: Option<PathBuf>,
    /// Prefix for relative `goto` URLs.
    pub base_url: Option<String>,
}

impl Default for ContextOptions {
    fn default() -> Self {
        ContextOptions {
            viewport: None,
            hooks: None,
            dialog_policy: DialogPolicy::Dismiss,
            downloads_dir: None,
            base_url: None,
        }
    }
}

impl ContextOptions {
    /// Where a `goto` of `url` leads: a URL naming its own scheme, as `about:blank`
    /// and `data:` URLs do, is absolute; anything else is relative to `base_url`.
    pub(crate) fn resolve(&self, url: &str) -> String {
        match &self.base_url {
            Some(base) if !has_scheme(url) => format!(
                "{}/{}",
                base.trim_end_matches('/'),
                url.trim_start_matches('/')
            ),
            Some(_) | None => url.to_string(),
        }
    }
}

/// Whether `url` opens with a scheme: a letter, then letters, digits, `+`, `-`
/// or `.` up to a colon (RFC 3986, section 3.1).
fn has_scheme(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    let mut characters = scheme.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|rest| rest.is_ascii_alphanumeric() || matches!(rest, '+' | '-' | '.'))
}

impl std::fmt::Debug for ContextOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextOptions")
            .field("viewport", &self.viewport)
            .field("dialog_policy", &self.dialog_policy)
            .field("downloads_dir", &self.downloads_dir)
            .field("base_url", &self.base_url)
            .finish()
    }
}

pub(crate) struct ContextInner {
    pub(crate) browser: Arc<BrowserInner>,
    pub(crate) session: Arc<Session>,
    pub(crate) user_context: Option<UserContextId>,
    pub(crate) hooks: Arc<dyn AppHooks>,
    pub(crate) options: ContextOptions,
    init_scripts: Mutex<Vec<String>>,
    pages: Mutex<Vec<Arc<PageInner>>>,
    owns_session: bool,
}

impl ContextInner {
    /// Scripts run at document start; Classic pages replay them before each command.
    pub(crate) fn init_scripts(&self) -> Vec<String> {
        self.init_scripts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn user_context_id(&self) -> UserContextId {
        self.user_context
            .clone()
            .unwrap_or_else(|| UserContextId::from("default".to_string()))
    }
}

/// An isolated set of pages sharing cookies and storage.
#[derive(Clone)]
pub struct BrowserContext {
    pub(crate) inner: Arc<ContextInner>,
}

impl std::fmt::Debug for BrowserContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserContext")
            .field("user_context", &self.inner.user_context)
            .field("options", &self.inner.options)
            .finish()
    }
}

impl BrowserContext {
    pub(crate) async fn open(
        browser: Arc<BrowserInner>,
        session: Arc<Session>,
        user_context: Option<UserContextId>,
        owns_session: bool,
        options: ContextOptions,
    ) -> Result<BrowserContext> {
        if let (Some(dir), false) = (&options.downloads_dir, session.coverage.directed_downloads) {
            bail!(
                "{} over {} keeps downloads where its driver puts them, not in {}",
                browser.engine,
                session.protocol(),
                dir.display()
            );
        }
        let hooks = options.hooks.clone().unwrap_or_else(hooks::global);
        let mut scripts: Vec<String> = hooks
            .init_scripts()
            .into_iter()
            .map(|script| script.into_owned())
            .collect();
        if let Some(predicate) = hooks.is_tracked_write_js() {
            scripts.push(js::writes_counter_script(predicate));
        }
        let context = BrowserContext {
            inner: Arc::new(ContextInner {
                browser,
                session,
                user_context,
                hooks,
                options,
                init_scripts: Mutex::new(Vec::new()),
                pages: Mutex::new(Vec::new()),
                owns_session,
            }),
        };
        if let (Some(bidi), false) = (
            &context.inner.session.bidi,
            context.inner.session.coverage.live_network,
        ) {
            bidi.send(AddPreloadScript {
                function_declaration: js::network_capture_preload(),
                contexts: None,
                user_contexts: Some(vec![context.inner.user_context_id()]),
            })
            .await
            .context("capture the network in every document")?;
        }
        if let (Some(bidi), true) = (
            &context.inner.session.bidi,
            context.inner.browser.engine.defers_scheduled_navigations(),
        ) {
            bidi.send(AddPreloadScript {
                function_declaration: js::leaving_preload(),
                contexts: None,
                user_contexts: Some(vec![context.inner.user_context_id()]),
            })
            .await
            .context("record the navigations documents ask for")?;
        }
        for script in scripts {
            context.add_init_script(&script).await?;
        }
        if let (Some(bidi), Some(dir)) = (
            &context.inner.session.bidi,
            &context.inner.options.downloads_dir,
        ) {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
            bidi.send(SetDownloadBehavior {
                download_behavior: Some(DownloadBehavior::Allowed {
                    destination_folder: dir.to_string_lossy().into_owned(),
                }),
                user_contexts: Some(vec![context.inner.user_context_id()]),
            })
            .await?;
        }
        Ok(context)
    }

    pub fn hooks(&self) -> &Arc<dyn AppHooks> {
        &self.inner.hooks
    }

    /// The browser this context belongs to.
    pub fn browser(&self) -> Browser {
        Browser {
            inner: self.inner.browser.clone(),
        }
    }

    /// Run `script` at the start of every document in this context from now on.
    pub async fn add_init_script(&self, script: &str) -> Result<()> {
        self.inner
            .init_scripts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(script.to_string());
        if let Some(bidi) = &self.inner.session.bidi {
            bidi.send(AddPreloadScript {
                function_declaration: js::preload_function(script),
                contexts: None,
                user_contexts: Some(vec![self.inner.user_context_id()]),
            })
            .await?;
        }
        Ok(())
    }

    /// Open a new tab.
    pub async fn new_page(&self) -> Result<Page> {
        let target = match &self.inner.session.bidi {
            Some(bidi) => {
                let created = bidi
                    .send(thirtyfour::bidi::modules::browsing_context::Create {
                        r#type: CreateType::Tab,
                        reference_context: None,
                        background: None,
                        user_context: self.inner.user_context.clone(),
                    })
                    .await?;
                PageTarget::Bidi(created.context)
            }
            None => {
                let mut current = self.inner.session.classic_window.lock().await;
                let handle = self
                    .inner
                    .session
                    .driver
                    .new_tab()
                    .await
                    .context("open a tab")?;
                self.inner
                    .session
                    .driver
                    .switch_to_window(handle.clone())
                    .await
                    .context("switch to the new tab")?;
                *current = Some(handle.clone());
                PageTarget::Classic(handle)
            }
        };
        self.adopt(target).await
    }

    /// Pages open in this context, including ones the page itself opened.
    pub async fn pages(&self) -> Result<Vec<Page>> {
        let live: Vec<PageTarget> = match &self.inner.session.bidi {
            Some(bidi) => {
                let tree = bidi
                    .send(GetTree {
                        max_depth: Some(0),
                        root: None,
                    })
                    .await?;
                let mine = self.inner.user_context_id();
                tree.contexts
                    .into_iter()
                    .filter(|info| {
                        info.user_context
                            .clone()
                            .unwrap_or_else(|| UserContextId::from("default".to_string()))
                            == mine
                    })
                    .map(|info| PageTarget::Bidi(info.context))
                    .collect()
            }
            None => self
                .inner
                .session
                .driver
                .windows()
                .await
                .context("list windows")?
                .into_iter()
                .map(PageTarget::Classic)
                .collect(),
        };
        let known = self.tracked();
        let mut pages = Vec::with_capacity(live.len());
        for target in live {
            match known.iter().find(|page| page.target == target) {
                Some(page) => pages.push(Page {
                    context: self.inner.clone(),
                    inner: page.clone(),
                }),
                None => pages.push(self.adopt(target).await?),
            }
        }
        *self
            .inner
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            pages.iter().map(|page| page.inner.clone()).collect();
        Ok(pages)
    }

    /// The first open page, opening one if there is none. On Classic, which
    /// lists windows in any order, the session's own window comes first.
    pub async fn page(&self) -> Result<Page> {
        let pages = self.pages().await?;
        let own = PageTarget::Classic(self.inner.session.first_window.clone());
        let first = pages
            .iter()
            .find(|page| page.inner.target == own)
            .or_else(|| pages.first());
        match first {
            Some(page) => Ok(page.clone()),
            None => self.new_page().await,
        }
    }

    fn tracked(&self) -> Vec<Arc<PageInner>> {
        self.inner
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn adopt(&self, target: PageTarget) -> Result<Page> {
        let page = Page::attach(self.inner.clone(), target).await?;
        self.inner
            .pages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(page.inner.clone());
        Ok(page)
    }

    /// Cookies visible to this context.
    pub async fn cookies(&self) -> Result<Vec<Cookie>> {
        match &self.inner.session.bidi {
            Some(bidi) => {
                let result = bidi
                    .send(GetCookies {
                        partition: self.partition(),
                    })
                    .await?;
                Ok(result
                    .cookies
                    .into_iter()
                    .map(|cookie| Cookie {
                        value: cookie.value.as_text(),
                        name: cookie.name,
                        domain: Some(cookie.domain),
                        path: Some(cookie.path),
                        expires: cookie.expiry,
                        http_only: Some(cookie.http_only),
                        secure: Some(cookie.secure),
                        same_site: cookie.same_site.as_deref().and_then(SameSite::from_wire),
                    })
                    .collect())
            }
            None => Ok(self
                .inner
                .session
                .driver
                .get_all_cookies()
                .await
                .context("read cookies")?
                .into_iter()
                .map(Cookie::from)
                .collect()),
        }
    }

    /// Add cookies. On Classic the current page must already be on the cookie's
    /// domain. Over BiDi a browser without
    /// [`Coverage::remote_host_cookies`](crate::Coverage) refuses a domain
    /// without a leading dot, which it would keep for every subdomain too.
    pub async fn add_cookies(&self, cookies: Vec<Cookie>) -> Result<()> {
        for cookie in cookies {
            match &self.inner.session.bidi {
                Some(bidi) => {
                    let domain = cookie
                        .domain
                        .clone()
                        .with_context(|| format!("cookie {} needs a domain", cookie.name))?;
                    if !self.inner.session.coverage.remote_host_cookies && names_one_host(&domain) {
                        bail!(
                            "cookie {} cannot be kept to {domain} alone: this browser keeps a \
                             cookie set for a domain on its subdomains too. Name .{domain} for \
                             that, or use Page::add_host_cookies on a page at {domain}",
                            cookie.name
                        );
                    }
                    bidi.send(SetCookie {
                        cookie: PartialCookie {
                            name: cookie.name.clone(),
                            value: BytesValue::String {
                                value: cookie.value.clone(),
                            },
                            domain,
                            path: cookie.path.clone(),
                            http_only: cookie.http_only,
                            secure: cookie.secure,
                            same_site: cookie
                                .same_site
                                .map(|same_site| same_site.as_str().to_string()),
                            expiry: cookie.expires,
                        },
                        partition: self.partition(),
                    })
                    .await
                    .with_context(|| format!("set cookie {}", cookie.name))?;
                }
                None => self
                    .inner
                    .session
                    .driver
                    .add_cookie(thirtyfour::Cookie::from(cookie.clone()))
                    .await
                    .with_context(|| format!("add cookie {}", cookie.name))?,
            }
        }
        Ok(())
    }

    pub async fn clear_cookies(&self) -> Result<()> {
        match &self.inner.session.bidi {
            Some(bidi) => {
                bidi.send(DeleteCookies {
                    partition: self.partition(),
                })
                .await?;
                Ok(())
            }
            None => self
                .inner
                .session
                .driver
                .delete_all_cookies()
                .await
                .context("delete cookies"),
        }
    }

    fn partition(&self) -> Partition {
        Partition::StorageKey {
            user_context: Some(self.inner.user_context_id()),
        }
    }

    /// Close every page; a BiDi user context or an owned session is removed too.
    pub async fn close(&self) -> Result<()> {
        if let (Some(bidi), Some(user_context)) =
            (&self.inner.session.bidi, &self.inner.user_context)
        {
            bidi.send(RemoveUserContext {
                user_context: user_context.clone(),
            })
            .await?;
            return Ok(());
        }
        if self.inner.owns_session {
            return self.inner.session.quit().await;
        }
        for page in self.pages().await? {
            page.close().await?;
        }
        Ok(())
    }
}

/// Whether a cookie domain names one host, as a domain without a leading dot
/// does unless it is an address, which only ever matches itself.
fn names_one_host(domain: &str) -> bool {
    !domain.starts_with('.')
        && domain
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_err()
}

#[cfg(test)]
mod tests {
    use super::{ContextOptions, names_one_host};

    #[test]
    fn a_url_naming_its_scheme_ignores_the_base() {
        let options = ContextOptions {
            base_url: Some("http://app.localhost/".to_string()),
            ..ContextOptions::default()
        };
        assert_eq!(options.resolve("about:blank"), "about:blank");
        assert_eq!(options.resolve("data:text/html,hi"), "data:text/html,hi");
        assert_eq!(
            options.resolve("https://other.test/x"),
            "https://other.test/x"
        );
        assert_eq!(options.resolve("/login"), "http://app.localhost/login");
        assert_eq!(
            options.resolve("login?next=a:b"),
            "http://app.localhost/login?next=a:b"
        );
        assert_eq!(ContextOptions::default().resolve("/login"), "/login");
    }

    #[test]
    fn only_a_dotless_name_is_one_host() {
        assert!(names_one_host("localhost"));
        assert!(names_one_host("auth.localhost"));
        assert!(!names_one_host(".localhost"));
        assert!(!names_one_host("127.0.0.1"));
        assert!(!names_one_host("[::1]"));
    }
}
