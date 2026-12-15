use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::spec::{Mode, OnFinish};

/// Written by `furmi init`, with `{agent}` replaced by [`default_config_toml`].
/// Must stay in sync with `Config::default()` (enforced by a test).
const CONFIG_TEMPLATE: &str = r#"# furmiculi configuration.
# Every value below is the built-in default; delete what you don't change.

[runner]
max_parallel = 3            # agent tasks running at once, overall
max_parallel_per_repo = 1   # agent tasks running at once in the same repo
max_parallel_commands = 3           # command tasks (`run:`) at once, overall:
max_parallel_commands_per_repo = 3  # their own slots, so a script never waits for an agent
tmux_session = "furmi"      # one session, one window per task
poll_interval = "30s"       # how often `furmi run` rescans the folders
# strip_env = ["GITHUB_TOKEN"]   # variables tasks don't inherit (furmi's own
#                                # notification tokens never reach them)
# daily_token_budget = 5000000   # hold the queue once today's tasks used this
#                                # many tokens; running ones still finish

# Fallbacks for any field a task or schedule doesn't set.
[defaults]
{agent}
mode = "headless"           # headless | interactive
worktree = true             # run each task in its own git worktree
on_finish = "none"          # none | commit | push | pr
retries = 1                 # extra attempts after a failure
retry_delay = "5m"
timeout = "2h"
commit_guard = true         # on_finish won't commit a `.env`, a private key or a 10 MB file
# base = "origin/main"      # what a task's new branch starts from (fetched
#                           # first); unset: whatever the repo has checked out
# setup = "npm ci"          # run in each task's workspace before its first
#                           # attempt; $FURMI_REPO is the repo it came from

# How to launch each agent, as argv lists (no shell involved).
# Placeholders: {prompt} {id}. `model_args` is appended only when a task (or
# the agent's `model = "..."`) sets a model, filling in {model}; without one
# the agent uses its own default. Add [agents.<name>] tables for any other
# CLI agent; these presets stay available unless you redefine them.
#
# `models_cmd` is how the dashboard asks the agent which models it can run,
# for the form's suggestions: one provider and a model per line, or a
# `provider  model` table. Only where the CLI can answer; leave it out and the
# form still takes any model you type. Answers are kept an hour.
#
# Headless runs can't answer permission prompts, so an agent that asks stops
# there. `[unattended]` below says how far each may go; flags you put on a
# `headless` line yourself take its place. hermes' one-shot `-z` and pi don't
# ask, and opencode reads its permissions from its own config.
#
# {prompt} is one argument. For a prompt too big or too private for a command
# line (`ps` shows it), {prompt_file} is the path of a file holding it, e.g.
#   headless = ["sh", "-c", "claude -p < {prompt_file}"]
#
# claude's headless preset asks for `--output-format json`, and pi's for
# `--mode json`: furmi parses those for token usage (see
# `tokens_in`/`tokens_out` in FORMAT.md), and pi's event stream is
# the only place it says a run failed. Drop the flag and furmi just won't record
# usage for that agent (pi's log also goes back to plain text).
[agents.claude]
headless = ["claude", "-p", "{prompt}", "--output-format", "json"]
interactive = ["claude", "{prompt}"]
model_args = ["--model", "{model}"]

[agents.codex]
headless = ["codex", "exec", "{prompt}"]
interactive = ["codex", "{prompt}"]
model_args = ["--model", "{model}"]

[agents.gemini]
headless = ["gemini", "--prompt", "{prompt}"]
interactive = ["gemini", "--prompt-interactive", "{prompt}"]
model_args = ["--model", "{model}"]

[agents.hermes]
headless = ["hermes", "-z", "{prompt}"]
interactive = ["hermes", "chat", "-q", "{prompt}"]
model_args = ["--model", "{model}"]

[agents.opencode]
headless = ["opencode", "run", "{prompt}"]
interactive = ["opencode", "--prompt", "{prompt}"]
model_args = ["--model", "{model}"]
models_cmd = ["opencode", "models"]

[agents.pi]
headless = ["pi", "--mode", "json", "{prompt}"]
interactive = ["pi", "{prompt}"]
model_args = ["--model", "{model}"]
models_cmd = ["pi", "--list-models"]

# How far each agent may go when nobody is there to answer its prompts:
#   "edits"  edit files in the task's workspace; commands still need approval
#   "all"    edit and run anything, with no approval and no sandbox
#   "ask"    add nothing (the agent stops at its first prompt)
# `furmi agents allow <agent> <level>` and the dashboard's Setup write this.
# [unattended]
# claude = "edits"   # --permission-mode acceptEdits   | all: --dangerously-skip-permissions
# codex = "edits"    # --full-auto                     | all: --dangerously-bypass-approvals-and-sandbox
# gemini = "edits"   # --approval-mode auto_edit       | all: --yolo

# The runner tidies up after itself, at start and then every `interval`: it
# removes the clean worktrees of done tasks, trims old attempt logs, requeues
# tasks that failed because of the machine (tmux gone, agent not installed),
# and reports problems in the dashboard. It only ever *suggests* destructive
# steps (deleting merged branches); see the README.
# [housekeeping]
# enabled = true
# interval = "1h"
# keep_attempts = 5      # log files kept per task
# max_requeues = 2       # automatic requeues per task

# The dashboard (`furmi web`, `furmi start`). The first `furmi web` asks once
# whether to serve this machine only or your other machines too (a tailnet),
# and writes this table, so it asks only that once. Flags beat it.
# [web]
# configured = true                       # the questions have been answered
# listen = "0.0.0.0:7433"               # ...to serve other machines
# allowed_hosts = ["this-box.ts.net"]   # the Host header those browsers send
# token_file = "~/.furmiculi/web-token" # shared secret every request carries

# Notifications when a task ends for good. Nothing is sent unless `on` is set.
# Secrets live in files (or the FURMI_NTFY_TOKEN / FURMI_TELEGRAM_BOT_TOKEN
# environment variables), never in this file. With [web] serving other
# machines under an allowed host, messages link to the task's dashboard page.
# [notify]
# on = ["failed", "finished"]    # finished | failed | needs_review
#
# [notify.ntfy]
# url = "https://ntfy.sh"        # or the full topic URL
# topic = "my-furmi"
# token_file = "~/.furmiculi/ntfy-token"   # only for a protected topic
#
# [notify.telegram]
# bot_token_file = "~/.furmiculi/telegram-token"
# chat_id = "123456789"
"#;

/// The config `furmi init` writes, with `agent` as the default agent (left
/// commented out if none was chosen).
pub fn default_config_toml(agent: Option<&str>) -> String {
    let line = match agent {
        Some(a) => format!("{:<28}# any [agents.*] below", format!("agent = \"{a}\"")),
        None => format!(
            "{:<28}# any [agents.*] below; tasks without one fail",
            "# agent = \"<name>\""
        ),
    };
    CONFIG_TEMPLATE.replace("{agent}", &line)
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub runner: Runner,
    pub defaults: Defaults,
    pub agents: BTreeMap<String, Agent>,
    pub web: Web,
    pub notify: crate::notify::Notify,
    pub housekeeping: Housekeeping,
    /// `[unattended]`: how far each agent may go without asking when nobody
    /// is there to answer, by agent name (see [`Leash`]).
    pub unattended: BTreeMap<String, Leash>,
}

/// How far an agent may go without asking, in a headless run. An agent's own
/// permission prompt can't be answered there, so one that would ask simply
/// stops: the task ends having changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Leash {
    /// Nothing is added: the agent asks, and so does nothing unattended.
    Ask,
    /// It may edit files in its workspace; commands still need approval.
    Edits,
    /// It may edit and run anything, with no approval and no sandbox.
    All,
}

impl Leash {
    pub fn as_str(self) -> &'static str {
        match self {
            Leash::Ask => "ask",
            Leash::Edits => "edits",
            Leash::All => "all",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "ask" => Ok(Leash::Ask),
            "edits" => Ok(Leash::Edits),
            "all" => Ok(Leash::All),
            other => bail!("`{other}` isn't one of ask, edits, all"),
        }
    }
}

/// The flags that let each preset act unattended: `(agent, edits, all)`.
/// Agents not listed need none: hermes' one-shot `-z` and pi don't ask, and
/// opencode takes its permissions from its own config file.
const UNATTENDED_FLAGS: &[(&str, &[&str], &[&str])] = &[
    (
        "claude",
        &["--permission-mode", "acceptEdits"],
        &["--dangerously-skip-permissions"],
    ),
    (
        "codex",
        &["--full-auto"],
        &["--dangerously-bypass-approvals-and-sandbox"],
    ),
    ("gemini", &["--approval-mode", "auto_edit"], &["--yolo"]),
];

/// Flags that mean the agent's own argv already says how far it may go, so
/// furmi adds nothing and warns about nothing.
const APPROVAL_FLAGS: &[&str] = &[
    "--permission-mode",
    "--dangerously-skip-permissions",
    "--allowedTools",
    "--allowed-tools",
    "--full-auto",
    "--dangerously-bypass-approvals-and-sandbox",
    "--sandbox",
    "--ask-for-approval",
    "--approval-mode",
    "--yolo",
];

/// Where an agent stands on acting unattended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unattended {
    /// This agent doesn't ask (or furmi doesn't know its flags).
    NotNeeded,
    /// Its `headless` argv carries approval flags of its own.
    Custom,
    /// `[unattended]` says how far it may go.
    Set(Leash),
    /// It would ask, and nothing says what to answer: it will stop there.
    Unset,
}

impl Unattended {
    pub fn as_str(self) -> &'static str {
        match self {
            Unattended::NotNeeded => "not_needed",
            Unattended::Custom => "custom",
            Unattended::Set(leash) => leash.as_str(),
            Unattended::Unset => "unset",
        }
    }
}

/// The flags furmi knows for `name`, as `(edits, all)`.
pub fn unattended_flags(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    UNATTENDED_FLAGS
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(_, edits, all)| (*edits, *all))
}

impl Config {
    pub fn unattended(&self, name: &str) -> Unattended {
        let Some(agent) = self.agents.get(name) else {
            return Unattended::NotNeeded;
        };
        if agent
            .headless
            .iter()
            .any(|a| APPROVAL_FLAGS.contains(&a.as_str()))
        {
            return Unattended::Custom;
        }
        // The flags are the preset program's: an agent called `claude` that
        // runs something else is none of furmi's business.
        let is_preset = agent
            .headless
            .first()
            .is_some_and(|p| Path::new(p).file_name().and_then(|f| f.to_str()) == Some(name));
        if unattended_flags(name).is_none() || !is_preset {
            return Unattended::NotNeeded;
        }
        match self.unattended.get(name) {
            Some(leash) => Unattended::Set(*leash),
            None => Unattended::Unset,
        }
    }

    /// What to add to `name`'s headless argv so it can act unattended.
    pub fn unattended_args(&self, name: &str) -> Vec<String> {
        let flags = match (self.unattended(name), unattended_flags(name)) {
            (Unattended::Set(Leash::Edits), Some((edits, _))) => edits,
            (Unattended::Set(Leash::All), Some((_, all))) => all,
            _ => return Vec::new(),
        };
        flags.iter().map(|f| f.to_string()).collect()
    }
}

/// Sets how far `name` may go unattended, in `[unattended]` of the config
/// file, leaving the rest of the file as it was.
pub fn set_unattended(path: &Path, name: &str, leash: Leash) -> Result<()> {
    let config = Config::load(path)?;
    match config.unattended(name) {
        Unattended::NotNeeded if !config.agents.contains_key(name) => {
            let known: Vec<_> = config.agents.keys().map(String::as_str).collect();
            bail!("unknown agent `{name}` (configured: {})", known.join(", "));
        }
        Unattended::NotNeeded => bail!(
            "`{name}` needs nothing here: it doesn't ask before acting, or furmi doesn't know \
             its flags (add them to its `headless` line in config.toml)"
        ),
        Unattended::Custom => bail!(
            "`{name}`'s `headless` line in config.toml already carries its own approval \
             flags; change them there"
        ),
        _ => {}
    }
    set_keys(
        path,
        "unattended",
        &[(name, toml_str(leash.as_str()))],
        |c| c.unattended.get(name) == Some(&leash),
    )
}

/// `[housekeeping]`: the runner's low-frequency tidy-up pass (see
/// `run::housekeeping`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Housekeeping {
    /// The off switch. Off, the runner never tidies and reports no health.
    pub enabled: bool,
    /// How often the pass runs (it also runs when the runner starts).
    #[serde(with = "crate::duration::serde_duration")]
    pub interval: Duration,
    /// Log attempts kept per task; older attempts' `.log`/`.exit`/`.usage`
    /// files, and their base-checkout snapshot, are deleted.
    pub keep_attempts: u32,
    /// How many times a task that failed for an environmental reason (tmux
    /// gone, agent not installed) is requeued automatically.
    pub max_requeues: u32,
}

impl Default for Housekeeping {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_secs(60 * 60),
            keep_attempts: 5,
            max_requeues: 2,
        }
    }
}

/// The dashboard, as `furmi web` / `furmi start` serve it. All optional: with
/// nothing set the dashboard listens on loopback, where the per-run token and
/// loopback checks are enough. A wide `listen` additionally needs
/// `allowed_hosts` and a `token_file` (or the same as flags) — `furmi web
/// --setup` fills all three in once.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    /// Whether the questions `furmi web --setup` asks have been answered —
    /// "this machine only" included. While this is false (and nothing else
    /// here is set), the first interactive `furmi web` asks, then saves it.
    pub configured: bool,
    /// Address to bind, e.g. `0.0.0.0:7433`. Unset: `127.0.0.1:<--port>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// Exact `Host` headers a non-loopback bind accepts. `host` or `host:port`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    /// File holding the shared bearer token for a non-loopback bind. `~` is
    /// expanded; the file must be 0600.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
    /// Serve a loopback dashboard to anything on this machine without asking
    /// it to sign in, as furmi did before 0.9. Off by default: any process,
    /// of any user here, could otherwise queue a task that runs as you.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub trust_local: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Runner {
    /// Agent tasks running at once, overall.
    pub max_parallel: usize,
    /// Agent tasks running at once in the same repo.
    pub max_parallel_per_repo: usize,
    /// Command tasks (`run:`) running at once, overall. They have slots of
    /// their own: a command is a script, not an agent, and should not wait
    /// for an hour-long agent run to finish first.
    pub max_parallel_commands: usize,
    /// Command tasks running at once in the same repo.
    pub max_parallel_commands_per_repo: usize,
    pub tmux_session: String,
    #[serde(with = "crate::duration::serde_duration")]
    pub poll_interval: Duration,
    /// Environment variables kept from the agents and commands tasks run, on
    /// top of furmi's own secrets (its notification tokens), which never
    /// reach them. For a token the runner's shell has and a task shouldn't.
    pub strip_env: Vec<String>,
    /// Stop starting tasks once today's finished tasks have used this many
    /// tokens (in and out together). Unset: no limit. Running tasks finish.
    pub daily_token_budget: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Defaults {
    pub agent: Option<String>,
    pub mode: Mode,
    pub worktree: bool,
    pub on_finish: OnFinish,
    pub retries: u32,
    #[serde(with = "crate::duration::serde_duration")]
    pub retry_delay: Duration,
    #[serde(with = "crate::duration::serde_duration")]
    pub timeout: Duration,
    /// What a task's new branch starts from when it doesn't say (`origin/main`).
    pub base: Option<String>,
    /// A shell command run in each task's workspace before its first attempt.
    pub setup: Option<String>,
    /// Refuse `on_finish` when the commit would take a file that looks like a
    /// secret (`.env`, a private key) or a very large one.
    pub commit_guard: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub headless: Vec<String>,
    pub interactive: Vec<String>,
    /// Appended when a model is set, with `{model}` filled in.
    #[serde(default)]
    pub model_args: Vec<String>,
    /// Model used when the task doesn't name one.
    #[serde(default)]
    pub model: Option<String>,
    /// Asks this CLI which models it can run (`pi --list-models`), for the
    /// dashboard form's suggestions. Empty when the CLI has no answer: the
    /// form then takes any name typed into it, and offers none.
    #[serde(default)]
    pub models_cmd: Vec<String>,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            max_parallel: 3,
            max_parallel_per_repo: 1,
            max_parallel_commands: 3,
            max_parallel_commands_per_repo: 3,
            tmux_session: "furmi".into(),
            poll_interval: Duration::from_secs(30),
            strip_env: Vec::new(),
            daily_token_budget: None,
        }
    }
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            agent: None,
            mode: Mode::Headless,
            worktree: true,
            on_finish: OnFinish::None,
            retries: 1,
            retry_delay: Duration::from_secs(5 * 60),
            timeout: Duration::from_secs(2 * 60 * 60),
            base: None,
            setup: None,
            commit_guard: true,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            runner: Runner::default(),
            defaults: Defaults::default(),
            agents: builtin_agents(),
            web: Web::default(),
            notify: Default::default(),
            housekeeping: Housekeeping::default(),
            unattended: BTreeMap::new(),
        }
    }
}

/// Presets for common CLI agents: `(name, headless, interactive, models_cmd)`.
/// All take `--model`. The headless ones ask for JSON output where the agent
/// has it (`claude --output-format json`, `pi --mode json`), because that is
/// what carries the token usage furmi records — and, for pi, the only place a
/// failed run is reported (its JSON mode exits 0 either way).
///
/// `models_cmd` is only there where the CLI has such a command: `pi --list-models`
/// and `opencode models`. claude, codex, gemini and hermes take a name (or have
/// an interactive picker) and never say one, so their list stays empty.
type Preset = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
);

const PRESETS: &[Preset] = &[
    (
        "claude",
        &["claude", "-p", "{prompt}", "--output-format", "json"],
        &["claude", "{prompt}"],
        &[],
    ),
    (
        "codex",
        &["codex", "exec", "{prompt}"],
        &["codex", "{prompt}"],
        &[],
    ),
    (
        "gemini",
        &["gemini", "--prompt", "{prompt}"],
        &["gemini", "--prompt-interactive", "{prompt}"],
        &[],
    ),
    (
        "hermes",
        &["hermes", "-z", "{prompt}"],
        &["hermes", "chat", "-q", "{prompt}"],
        &[],
    ),
    (
        "opencode",
        &["opencode", "run", "{prompt}"],
        &["opencode", "--prompt", "{prompt}"],
        &["opencode", "models"],
    ),
    (
        "pi",
        &["pi", "--mode", "json", "{prompt}"],
        &["pi", "{prompt}"],
        &["pi", "--list-models"],
    ),
];

fn builtin_agents() -> BTreeMap<String, Agent> {
    let argv = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect();
    PRESETS
        .iter()
        .map(|(name, headless, interactive, models_cmd)| {
            let agent = Agent {
                headless: argv(headless),
                interactive: argv(interactive),
                model_args: argv(&["--model", "{model}"]),
                model: None,
                models_cmd: argv(models_cmd),
            };
            (name.to_string(), agent)
        })
        .collect()
}

/// How to install each preset's CLI, checked to exist and to provide the
/// program the preset runs. Most are npm packages; hermes has its own
/// installer.
const INSTALL_HINTS: &[(&str, &str)] = &[
    ("claude", "npm install -g @anthropic-ai/claude-code"),
    ("codex", "npm install -g @openai/codex"),
    ("gemini", "npm install -g @google/gemini-cli"),
    (
        "hermes",
        "curl -fsSL https://hermes-agent.nousresearch.com/install.sh | bash",
    ),
    ("opencode", "npm install -g opencode-ai"),
    ("pi", "npm install -g @mariozechner/pi-coding-agent"),
];

/// One agent as the setup views show it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AgentStatus {
    pub name: String,
    /// The program that runs it, e.g. `claude`.
    pub program: String,
    pub installed: bool,
    pub is_default: bool,
    /// A command that installs it, for the built-in presets.
    pub install: Option<&'static str>,
    /// Where it stands on acting unattended: `not_needed`, `custom`, `unset`,
    /// or the level set (`ask`, `edits`, `all`).
    pub unattended: &'static str,
    /// The flags each level adds, for the setup views to show.
    pub edits_flags: Option<String>,
    pub all_flags: Option<String>,
}

/// Every configured agent, built-in presets first in their usual order.
pub fn agent_statuses(config: &Config) -> Vec<AgentStatus> {
    let order = |name: &str| {
        PRESETS
            .iter()
            .position(|(p, ..)| *p == name)
            .unwrap_or(usize::MAX)
    };
    let mut agents: Vec<AgentStatus> = config
        .agents
        .iter()
        .map(|(name, agent)| {
            let program = agent.headless.first().cloned().unwrap_or_default();
            AgentStatus {
                installed: on_path(&program) || Path::new(&program).is_file(),
                is_default: config.defaults.agent.as_deref() == Some(name.as_str()),
                install: INSTALL_HINTS
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, cmd)| *cmd),
                unattended: config.unattended(name).as_str(),
                edits_flags: unattended_flags(name).map(|(edits, _)| edits.join(" ")),
                all_flags: unattended_flags(name).map(|(_, all)| all.join(" ")),
                name: name.clone(),
                program,
            }
        })
        .collect();
    agents.sort_by_key(|a| (order(&a.name), a.name.clone()));
    agents
}

/// Makes `name` the default agent in the config file, leaving the rest of it
/// (comments, ordering, the user's own edits) as it was. Refuses names the
/// config doesn't define, and never writes a file that wouldn't parse.
pub fn set_default_agent(path: &Path, name: &str) -> Result<()> {
    let text = if path.exists() {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
    } else {
        default_config_toml(None)
    };
    let config = Config::parse(&text)?;
    if !config.agents.contains_key(name) {
        let known: Vec<_> = config.agents.keys().map(String::as_str).collect();
        bail!("unknown agent `{name}` (configured: {})", known.join(", "));
    }
    let updated = with_default_agent(&text, name);
    let check = Config::parse(&updated)?;
    if check.defaults.agent.as_deref() != Some(name) {
        bail!("couldn't set the default agent in {}", path.display());
    }
    crate::fsutil::write_atomic(path, updated)
}

/// Sets `runner.max_parallel`, `runner.max_parallel_per_repo` and
/// `runner.poll_interval` in the config file, leaving the rest of it as it
/// was. The runner re-reads the config every poll, so a running `furmi run`
/// picks the new values up on its own.
pub fn set_runner_limits(
    path: &Path,
    max_parallel: usize,
    per_repo: usize,
    poll_interval: &str,
) -> Result<()> {
    let keys = [
        ("max_parallel", max_parallel.to_string()),
        ("max_parallel_per_repo", per_repo.to_string()),
        ("poll_interval", toml_str(poll_interval)),
    ];
    set_keys(path, "runner", &keys, |c| {
        c.runner.max_parallel == max_parallel && c.runner.max_parallel_per_repo == per_repo
    })
}

/// Sets (or, with 0, lifts) `runner.daily_token_budget`.
pub fn set_daily_budget(path: &Path, tokens: u64) -> Result<()> {
    set_keys(
        path,
        "runner",
        &[("daily_token_budget", tokens.to_string())],
        |c| c.runner.daily_token_budget == Some(tokens),
    )
}

/// What the dashboard's notification form holds. Secrets aren't part of it:
/// they stay in files, or in the environment.
pub struct NotifyForm<'a> {
    /// `finished`, `failed`, `needs_review`.
    pub on: &'a [String],
    pub ntfy_url: &'a str,
    pub ntfy_topic: &'a str,
    pub telegram_chat_id: &'a str,
}

/// Writes the notification settings: which endings to send, and where. A
/// service whose fields are left empty is not touched.
pub fn set_notify(path: &Path, form: &NotifyForm) -> Result<()> {
    for event in form.on {
        if !["finished", "failed", "needs_review"].contains(&event.as_str()) {
            bail!("`{event}` isn't one of finished, failed, needs_review");
        }
    }
    let on = format!(
        "[{}]",
        form.on
            .iter()
            .map(|e| toml_str(e))
            .collect::<Vec<_>>()
            .join(", ")
    );
    set_keys(path, "notify", &[("on", on)], |c| {
        c.notify.on.len() == form.on.len()
    })?;
    let (url, topic) = (form.ntfy_url.trim(), form.ntfy_topic.trim());
    if !url.is_empty() || !topic.is_empty() {
        let mut keys = Vec::new();
        if !url.is_empty() {
            if !url.starts_with("https://") && !url.starts_with("http://") {
                bail!("the ntfy address must start with https:// (or http://)");
            }
            keys.push(("url", toml_str(url)));
        }
        if !topic.is_empty() {
            keys.push(("topic", toml_str(topic)));
        }
        set_keys(path, "notify.ntfy", &keys, |c| c.notify.ntfy.is_some())?;
    }
    let chat = form.telegram_chat_id.trim();
    if !chat.is_empty() {
        set_keys(
            path,
            "notify.telegram",
            &[("chat_id", toml_str(chat))],
            |c| c.notify.telegram.is_some(),
        )?;
    }
    Ok(())
}

/// The `[defaults]` a task falls back to (everything but the agent, which has
/// its own setter).
pub struct DefaultsForm<'a> {
    pub mode: &'a str,
    pub worktree: bool,
    pub on_finish: &'a str,
    pub retries: u32,
    pub retry_delay: &'a str,
    pub timeout: &'a str,
}

pub fn set_defaults(path: &Path, form: &DefaultsForm) -> Result<()> {
    let keys = [
        ("mode", toml_str(form.mode)),
        ("worktree", form.worktree.to_string()),
        ("on_finish", toml_str(form.on_finish)),
        ("retries", form.retries.to_string()),
        ("retry_delay", toml_str(form.retry_delay)),
        ("timeout", toml_str(form.timeout)),
    ];
    set_keys(path, "defaults", &keys, |c| {
        c.defaults.worktree == form.worktree && c.defaults.retries == form.retries
    })
}

/// `s` as a quoted TOML string.
fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Writes `keys` (already rendered as TOML values) into `[table]`, never
/// writing a file that wouldn't parse, or whose result `verify` rejects.
fn set_keys(
    path: &Path,
    table: &str,
    keys: &[(&str, String)],
    verify: impl Fn(&Config) -> bool,
) -> Result<()> {
    let text = if path.exists() {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
    } else {
        default_config_toml(None)
    };
    Config::parse(&text)?;
    let updated = with_table_keys(&text, table, keys);
    let check = Config::parse(&updated)?;
    if !verify(&check) {
        bail!("couldn't save the settings in {}", path.display());
    }
    crate::fsutil::write_atomic(path, updated)
}

/// `text` with `keys` set in `[table]`: an existing line is replaced in place
/// (its comment kept), a missing one added at the end of the table, and a
/// missing table appended.
fn with_table_keys(text: &str, table: &str, keys: &[(&str, String)]) -> String {
    let header = format!("[{table}]");
    let key_of = |l: &str| {
        let (key, _) = l.trim_start().split_once('=')?;
        Some(key.trim().to_string())
    };
    let mut out = String::new();
    let mut inside = false;
    let mut seen_table = false;
    let mut done = vec![false; keys.len()];
    let flush_missing = |out: &mut String, done: &mut Vec<bool>| {
        for (i, (key, value)) in keys.iter().enumerate() {
            if !done[i] {
                out.push_str(&format!("{key} = {value}\n"));
                done[i] = true;
            }
        }
    };
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            if inside {
                flush_missing(&mut out, &mut done);
            }
            inside = t.trim_end().starts_with(&header);
            seen_table |= inside;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if inside
            && let Some(key) = key_of(line)
            && let Some(i) = keys.iter().position(|(k, _)| *k == key)
        {
            let set = format!("{key} = {}", keys[i].1);
            match line.find('#') {
                Some(at) => out.push_str(&format!("{set:<28}{}\n", &line[at..])),
                None => out.push_str(&format!("{set}\n")),
            }
            done[i] = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if inside {
        flush_missing(&mut out, &mut done);
    }
    if !seen_table {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&header);
        out.push('\n');
        flush_missing(&mut out, &mut done);
    }
    out
}

/// `text` with `agent = "<name>"` in its `[defaults]` table: replacing the
/// existing line (or, failing that, a commented-out one), else adding one.
fn with_default_agent(text: &str, name: &str) -> String {
    let line = format!(
        "{:<28}# any [agents.*] below\n",
        format!("agent = \"{name}\"")
    );
    let sets_agent =
        |s: &str| s.starts_with("agent") && s["agent".len()..].trim_start().starts_with('=');
    // An `agent` key, or a commented-out one like the template's example.
    let is_active = |l: &str| sets_agent(l.trim_start());
    let is_example = |l: &str| {
        let t = l.trim_start();
        t.starts_with('#')
            && !t.starts_with("##")
            && sets_agent(t.trim_start_matches('#').trim_start())
    };

    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // Which lines are inside [defaults].
    let mut in_defaults = Vec::with_capacity(lines.len());
    let mut inside = false;
    for l in &lines {
        let t = l.trim_start();
        if t.starts_with('[') {
            inside = t.trim_end().starts_with("[defaults]");
        }
        in_defaults.push(inside);
    }
    let has_active = lines
        .iter()
        .zip(&in_defaults)
        .any(|(l, d)| *d && is_active(l));
    let target = lines.iter().zip(&in_defaults).position(|(l, d)| {
        *d && if has_active {
            is_active(l)
        } else {
            is_example(l)
        }
    });

    let mut out = String::new();
    match target {
        Some(at) => {
            for (i, l) in lines.iter().enumerate() {
                out.push_str(if i == at { &line } else { l });
            }
        }
        None => match lines.iter().position(|l| l.trim_end() == "[defaults]") {
            // Right under the header, where the other defaults are.
            Some(header) => {
                for (i, l) in lines.iter().enumerate() {
                    out.push_str(l);
                    if i == header {
                        if !l.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str(&line);
                    }
                }
            }
            None => {
                out.push_str(text);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("\n[defaults]\n");
                out.push_str(&line);
            }
        },
    }
    out
}

/// Saves the dashboard's answers in the config file, leaving the rest of it
/// (comments, ordering, the user's own edits) as it was. What `furmi web
/// --setup` calls once; after that a plain `furmi web` reads this back.
/// Refuses to write a file that wouldn't parse or wouldn't round-trip.
pub fn set_web_config(path: &Path, web: &Web) -> Result<()> {
    let text = if path.exists() {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
    } else {
        default_config_toml(None)
    };
    // Parse first: saving a dashboard setting isn't worth clobbering a config
    // the user is still editing.
    Config::parse(&text)?;
    let updated = with_web(&text, web);
    let check = Config::parse(&updated)?;
    if &check.web != web {
        bail!("couldn't save the [web] settings in {}", path.display());
    }
    crate::fsutil::write_atomic(path, updated)
}

/// `text` with a `[web]` table carrying `web`: an existing table is replaced
/// in place (whatever sits above it kept), else one is appended.
fn with_web(text: &str, web: &Web) -> String {
    let block = web_table(web);
    let mut out = String::with_capacity(text.len() + block.len());
    let mut wrote = false;
    let mut dropping = false;
    for line in text.lines() {
        let t = line.trim();
        if dropping {
            if t.starts_with('[') {
                dropping = false;
            } else {
                continue;
            }
        }
        if !wrote && t == "[web]" {
            out.push_str(&block);
            wrote = true;
            dropping = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !wrote {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str(&block);
    }
    out
}

/// The `[web]` table as TOML text, keys rendered by the serializer so nothing
/// needs quoting by hand. The comment sits inside the table (not above it), so
/// replacing the table on a later `--setup` replaces it too instead of piling
/// up copies.
fn web_table(web: &Web) -> String {
    let body = toml::to_string(web).unwrap_or_default();
    format!("[web]\n# Written by `furmi web --setup`; flags beat these.\n{body}")
}

/// Preset agents whose program is on `$PATH`, in preset order.
pub fn installed_presets() -> Vec<&'static str> {
    PRESETS
        .iter()
        .filter(|(_, headless, ..)| on_path(headless[0]))
        .map(|(name, ..)| *name)
        .collect()
}

pub fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Whether `argv` has somewhere to put the task's prompt: `{prompt}` inline,
/// or `{prompt_file}`, the file it is written to for a launcher that would
/// rather read it.
fn takes_the_prompt(argv: &[String]) -> bool {
    argv.iter()
        .any(|a| a.contains("{prompt}") || a.contains("{prompt_file}"))
}

impl Config {
    /// Loads `path`, or the defaults if it doesn't exist.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut config: Config = toml::from_str(text)?;
        // Built-in agents stay available unless overridden by name.
        for (name, agent) in builtin_agents() {
            config.agents.entry(name).or_insert(agent);
        }
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<()> {
        if self.runner.max_parallel == 0 || self.runner.max_parallel_per_repo == 0 {
            bail!("runner.max_parallel and runner.max_parallel_per_repo must be at least 1");
        }
        if self.runner.max_parallel_commands == 0 || self.runner.max_parallel_commands_per_repo == 0
        {
            bail!(
                "runner.max_parallel_commands and runner.max_parallel_commands_per_repo \
                 must be at least 1"
            );
        }
        if self.housekeeping.keep_attempts == 0 {
            bail!("housekeeping.keep_attempts must be at least 1");
        }
        if self.housekeeping.interval.is_zero() {
            bail!("housekeeping.interval must not be zero");
        }
        for (name, agent) in &self.agents {
            if agent.headless.is_empty() || agent.interactive.is_empty() {
                bail!("agents.{name}: `headless` and `interactive` must not be empty");
            }
            // A headless run has no UI to type into: with no way to receive the
            // prompt it does nothing, and is archived `done`. An interactive
            // session opens its own UI, so it may take none.
            if !takes_the_prompt(&agent.headless) {
                bail!(
                    "agents.{name}.headless: no `{{prompt}}` in the argv (nor `{{prompt_file}}`), \
                     so the task's prompt would never reach the agent"
                );
            }
        }
        if let Some(agent) = &self.defaults.agent
            && !self.agents.contains_key(agent)
        {
            bail!("defaults.agent `{agent}` is not defined under [agents]");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sets_table_keys_in_place_keeping_comments() {
        let keys = [
            ("max_parallel", "5".to_string()),
            ("max_parallel_per_repo", "2".to_string()),
            ("poll_interval", super::toml_str("10s")),
        ];
        let out = super::with_table_keys(&super::default_config_toml(None), "runner", &keys);
        assert!(out.contains("max_parallel = 5   "));
        assert!(out.contains("# agent tasks running at once, overall"));
        let c = super::Config::parse(&out).unwrap();
        assert_eq!(
            (c.runner.max_parallel, c.runner.max_parallel_per_repo),
            (5, 2)
        );
        assert_eq!(c.runner.poll_interval, std::time::Duration::from_secs(10));
        // No table, or a table missing a key.
        for text in [
            "",
            "[runner]\ntmux_session = \"x\"\n\n[defaults]\nmode = \"headless\"\n",
        ] {
            let c = super::Config::parse(&super::with_table_keys(text, "runner", &keys)).unwrap();
            assert_eq!(c.runner.max_parallel, 5);
        }
    }

    #[test]
    fn sets_defaults_and_rejects_bad_values() {
        let dir = std::env::temp_dir().join(format!("furmi-defaults-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let form = super::DefaultsForm {
            mode: "interactive",
            worktree: false,
            on_finish: "pr",
            retries: 0,
            retry_delay: "1m",
            timeout: "30m",
        };
        super::set_defaults(&path, &form).unwrap();
        let c = super::Config::load(&path).unwrap();
        assert!(!c.defaults.worktree);
        assert_eq!(c.defaults.timeout, std::time::Duration::from_secs(1800));
        let bad = super::DefaultsForm {
            timeout: "soon",
            ..form
        };
        assert!(super::set_defaults(&path, &bad).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sets_the_default_agent_in_place() {
        // The template, with and without an agent chosen.
        for original in [
            default_config_toml(None),
            default_config_toml(Some("claude")),
        ] {
            let updated = with_default_agent(&original, "codex");
            assert_eq!(
                updated
                    .lines()
                    .filter(|l| l.starts_with("agent = "))
                    .count(),
                1
            );
            assert!(updated.contains("agent = \"codex\""));
            assert!(!updated.contains("# agent = \"<name>\""));
            // Everything else is as it was.
            let strip = |t: &str| {
                t.lines()
                    .filter(|l| !l.contains("agent = \"") && !l.contains("# agent ="))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            assert_eq!(strip(&original), strip(&updated));
            assert_eq!(
                Config::parse(&updated).unwrap().defaults.agent.as_deref(),
                Some("codex")
            );
        }
    }

    #[test]
    fn command_limits_default_apart_from_the_agent_limits_and_cannot_be_zero() {
        let c = Config::default();
        assert_eq!(c.runner.max_parallel_commands, 3);
        assert_eq!(c.runner.max_parallel_commands_per_repo, 3);
        let err = Config::parse("[runner]\nmax_parallel_commands = 0\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("max_parallel_commands"), "{err}");
        // Raising the agent limit leaves the command limits alone.
        let c = Config::parse("[runner]\nmax_parallel = 8\n").unwrap();
        assert_eq!(c.runner.max_parallel_commands, 3);
    }

    #[test]
    fn prefers_the_active_line_over_a_commented_example() {
        let text =
            "[defaults]\n# agent = \"<name>\"\nagent = \"claude\"  # mine\nmode = \"headless\"\n";
        let updated = with_default_agent(text, "pi");
        assert_eq!(updated.matches("agent = ").count(), 2, "{updated}");
        assert!(updated.contains("# agent = \"<name>\"\n"), "{updated}");
        assert!(Config::parse(&updated).is_ok(), "{updated}");
        assert_eq!(
            Config::parse(&updated).unwrap().defaults.agent.as_deref(),
            Some("pi")
        );
    }

    #[test]
    fn adds_the_agent_when_there_is_no_line_or_no_table() {
        let no_line = "[runner]\nmax_parallel = 2\n\n[defaults]\nmode = \"headless\"\n\n[agents.x]\nheadless = [\"x\", \"{prompt}\"]\ninteractive = [\"x\", \"{prompt}\"]\n";
        let updated = with_default_agent(no_line, "claude");
        let config = Config::parse(&updated).unwrap();
        assert_eq!(config.defaults.agent.as_deref(), Some("claude"));
        assert_eq!(config.runner.max_parallel, 2);

        for text in [
            "",
            "[runner]\nmax_parallel = 2",
            "[runner]\nmax_parallel = 2\n",
        ] {
            let updated = with_default_agent(text, "claude");
            let config = Config::parse(&updated).unwrap();
            assert_eq!(
                config.defaults.agent.as_deref(),
                Some("claude"),
                "{updated}"
            );
        }
        // A key named `agent` in another table isn't touched.
        let other = "[agents.x]\nheadless = [\"x\", \"{prompt}\"]\ninteractive = [\"x\", \"{prompt}\"]\nmodel = \"m\"\n";
        let updated = with_default_agent(other, "x");
        assert!(updated.contains("model = \"m\""));
        assert_eq!(
            Config::parse(&updated).unwrap().defaults.agent.as_deref(),
            Some("x")
        );
    }

    #[test]
    fn set_default_agent_validates_and_writes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        // No config yet: it's created from the template.
        set_default_agent(&path, "gemini").unwrap();
        assert_eq!(
            Config::load(&path).unwrap().defaults.agent.as_deref(),
            Some("gemini")
        );

        let before = std::fs::read_to_string(&path).unwrap();
        let err = set_default_agent(&path, "nonesuch")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown agent"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        // A custom agent defined in the file can be chosen too.
        std::fs::write(
            &path,
            format!("{before}\n[agents.mine]\nheadless = [\"mine\", \"{{prompt}}\"]\ninteractive = [\"mine\", \"{{prompt}}\"]\n"),
        )
        .unwrap();
        set_default_agent(&path, "mine").unwrap();
        assert_eq!(
            Config::load(&path).unwrap().defaults.agent.as_deref(),
            Some("mine")
        );

        // A file that doesn't parse is reported, not overwritten.
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(set_default_agent(&path, "claude").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is [not toml");
    }

    #[test]
    fn agent_statuses_list_presets_in_order_with_install_commands() {
        let config = Config::parse("[defaults]\nagent = \"codex\"\n").unwrap();
        let agents = agent_statuses(&config);
        let names: Vec<_> = agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            ["claude", "codex", "gemini", "hermes", "opencode", "pi"]
        );
        assert!(agents.iter().all(|a| a.install.is_some()));
        assert_eq!(agents.iter().filter(|a| a.is_default).count(), 1);
        assert!(
            agents
                .iter()
                .find(|a| a.name == "codex")
                .unwrap()
                .is_default
        );
    }

    use super::*;

    #[test]
    fn web_settings_are_optional_and_strict() {
        let c = Config::parse(
            "[web]\nlisten = \"0.0.0.0:7433\"\nallowed_hosts = [\"box.ts.net\"]\n\
             token_file = \"~/.furmiculi/web-token\"\n",
        )
        .unwrap();
        assert_eq!(c.web.listen.as_deref(), Some("0.0.0.0:7433"));
        assert_eq!(c.web.allowed_hosts, ["box.ts.net"]);
        assert_eq!(
            c.web.token_file.as_deref(),
            Some(Path::new("~/.furmiculi/web-token"))
        );
        // Nothing set: loopback, as before [web] existed.
        assert_eq!(Config::default().web, Web::default());
        // "This machine only", answered: just the marker.
        let only = Config::parse("[web]\nconfigured = true\n").unwrap();
        assert!(only.web.configured);
        assert_eq!(only.web.listen, None);
        // A typo inside [web] is caught like anywhere else.
        assert!(Config::parse("[web]\nallowed_host = [\"box.ts.net\"]\n").is_err());
    }

    #[test]
    fn saves_the_web_settings_without_touching_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let web = Web {
            configured: true,
            listen: Some("0.0.0.0:7433".into()),
            allowed_hosts: vec!["box.ts.net".into(), "100.64.0.10".into()],
            token_file: Some(PathBuf::from("~/.furmiculi/web-token")),
            trust_local: false,
        };

        // No config yet: created from the template, comments and all.
        set_web_config(&path, &web).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains("# furmiculi configuration."), "{first}");
        assert_eq!(Config::load(&path).unwrap().web, web);
        assert_eq!(
            first.lines().filter(|l| l.trim() == "[web]").count(),
            1,
            "{first}"
        );
        // The template's commented-out example is left for the reader.
        assert!(first.contains("# [web]\n"), "{first}");

        // Changing it replaces the table rather than adding a second one, and
        // writing the same settings twice doesn't grow the file.
        let changed = Web {
            allowed_hosts: vec!["other.ts.net".into()],
            ..web.clone()
        };
        set_web_config(&path, &changed).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            second.lines().filter(|l| l.trim() == "[web]").count(),
            1,
            "{second}"
        );
        assert!(second.contains("# furmiculi configuration."), "{second}");
        assert_eq!(Config::load(&path).unwrap().web, changed);
        set_web_config(&path, &changed).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), second);

        // A file that doesn't parse is reported, not overwritten.
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(set_web_config(&path, &web).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is [not toml");
    }

    #[test]
    fn default_template_matches_builtin_defaults() {
        assert_eq!(
            Config::parse(&default_config_toml(None)).unwrap(),
            Config::default()
        );
        let with_agent = Config::parse(&default_config_toml(Some("codex"))).unwrap();
        assert_eq!(with_agent.defaults.agent.as_deref(), Some("codex"));
    }

    #[test]
    fn hermes_preset_is_one_shot_and_chat() {
        let c = Config::default();
        let hermes = &c.agents["hermes"];
        assert_eq!(hermes.headless, ["hermes", "-z", "{prompt}"]);
        assert_eq!(hermes.interactive, ["hermes", "chat", "-q", "{prompt}"]);
        assert_eq!(hermes.model_args, ["--model", "{model}"]);
        // No auto-approve flag: `--yolo` is hermes' own, left to the user.
        assert!(!hermes.headless.iter().any(|a| a == "--yolo"));
    }

    #[test]
    fn partial_config_keeps_other_defaults() {
        let c = Config::parse("[runner]\nmax_parallel = 8\n").unwrap();
        assert_eq!(c.runner.max_parallel, 8);
        assert_eq!(c.runner.tmux_session, "furmi");
        assert_eq!(c.agents.len(), PRESETS.len());
    }

    #[test]
    fn rejects_a_preset_the_prompt_cannot_reach() {
        // With no placeholder the task runs with nothing to do, exits 0 and
        // archives `done` having changed nothing.
        let both = |headless: &str, interactive: &str| {
            format!("[agents.silent]\nheadless = {headless}\ninteractive = {interactive}\n")
        };
        let err = |text: &str| format!("{:#}", Config::parse(text).unwrap_err());
        let ok = "[\"claude\", \"{prompt}\"]";

        let e = err(&both("[\"sh\", \"-c\", \"exit 0\"]", ok));
        assert!(e.contains("agents.silent.headless"), "{e}");
        // Either placeholder is enough: `{prompt_file}` is how a launcher that
        // would rather read the prompt gets it. An interactive session opens
        // its own UI, so it may take neither.
        for text in [
            both(ok, ok),
            both("[\"sh\", \"-c\", \"claude -p < {prompt_file}\"]", ok),
            both(ok, "[\"nvim\"]"),
        ] {
            assert!(Config::parse(&text).is_ok(), "{text}");
        }
    }

    #[test]
    fn custom_agents_are_added_to_builtins() {
        let c = Config::parse(
            "[agents.aider]\nheadless = [\"aider\", \"--message\", \"{prompt}\"]\ninteractive = [\"aider\", \"{prompt}\"]\n",
        )
        .unwrap();
        assert!(c.agents.contains_key("claude"));
        assert!(c.agents["aider"].model_args.is_empty());
    }

    #[test]
    fn rejects_typos() {
        assert!(Config::parse("[runner]\nmax_paralel = 2\n").is_err());
    }

    #[test]
    fn unattended_levels_add_each_presets_own_flags() {
        use super::{Config, Leash, Unattended};
        let c =
            Config::parse("[unattended]\nclaude = \"edits\"\ncodex = \"all\"\ngemini = \"ask\"\n")
                .unwrap();
        assert_eq!(c.unattended("claude"), Unattended::Set(Leash::Edits));
        assert_eq!(
            c.unattended_args("claude"),
            ["--permission-mode", "acceptEdits"]
        );
        assert_eq!(
            c.unattended_args("codex"),
            ["--dangerously-bypass-approvals-and-sandbox"]
        );
        assert!(c.unattended_args("gemini").is_empty());
        // Agents that don't ask need nothing, and nothing warns about them.
        assert_eq!(c.unattended("pi"), Unattended::NotNeeded);
        assert_eq!(Config::default().unattended("claude"), Unattended::Unset);

        // Flags already on the headless line are the user's own: nothing is
        // added on top, whatever [unattended] says.
        let own = Config::parse(
            "[unattended]\nclaude = \"all\"\n[agents.claude]\n\
             headless = [\"claude\", \"-p\", \"{prompt}\", \"--permission-mode\", \"plan\"]\n\
             interactive = [\"claude\", \"{prompt}\"]\n",
        )
        .unwrap();
        assert_eq!(own.unattended("claude"), Unattended::Custom);
        assert!(own.unattended_args("claude").is_empty());

        // An agent that only shares a preset's name isn't given its flags.
        let other = Config::parse(
            "[agents.claude]\nheadless = [\"sh\", \"-c\", \"{prompt}\"]\ninteractive = [\"sh\", \"{prompt}\"]\n",
        )
        .unwrap();
        assert_eq!(other.unattended("claude"), Unattended::NotNeeded);
    }

    #[test]
    fn set_unattended_writes_the_table_and_keeps_the_rest() {
        use super::{Config, Leash};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, super::default_config_toml(Some("claude"))).unwrap();
        super::set_unattended(&path, "claude", Leash::Edits).unwrap();
        super::set_unattended(&path, "claude", Leash::All).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("\n[unattended]\n").count(), 1, "{text}");
        let c = Config::load(&path).unwrap();
        assert_eq!(c.unattended.get("claude"), Some(&Leash::All));
        assert_eq!(c.defaults.agent.as_deref(), Some("claude"));
        assert!(super::set_unattended(&path, "pi", Leash::All).is_err());
    }
}
