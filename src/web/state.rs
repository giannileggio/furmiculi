//! What `/api/state` serves: the counts, the queue, running and archived
//! rows, the schedules, the files that wouldn't parse, the runner, and what
//! the new-task form offers.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use serde::Serialize;

use crate::cmd::md_files;
use crate::config::{Config, on_path};
use crate::edit;
use crate::home::{Home, contract_tilde};
use crate::run::RunnerState;
use crate::schedule::Schedule;
use crate::task::{Status, Task, now};

#[derive(Serialize)]
struct Row {
    id: String,
    status: &'static str,
    when: String,
    /// The instant behind `when`, RFC 3339 (and `None` when there is none:
    /// "as soon as possible"). The page sorts and time-filters on this and
    /// ticks the "running for" clock from it, since the printed form has
    /// minute precision and its own idea of "asap".
    when_at: Option<String>,
    /// How long its latest attempt ran, for the Stats view. `started_at` moves
    /// with each attempt, so this leaves out earlier attempts and retry delays.
    ran_secs: Option<i64>,
    /// Token usage, for the Stats view's totals, which say how many tasks
    /// reported any. It only exists for completed headless runs of agents that
    /// print JSON, so no table has a column of it: that would be mostly dashes
    /// and easy to mistake for accounting.
    tokens_in: Option<u64>,
    tokens_out: Option<u64>,
    repo: String,
    /// What the page groups it under: the main repo when `repo` is one of its
    /// worktrees, else `repo` itself.
    project: String,
    /// Whether the `repo` folder no longer exists.
    gone: bool,
    branch: String,
    /// The agent's name, or `command` for a command task.
    agent: String,
    /// Whether this is a command task, so the page doesn't mistake `agent` for
    /// an agent's name (one can be called `command`) or look for a model.
    command: bool,
    /// The model this task is about: what it actually ran with once it has
    /// run (its own `model_used`, from the agent's output), else the model it
    /// pins, else the one its agent is configured with. `"-"` when nothing
    /// says, e.g. an agent on its own default. Its own field rather than glued
    /// onto the agent because real model names are long (`hf.co/unsloth/\
    /// Qwen3.6-35B-A3B-GGUF:UD-Q4_K_XL`).
    model: String,
    /// Which of those `model` came from, so the page can say where it got it:
    /// `used` (the agent reported it), `task` (the task pins it), `agent` (the
    /// agent's configured default) or `none`.
    model_source: &'static str,
    /// What the task asks for, on one line and short: enough to search it and
    /// to tell two tasks in the same repo apart without opening either.
    summary: String,
    /// Why a failed (or otherwise unfinished) task ended up that way.
    error: Option<String>,
    /// Why a waiting task hasn't started, when it is waiting on other tasks.
    #[serde(skip_serializing_if = "Option::is_none")]
    waits: Option<String>,
    /// How many attempts it has had, for the log viewer's picker.
    attempts: u32,
    /// Tasks it runs after, and its place in the queue (0 unless set).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    after: Vec<String>,
    priority: i32,
}

#[derive(Serialize)]
struct ScheduleRow {
    id: String,
    /// The first line of what it asks the agent to do.
    summary: String,
    enabled: bool,
    cron: String,
    next: String,
    repo: String,
    /// See `Row::project`.
    project: String,
    /// The task its latest firing made, and how that went.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_run: Option<LastRun>,
    /// How many of its latest finished runs failed in a row.
    failing: usize,
}

#[derive(Serialize)]
struct LastRun {
    id: String,
    status: &'static str,
    /// RFC 3339, of when it finished, started or was queued.
    at: Option<String>,
}

#[derive(Serialize)]
struct TemplateRow {
    id: String,
    /// What it is for, in the words of its author.
    description: String,
    /// The first line of its prompt.
    summary: String,
    /// The project it names; empty when whoever uses it chooses.
    repo: String,
    agent: String,
    command: bool,
}

/// A task, schedule or config file that couldn't be read.
#[derive(Serialize)]
struct InvalidRow {
    file: String,
    error: String,
}

#[derive(Serialize)]
struct RunnerRow {
    alive: bool,
    paused: bool,
    last_tick: Option<String>,
}

#[derive(Serialize, Default)]
struct Counts {
    drafts: usize,
    pending: usize,
    running: usize,
    done: usize,
    failed: usize,
    cancelled: usize,
    needs_review: usize,
    schedules: usize,
    templates: usize,
    invalid: usize,
}

/// What the "New task" form offers and pre-selects.
#[derive(Serialize)]
struct FormInfo {
    /// Repos to suggest, most relevant first.
    repos: Vec<String>,
    agents: Vec<String>,
    /// The default agent, if one is set.
    agent: Option<String>,
    on_finish: &'static str,
}

#[derive(Serialize)]
struct State {
    /// The furmi version serving this state, so a page (or a hub) can tell
    /// when the server behind it has been replaced.
    version: &'static str,
    home: String,
    generated_at: String,
    counts: Counts,
    queue: Vec<Row>,
    /// Tasks saved for review: not queued, so the runner leaves them alone.
    drafts: Vec<Row>,
    running: Vec<Row>,
    archive: Vec<Row>,
    schedules: Vec<ScheduleRow>,
    /// Only this machine's own: a template is a file to start tasks from, and
    /// is not merged in from other nodes.
    templates: Vec<TemplateRow>,
    invalid: Vec<InvalidRow>,
    runner: RunnerRow,
    form: FormInfo,
    /// Problems and suggestions from the runner's last housekeeping pass.
    health: Vec<crate::run::Health>,
    /// Today's token use against the budget, when one is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    budget: Option<crate::run::Budget>,
}

/// Loads every file in `paths`, setting aside the ones that don't parse
/// instead of failing the whole dashboard over one bad file.
fn load_all<T>(
    paths: Vec<std::path::PathBuf>,
    load: impl Fn(&std::path::Path) -> Result<T>,
    invalid: &mut Vec<InvalidRow>,
) -> Vec<T> {
    let mut ok = Vec::new();
    for path in paths {
        match load(&path) {
            Ok(v) => ok.push(v),
            Err(e) => invalid.push(InvalidRow {
                file: contract_tilde(&path),
                error: format!("{e:#}"),
            }),
        }
    }
    ok
}

/// How long a snapshot is reused even when no file moved: the parts of the
/// state that come from the clock or the process table (the runner being
/// alive, a schedule's next run, `generated_at`) change without a file doing so.
///
/// It also bounds how stale a snapshot can get after a change the stamps
/// can't see: furmi writes task files by atomic rename, which moves the
/// directory's mtime, but a file edited in place (by hand, or by an editor)
/// doesn't, and shows up once this expires.
const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

/// A directory or file that changed this recently might change again within
/// the filesystem's timestamp granularity without its mtime moving, so a
/// snapshot taken then isn't trusted (the "racily clean" rule git uses).
const RACY: Duration = Duration::from_secs(2);

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

struct Snapshot {
    stamps: [Stamp; 6],
    taken: Instant,
    json: String,
}

type SnapshotKey = (PathBuf, Option<String>);

static SNAPSHOTS: Mutex<Option<HashMap<SnapshotKey, Snapshot>>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// Full rebuilds done on this thread, so tests can tell a cache hit from a rescan.
    static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The state as JSON, shared by every caller in the process. Every write furmi
/// makes to a task or schedule is an atomic rename, which moves the mtime of
/// the directory it lands in, so an unchanged `tasks/`, `archive/` and
/// `schedules/` (plus config and runner heartbeat) means nothing needs
/// re-reading. The lock is held while rebuilding, so tabs asking at once
/// share one scan instead of each doing their own.
pub(super) fn state_json(home: &Home, cwd_repo: Option<&str>) -> Result<String> {
    let stamps = [
        stamp(&home.tasks()),
        stamp(&home.archive()),
        stamp(&home.schedules()),
        stamp(&home.templates()),
        stamp(&home.config_path()),
        stamp(&home.runner_state()),
    ];
    let key = (home.root().to_path_buf(), cwd_repo.map(str::to_string));
    let mut guard = SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(s) = cache.get(&key)
        && s.stamps == stamps
        && s.taken.elapsed() < SNAPSHOT_TTL
    {
        return Ok(s.json.clone());
    }
    let started = SystemTime::now();
    let json = build_state_json(home, cwd_repo)?;
    let racy = stamps
        .iter()
        .flatten()
        .any(|(m, _)| started.duration_since(*m).map_or(true, |age| age < RACY));
    if racy {
        cache.remove(&key);
    } else {
        cache.insert(
            key,
            Snapshot {
                stamps,
                taken: Instant::now(),
                json: json.clone(),
            },
        );
    }
    Ok(json)
}

/// How many finished tasks `/api/state` sends, newest first. The frame goes to
/// every open tab on every change, so it can't grow with the archive. `counts`
/// still covers all of them.
const ARCHIVE_ROWS: usize = 500;

fn build_state_json(home: &Home, cwd_repo: Option<&str>) -> Result<String> {
    #[cfg(test)]
    BUILDS.with(|b| b.set(b.get() + 1));
    let mut invalid = Vec::new();
    let config = Config::load(&home.config_path()).unwrap_or_else(|e| {
        invalid.push(InvalidRow {
            file: contract_tilde(&home.config_path()),
            error: format!("{e:#} (showing built-in defaults)"),
        });
        Config::default()
    });
    let mut counts = Counts::default();

    let (mut running_tasks, queue_tasks): (Vec<_>, Vec<_>) =
        load_all(md_files(&home.tasks())?, Task::load, &mut invalid)
            .into_iter()
            .partition(|t| t.status == Status::Running);
    // Drafts wait for a person, not for the runner: a list of their own.
    let (mut draft_tasks, mut queue_tasks): (Vec<_>, Vec<_>) = queue_tasks
        .into_iter()
        .partition(|t| t.status == Status::Draft);
    queue_tasks.sort_by_key(|t| (t.scheduled_at.or(t.created_at), t.id.clone()));
    draft_tasks.sort_by_key(|t| (Reverse(t.created_at), t.id.clone()));
    running_tasks.sort_by_key(|t| (t.started_at, t.id.clone()));
    counts.drafts = draft_tasks.len();
    counts.pending = queue_tasks.len();
    counts.running = running_tasks.len();

    let mut archive_tasks = load_all(md_files(&home.archive())?, Task::load, &mut invalid);
    for t in &archive_tasks {
        match t.status {
            Status::Done => counts.done += 1,
            Status::Failed => counts.failed += 1,
            Status::Cancelled => counts.cancelled += 1,
            Status::NeedsReview => counts.needs_review += 1,
            Status::Pending | Status::Running | Status::Draft => {}
        }
    }
    archive_tasks.sort_by_key(|t| Reverse(t.finished_at));
    let form = form_info(
        home,
        &config,
        cwd_repo,
        &[&running_tasks, &queue_tasks, &draft_tasks, &archive_tasks],
    );

    let mut projects = Projects::default();
    let schedules: Vec<ScheduleRow> =
        load_all(md_files(&home.schedules())?, Schedule::load, &mut invalid)
            .into_iter()
            .map(|s| {
                let repo = s.spec.resolve(&config.defaults).repo;
                let next = match s.next_after(chrono::Local::now()) {
                    Ok(t) if s.enabled => fmt_time(t.fixed_offset()),
                    Ok(_) => "-".into(),
                    Err(_) => "invalid".into(),
                };
                ScheduleRow {
                    id: s.id.clone(),
                    summary: summary_of(s.spec.display_title(), s.spec.ask(&s.prompt)),
                    enabled: s.enabled,
                    cron: s.cron.clone(),
                    next,
                    project: projects.of(&repo).0,
                    repo: contract_tilde(&repo),
                    last_run: {
                        let by = format!("schedule:{}", s.id);
                        running_tasks
                            .iter()
                            .chain(&queue_tasks)
                            .chain(&archive_tasks)
                            .filter(|t| t.created_by.as_deref() == Some(by.as_str()))
                            .max_by_key(|t| t.created_at)
                            .map(|t| LastRun {
                                id: t.id.clone(),
                                status: t.status.as_str(),
                                at: t
                                    .finished_at
                                    .or(t.started_at)
                                    .or(t.created_at)
                                    .map(|at| at.to_rfc3339()),
                            })
                    },
                    failing: crate::run::failure_streak_in(&archive_tasks, &s.id),
                }
            })
            .collect();
    counts.schedules = schedules.len();

    let (found, unreadable) = crate::template::list(home);
    invalid.extend(unreadable.into_iter().map(|(file, error)| InvalidRow {
        file: contract_tilde(std::path::Path::new(&file)),
        error,
    }));
    let templates: Vec<TemplateRow> = found
        .iter()
        .map(|t| TemplateRow {
            id: t.id.clone(),
            description: t.description.clone().unwrap_or_default(),
            summary: summary_of(t.spec.display_title(), t.spec.ask(&t.prompt)),
            repo: t.repo().map(contract_tilde).unwrap_or_default(),
            agent: t.spec.resolve(&config.defaults).runner().to_string(),
            command: t.spec.run.is_some(),
        })
        .collect();
    counts.templates = templates.len();
    counts.invalid = invalid.len();

    let state = State {
        version: crate::version::CURRENT,
        home: contract_tilde(home.root()),
        generated_at: fmt_time(now()),
        counts,
        queue: queue_tasks
            .iter()
            .map(|t| Row {
                waits: crate::run::blocked_by(home, t),
                ..to_row(t, &config, &mut projects)
            })
            .collect(),
        drafts: draft_tasks
            .iter()
            .map(|t| to_row(t, &config, &mut projects))
            .collect(),
        running: running_tasks
            .iter()
            .map(|t| to_row(t, &config, &mut projects))
            .collect(),
        archive: archive_tasks
            .iter()
            .enumerate()
            // One that needs review waits for a person, however old it is.
            .filter(|(i, t)| *i < ARCHIVE_ROWS || t.status == Status::NeedsReview)
            .map(|(_, t)| t)
            .map(|t| to_row(t, &config, &mut projects))
            .collect(),
        schedules,
        templates,
        invalid,
        runner: RunnerRow {
            alive: home.runner_alive(),
            paused: home.is_paused(),
            last_tick: RunnerState::load(home)
                .and_then(|s| s.last_tick_at)
                .map(fmt_time),
        },
        form,
        health: crate::run::load_health(home),
        budget: crate::run::budget(home, &config, now()),
    };
    Ok(serde_json::to_string(&state)?)
}

/// What this node can host, for a hub placing a task: the repos it has a clone
/// of, keyed by the remote identity (`github.com/me/app`) rather than the
/// local path, and the agents that can run here. Repos without an `origin`
/// have no identity another machine could ask for, so they're left out.
pub(super) fn repos_json(home: &Home, cwd_repo: Option<&str>) -> Result<String> {
    let hosts = hostable(home, cwd_repo)?;
    let repos: Vec<_> = hosts
        .repos
        .iter()
        .map(|(remote, path)| serde_json::json!({ "remote": remote, "path": path }))
        .collect();
    Ok(serde_json::json!({
        "repos": repos,
        "agents": hosts.agents,
        "agent": hosts.agent,
        "running": hosts.running,
        "max_parallel": hosts.max_parallel,
    })
    .to_string())
}

/// What a node can run: its repos by remote identity, and its usable agents.
pub(super) struct Hostable {
    /// `(remote, path)`, one per remote.
    pub repos: Vec<(String, String)>,
    pub agents: Vec<String>,
    pub agent: Option<String>,
    /// Tasks running now, and how many may at once: what `auto` placement weighs.
    pub running: usize,
    pub queued: usize,
    /// Running tasks per remote.
    pub running_in: std::collections::BTreeMap<String, usize>,
    pub runner_alive: bool,
    pub max_parallel: usize,
    pub max_parallel_per_repo: usize,
}

pub(super) fn hostable(home: &Home, cwd_repo: Option<&str>) -> Result<Hostable> {
    let config = Config::load(&home.config_path())?;
    let mut ignored = Vec::new();
    let running_and_queue = load_all(md_files(&home.tasks())?, Task::load, &mut ignored);
    let archive = load_all(md_files(&home.archive())?, Task::load, &mut ignored);
    let form = form_info(home, &config, cwd_repo, &[&running_and_queue, &archive]);
    let mut seen = std::collections::BTreeSet::new();
    let repos = form
        .repos
        .iter()
        .filter_map(|path| {
            // The checkout's root, not a subfolder a task happened to name.
            let root = crate::git::repo_key(&crate::home::expand_tilde(path.as_ref()));
            let remote = crate::git::remote_id(&root)?;
            seen.insert(remote.clone())
                .then(|| (remote, contract_tilde(&root)))
        })
        .collect();
    let mut running_in = std::collections::BTreeMap::new();
    for t in running_and_queue
        .iter()
        .filter(|t| t.status == Status::Running)
    {
        // Tasks from before `remote` was recorded are known by their repo.
        let remote = t.remote.clone().or_else(|| {
            if t.spec
                .resolve(&config.defaults)
                .repo
                .starts_with(home.scratch())
            {
                return None;
            }
            let path = crate::home::expand_tilde(&t.spec.resolve(&config.defaults).repo);
            crate::git::remote_id(&crate::git::repo_key(&path))
        });
        if let Some(remote) = remote {
            *running_in.entry(remote).or_insert(0) += 1;
        }
    }
    Ok(Hostable {
        repos,
        agents: form.agents,
        agent: form.agent,
        running: running_and_queue
            .iter()
            .filter(|t| t.status == Status::Running)
            .count(),
        queued: running_and_queue
            .iter()
            .filter(|t| t.status == Status::Pending)
            .count(),
        running_in,
        runner_alive: home.runner_alive(),
        max_parallel: config.runner.max_parallel,
        max_parallel_per_repo: config.runner.max_parallel_per_repo,
    })
}

/// This machine's clone of the repo whose remote identity is `remote`.
pub(super) fn path_of_remote(home: &Home, cwd_repo: Option<&str>, remote: &str) -> Result<String> {
    hostable(home, cwd_repo)?
        .repos
        .into_iter()
        .find(|(r, _)| r == remote)
        .map(|(_, path)| path)
        .ok_or_else(|| anyhow::anyhow!("no clone of {remote} on this machine"))
}

/// Repos from the folder `furmi web` started in, then from recent tasks (newest
/// first, each once), plus the configured agents and finish action.
fn form_info(
    home: &Home,
    config: &Config,
    cwd_repo: Option<&str>,
    tasks: &[&Vec<Task>],
) -> FormInfo {
    let mut recent: Vec<&Task> = tasks.iter().flat_map(|t| t.iter()).collect();
    recent.sort_by_key(|t| Reverse(t.created_at));
    let mut repos: Vec<String> = Vec::new();
    for repo in cwd_repo.map(str::to_string).into_iter().chain(
        recent
            .iter()
            .map(|t| t.spec.resolve(&config.defaults).repo)
            // A scratch folder is no project to offer again.
            .filter(|repo| !repo.starts_with(home.scratch()))
            .map(|repo| contract_tilde(&repo)),
    ) {
        if !repos.contains(&repo) {
            repos.push(repo);
        }
    }
    // Only agents that can actually run here (the default always counts), so
    // the form doesn't offer a choice that would just fail.
    let agents = config
        .agents
        .iter()
        .filter(|(name, agent)| {
            config.defaults.agent.as_deref() == Some(name.as_str())
                || agent.headless.first().is_some_and(|p| on_path(p))
        })
        .map(|(name, _)| name.clone())
        .collect();
    FormInfo {
        repos,
        agents,
        agent: config.defaults.agent.clone(),
        on_finish: edit::on_finish_str(config.defaults.on_finish),
    }
}

/// The project of each folder and whether the folder is gone, looked up once
/// per folder: an archive holds thousands of tasks in a handful of them.
#[derive(Default)]
struct Projects(HashMap<PathBuf, (String, bool)>);

impl Projects {
    fn of(&mut self, repo: &Path) -> (String, bool) {
        if let Some(known) = self.0.get(repo) {
            return known.clone();
        }
        let main = crate::git::main_checkout(repo);
        let found = (
            contract_tilde(main.as_deref().unwrap_or(repo)),
            // A folder that can't be looked at isn't known to be gone.
            !repo.try_exists().unwrap_or(true),
        );
        self.0.insert(repo.to_path_buf(), found.clone());
        found
    }
}

fn to_row(t: &Task, config: &Config, projects: &mut Projects) -> Row {
    let eff = t.spec.resolve(&config.defaults);
    let (project, gone) = projects.of(&eff.repo);
    let at = match (t.finished_at, t.started_at, t.scheduled_at) {
        (Some(at), _, _) | (None, Some(at), _) | (None, None, Some(at)) => Some(at),
        (None, None, None) => None,
    };
    let (model, model_source) = t.model_in_use(config);
    Row {
        id: t.id.clone(),
        status: t.status.as_str(),
        when: at.map(fmt_time).unwrap_or_else(|| {
            if t.status == Status::Draft {
                "not queued"
            } else {
                "asap"
            }
            .into()
        }),
        when_at: at.map(|at| at.to_rfc3339()),
        ran_secs: t
            .started_at
            .zip(t.finished_at)
            .map(|(start, end)| (end - start).num_seconds())
            .filter(|secs| *secs >= 0),
        tokens_in: t.tokens_in,
        tokens_out: t.tokens_out,
        repo: contract_tilde(&eff.repo),
        project,
        gone,
        branch: t.effective_branch(config).unwrap_or_else(|| "-".into()),
        agent: eff.runner().to_string(),
        command: eff.run.is_some(),
        summary: summary_of(t.spec.display_title(), t.spec.ask(&t.prompt)),
        model,
        model_source,
        error: t.error.clone().filter(|e| !e.trim().is_empty()),
        waits: None,
        attempts: t.attempts,
        after: t.spec.after.clone(),
        priority: t.spec.priority.unwrap_or(0),
    }
}

/// What a listing shows on one line: the task's own `title` when it has one,
/// else the first non-empty line of what it asks — which for a prompt written
/// like a message is the ask. Cut short: a table cell is not a paragraph.
fn summary_of(title: Option<&str>, ask: &str) -> String {
    if let Some(title) = title {
        return cut(title.trim());
    }
    let line = ask
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    cut(line.trim_start_matches(['#', '-', '*', '>', ' ']))
}

fn cut(line: &str) -> String {
    let mut summary: String = line.chars().take(120).collect();
    if summary.len() < line.len() {
        summary = summary.trim_end().to_string();
        summary.push('…');
    }
    summary
}

pub(super) fn fmt_time(t: chrono::DateTime<chrono::FixedOffset>) -> String {
    t.with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// What `auto` placement weighs for this machine.
pub(super) fn capacity(home: &Home, cwd_repo: Option<&str>) -> Result<crate::nodes::Capacity> {
    let h = hostable(home, cwd_repo)?;
    Ok(crate::nodes::Capacity {
        remotes: h.repos.into_iter().map(|(remote, _)| remote).collect(),
        agents: h.agents,
        running: h.running,
        queued: h.queued,
        running_in: h.running_in.into_iter().collect(),
        runner_alive: h.runner_alive,
        max_parallel: Some(h.max_parallel),
        max_parallel_per_repo: Some(h.max_parallel_per_repo),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::TaskSpec;

    fn to_row(t: &Task, config: &Config) -> Row {
        super::to_row(t, config, &mut Projects::default())
    }

    #[test]
    fn a_row_says_when_its_folder_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mut task = task("t");
        task.spec.repo = dir.path().join("app");
        std::fs::create_dir(&task.spec.repo).unwrap();
        let row = to_row(&task, &Config::default());
        assert!(!row.gone);
        assert_eq!(row.project, row.repo);

        std::fs::remove_dir(&task.spec.repo).unwrap();
        let row = to_row(&task, &Config::default());
        assert!(row.gone);
        assert_eq!(row.project, row.repo);
    }

    /// Pushes every stamped path's mtime into the past, as if the files had
    /// been quiet for a while (a fresh mtime is deliberately not trusted).
    fn age(home: &Home) {
        let old = SystemTime::now() - Duration::from_secs(3600);
        for dir in [home.tasks(), home.archive(), home.schedules()] {
            std::fs::File::open(dir).unwrap().set_modified(old).unwrap();
        }
    }

    fn builds() -> usize {
        BUILDS.with(|b| b.get())
    }

    fn home_in(dir: &tempfile::TempDir) -> Home {
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        for d in home.dirs() {
            std::fs::create_dir_all(d).unwrap();
        }
        home
    }

    fn task(id: &str) -> Task {
        let spec = crate::spec::TaskSpec {
            title: None,
            repo: "/tmp".into(),
            branch: None,
            worktree: None,
            agent: Some("claude".into()),
            model: None,
            mode: None,
            on_finish: None,
            retries: None,
            retry_delay: None,
            timeout: None,
            run: None,
            base: None,
            setup: None,
            after: Vec::new(),
            priority: None,
        };
        Task::new(id.into(), spec, "do it".into())
    }

    #[test]
    fn an_idle_dashboard_reuses_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        age(&home);
        let before = builds();
        let first = state_json(&home, None).unwrap();
        for _ in 0..5 {
            assert_eq!(state_json(&home, None).unwrap(), first);
        }
        assert_eq!(builds() - before, 1, "only the first look scans");
    }

    #[test]
    fn a_change_is_picked_up_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        age(&home);
        let quiet = state_json(&home, None).unwrap();
        assert!(!quiet.contains("\"id\":\"fresh\""));
        let before = builds();

        // A status update is an atomic rewrite of a file in tasks/.
        let t = task("fresh");
        t.save(&home.tasks().join("fresh.md")).unwrap();
        let after = state_json(&home, None).unwrap();
        assert!(after.contains("\"id\":\"fresh\""));
        assert_eq!(builds() - before, 1);

        // Right after a write the directory is too fresh to trust, so the
        // next look rescans rather than risk missing a same-tick change.
        let mut t = t;
        t.status = Status::Failed;
        t.save(&home.tasks().join("fresh.md")).unwrap();
        assert_ne!(state_json(&home, None).unwrap(), after);
    }

    #[test]
    fn the_state_says_which_version_serves_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        for d in home.dirs() {
            std::fs::create_dir_all(d).unwrap();
        }
        let state: serde_json::Value =
            serde_json::from_str(&state_json(&home, None).unwrap()).unwrap();
        assert_eq!(state["version"], crate::version::CURRENT);
    }

    #[test]
    fn a_row_says_how_long_its_task_ran_and_what_it_used() {
        let spec = crate::edit::blank_spec("/tmp".into());
        let config = Config::default();
        let mut task = Task::new("t".into(), spec, "do it".into());
        let row = to_row(&task, &config);
        assert_eq!(
            (row.ran_secs, row.tokens_in, row.tokens_out),
            (None, None, None)
        );

        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap();
        task.started_at = Some(at("2026-11-04T10:00:00+01:00"));
        task.finished_at = Some(at("2026-11-04T10:01:30+01:00"));
        task.tokens_in = Some(1200);
        task.tokens_out = Some(340);
        let row = to_row(&task, &config);
        assert_eq!(row.ran_secs, Some(90));
        assert_eq!((row.tokens_in, row.tokens_out), (Some(1200), Some(340)));

        // A clock that jumped back says nothing about how long it ran.
        task.finished_at = Some(at("2026-11-04T09:59:00+01:00"));
        assert_eq!(to_row(&task, &config).ran_secs, None);
    }

    #[test]
    fn a_failed_tasks_reason_reaches_its_row() {
        let spec = TaskSpec {
            title: None,
            repo: "/tmp".into(),
            branch: None,
            worktree: None,
            agent: Some("claude".into()),
            model: None,
            mode: None,
            on_finish: None,
            retries: None,
            retry_delay: None,
            timeout: None,
            run: None,
            base: None,
            setup: None,
            after: Vec::new(),
            priority: None,
        };
        let mut task = Task::new("t".into(), spec, "do it".into());
        let config = Config::default();
        assert_eq!(to_row(&task, &config).error, None);

        task.status = Status::Failed;
        task.error = Some("exit code 1".into());
        assert_eq!(to_row(&task, &config).error.as_deref(), Some("exit code 1"));

        // A provider/model failure reaches the dashboard with its reason.
        task.error = Some("the agent's provider rejected the run: model is not available".into());
        assert!(
            to_row(&task, &config)
                .error
                .unwrap()
                .contains("provider rejected the run")
        );

        task.error = Some("  ".into());
        assert_eq!(to_row(&task, &config).error, None);
    }

    #[test]
    fn a_title_is_what_the_row_shows_instead_of_the_prompts_first_line() {
        let mut task = task("titled");
        assert_eq!(to_row(&task, &Config::default()).summary, "do it");
        task.spec.title = Some("  A short title  ".into());
        assert_eq!(to_row(&task, &Config::default()).summary, "A short title");
        // And the longest a row shows is still one line, cut at 120 chars.
        task.spec.title = Some("x".repeat(130));
        assert_eq!(
            to_row(&task, &Config::default()).summary.chars().count(),
            121
        );
    }

    #[test]
    fn a_command_task_shows_as_a_command() {
        let spec = TaskSpec {
            title: None,
            run: Some("make backup\nmake clean".into()),
            ..crate::edit::blank_spec("/tmp".into())
        };
        let task = Task::new("t".into(), spec, String::new());
        let mut config = Config::default();
        config.defaults.agent = Some("pi".into());

        let row = to_row(&task, &config);
        assert_eq!(row.agent, "command");
        assert!(row.command);
        assert_eq!(row.model, "-");
        assert_eq!(row.summary, "make backup");
    }

    #[test]
    fn only_the_newest_finished_tasks_are_sent_but_all_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let start = now() - chrono::Duration::days(1);
        for i in 0..ARCHIVE_ROWS + 2 {
            let mut t = task(&format!("t{i}"));
            // The oldest still needs a look.
            t.status = if i == 0 {
                Status::NeedsReview
            } else {
                Status::Done
            };
            t.finished_at = Some(start + chrono::Duration::seconds(i as i64));
            t.save(&home.archive().join(format!("t{i}.md"))).unwrap();
        }

        let state: serde_json::Value =
            serde_json::from_str(&build_state_json(&home, None).unwrap()).unwrap();
        let rows = state["archive"].as_array().unwrap();
        assert_eq!(rows.len(), ARCHIVE_ROWS + 1);
        assert_eq!(rows[0]["id"], format!("t{}", ARCHIVE_ROWS + 1));
        assert!(rows.iter().any(|r| r["id"] == "t0"));
        assert!(!rows.iter().any(|r| r["id"] == "t1"));
        assert_eq!(state["counts"]["done"], ARCHIVE_ROWS + 1);
        assert_eq!(state["counts"]["needs_review"], 1);
    }

    #[test]
    fn drafts_and_templates_have_lists_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        std::fs::create_dir_all(home.templates()).unwrap();
        let mut draft = task("later");
        draft.status = Status::Draft;
        draft.save(&home.tasks().join("later.md")).unwrap();
        task("now").save(&home.tasks().join("now.md")).unwrap();
        std::fs::write(
            home.templates().join("tpl.md"),
            "---\nid: tpl\ndescription: A template\n---\n\nDo the thing.\n",
        )
        .unwrap();
        std::fs::write(home.templates().join("broken.md"), "no frontmatter").unwrap();

        let state: serde_json::Value =
            serde_json::from_str(&build_state_json(&home, None).unwrap()).unwrap();
        let ids = |list: &str| -> Vec<String> {
            state[list]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids("drafts"), ["later"]);
        assert_eq!(ids("queue"), ["now"]);
        assert_eq!(state["drafts"][0]["status"], "draft");
        assert_eq!(state["drafts"][0]["when"], "not queued");
        assert_eq!(state["counts"]["drafts"], 1);
        assert_eq!(state["counts"]["pending"], 1);
        assert_eq!(ids("templates"), ["tpl"]);
        assert_eq!(state["templates"][0]["description"], "A template");
        assert_eq!(state["templates"][0]["repo"], "");
        // A template that can't be read is reported, not hidden.
        assert_eq!(state["counts"]["invalid"], 1);
    }

    #[test]
    fn a_row_carries_the_time_the_page_sorts_on() {
        let spec = TaskSpec {
            title: None,
            repo: "/tmp".into(),
            branch: None,
            worktree: None,
            agent: None,
            model: None,
            mode: None,
            on_finish: None,
            retries: None,
            retry_delay: None,
            timeout: None,
            run: None,
            base: None,
            setup: None,
            after: Vec::new(),
            priority: None,
        };
        let mut task = Task::new("t".into(), spec, "do it".into());
        let config = Config::default();

        // Waiting with no start time: nothing to sort on or count down from.
        let row = to_row(&task, &config);
        assert_eq!(row.when, "asap");
        assert_eq!(row.when_at, None);
        assert_eq!(row.agent, "-");
        assert_eq!(row.model, "-");

        // Running: a real timestamp, in a form the page can parse, and the
        // agent and model each on their own (the page shows them side by side).
        task.status = Status::Running;
        task.started_at = Some(now());
        task.spec.agent = Some("pi".into());
        task.spec.model = Some("hf.co/unsloth/Qwen3.6-35B-A3B-GGUF:UD-Q4_K_XL".into());
        let row = to_row(&task, &config);
        assert_eq!(row.agent, "pi");
        assert_eq!(row.model, "hf.co/unsloth/Qwen3.6-35B-A3B-GGUF:UD-Q4_K_XL");
        let at = row.when_at.expect("a running task knows when it started");
        assert!(chrono::DateTime::parse_from_rfc3339(&at).is_ok(), "{at}");
    }

    #[test]
    fn the_model_column_names_what_ran_and_says_where_it_got_the_name() {
        let spec = TaskSpec {
            title: None,
            repo: "/tmp".into(),
            branch: None,
            worktree: None,
            agent: None,
            model: None,
            mode: None,
            on_finish: None,
            retries: None,
            retry_delay: None,
            timeout: None,
            run: None,
            base: None,
            setup: None,
            after: Vec::new(),
            priority: None,
        };
        let mut task = Task::new("t".into(), spec, "do it".into());
        let mut config = Config::default();

        // Nothing anywhere: nothing to name.
        assert_eq!(to_row(&task, &config).model, "-");
        assert_eq!(to_row(&task, &config).model_source, "none");

        // The agent's configured model is the answer when the task pins none.
        config.agents.insert(
            "pi".into(),
            crate::config::Agent {
                headless: Vec::new(),
                interactive: Vec::new(),
                model_args: Vec::new(),
                model: Some("agent/default".into()),
                models_cmd: Vec::new(),
            },
        );
        config.defaults.agent = Some("pi".into());
        let row = to_row(&task, &config);
        assert_eq!(row.model, "agent/default");
        assert_eq!(row.model_source, "agent");

        // A task that pins one says so, overriding the agent's.
        task.spec.model = Some("pinned/model".into());
        let row = to_row(&task, &config);
        assert_eq!(row.model, "pinned/model");
        assert_eq!(row.model_source, "task");

        // Still waiting: what it *will* run with is the pinned model, even if
        // an earlier attempt reported its own.
        task.model_used = Some("reported/model".into());
        assert_eq!(to_row(&task, &config).model, "pinned/model");

        // Finished: the agent's own answer is the truth, model_used wins.
        task.status = Status::Done;
        task.finished_at = Some(now());
        let row = to_row(&task, &config);
        assert_eq!(row.model, "reported/model");
        assert_eq!(row.model_source, "used");

        // A finished task with no report of its own falls back to the pin.
        task.model_used = None;
        assert_eq!(to_row(&task, &config).model, "pinned/model");
    }
}
