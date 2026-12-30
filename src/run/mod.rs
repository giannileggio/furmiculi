//! `furmi run`: enqueue due schedules, poll running tasks, start pending ones.
//!
//! Each task runs in its own tmux window, named after the task id. The
//! window runs `furmi exec <id>`, which loads the task, runs the agent and
//! records its exit status in `logs/<id>.<attempt>.exit`. So the prompt
//! never passes through tmux's command line (which splits arguments ending
//! in `;` and caps message size), and the outcome doesn't depend on tmux's
//! own exit-status tracking (which lags behind `pane_dead`).
//!
//! Split by what the runner does: [`scheduler`] enqueues due schedules,
//! [`starting`] starts pending tasks (within the parallelism limits),
//! [`reaping`] reaps running ones and
//! [`finishing`] closes them out, [`housekeeping`] tidies up now and then, and [`mod@exec`] is the per-task process that
//! runs the agent (parsing its output for usage in [`usage`]). [`mod@log`] is
//! the runner log.

mod escape;
mod exec;
mod finishing;
mod housekeeping;
mod log;
mod reaping;
mod scheduler;
mod starting;
mod usage;

pub use exec::exec;
pub use finishing::{archive, complete};
pub use housekeeping::{Fix, Health, apply_fixes, load_health};
pub use log::log;
pub use reaping::{save_log, window_of};
pub use scheduler::{
    enqueue_now as enqueue_schedule_now, failure_streak, failure_streak_in, run_now,
};
pub(crate) use usage::model_from_log;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

use crate::cmd::md_files;
use crate::config::Config;
use crate::fsutil;
use crate::home::Home;
use crate::task::{Status, Task, now};

use self::finishing::finalize;
use self::housekeeping::Housekeeper;
use self::log::LOG_FILE;
use self::reaping::poll_running;
use self::scheduler::enqueue_schedules;
use self::starting::start_pending;

/// Set from the SIGTERM/SIGINT handler (see [`install_shutdown_handler`]).
/// The runner checks it between passes, so a signal can't tear down a
/// half-finished tick or the tmux windows running tasks live in.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Turns SIGTERM/SIGINT into a request to stop after the current pass.
/// Without it the process dies mid-tick, which can leave a task file
/// written but not yet archived. Running tasks keep going in their tmux
/// windows either way; the next `furmi run` picks them up.
pub fn install_shutdown_handler() {
    // SAFETY: `on_shutdown` only stores to an atomic, which is
    // async-signal-safe; the previous disposition was the default.
    unsafe {
        let handler = on_shutdown as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
}

/// The first signal asks for a clean stop. A second one means the pass is
/// stuck (e.g. a slow push) and the user wants out now: exit immediately
/// (`_exit` is async-signal-safe). Running tasks live in tmux and survive.
extern "C" fn on_shutdown(_signal: libc::c_int) {
    if SHUTDOWN.swap(true, Ordering::Relaxed) {
        // SAFETY: `_exit` is async-signal-safe and never returns.
        unsafe { libc::_exit(130) }
    }
}

/// Whether a stop has been requested (SIGTERM/SIGINT).
pub fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::Relaxed)
}

pub fn run(home: &Home, once: bool) -> Result<()> {
    home.ensure_initialized()?;
    let _runner = home.claim_runner()?;
    install_shutdown_handler();
    let _ = LOG_FILE.set(home.runner_log());
    let mut config = Config::load(&home.config_path())?;
    let mut state = RunnerState {
        pid: std::process::id(),
        started_at: now(),
        last_tick_at: None,
        last_error: None,
    };
    if !once {
        log(&format!(
            "watching {} every {}",
            home.root().display(),
            crate::duration::format(config.runner.poll_interval)
        ));
    }
    let mut housekeeper = Housekeeper::new();
    loop {
        // The home may have been removed while this runner slept (a test's
        // temporary home, say): nothing left to watch, so stop instead of
        // polling a queue that no longer exists. `--once` keeps its old
        // behaviour. Best effort: `runner.log` went with the home, so the
        // line is also printed to stdout.
        if !once && !home.root().exists() {
            log(&format!(
                "the home {} is gone; stopping",
                home.root().display()
            ));
            return Ok(());
        }
        let result = tick(home, &config);
        if !once {
            // Paused (`furmi pause`): health is still reported, nothing changes.
            housekeeper.tick(home, &config, !home.is_paused());
        }
        state.last_tick_at = Some(now());
        state.last_error = result.as_ref().err().map(|e| format!("{e:#}"));
        if !once {
            state.save(home);
        }
        if let Err(e) = result {
            if once {
                return Err(e);
            }
            log(&format!("error: {e:#}"));
        }
        if once {
            return Ok(());
        }
        if !sleep_until_tick(config.runner.poll_interval) {
            log(
                "stopping on request: running tasks keep going in their tmux windows; \
                 `furmi run` will pick them up again",
            );
            return Ok(());
        }
        match Config::load(&home.config_path()) {
            Ok(c) => config = c,
            Err(e) => log(&format!("keeping the previous config: {e:#}")),
        }
    }
}

/// Sleeps up to `duration`, returning `false` as soon as a stop is
/// requested. Short slices keep a long poll interval from delaying a
/// signal-driven stop.
fn sleep_until_tick(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if shutdown_requested() {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
    !shutdown_requested()
}

/// The runner's heartbeat, in `runner.json`: lets `furmi status` tell a live
/// runner from a dead or wedged one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerState {
    pub pid: u32,
    pub started_at: DateTime<FixedOffset>,
    pub last_tick_at: Option<DateTime<FixedOffset>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl RunnerState {
    fn save(&self, home: &Home) {
        let written = serde_json::to_string(self)
            .map_err(anyhow::Error::from)
            .and_then(|json| fsutil::write_atomic(&home.runner_state(), json));
        if let Err(e) = written {
            log(&format!("could not write the heartbeat: {e:#}"));
        }
    }

    pub fn load(home: &Home) -> Option<Self> {
        let text = std::fs::read_to_string(home.runner_state()).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// One pass. The home lock is held while task files change, but not while
/// `on_finish` runs (it can talk to the network): successful tasks are
/// collected under the lock and finalized after it's released.
fn tick(home: &Home, config: &Config) -> Result<()> {
    let succeeded = {
        let _lock = home.lock()?;
        let now = now();
        // Paused (`furmi pause`): reaping and finishing carry on, but no
        // schedule fires and nothing new starts.
        let paused = home.is_paused();
        if !paused {
            enqueue_schedules(home, config, now)?;
        }
        let succeeded = poll_running(home, config, now)?;
        // Over today's token budget: the queue is held, like a pause that
        // lifts by itself at midnight. What is running still finishes.
        let over = budget(home, config, now).is_some_and(|b| b.held);
        if over && !paused {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log(
                    "today's token budget (runner.daily_token_budget) is used up: nothing new starts until tomorrow",
                );
            }
        }
        if !paused && !over {
            start_pending(home, config, now)?;
        }
        succeeded
    };
    for (path, task) in succeeded {
        let id = task.id.clone();
        if let Err(e) = finalize(home, config, &path, task) {
            log(&format!("finishing {id}: {e:#}"));
        }
    }
    Ok(())
}

/// Why a task that names others in `after` can't start yet, or `None` when
/// they have all finished as done. A dependency that failed keeps this one
/// waiting rather than failing it: `furmi retry` on the first lets both go on.
pub fn blocked_by(home: &Home, task: &Task) -> Option<String> {
    for dep in &task.spec.after {
        let archived = home.archive().join(format!("{dep}.md"));
        let queued = home.tasks().join(format!("{dep}.md"));
        if queued.exists() {
            return Some(format!("waits for `{dep}` to finish"));
        }
        match Task::load(&archived) {
            Ok(t) if t.status == Status::Done => {}
            Ok(t) => {
                return Some(format!(
                    "waits for `{dep}`, which ended as {}: `furmi retry {dep}` to try it again, \
                     or edit this task to stop waiting",
                    t.status.as_str().replace('_', " ")
                ));
            }
            Err(_) => return Some(format!("waits for `{dep}`, and there is no such task")),
        }
    }
    None
}

/// Today's token use against `[runner] daily_token_budget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Budget {
    pub limit: u64,
    /// Tokens, in and out, of the tasks that finished today (local time).
    pub spent: u64,
    /// Whether the queue is held because of it.
    pub held: bool,
}

/// `None` when no budget is set.
pub fn budget(home: &Home, config: &Config, now: DateTime<FixedOffset>) -> Option<Budget> {
    // 0 is how the dashboard's form says "no budget".
    let limit = config
        .runner
        .daily_token_budget
        .filter(|limit| *limit > 0)?;
    let today = now.date_naive();
    // This runs on every tick, over an archive that only grows. A task is saved
    // as it is archived, so a file last written before this can't have finished
    // today. Two days, to stay clear of midnight and clock changes.
    let recent = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60);
    let spent = md_files(&home.archive())
        .unwrap_or_default()
        .iter()
        .filter(|path| {
            std::fs::metadata(path)
                .and_then(|m| m.modified())
                .map_or(true, |at| at >= recent)
        })
        .filter_map(|path| Task::load(path).ok())
        .filter(|t| {
            t.finished_at
                .is_some_and(|at| at.with_timezone(&now.timezone()).date_naive() == today)
        })
        .map(|t| t.tokens_in.unwrap_or(0) + t.tokens_out.unwrap_or(0))
        .sum();
    Some(Budget {
        limit,
        spent,
        held: spent >= limit,
    })
}

// --- helpers -------------------------------------------------------------------

pub(super) fn status_file(home: &Home, id: &str, attempt: u32) -> PathBuf {
    home.logs().join(format!("{id}.{attempt}.exit"))
}

pub(super) fn log_file(home: &Home, id: &str, attempt: u32) -> PathBuf {
    home.logs().join(format!("{id}.{attempt}.log"))
}

pub(super) fn usage_file(home: &Home, id: &str, attempt: u32) -> PathBuf {
    home.logs().join(format!("{id}.{attempt}.usage"))
}

pub(super) fn load_tasks(home: &Home, status: Status) -> Result<Vec<(PathBuf, Task)>> {
    let mut out = Vec::new();
    for path in md_files(&home.tasks())? {
        match Task::load(&path) {
            Ok(t) if t.status == status => out.push((path, t)),
            Ok(_) => {}
            Err(e) => log(&format!("skipping {}: {e:#}", path.display())),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn todays_tokens_are_read_from_recently_written_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        for d in home.dirs() {
            std::fs::create_dir_all(d).unwrap();
        }
        let mut config = Config::default();
        config.runner.daily_token_budget = Some(100);
        let now = now();
        for id in ["new", "stale"] {
            let finished = now.to_rfc3339();
            std::fs::write(
                home.archive().join(format!("{id}.md")),
                format!(
                    "---\nid: {id}\nrepo: /tmp\nstatus: done\nfinished_at: {finished}\ntokens_in: 10\n---\n\np\n"
                ),
            )
            .unwrap();
        }
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(400_000);
        std::fs::File::options()
            .write(true)
            .open(home.archive().join("stale.md"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();

        assert_eq!(budget(&home, &config, now).unwrap().spent, 10);
    }
}
