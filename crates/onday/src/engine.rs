//! Browser engines and the WebDriver capabilities that launch them.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thirtyfour::{Capabilities, CapabilitiesHelper, ChromiumLikeCapabilities, DesiredCapabilities};

use crate::launch::{LaunchOptions, ProtocolPreference};

/// A browser engine. Each maps to the stock browser and its WebDriver server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// Chrome, Chromium or Chrome for Testing, driven by chromedriver.
    #[default]
    Chromium,
    /// Firefox, driven by geckodriver.
    Firefox,
    /// WebKit's own automation browser: MiniBrowser driven by minidriver from a
    /// WebKit build on macOS, WebKitGTK's MiniBrowser by WebKitWebDriver elsewhere.
    /// Each session launches its own browser with empty, non-persistent storage.
    Webkit,
    /// The installed Safari, driven by safaridriver (macOS only). Safari allows
    /// one automation session per machine and takes no profile, binary or flags.
    Safari,
}

impl Engine {
    pub const ALL: [Engine; 4] = [
        Engine::Chromium,
        Engine::Firefox,
        Engine::Webkit,
        Engine::Safari,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Chromium => "chromium",
            Engine::Firefox => "firefox",
            Engine::Webkit => "webkit",
            Engine::Safari => "safari",
        }
    }

    /// Whether the browser can keep a profile directory between launches
    /// ([`LaunchOptions::user_data_dir`]).
    pub fn takes_profile(self) -> bool {
        match self {
            Engine::Chromium | Engine::Firefox => true,
            Engine::Webkit | Engine::Safari => false,
        }
    }

    /// Whether mouse input is synthesized at the browser window and hit-tested
    /// there, as onday sets Firefox up, so a point the window's content area
    /// does not hold reaches nothing, whatever viewport the page emulates.
    pub(crate) fn hit_tests_input_at_the_window(self) -> bool {
        match self {
            Engine::Firefox => true,
            Engine::Chromium | Engine::Webkit | Engine::Safari => false,
        }
    }

    /// Whether the browser starts a navigation a document asks for while it is
    /// still loading only after that document's load, as WebKit's navigation
    /// scheduler does, rather than at once.
    pub(crate) fn defers_scheduled_navigations(self) -> bool {
        match self {
            Engine::Webkit | Engine::Safari => true,
            Engine::Chromium | Engine::Firefox => false,
        }
    }

    /// Whether the driver answers a navigate command that another navigation
    /// interrupted before it reports the navigation that interrupted it, as
    /// WebKit's does.
    pub(crate) fn reports_interruptions_late(self) -> bool {
        match self {
            Engine::Webkit | Engine::Safari => true,
            Engine::Chromium | Engine::Firefox => false,
        }
    }

    /// Whether the driver's own screenshot of an element inside a frame works.
    /// Safari's fails once the page has scrolled.
    pub(crate) fn shoots_framed_elements(self) -> bool {
        match self {
            Engine::Chromium | Engine::Firefox | Engine::Webkit => true,
            Engine::Safari => false,
        }
    }

    /// Capabilities for a new session of this engine.
    pub(crate) fn capabilities(self, options: &LaunchOptions) -> Result<Capabilities> {
        match (self, options.protocol) {
            (Engine::Firefox, ProtocolPreference::Classic) => {
                bail!("Firefox is driven over WebDriver BiDi only; leave the protocol on Auto")
            }
            // Classic only loses what WebKit's BiDi has; a WebKitWebDriver built
            // without BiDi falls back to Classic by itself.
            (Engine::Webkit, ProtocolPreference::Classic) => bail!(
                "webkit speaks BiDi where its driver offers it and falls back to Classic by itself; leave the protocol on Auto"
            ),
            (Engine::Chromium | Engine::Safari, ProtocolPreference::Classic)
            | (_, ProtocolPreference::Auto) => {}
        }
        let mut caps = match self {
            Engine::Chromium => chromium_capabilities(options)?,
            Engine::Firefox => firefox_capabilities(options)?,
            Engine::Webkit => webkit_capabilities(options)?,
            Engine::Safari => safari_capabilities(options)?,
        };
        caps.set("pageLoadStrategy", options.page_load_strategy.as_str())
            .context("set page load strategy")?;
        // The W3C key; thirtyfour's helper only writes the legacy one.
        caps.set("unhandledPromptBehavior", options.prompt_behavior.as_str())
            .context("set prompt behaviour")?;
        if options.accept_insecure_certs {
            caps.accept_insecure_certs(true)
                .context("accept insecure certs")?;
        }
        if options.protocol == ProtocolPreference::Auto {
            caps.enable_bidi().context("request webSocketUrl")?;
        }
        Ok(caps)
    }
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Engine {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chromium" | "chrome" | "chrome-for-testing" | "edge" => Ok(Engine::Chromium),
            "firefox" | "gecko" => Ok(Engine::Firefox),
            "webkit" | "minibrowser" => Ok(Engine::Webkit),
            "safari" => Ok(Engine::Safari),
            other => {
                bail!("unknown engine {other:?}; expected chromium, firefox, webkit or safari")
            }
        }
    }
}

fn chromium_capabilities(options: &LaunchOptions) -> Result<Capabilities> {
    let mut caps = DesiredCapabilities::chrome();
    if options.headless {
        caps.add_arg("--headless=new").context("headless arg")?;
    }
    if options.no_sandbox {
        caps.add_arg("--no-sandbox").context("no-sandbox arg")?;
    }
    // Small /dev/shm on containers and servers crashes the renderer; spill to /tmp.
    caps.add_arg("--disable-dev-shm-usage")
        .context("dev-shm arg")?;
    // As Playwright launches it: a window behind others keeps rendering at full
    // speed instead of being treated as hidden, so pages and waits behave as seen.
    for arg in [
        "--disable-backgrounding-occluded-windows",
        "--disable-renderer-backgrounding",
        "--disable-background-timer-throttling",
    ] {
        caps.add_arg(arg)
            .with_context(|| format!("chrome arg {arg}"))?;
    }
    if let Some((width, height)) = options.window_size {
        caps.add_arg(&format!("--window-size={width},{height}"))
            .context("window-size arg")?;
    }
    if let Some(dir) = &options.user_data_dir {
        caps.add_arg(&format!("--user-data-dir={}", dir.display()))
            .context("user-data-dir arg")?;
    }
    if let Some(binary) = &options.executable {
        caps.set_binary(&binary.to_string_lossy())
            .context("chrome binary")?;
    }
    for arg in &options.args {
        caps.add_arg(arg)
            .with_context(|| format!("chrome arg {arg}"))?;
    }
    Ok(caps.into())
}

fn firefox_capabilities(options: &LaunchOptions) -> Result<Capabilities> {
    let mut caps = DesiredCapabilities::firefox();
    // Virtual authenticators live in Firefox's soft token. Without these a
    // ceremony goes to macOS passkeys or waits for a USB key, never reaching one.
    let mut prefs = thirtyfour::common::capabilities::firefox::FirefoxPreferences::new();
    for (pref, value) in [
        ("security.webauthn.enable_macos_passkeys", false),
        ("security.webauth.webauthn_enable_softtoken", true),
        ("security.webauth.webauthn_enable_usbtoken", false),
    ] {
        prefs
            .set(pref, value)
            .with_context(|| format!("firefox pref {pref}"))?;
    }
    // Mouse input is synthesized at the browser window, where it is hit-tested
    // as a person's would be. By default it is sent inside the target frame,
    // which never reaches another process and ignores the transforms around a
    // frame in this one.
    prefs
        .set("remote.events.async.mouse.enabled", true)
        .context("firefox pref remote.events.async.mouse.enabled")?;
    caps.set_preferences(prefs).context("firefox prefs")?;
    if options.headless {
        caps.set_headless().context("headless arg")?;
    }
    if let Some((width, height)) = options.window_size {
        caps.add_arg(&format!("--width={width}"))
            .context("width arg")?;
        caps.add_arg(&format!("--height={height}"))
            .context("height arg")?;
    }
    if let Some(dir) = &options.user_data_dir {
        caps.add_arg("-profile").context("profile arg")?;
        caps.add_arg(&dir.to_string_lossy())
            .context("profile path arg")?;
    }
    if let Some(binary) = &options.executable {
        caps.set_firefox_binary(&binary.to_string_lossy())
            .context("firefox binary")?;
    }
    for arg in &options.args {
        caps.add_arg(arg)
            .with_context(|| format!("firefox arg {arg}"))?;
    }
    Ok(caps.into())
}

/// A launch option `engine` cannot honour, refused rather than dropped.
fn refuse(engine: Engine, option: &str, why: &str) -> anyhow::Error {
    anyhow::anyhow!("{engine} cannot take {option}: {why}")
}

#[derive(Serialize)]
struct WebkitGtkOptions {
    binary: String,
    args: Vec<String>,
}

/// minidriver's options: it always launches the MiniBrowser beside it, so a
/// `binary` is refused, and passes `args` on to it.
#[derive(Serialize)]
struct MinidriverOptions<'a> {
    args: &'a [String],
}

fn webkit_capabilities(options: &LaunchOptions) -> Result<Capabilities> {
    if options.user_data_dir.is_some() {
        return Err(refuse(
            Engine::Webkit,
            "a profile directory",
            "its automation browser keeps every session's storage in memory",
        ));
    }
    if cfg!(target_os = "macos") {
        return minidriver_capabilities(options);
    }
    let binary = options
        .executable
        .clone()
        .unwrap_or_else(|| "MiniBrowser".into());
    let browser_name = binary
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "MiniBrowser".to_string());
    let mut args = vec!["--automation".to_string()];
    if options.headless {
        args.push("--headless".to_string());
    }
    args.extend(options.args.iter().cloned());
    let mut caps = Capabilities::new();
    caps.set("browserName", browser_name)
        .context("webkit browserName")?;
    caps.set(
        "webkitgtk:browserOptions",
        WebkitGtkOptions {
            binary: binary.to_string_lossy().into_owned(),
            args,
        },
    )
    .context("webkitgtk options")?;
    Ok(caps)
}

fn minidriver_capabilities(options: &LaunchOptions) -> Result<Capabilities> {
    if options.headless {
        return Err(refuse(
            Engine::Webkit,
            "headless mode",
            "MiniBrowser on macOS always opens a window; launch it headed",
        ));
    }
    if options.executable.is_some() {
        return Err(refuse(
            Engine::Webkit,
            "a browser binary",
            "minidriver launches the MiniBrowser of its own build",
        ));
    }
    let mut caps = Capabilities::new();
    if !options.args.is_empty() {
        caps.set(
            "webkit:browserOptions",
            MinidriverOptions {
                args: &options.args,
            },
        )
        .context("minidriver options")?;
    }
    Ok(caps)
}

fn safari_capabilities(options: &LaunchOptions) -> Result<Capabilities> {
    if !cfg!(target_os = "macos") {
        bail!("safari runs on macOS only; use the webkit engine for WebKitGTK");
    }
    let refused = if options.headless {
        Some((
            "headless mode",
            "Safari always opens a window; launch it headed",
        ))
    } else if options.executable.is_some() {
        Some((
            "a browser binary",
            "safaridriver drives the installed Safari",
        ))
    } else if options.user_data_dir.is_some() {
        Some((
            "a profile directory",
            "Safari runs automation in its own windows of the user's installation",
        ))
    } else if !options.args.is_empty() {
        Some(("browser arguments", "safaridriver passes none to Safari"))
    } else {
        None
    };
    if let Some((option, why)) = refused {
        return Err(refuse(Engine::Safari, option, why));
    }
    Ok(DesiredCapabilities::safari().into())
}

#[cfg(test)]
mod tests {
    use super::Engine;
    use crate::launch::{LaunchOptions, ProtocolPreference};

    #[test]
    fn firefox_and_webkit_refuse_classic() {
        let classic = LaunchOptions::new(Engine::Firefox).protocol(ProtocolPreference::Classic);
        let refused = Engine::Firefox.capabilities(&classic);
        assert!(
            refused.is_err_and(|error| error.to_string().contains("BiDi only")),
            "Firefox took a Classic session"
        );
        let webkit = LaunchOptions::new(Engine::Webkit)
            .headed()
            .protocol(ProtocolPreference::Classic);
        assert!(refusal(Engine::Webkit, &webkit).contains("leave the protocol on Auto"));
        assert!(
            Engine::Firefox
                .capabilities(&LaunchOptions::new(Engine::Firefox))
                .is_ok()
        );
        assert!(Engine::Chromium.capabilities(&classic).is_ok());
    }

    fn refusal(engine: Engine, options: &LaunchOptions) -> String {
        match engine.capabilities(options) {
            Ok(caps) => panic!("{engine} took {options:?} as {caps:?}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn engine_names_parse() {
        for (name, engine) in [
            ("chrome", Engine::Chromium),
            ("gecko", Engine::Firefox),
            ("webkit", Engine::Webkit),
            ("safari", Engine::Safari),
        ] {
            assert_eq!(name.parse::<Engine>().ok(), Some(engine), "{name}");
        }
        for engine in Engine::ALL {
            assert_eq!(engine.as_str().parse::<Engine>().ok(), Some(engine));
        }
    }

    #[test]
    fn webkit_refuses_a_profile() {
        let options = LaunchOptions::new(Engine::Webkit)
            .headed()
            .user_data_dir("/tmp/profile");
        assert!(refusal(Engine::Webkit, &options).contains("a profile directory"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn minidriver_takes_arguments_and_refuses_what_it_cannot_honour() {
        let headed = LaunchOptions::new(Engine::Webkit).headed();
        let caps = Engine::Webkit
            .capabilities(&headed.clone().arg("--site-isolation"))
            .expect("minidriver capabilities");
        assert_eq!(
            caps.get("webkit:browserOptions"),
            Some(&serde_json::json!({ "args": ["--site-isolation"] }))
        );
        let plain = Engine::Webkit
            .capabilities(&headed.clone())
            .expect("minidriver capabilities");
        assert_eq!(plain.get("webkit:browserOptions"), None);
        assert!(refusal(Engine::Webkit, &LaunchOptions::new(Engine::Webkit)).contains("headless"));
        assert!(
            refusal(
                Engine::Webkit,
                &headed.executable("/Applications/Safari.app")
            )
            .contains("a browser binary")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn safari_refuses_what_it_cannot_honour() {
        let headed = LaunchOptions::new(Engine::Safari).headed();
        assert!(Engine::Safari.capabilities(&headed).is_ok());
        for (options, option) in [
            (LaunchOptions::new(Engine::Safari), "headless"),
            (headed.clone().executable("/bin/safari"), "a browser binary"),
            (
                headed.clone().user_data_dir("/tmp/profile"),
                "a profile directory",
            ),
            (headed.clone().arg("--private"), "browser arguments"),
        ] {
            assert!(
                refusal(Engine::Safari, &options).contains(option),
                "{option}"
            );
        }
    }
}
