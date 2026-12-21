//! The session: its id, and the directory `<output-dir>/<id>/` with its lock,
//! metadata, profile, logs, screenshots and downloads. The directory is created by
//! the first tool that needs it, so a server started in a project leaves nothing
//! behind until a browser tool runs. What is moved or deleted from it later is
//! created again by the next tool.

use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use onday::{ConsoleMessage, Engine, NetworkEntry};
use serde::Serialize;
use time::OffsetDateTime;
use time::macros::format_description;
use tokio::sync::OnceCell;
use tracing_subscriber::fmt::MakeWriter;

use crate::profile::ProfileSource;

/// What the session directory holds besides files and profiles.
const SUBDIRECTORIES: [&str; 4] = ["logs", "screenshots", "downloads", "snapshots"];

pub struct Session {
    pub id: String,
    pub root: PathBuf,
    log: McpLog,
    dir: OnceCell<Arc<SessionDir>>,
}

impl Session {
    /// Settle the id and the location without touching the filesystem.
    pub fn new(output_dir: &Path, id: Option<String>, log: McpLog) -> Result<Session> {
        let id = match id {
            Some(id) => validate_id(id)?,
            None => generated_id()?,
        };
        let root = absolute(&output_dir.join(&id))?;
        Ok(Session {
            id,
            root,
            log,
            dir: OnceCell::new(),
        })
    }

    /// The session directory, created and locked on first use, and put back
    /// where any of it was moved or deleted since.
    pub async fn dir(&self) -> Result<Arc<SessionDir>> {
        let dir = self
            .dir
            .get_or_try_init(|| async {
                SessionDir::open(&self.id, &self.root, &self.log).map(Arc::new)
            })
            .await?;
        dir.restore()
            .with_context(|| format!("restore {}", self.root.display()))?;
        Ok(dir.clone())
    }

    /// Another session in the same output directory, to copy a profile from.
    pub fn profile_source(&self, id: String) -> Result<ProfileSource> {
        let id = validate_id(id)?;
        if id == self.id {
            bail!("session {id} cannot copy its own profile");
        }
        let output_dir = self
            .root
            .parent()
            .with_context(|| format!("{} has no output directory", self.root.display()))?;
        Ok(ProfileSource::new(id.clone(), output_dir.join(id)))
    }

    /// The session directory if a tool has created it.
    pub fn opened(&self) -> Option<&Arc<SessionDir>> {
        self.dir.get()
    }
}

/// A file held open for the session, and the path it was opened at.
struct SessionFile {
    path: PathBuf,
    file: File,
}

impl SessionFile {
    fn append(path: PathBuf) -> Result<SessionFile> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;
        Ok(SessionFile { path, file })
    }

    /// Whether the open file is still the one at its path: a handle follows a
    /// file that is moved, and outlives one that is deleted.
    fn in_place(&self) -> Result<bool> {
        let there = match std::fs::metadata(&self.path) {
            Ok(there) => there,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("stat {}", self.path.display()));
            }
        };
        let held = self
            .file
            .metadata()
            .with_context(|| format!("stat the open {}", self.path.display()))?;
        Ok((held.dev(), held.ino()) == (there.dev(), there.ino()))
    }

    /// Open the log again at its path if it is no longer there.
    fn reopen_if_gone(&mut self) -> Result<()> {
        if !self.in_place()? {
            *self = SessionFile::append(self.path.clone())?;
        }
        Ok(())
    }
}

/// Tracing output: stderr until the session directory exists, then `logs/mcp.log`.
#[derive(Clone, Default)]
pub struct McpLog(Arc<Mutex<Option<SessionFile>>>);

impl McpLog {
    fn lock(&self) -> MutexGuard<'_, Option<SessionFile>> {
        locked(&self.0)
    }
}

pub struct McpLogWriter<'a>(MutexGuard<'a, Option<SessionFile>>);

impl Write for McpLogWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.as_mut() {
            Some(log) => log.file.write(buf),
            None => std::io::stderr().write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.as_mut() {
            Some(log) => log.file.flush(),
            None => std::io::stderr().flush(),
        }
    }
}

impl<'a> MakeWriter<'a> for McpLog {
    type Writer = McpLogWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        McpLogWriter(self.lock())
    }
}

pub struct SessionDir {
    id: String,
    root: PathBuf,
    /// Held for the process lifetime; the OS releases it if the process dies.
    lock: Mutex<SessionFile>,
    console_log: Mutex<SessionFile>,
    network_log: Mutex<SessionFile>,
    mcp_log: McpLog,
    /// What `session.json` last said.
    metadata: Mutex<String>,
}

#[derive(Serialize)]
struct Metadata<'a> {
    id: &'a str,
    pid: u32,
    cwd: String,
    started_at: String,
    engine: Option<Engine>,
    protocol: Option<String>,
}

impl SessionDir {
    /// Create (or reclaim) the session directory, take its lock and start `logs/mcp.log`.
    fn open(id: &str, root: &Path, log: &McpLog) -> Result<SessionDir> {
        create_subdirectories(root)?;
        let lock = take_lock(id, root)?;
        let console_log = SessionFile::append(root.join("logs/console.log"))?;
        let network_log = SessionFile::append(root.join("logs/network.log"))?;
        let mcp_log = SessionFile::append(root.join("logs/mcp.log"))?;
        let dir = SessionDir {
            id: id.to_string(),
            root: root.to_path_buf(),
            lock: Mutex::new(lock),
            console_log: Mutex::new(console_log),
            network_log: Mutex::new(network_log),
            mcp_log: log.clone(),
            metadata: Mutex::new(String::new()),
        };
        dir.write_metadata(None, None)?;
        *log.lock() = Some(mcp_log);
        tracing::info!("session {id} at {}", root.display());
        Ok(dir)
    }

    /// Whether the directory at the session's path is still the one it opened.
    pub fn in_place(&self) -> Result<bool> {
        locked(&self.lock).in_place()
    }

    /// Create again whatever was moved or deleted. A session that lost its
    /// directory takes the lock of the new one, and fails if another process has
    /// taken the session's name meanwhile.
    fn restore(&self) -> Result<()> {
        create_subdirectories(&self.root)?;
        let moved = {
            let mut lock = locked(&self.lock);
            let moved = !lock.in_place()?;
            if moved {
                *lock = take_lock(&self.id, &self.root)?;
            }
            moved
        };
        locked(&self.console_log).reopen_if_gone()?;
        locked(&self.network_log).reopen_if_gone()?;
        if let Some(log) = self.mcp_log.lock().as_mut() {
            log.reopen_if_gone()?;
        }
        let metadata = self.root.join("session.json");
        if !metadata
            .try_exists()
            .with_context(|| format!("stat {}", metadata.display()))?
        {
            std::fs::write(&metadata, locked(&self.metadata).as_str())
                .context("write session.json")?;
        }
        if moved {
            tracing::warn!(
                "the session directory was moved or deleted; created it again at {}",
                self.root.display()
            );
        }
        Ok(())
    }

    pub fn profile(&self, engine: Engine) -> PathBuf {
        profile_path(&self.root, engine)
    }

    pub fn driver_log(&self) -> PathBuf {
        self.root.join("logs/driver.log")
    }

    pub fn screenshots(&self) -> PathBuf {
        self.root.join("screenshots")
    }

    pub fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }

    pub fn snapshots(&self) -> PathBuf {
        self.root.join("snapshots")
    }

    pub fn write_metadata(&self, engine: Option<Engine>, protocol: Option<String>) -> Result<()> {
        let metadata = Metadata {
            id: &self.id,
            pid: std::process::id(),
            cwd: std::env::current_dir()
                .context("read the working directory")?
                .display()
                .to_string(),
            started_at: now()?,
            engine,
            protocol,
        };
        let text = serde_json::to_string_pretty(&metadata).context("serialize session.json")?;
        std::fs::write(self.root.join("session.json"), &text).context("write session.json")?;
        *locked(&self.metadata) = text;
        Ok(())
    }

    pub fn log_console(&self, message: &ConsoleMessage) {
        let line = format!(
            "{} [{}] {}{}",
            message.timestamp,
            message.level,
            message.text,
            message
                .location
                .as_deref()
                .map(|at| format!(" ({at})"))
                .unwrap_or_default()
        );
        write_line(&self.console_log, &line);
    }

    pub fn log_network(&self, entry: &NetworkEntry) {
        let outcome = match (&entry.status, &entry.error) {
            (Some(status), _) => status.to_string(),
            (None, Some(error)) => format!("FAILED {error}"),
            (None, None) => "pending".to_string(),
        };
        let line = format!(
            "{} {} {} -> {outcome}{}",
            entry.started,
            entry.method,
            entry.url,
            settled_note(entry)
        );
        write_line(&self.network_log, &line);
    }

    /// The pid holding this session, for status output.
    pub fn holder(&self) -> Result<String> {
        let lock = locked(&self.lock);
        // Positional: the handle's cursor sits past the pid it wrote.
        let length = lock.file.metadata().context("stat the lock file")?.len();
        let mut pid = vec![0; usize::try_from(length).context("size the lock file")?];
        lock.file
            .read_exact_at(&mut pid, 0)
            .context("read the lock file")?;
        String::from_utf8(pid).context("decode the lock file")
    }
}

fn create_subdirectories(root: &Path) -> Result<()> {
    for name in SUBDIRECTORIES {
        let path = root.join(name);
        std::fs::create_dir_all(&path).with_context(|| format!("create {}", path.display()))?;
    }
    Ok(())
}

/// Lock the session directory for this process and record its pid.
fn take_lock(id: &str, root: &Path) -> Result<SessionFile> {
    let path = root.join("lock");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            let holder = std::fs::read_to_string(&path)
                .map(|pid| pid.trim().to_string())
                .unwrap_or_else(|error| format!("unreadable: {error}"));
            bail!(
                "session {id} is in use by another onday_mcp (pid {holder}); pick another --session"
            );
        }
        Err(TryLockError::Error(error)) => {
            return Err(error).with_context(|| format!("lock {}", path.display()));
        }
    }
    file.set_len(0).context("reset the lock file")?;
    write!(file, "{}", std::process::id()).context("record the pid in the lock file")?;
    Ok(SessionFile { path, file })
}

fn locked<Held>(slot: &Mutex<Held>) -> MutexGuard<'_, Held> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_line(log: &Mutex<SessionFile>, line: &str) {
    if let Err(error) = writeln!(locked(log).file, "{line}") {
        tracing::warn!("writing a session log failed: {error}");
    }
}

/// Where the session at `root` keeps its `engine` browser profile.
pub fn profile_path(root: &Path, engine: Engine) -> PathBuf {
    root.join(format!("profile-{engine}"))
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()
        .context("read the working directory")?
        .join(path))
}

fn now() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .context("format the time")
}

fn validate_id(id: String) -> Result<String> {
    let valid = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && !id.starts_with('.');
    if !valid {
        bail!("session id {id:?} must be 1-64 letters, digits, '-', '_' or '.'");
    }
    Ok(id)
}

fn generated_id() -> Result<String> {
    let stamp = OffsetDateTime::now_utc()
        .format(format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .context("format the session id")?;
    let salt = RandomState::new().hash_one(std::process::id()) & 0xffff;
    Ok(format!("{stamp}-{salt:04x}"))
}

/// When a request settled and how long it took, both milliseconds; nothing
/// for one still pending, rather than a duration it does not have yet.
pub fn settled_note(entry: &NetworkEntry) -> String {
    match (entry.settled_at, entry.duration_ms) {
        (Some(at), Some(took)) => format!(" (settled {at}, {took}ms)"),
        (Some(at), None) => format!(" (settled {at})"),
        (None, _) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_reject_path_tricks() {
        assert!(validate_id("../escape".to_string()).is_err());
        assert!(validate_id(".hidden".to_string()).is_err());
        assert!(validate_id("session1".to_string()).is_ok());
    }

    fn shared(base: &Path) -> Session {
        Session::new(base, Some("shared".to_string()), McpLog::default()).expect("new session")
    }

    #[tokio::test]
    async fn the_directory_waits_for_first_use() {
        let base = std::env::temp_dir().join(format!("onday-lazy-test-{}", std::process::id()));
        let session = shared(&base);
        assert!(
            !base.exists(),
            "constructing a session touched the filesystem"
        );
        assert!(session.opened().is_none());
        let dir = session.dir().await.expect("open on first use");
        assert!(base.join("shared/logs/mcp.log").exists());
        assert_eq!(
            dir.holder().expect("holder"),
            std::process::id().to_string()
        );
        drop(dir);
        assert!(session.opened().is_some());
        drop(session);
        std::fs::remove_dir_all(&base).expect("clean up");
    }

    #[test]
    fn a_profile_source_is_another_session_beside_this_one() {
        let base = std::env::temp_dir().join(format!("onday-source-test-{}", std::process::id()));
        let session = shared(&base);
        assert!(session.profile_source("shared".to_string()).is_err());
        assert!(session.profile_source("../escape".to_string()).is_err());
        let source = session
            .profile_source("earlier".to_string())
            .expect("another session");
        let refusal = source
            .replace(Engine::Chromium, &base.join("target"))
            .expect_err("copied from a session that does not exist");
        let sibling = session.root.with_file_name("earlier");
        assert!(
            refusal.to_string().contains(&sibling.display().to_string()),
            "{refusal:#}"
        );
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    }

    #[tokio::test]
    async fn a_moved_directory_is_created_again_with_its_logs() {
        let base = std::env::temp_dir().join(format!("onday-moved-test-{}", std::process::id()));
        let session = shared(&base);
        let dir = session.dir().await.expect("open on first use");
        dir.write_metadata(Some(Engine::Firefox), Some("bidi".to_string()))
            .expect("record the browser");
        write_line(&dir.console_log, "before the move");
        let away = base.join("away");
        std::fs::rename(&session.root, &away).expect("move the directory away");
        assert!(!dir.in_place().expect("look for the directory"));

        let restored = session.dir().await.expect("create it again");
        assert!(restored.in_place().expect("look for the directory"));
        for name in SUBDIRECTORIES {
            assert!(session.root.join(name).is_dir(), "{name} is missing");
        }
        // Through the handle taken before the move, as a page's log stream holds it.
        write_line(&dir.console_log, "after the move");
        write_line(&dir.network_log, "a request");
        writeln!(session.log.make_writer(), "a trace").expect("write the MCP log");
        assert_eq!(
            read(session.root.join("logs/console.log")),
            "after the move\n"
        );
        assert_eq!(read(session.root.join("logs/network.log")), "a request\n");
        assert!(read(session.root.join("logs/mcp.log")).contains("a trace"));
        assert_eq!(read(away.join("logs/console.log")), "before the move\n");
        assert_eq!(
            read(session.root.join("session.json")),
            read(away.join("session.json"))
        );
        assert_eq!(
            read(session.root.join("lock")),
            std::process::id().to_string()
        );
        assert!(
            shared(&base).dir().await.is_err(),
            "the recreated directory is not locked"
        );
        std::fs::remove_dir_all(&base).expect("clean up");
    }

    #[tokio::test]
    async fn a_deleted_part_of_the_directory_is_created_again() {
        let base = std::env::temp_dir().join(format!("onday-part-test-{}", std::process::id()));
        let session = shared(&base);
        let dir = session.dir().await.expect("open on first use");
        write_line(&dir.network_log, "kept");
        std::fs::remove_dir_all(dir.snapshots()).expect("delete the snapshots");
        std::fs::remove_file(session.root.join("logs/console.log")).expect("delete a log");
        session.dir().await.expect("create the parts again");
        assert!(dir.snapshots().is_dir());
        write_line(&dir.console_log, "after");
        assert_eq!(read(session.root.join("logs/console.log")), "after\n");
        assert_eq!(read(session.root.join("logs/network.log")), "kept\n");
        std::fs::remove_dir_all(&base).expect("clean up");
    }

    #[tokio::test]
    async fn a_session_whose_name_was_taken_does_not_share_the_new_directory() {
        let base = std::env::temp_dir().join(format!("onday-taken-test-{}", std::process::id()));
        let first = shared(&base);
        first.dir().await.expect("first open");
        std::fs::rename(&first.root, base.join("away")).expect("move the directory away");
        let second = shared(&base);
        second.dir().await.expect("open under the free name");
        let refused = first.dir().await.err().expect("shared a taken directory");
        assert!(
            format!("{refused:#}").contains("in use by another onday_mcp"),
            "{refused:#}"
        );
        std::fs::remove_dir_all(&base).expect("clean up");
    }

    #[tokio::test]
    async fn a_second_process_cannot_take_a_live_session() {
        let base = std::env::temp_dir().join(format!("onday-lock-test-{}", std::process::id()));
        let first = shared(&base);
        first.dir().await.expect("first open");
        let second = shared(&base);
        assert!(second.dir().await.is_err());
        drop(first);
        let third = shared(&base);
        assert!(third.dir().await.is_ok());
        drop(third);
        std::fs::remove_dir_all(&base).expect("clean up");
    }
}
