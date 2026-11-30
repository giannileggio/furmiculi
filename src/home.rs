use std::fs::TryLockError;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// How a dashboard was started, kept in its lock file so `furmi restart` can
/// start it again the same way. Never the bearer token: only where to find it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    /// Started by `furmi start` (the runner with it) rather than `furmi web`.
    #[serde(default)]
    pub with_runner: bool,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub listen: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// The token was given as `--token` on the command line, so it isn't
    /// recorded anywhere and a restart can't supply it.
    #[serde(default)]
    pub inline_token: bool,
}

/// The dashboard serving a home, as its lock file records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dashboard {
    pub pid: u32,
    pub addr: String,
    /// The furmi version it runs; None for a lock file from before versions.
    pub version: Option<String>,
    /// How it was started; None likewise.
    pub launch: Option<Launch>,
}

/// A lock file's contents: the first line is what every furmi has always
/// written (`pid` for the runner, `pid addr` for the dashboard), then one
/// `key value` line per extra. Extras are only ever added, so a file from an
/// older furmi parses as having none.
fn write_record(
    file: &mut std::fs::File,
    head: &str,
    extras: &[(&str, String)],
) -> std::io::Result<()> {
    let mut text = head.to_string();
    for (key, value) in extras {
        text.push_str(&format!("\n{key} {value}"));
    }
    file.set_len(0)?;
    write!(file, "{text}")
}

fn read_record(path: &Path) -> Option<(String, Vec<(String, String)>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let head = lines.next()?.trim().to_string();
    let extras = lines
        .filter_map(|l| l.split_once(' '))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect();
    Some((head, extras))
}

fn extra<'a>(extras: &'a [(String, String)], key: &str) -> Option<&'a str> {
    extras
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// How long a command waits for another `furmi` process to release the lock
/// before giving up, instead of hanging behind a stuck one.
const LOCK_TIMEOUT: Duration = Duration::from_secs(120);

/// The single folder holding everything furmiculi owns.
///
/// Resolved from `--home`, then `$FURMI_HOME`, then `~/.furmiculi`.
pub struct Home {
    root: PathBuf,
}

impl Home {
    pub fn resolve(flag: Option<PathBuf>) -> Result<Self> {
        let root = match flag.or_else(|| std::env::var_os("FURMI_HOME").map(PathBuf::from)) {
            Some(p) => std::path::absolute(expand_tilde(&p))?,
            None => default_root()?,
        };
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn tasks(&self) -> PathBuf {
        self.root.join("tasks")
    }

    pub fn schedules(&self) -> PathBuf {
        self.root.join("schedules")
    }

    /// Tasks to start new tasks from. Not in [`Home::dirs`]: a home made before
    /// templates existed is still initialized, and the folder appears (with the
    /// starter templates) the first time furmi runs.
    pub fn templates(&self) -> PathBuf {
        self.root.join("templates")
    }

    pub fn archive(&self) -> PathBuf {
        self.root.join("archive")
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.root.join("worktrees")
    }

    /// Where tasks with no project run: one empty folder per task.
    pub fn scratch(&self) -> PathBuf {
        self.root.join("scratch")
    }

    /// Whether this is `~/.furmiculi`, which `furmi` finds without
    /// `--home` or `$FURMI_HOME`.
    pub fn is_default(&self) -> bool {
        default_root().is_ok_and(|d| d == self.root)
    }

    /// The `furmi-tasks` skill's folder.
    pub fn skill_dir(&self) -> PathBuf {
        self.root.join(".agents/skills/furmi-tasks")
    }

    pub fn dirs(&self) -> [PathBuf; 6] {
        [
            self.tasks(),
            self.schedules(),
            self.archive(),
            self.logs(),
            self.worktrees(),
            self.scratch(),
        ]
    }

    /// Where `furmi run` appends its log (rotated when it grows large).
    pub fn runner_log(&self) -> PathBuf {
        self.root.join("runner.log")
    }

    /// Heartbeat written by `furmi run` every pass: pid, start and last tick.
    pub fn runner_state(&self) -> PathBuf {
        self.root.join("runner.json")
    }

    /// Marker file: while it exists the runner starts nothing and enqueues no
    /// schedules (`furmi pause`). A file of its own, not a field of
    /// `runner.json`, so it outlives the runner and works with none running.
    pub fn paused_marker(&self) -> PathBuf {
        self.root.join("paused")
    }

    pub fn is_paused(&self) -> bool {
        self.paused_marker().exists()
    }

    /// Pauses or resumes the runner; returns whether the state changed.
    pub fn set_paused(&self, paused: bool) -> Result<bool> {
        let path = self.paused_marker();
        let was = path.exists();
        if paused && !was {
            crate::fsutil::write_atomic(&path, "")
                .with_context(|| format!("writing {}", path.display()))?;
        } else if !paused && was {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        Ok(paused != was)
    }

    /// What the last housekeeping pass found wrong, for the dashboard.
    pub fn health_file(&self) -> PathBuf {
        self.root.join("health.json")
    }

    /// The models each agent's CLI last named, with when it said so: a
    /// shortcut for the dashboard's form, thrown away at will.
    pub fn models_cache(&self) -> PathBuf {
        self.root.join("models-cache.json")
    }

    /// Where a backgrounded dashboard (`furmi start -d`, `furmi web -d`)
    /// appends its output: it has no terminal to print to.
    pub fn web_log(&self) -> PathBuf {
        self.root.join("web.log")
    }

    /// Where a serving dashboard records itself (pid and address), under a
    /// lock that dies with the process.
    /// A loopback dashboard's signed-in browsers, kept across restarts (0600).
    pub fn web_sessions(&self) -> PathBuf {
        self.root.join(".web-sessions")
    }

    /// A remote dashboard's remembered browsers (0600): a file of their own,
    /// so neither kind of dashboard reads the other's.
    pub fn web_sessions_remote(&self) -> PathBuf {
        self.root.join(".web-sessions-remote")
    }

    pub fn web_lock(&self) -> PathBuf {
        self.root.join(".web.lock")
    }

    /// Records this process as the dashboard for this home, with `addr`, and
    /// holds the record until the returned file is dropped (or the process
    /// dies). Used to offer taking the address over: see
    /// [`dashboard`](Self::dashboard).
    pub fn claim_dashboard(&self, addr: &str, launch: &Launch) -> Result<std::fs::File> {
        let path = self.web_lock();
        // Like the runner's lock: not `File::create`, which would wipe the
        // running dashboard's entry just by trying to take the lock.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.try_lock()
            .map_err(|e| anyhow::anyhow!("locking {}: {e}", path.display()))?;
        write_record(
            &mut file,
            &format!("{} {addr}", std::process::id()),
            &[
                ("version", crate::version::CURRENT.to_string()),
                ("launch", serde_json::to_string(launch)?),
            ],
        )
        .with_context(|| format!("writing {}", path.display()))?;
        Ok(file)
    }

    /// The pid and address of the dashboard serving this home, if one is
    /// holding the lock now. A stale file from a crashed dashboard is never
    /// trusted: without the lock, its pid may long since have been reused.
    pub fn dashboard(&self) -> Option<(u32, String)> {
        self.dashboard_info().map(|d| (d.pid, d.addr))
    }

    /// [`dashboard`](Self::dashboard) with the version and start flags it
    /// recorded, when it recorded them.
    pub fn dashboard_info(&self) -> Option<Dashboard> {
        let file = std::fs::File::open(self.web_lock()).ok()?;
        if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
            return None;
        }
        let (head, extras) = read_record(&self.web_lock())?;
        let (pid, addr) = head.split_once(' ')?;
        Some(Dashboard {
            pid: pid.parse().ok()?,
            addr: addr.to_string(),
            version: extra(&extras, "version").map(String::from),
            launch: extra(&extras, "launch").and_then(|l| serde_json::from_str(l).ok()),
        })
    }

    /// Waits until no other `furmi` process is changing task files, and holds
    /// that lock until the returned file is dropped. Gives up after two
    /// minutes with an error, so a stuck process can't hang everything else.
    pub fn lock(&self) -> Result<std::fs::File> {
        let path = self.root.join(".lock");
        let file =
            std::fs::File::create(&path).with_context(|| format!("opening {}", path.display()))?;
        let deadline = Instant::now() + LOCK_TIMEOUT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::WouldBlock) => bail!(
                    "{} is locked by another furmi process for over {}; if nothing is running, \
                     it may be stuck (see `furmi status`)",
                    path.display(),
                    crate::duration::format(LOCK_TIMEOUT)
                ),
                Err(TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("locking {}", path.display()));
                }
            }
        }
    }

    /// Claims the right to be *the* `furmi run` for this home, until the
    /// returned file is dropped (or the process dies). Fails if another
    /// runner holds it. While held, the file contains this process's pid, so
    /// `furmi stop` knows who to ask to stop (see [`runner_pid`](Self::runner_pid)).
    pub fn claim_runner(&self) -> Result<std::fs::File> {
        let path = self.root.join(".runner.lock");
        // Not `File::create`: that would wipe a running runner's pid just
        // by trying (and failing) to take the lock.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {
                write_record(
                    &mut file,
                    &std::process::id().to_string(),
                    &[("version", crate::version::CURRENT.to_string())],
                )
                .with_context(|| format!("writing {}", path.display()))?;
                Ok(file)
            }
            Err(TryLockError::WouldBlock) => {
                bail!(
                    "another `furmi run` is already running for {}",
                    self.root.display()
                )
            }
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("locking {}", path.display()))
            }
        }
    }

    /// Whether some process currently holds [`claim_runner`](Self::claim_runner).
    pub fn runner_alive(&self) -> bool {
        let Ok(file) = std::fs::File::open(self.root.join(".runner.lock")) else {
            return false;
        };
        matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
    }

    /// The pid of the running runner, if there is one and it has written it
    /// yet. Only trusted while the lock is held, so a stale file from a dead
    /// runner (whose pid something else may have reused) is never returned.
    pub fn runner_pid(&self) -> Option<u32> {
        if !self.runner_alive() {
            return None;
        }
        read_record(&self.root.join(".runner.lock"))?.0.parse().ok()
    }

    /// The furmi version the running runner recorded, if it recorded one.
    pub fn runner_version(&self) -> Option<String> {
        if !self.runner_alive() {
            return None;
        }
        let (_, extras) = read_record(&self.root.join(".runner.lock"))?;
        extra(&extras, "version").map(String::from)
    }

    /// Fails with a helpful message if `furmi init` has not been run.
    pub fn ensure_initialized(&self) -> Result<()> {
        if !self.tasks().is_dir() {
            bail!(
                "{} is not initialized; run `furmi init` first",
                self.root.display()
            );
        }
        Ok(())
    }
}

fn default_root() -> Result<PathBuf> {
    Ok(home_dir()?.join(".furmiculi"))
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("$HOME is not set")
}

/// Expands a leading `~` to `$HOME`. Other paths are returned unchanged.
pub fn expand_tilde(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => match home_dir() {
            Ok(home) => home.join(rest),
            Err(_) => path.to_path_buf(),
        },
        Err(_) => path.to_path_buf(),
    }
}

/// Inverse of [`expand_tilde`], for display.
pub fn contract_tilde(path: &Path) -> String {
    if let Ok(home) = home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return Path::new("~").join(rest).display().to_string();
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Waits up to a second for a lock this test just dropped to be free.
    /// Other tests start programs from this same process, and a child holds a
    /// copy of every open file until its `exec`, so the lock can outlive the
    /// drop by a few milliseconds.
    fn assert_released<T: std::fmt::Debug>(holder: impl Fn() -> Option<T>) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while holder().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let left = holder();
        assert!(left.is_none(), "the lock is still held: {left:?}");
    }

    #[test]
    fn a_dashboard_records_itself_only_while_it_serves() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(home.dashboard(), None);

        let claim = home
            .claim_dashboard("0.0.0.0:7433", &Launch::default())
            .unwrap();
        assert_eq!(
            home.dashboard(),
            Some((std::process::id(), "0.0.0.0:7433".to_string()))
        );
        // Only the dashboard serving may hold the record.
        assert!(
            home.claim_dashboard("127.0.0.1:7433", &Launch::default())
                .is_err()
        );

        // Once it's gone, the file is ignored: a crashed dashboard's pid may
        // have been reused by now.
        drop(claim);
        assert_released(|| home.dashboard());
    }

    #[test]
    fn a_dashboard_records_its_version_and_how_it_was_started() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        let launch = Launch {
            with_runner: true,
            port: 7500,
            listen: Some("0.0.0.0:7500".into()),
            token_file: Some(PathBuf::from("/tmp/tok")),
            allowed_hosts: vec!["box.ts.net".into()],
            inline_token: false,
        };
        let _claim = home.claim_dashboard("0.0.0.0:7500", &launch).unwrap();
        let info = home.dashboard_info().unwrap();
        assert_eq!(info.pid, std::process::id());
        assert_eq!(info.addr, "0.0.0.0:7500");
        assert_eq!(info.version.as_deref(), Some(crate::version::CURRENT));
        assert_eq!(info.launch, Some(launch));
        // The file never holds a token: it has no field for one.
        let text = std::fs::read_to_string(home.web_lock()).unwrap();
        assert!(!text.contains("token\":\""), "{text}");
    }

    #[test]
    fn a_lock_file_from_before_versions_still_parses() {
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        // Written the old way, and held the way a live dashboard holds it.
        let mut old = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .open(home.web_lock())
            .unwrap();
        old.try_lock().unwrap();
        write!(old, "4242 127.0.0.1:7433").unwrap();
        assert_eq!(home.dashboard(), Some((4242, "127.0.0.1:7433".to_string())));
        let info = home.dashboard_info().unwrap();
        assert_eq!((info.version, info.launch), (None, None));

        let mut runner = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join(".runner.lock"))
            .unwrap();
        runner.try_lock().unwrap();
        write!(runner, "4343").unwrap();
        assert_eq!(home.runner_pid(), Some(4343));
        assert_eq!(home.runner_version(), None);
    }

    #[test]
    fn expand_and_contract_tilde_round_trip() {
        let home = home_dir().unwrap();

        assert_eq!(expand_tilde(Path::new("~/foo/bar")), home.join("foo/bar"));
        let absolute = Path::new("/not/under/home");
        assert_eq!(expand_tilde(absolute), absolute);

        assert_eq!(contract_tilde(&home.join("foo/bar")), "~/foo/bar");
        assert_eq!(contract_tilde(absolute), "/not/under/home");
    }

    #[test]
    fn resolve_uses_the_given_path_and_is_not_default() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();

        assert_eq!(home.root(), dir.path());
        assert!(!home.is_default());
        assert_eq!(home.config_path(), dir.path().join("config.toml"));
        assert_eq!(
            home.skill_dir(),
            dir.path().join(".agents/skills/furmi-tasks")
        );
        assert_eq!(
            home.dirs(),
            [
                dir.path().join("tasks"),
                dir.path().join("schedules"),
                dir.path().join("archive"),
                dir.path().join("logs"),
                dir.path().join("worktrees"),
                dir.path().join("scratch"),
            ]
        );
    }

    #[test]
    fn resolve_expands_a_leading_tilde() {
        let home = Home::resolve(Some(PathBuf::from("~/.furmiculi-test"))).unwrap();
        assert_eq!(home.root(), home_dir().unwrap().join(".furmiculi-test"));
    }

    #[test]
    fn the_runner_lock_holds_its_pid_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(home.runner_pid(), None);

        let claim = home.claim_runner().unwrap();
        assert_eq!(home.runner_pid(), Some(std::process::id()));
        assert_eq!(
            home.runner_version().as_deref(),
            Some(crate::version::CURRENT)
        );

        // A second runner is refused, and doesn't disturb the first's pid.
        assert!(home.claim_runner().is_err());
        assert_eq!(home.runner_pid(), Some(std::process::id()));

        // Once released, the leftover file is not mistaken for a live runner.
        drop(claim);
        assert_released(|| home.runner_pid());
    }

    #[test]
    fn ensure_initialized_checks_for_the_tasks_dir() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();

        assert!(home.ensure_initialized().is_err());
        std::fs::create_dir_all(home.tasks()).unwrap();
        assert!(home.ensure_initialized().is_ok());
    }
}
