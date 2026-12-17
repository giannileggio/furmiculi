//! End-to-end tests of the runner (`furmi run`) against the built binary, with
//! a stub "agent" that just runs the task's prompt as a shell command.
//!
//! Each test gets its own home, its own git repo and its own tmux server
//! (via `TMUX_TMPDIR`), so nothing touches the real user's tmux or files.
//! Needs `tmux` and `git`, like the runner itself.

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

mod support;

use support::ChildGuard;

struct Env {
    home: tempfile::TempDir,
    repo: tempfile::TempDir,
    tmux: tempfile::TempDir,
    /// Every long-lived child this environment spawned, killed and reaped in
    /// `Drop` even when a test panicked before its own `kill`.
    children: RefCell<Vec<ChildGuard>>,
}

/// The tmux session tasks run in (see the config `Env::new` writes).
const SESSION: &str = "furmit";

/// The binary under test. `CARGO_BIN_EXE_furmi` is baked in at compile time,
/// and cargo doesn't rebuild a test just because that path changed, so a test
/// binary built before the checkout moved (it did: see docs/RENAME.md) spawns
/// a path that no longer exists. Fall back to the `furmi` cargo just built
/// next to the deps folder, i.e. `target/debug/deps/<test>` → `target/debug`.
fn furmi_bin() -> PathBuf {
    let baked = PathBuf::from(env!("CARGO_BIN_EXE_furmi"));
    if baked.exists() {
        return baked;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("furmi")))
        .filter(|path| path.exists())
        .unwrap_or(baked)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("running git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Env {
    fn new(extra_config: &str) -> Env {
        Env::with_poll(extra_config, "1s")
    }

    fn with_poll(extra_config: &str, poll_interval: &str) -> Env {
        let env = Env {
            home: tempfile::tempdir().unwrap(),
            repo: tempfile::tempdir().unwrap(),
            tmux: tempfile::tempdir().unwrap(),
            children: RefCell::new(Vec::new()),
        };
        ok(env
            .furmi()
            .args(["init", "--agent", "claude", "--no-global-skill"])
            .output()
            .unwrap());
        std::fs::write(
            env.home.path().join("config.toml"),
            format!(
                "[runner]\ntmux_session = \"{SESSION}\"\npoll_interval = \"{poll_interval}\"\n{extra_config}\n\
                 [defaults]\nagent = \"stub\"\nretry_delay = \"1s\"\n\n\
                 [agents.stub]\nheadless = [\"sh\", \"-c\", \"{{prompt}}\"]\n\
                 interactive = [\"sh\", \"-c\", \"{{prompt}}\"]\n"
            ),
        )
        .unwrap();
        let repo = env.repo.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        env
    }

    fn furmi(&self) -> Command {
        let mut cmd = Command::new(furmi_bin());
        cmd.env("HOME", self.home.path())
            .env("TMUX_TMPDIR", self.tmux.path())
            .env_remove("TMUX")
            .env("FURMI_NO_UPDATE_CHECK", "1")
            .arg("--home")
            .arg(self.home.path())
            .stdin(Stdio::null());
        cmd
    }

    fn furmi_ok(&self, args: &[&str]) -> Output {
        ok(self.furmi().args(args).output().unwrap())
    }

    /// Queues a task running `prompt` in the test repo.
    fn add(&self, id: &str, prompt: &str, extra: &[&str]) {
        self.add_in(&self.repo.path().display().to_string(), id, prompt, extra);
    }

    /// Queues a task with an explicit `--repo`, to try another spelling of
    /// the same path (e.g. through a symlink).
    fn add_in(&self, repo: &str, id: &str, prompt: &str, extra: &[&str]) {
        let mut args = vec!["add", "--repo", repo, "--id", id, "--prompt", prompt];
        args.extend(extra);
        self.furmi_ok(&args);
    }

    /// One `furmi run --once` pass.
    fn tick(&self) {
        self.furmi_ok(&["run", "--once"]);
    }

    fn task_path(&self, id: &str) -> Option<PathBuf> {
        ["tasks", "archive"]
            .iter()
            .map(|d| self.home.path().join(d).join(format!("{id}.md")))
            .find(|p| p.exists())
    }

    /// A frontmatter value of the task, and whether it's archived.
    fn field(&self, id: &str, key: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.task_path(id)?).ok()?;
        text.lines()
            .skip(1)
            .take_while(|l| *l != "---")
            .find_map(|l| l.strip_prefix(&format!("{key}: ")).map(str::to_string))
    }

    fn archived(&self, id: &str) -> bool {
        self.home
            .path()
            .join("archive")
            .join(format!("{id}.md"))
            .exists()
    }

    fn worktree(&self, id: &str) -> PathBuf {
        self.home.path().join("worktrees").join(id)
    }

    /// Ticks until `id` is archived, and returns its final status.
    fn run_until_archived(&self, id: &str) -> String {
        wait_for(
            &format!("{id} to be archived"),
            Duration::from_secs(60),
            || {
                self.tick();
                self.archived(id)
            },
        );
        self.field(id, "status").unwrap()
    }

    /// Runs `furmi exec` for `id` the way the runner's tmux window would
    /// (leading a process group of its own), with no runner or polling loop
    /// anywhere.
    fn exec(&self, id: &str) -> (Output, PathBuf) {
        let status = self.home.path().join(format!("logs/{id}.1.exit"));
        let out = self
            .furmi()
            .args(["exec", id, "--status-file"])
            .arg(&status)
            .process_group(0)
            .output()
            .unwrap();
        (out, status)
    }

    fn tmux_kill_server(&self) {
        let _ = Command::new("tmux")
            .arg("kill-server")
            .env("TMUX_TMPDIR", self.tmux.path())
            .env_remove("TMUX")
            .output();
    }

    /// Kills the session tasks run in, leaving the server (and any
    /// other sessions) alone.
    fn tmux_kill_session(&self) {
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &format!("={SESSION}")])
            .env("TMUX_TMPDIR", self.tmux.path())
            .env_remove("TMUX")
            .output();
    }

    /// Runs `furmi run` in the background, like `furmi start` does.
    fn runner(&self) -> ChildGuard {
        let mut cmd = self.furmi();
        cmd.arg("run").stdout(Stdio::null()).stderr(Stdio::null());
        self.spawn(&mut cmd)
    }

    /// Runs one `furmi run --once` pass in the background.
    fn run_once(&self) -> ChildGuard {
        let mut cmd = self.furmi();
        cmd.args(["run", "--once"]);
        self.spawn(&mut cmd)
    }

    /// Spawns a child and hands it to the environment, so it is cleaned up
    /// when the environment drops.
    fn spawn(&self, cmd: &mut Command) -> ChildGuard {
        let child = ChildGuard::spawn(cmd).unwrap();
        self.children.borrow_mut().push(child.clone());
        child
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Before the tmux server: a runner still alive would only see its
        // windows vanish. Draining kills even while a test still holds a
        // guard of its own, which is what makes a panic safe.
        for mut child in self.children.borrow_mut().drain(..) {
            child.kill_and_wait();
        }
        self.tmux_kill_server();
    }
}

fn ok(out: Output) -> Output {
    assert!(
        out.status.success(),
        "expected success, got {:?}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Whether a process is still running (a zombie doesn't count).
fn alive(pid: &str) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

#[test]
fn a_no_worktree_run_warns_and_names_the_paths_it_commits() {
    // `worktree: false` edits the user's own checkout, so the runner says so
    // and lists what `on_finish` swept into the commit.
    let env = Env::new("");
    env.add(
        "inplace",
        "echo data > inplace.txt",
        &["--no-worktree", "--on-finish", "commit"],
    );

    assert_eq!(env.run_until_archived("inplace"), "done");
    let log = std::fs::read_to_string(env.home.path().join("runner.log")).unwrap();
    assert!(log.contains("warning: inplace runs directly in"), "{log}");
    assert!(log.contains("worktree: false"), "{log}");
    assert!(
        log.contains("inplace: on_finish commits 1 changed path(s)"),
        "{log}"
    );
    assert!(log.contains("?? inplace.txt"), "{log}");
    // It really did commit in the user's checkout.
    assert_eq!(
        git(
            env.repo.path(),
            &["show", "--name-only", "--format=", "HEAD"]
        ),
        "inplace.txt"
    );
}

#[test]
fn a_task_runs_to_done_and_its_work_is_committed() {
    let env = Env::new("");
    env.add(
        "happy",
        "echo hello-from-agent; echo data > out.txt",
        &["--on-finish", "commit"],
    );

    assert_eq!(env.run_until_archived("happy"), "done");
    assert_eq!(env.field("happy", "attempts").as_deref(), Some("1"));

    let log = std::fs::read_to_string(env.home.path().join("logs/happy.1.log")).unwrap();
    assert!(log.contains("hello-from-agent"), "{log}");
    let wt = env.worktree("happy");
    assert_eq!(
        git(&wt, &["show", "--name-only", "--format=", "HEAD"]),
        "out.txt"
    );
    assert_eq!(git(&wt, &["branch", "--show-current"]), "furmi/happy");
}

#[test]
fn a_failing_task_is_retried_then_archived_as_failed() {
    let env = Env::new("");
    env.add("flaky", "echo boom >&2; exit 3", &["--retries", "1"]);

    assert_eq!(env.run_until_archived("flaky"), "failed");
    assert_eq!(env.field("flaky", "attempts").as_deref(), Some("2"));
    assert_eq!(env.field("flaky", "exit_code").as_deref(), Some("3"));
    assert!(env.field("flaky", "error").unwrap().contains("status 3"));
    for attempt in [1, 2] {
        let log =
            std::fs::read_to_string(env.home.path().join(format!("logs/flaky.{attempt}.log")))
                .unwrap();
        assert!(log.contains("boom"), "stderr is logged too: {log}");
    }
}

/// Queues a command task in the test repo.
fn add_command(env: &Env, id: &str, command: &str, extra: &[&str]) {
    let repo = env.repo.path().display().to_string();
    let mut args = vec!["add", "--repo", &repo, "--id", id, "--run", command];
    args.extend(extra);
    env.furmi_ok(&args);
}

#[test]
fn a_failing_command_is_retried_then_archived_as_failed() {
    let env = Env::new("");
    add_command(
        &env,
        "flaky-cmd",
        // Words that would mark an agent's failure as not worth retrying.
        "echo run >> runs.txt; echo 'model not found' >&2; exit 3",
        &["--retries", "1"],
    );

    assert_eq!(env.run_until_archived("flaky-cmd"), "failed");
    assert_eq!(env.field("flaky-cmd", "attempts").as_deref(), Some("2"));
    assert_eq!(env.field("flaky-cmd", "exit_code").as_deref(), Some("3"));
    assert!(
        env.field("flaky-cmd", "error")
            .unwrap()
            .contains("status 3")
    );
    // It ran twice, in the repo itself rather than a worktree.
    let runs = std::fs::read_to_string(env.repo.path().join("runs.txt")).unwrap();
    assert_eq!(runs.lines().count(), 2, "{runs}");
    assert!(!env.worktree("flaky-cmd").exists());
    for attempt in [1, 2] {
        let log = env
            .home
            .path()
            .join(format!("logs/flaky-cmd.{attempt}.log"));
        let log = std::fs::read_to_string(log).unwrap();
        assert!(log.contains("model not found"), "stderr is logged: {log}");
        let exit = env
            .home
            .path()
            .join(format!("logs/flaky-cmd.{attempt}.exit"));
        assert_eq!(std::fs::read_to_string(exit).unwrap(), "exit 3");
    }
}

#[test]
fn a_command_timeout_stops_it_and_everything_it_started() {
    let env = Env::new("");
    add_command(
        &env,
        "slow-cmd",
        "sleep 300 & echo $! > pid.txt; wait",
        &["--timeout", "2s", "--retries", "0"],
    );

    assert_eq!(env.run_until_archived("slow-cmd"), "failed");
    assert!(
        env.field("slow-cmd", "error")
            .unwrap()
            .contains("timed out")
    );
    let pid = std::fs::read_to_string(env.repo.path().join("pid.txt")).unwrap();
    wait_for("the sleep to be killed", Duration::from_secs(10), || {
        !alive(pid.trim())
    });
}

#[test]
fn a_command_runs_with_no_agent_or_input_and_its_output_is_only_output() {
    // Stdin is closed, so `cat` ends, and the JSON it prints isn't an agent's
    // report of usage or failure.
    let env = Env::new("");
    add_command(
        &env,
        "chore",
        r#"cat; echo "id=$FURMI_TASK_ID"; echo '{"usage":{"input_tokens":5,"output_tokens":5}}'; echo '{"type":"agent_settled","aborted":true}'"#,
        &[],
    );

    assert_eq!(env.run_until_archived("chore"), "done");
    assert_eq!(env.field("chore", "exit_code").as_deref(), Some("0"));
    assert_eq!(env.field("chore", "tokens_in"), None);
    assert_eq!(env.field("chore", "agent"), None);
    let log = std::fs::read_to_string(env.home.path().join("logs/chore.1.log")).unwrap();
    assert!(log.contains("id=chore"), "{log}");
    // It's the default for a command, so nothing to warn about.
    let runner_log = std::fs::read_to_string(env.home.path().join("runner.log")).unwrap();
    assert!(!runner_log.contains("warning: chore"), "{runner_log}");

    let ls = String::from_utf8(env.furmi_ok(&["ls", "--archive"]).stdout).unwrap();
    let row = ls.lines().find(|l| l.starts_with("chore")).unwrap();
    assert!(row.contains("command"), "{ls}");
}

#[test]
fn a_command_in_a_worktree_has_its_work_committed() {
    let env = Env::new("");
    add_command(
        &env,
        "wt-cmd",
        "echo data > out.txt",
        &["--worktree", "--on-finish", "commit"],
    );

    assert_eq!(env.run_until_archived("wt-cmd"), "done");
    let wt = env.worktree("wt-cmd");
    assert_eq!(
        git(&wt, &["show", "--name-only", "--format=", "HEAD"]),
        "out.txt"
    );
    assert_eq!(git(&wt, &["branch", "--show-current"]), "furmi/wt-cmd");
    // The commit is named after what ran, there being no prompt.
    assert!(git(&wt, &["log", "-1", "--format=%B"]).contains("echo data > out.txt"),);
    assert!(!env.repo.path().join("out.txt").exists());
}

#[test]
fn a_schedule_queues_a_command_task() {
    let env = Env::new("");
    let long_ago = chrono::Local::now().fixed_offset() - chrono::Duration::hours(3);
    std::fs::write(
        env.home.path().join("schedules/backup.md"),
        format!(
            "---\nid: backup\ncron: \"* * * * *\"\nrepo: {}\nrun: echo fired > fired.txt\n\
             last_enqueued_at: {}\n---\n",
            env.repo.path().display(),
            long_ago.to_rfc3339()
        ),
    )
    .unwrap();

    let fired = env.repo.path().join("fired.txt");
    wait_for("the command to run", Duration::from_secs(60), || {
        env.tick();
        fired.exists()
    });
    let archive: Vec<_> = wait_for_archive(&env);
    assert!(
        archive[0].contains("created_by: schedule:backup"),
        "{archive:?}"
    );
    assert!(
        archive[0].contains("run: echo fired > fired.txt"),
        "{archive:?}"
    );
}

/// The archived task files, once there is one.
fn wait_for_archive(env: &Env) -> Vec<String> {
    let dir = env.home.path().join("archive");
    let read = || -> Vec<String> {
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect()
    };
    wait_for("a task to be archived", Duration::from_secs(60), || {
        env.tick();
        !read().is_empty()
    });
    read()
}

#[test]
fn a_timeout_stops_the_agent_and_everything_it_started() {
    let env = Env::new("");
    env.add(
        "slow",
        "sleep 300 & echo $! > pid.txt; wait",
        &["--timeout", "2s", "--retries", "0"],
    );

    assert_eq!(env.run_until_archived("slow"), "failed");
    assert!(env.field("slow", "error").unwrap().contains("timed out"));
    let pid = std::fs::read_to_string(env.worktree("slow").join("pid.txt")).unwrap();
    wait_for("the sleep to be killed", Duration::from_secs(10), || {
        !alive(pid.trim())
    });
}

#[test]
fn exec_stops_a_headless_attempt_at_its_timeout_with_no_runner() {
    // The runner enforces `timeout`, but it may not be there: killed, or never
    // started again after a reboot. Then nothing enforced it, and an agent
    // waiting on a provider that stopped answering sat in `child.wait()` for
    // days. The attempt stops itself now.
    let env = Env::new("");
    add_command(
        &env,
        "own-timeout",
        "echo working; sleep 300 & echo $! > \"$FURMI_HOME/pid.txt\"; wait",
        &["--timeout", "2s"],
    );

    let started = Instant::now();
    let (out, status) = env.exec("own-timeout");
    let took = started.elapsed();

    assert!(!out.status.success(), "a timed-out attempt exits non-zero");
    assert!(
        took >= Duration::from_secs(2),
        "stopped before its timeout: {took:?}"
    );
    assert!(
        took < Duration::from_secs(30),
        "the timeout never fired: {took:?}"
    );
    // The record the reaper would have written: a timeout, no exit code.
    assert_eq!(std::fs::read_to_string(&status).unwrap(), "timed out");
    // What it printed before the deadline is kept, and the end of the log says
    // why it stopped.
    let log = std::fs::read_to_string(env.home.path().join("logs/own-timeout.1.log")).unwrap();
    assert!(log.contains("working"), "{log}");
    assert!(log.contains("timed out after 2s"), "{log}");
    // The whole group went, not just the shell that was waited on.
    let pid = std::fs::read_to_string(env.home.path().join("pid.txt")).unwrap();
    wait_for("the sleep to be killed", Duration::from_secs(10), || {
        !alive(pid.trim())
    });
}

/// Cancels a task running `prompt`, which writes the pid of a process that
/// ignores SIGTERM to `$FURMI_HOME/pid.txt`, and checks that it is gone.
fn cancel_kills(prompt: &str) {
    let env = Env::new("");
    env.add("stubborn", prompt, &[]);
    env.tick();
    let file = env.home.path().join("pid.txt");
    wait_for("the agent to start", Duration::from_secs(30), || {
        std::fs::read_to_string(&file).is_ok_and(|s| s.ends_with('\n'))
    });
    let pid = std::fs::read_to_string(&file).unwrap().trim().to_string();
    assert!(alive(&pid), "the process is running");

    env.furmi_ok(&["cancel", "stubborn"]);

    let gone = (0..20).any(|_| {
        std::thread::sleep(Duration::from_millis(300));
        !alive(&pid)
    });
    if !gone {
        // Don't leave it behind when the test fails.
        let _ = Command::new("kill").args(["-9", &pid]).status();
    }
    assert!(gone, "the process outlived `furmi cancel`");
}

#[test]
fn cancel_kills_an_agent_that_ignores_sigterm() {
    cancel_kills("trap '' TERM HUP; echo $$ > \"$FURMI_HOME/pid.txt\"; exec sleep 300");
}

#[test]
fn cancel_kills_what_an_agent_started_and_ignores_sigterm() {
    // The agent itself goes at the first signal; what it started doesn't, and
    // only the force-kill reaches that.
    cancel_kills("(trap '' TERM HUP; exec sleep 300) & echo $! > \"$FURMI_HOME/pid.txt\"; wait");
}

#[test]
fn an_interactive_attempt_is_never_timed_out() {
    // `timeout` is for headless attempts only: an interactive session waits
    // for the human in `furmi exec` as it does in the reaper.
    let env = Env::new("");
    env.add(
        "chatty",
        "sleep 3",
        &["--mode", "interactive", "--timeout", "1s"],
    );

    let started = Instant::now();
    let (out, status) = env.exec("chatty");
    let took = started.elapsed();

    assert!(
        out.status.success(),
        "an interactive session ends with its agent: {out:?}"
    );
    assert!(
        took >= Duration::from_secs(3),
        "the timeout cut an interactive session short: {took:?}"
    );
    assert_eq!(std::fs::read_to_string(&status).unwrap(), "exit 0");
}

#[test]
fn a_child_left_holding_the_pipes_does_not_stall_the_run() {
    let env = Env::new("");
    // The agent exits at once, but leaves a `sleep` behind that inherited
    // its stdout and stderr, so the tees never reach EOF. The attempt's exit
    // status is what decides the run: waiting for the pipes would report a
    // timeout for work that finished in a second.
    env.add("leaky", "echo done; sleep 300 &", &["--retries", "0"]);

    let started = Instant::now();
    assert_eq!(env.run_until_archived("leaky"), "done");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "a child the agent left behind held back the run's outcome"
    );
    let log = std::fs::read_to_string(env.home.path().join("logs/leaky.1.log")).unwrap();
    assert!(log.contains("done"), "{log}");
}

#[test]
fn killing_furmi_exec_takes_the_agent_with_it() {
    // Out of memory, say. The runner counts it as an interruption and starts
    // another attempt, so the first agent must not still be working.
    let env = Env::new("");
    env.add(
        "orphan",
        "echo \"$$ $PPID\" > \"$FURMI_HOME/pid.txt\"; exec sleep 300",
        &[],
    );
    env.tick();
    let file = env.home.path().join("pid.txt");
    wait_for("the agent to start", Duration::from_secs(30), || {
        std::fs::read_to_string(&file).is_ok_and(|s| s.ends_with('\n'))
    });
    let text = std::fs::read_to_string(&file).unwrap();
    let (agent, exec) = text.trim().split_once(' ').unwrap();

    let killed = Command::new("kill").args(["-9", exec]).status().unwrap();
    assert!(killed.success(), "{killed}");

    let gone = (0..20).any(|_| {
        std::thread::sleep(Duration::from_millis(300));
        !alive(agent)
    });
    if !gone {
        let _ = Command::new("kill").args(["-9", agent]).status();
    }
    assert!(gone, "the agent outlived `furmi exec`");
}

/// pi retries a transient provider error in-process. The error appears in
/// the stream, but the retry succeeds and the run is green: its exit stays 0.
#[test]
fn a_retried_provider_error_archives_as_done() {
    let env = Env::new("");
    let stream = [
        r#"{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"Request timed out."}}"#,
        r#"{"type":"auto_retry_start","attempt":1,"maxAttempts":3}"#,
        r#"{"type":"auto_retry_end","attempt":1,"success":true}"#,
        r#"{"type":"message_end","message":{"role":"assistant","stopReason":"stop"}}"#,
        r#"{"type":"agent_settled","aborted":false}"#,
    ]
    .iter()
    .map(|line| format!("'{line}'"))
    .collect::<Vec<_>>()
    .join(" ");
    env.add(
        "retried",
        &format!("printf '%s\\n' {stream}"),
        &["--retries", "0"],
    );

    assert_eq!(env.run_until_archived("retried"), "done");
    assert_eq!(env.field("retried", "exit_code").as_deref(), Some("0"));
}

/// pi exits 0 when a reply stops at the output limit, so the truncated answer
/// would otherwise archive as a finished run.
#[test]
fn a_reply_cut_off_at_the_output_limit_archives_as_failed() {
    let env = Env::new("");
    let stream = [
        r#"{"type":"message_end","message":{"role":"assistant","stopReason":"length"}}"#,
        r#"{"type":"agent_settled","aborted":false}"#,
    ]
    .iter()
    .map(|line| format!("'{line}'"))
    .collect::<Vec<_>>()
    .join(" ");
    env.add(
        "truncated",
        &format!("printf '%s\\n' {stream}"),
        &["--retries", "0"],
    );

    assert_eq!(env.run_until_archived("truncated"), "failed");
    assert_eq!(env.field("truncated", "exit_code").as_deref(), Some("1"));
}

#[test]
fn losing_the_tmux_server_requeues_without_using_a_retry() {
    let env = Env::new("");
    env.add("survivor", "sleep 300", &["--retries", "0"]);

    env.tick();
    assert_eq!(env.field("survivor", "status").as_deref(), Some("running"));
    env.tmux_kill_server(); // like a reboot

    env.tick();
    assert_eq!(env.field("survivor", "status").as_deref(), Some("running"));
    assert_eq!(env.field("survivor", "interruptions").as_deref(), Some("1"));
    assert_eq!(env.field("survivor", "attempts").as_deref(), Some("2"));
    assert!(
        !env.archived("survivor"),
        "retries: 0, yet it wasn't failed"
    );

    env.furmi_ok(&["cancel", "survivor"]);
}

#[test]
fn only_one_runner_per_home_and_status_notices() {
    let env = Env::new("");
    let status =
        |env: &Env| String::from_utf8_lossy(&env.furmi_ok(&["status"]).stdout).into_owned();
    assert!(status(&env).contains("NOT running"));

    let mut runner = env.runner();
    wait_for("the runner to show up", Duration::from_secs(10), || {
        status(&env).contains("runner     running")
    });

    let second = env.furmi().args(["run", "--once"]).output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));

    runner.kill().unwrap();
    runner.wait().unwrap();
    assert!(
        status(&env).contains("NOT running"),
        "the claim dies with the runner"
    );
}

#[test]
fn doctor_checks_the_setup() {
    let env = Env::new("");
    let out = env.furmi().arg("doctor").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("ok    tmux is installed"), "{text}");
    assert!(text.contains("agent `stub`"), "{text}");

    std::fs::write(env.home.path().join("tasks/bad.md"), "garbage").unwrap();
    let out = env.furmi().arg("doctor").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("bad.md"));
}

/// Schedule file whose last firing was long ago, so the next pass enqueues.
fn due_schedule(env: &Env, extra: &str) {
    let long_ago = chrono::Local::now().fixed_offset() - chrono::Duration::hours(3);
    std::fs::write(
        env.home.path().join("schedules/tick.md"),
        format!(
            "---\nid: tick\ncron: \"* * * * *\"\nrepo: {}\nretries: 0\n{extra}\
             last_enqueued_at: {}\n---\n\nsleep 300\n",
            env.repo.path().display(),
            long_ago.to_rfc3339()
        ),
    )
    .unwrap();
}

fn scheduled_tasks(env: &Env, schedule: &str) -> usize {
    std::fs::read_dir(env.home.path().join("tasks"))
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
        .filter(|t| t.contains(&format!("created_by: schedule:{schedule}")))
        .count()
}

#[test]
fn a_schedule_does_not_pile_up_runs_unless_allowed() {
    let env = Env::new("");
    due_schedule(&env, "");
    env.tick();
    assert_eq!(scheduled_tasks(&env, "tick"), 1);

    due_schedule(&env, ""); // another slot passed; the first run is still going
    env.tick();
    assert_eq!(
        scheduled_tasks(&env, "tick"),
        1,
        "skipped while the last run is queued"
    );

    due_schedule(&env, "allow_overlap: true\n");
    env.tick();
    assert_eq!(scheduled_tasks(&env, "tick"), 2);
}

#[test]
fn status_totals_the_tokens_used_today() {
    let env = Env::new("");
    for (id, tokens_in, tokens_out) in [("one", 1200, 300), ("two", 800, 200)] {
        std::fs::write(
            env.home.path().join(format!("archive/{id}.md")),
            format!(
                "---\nid: {id}\nstatus: done\nrepo: {}\nfinished_at: {}\ntokens_in: {tokens_in}\ntokens_out: {tokens_out}\n---\n\nx\n",
                env.repo.path().display(),
                chrono::Local::now().to_rfc3339()
            ),
        )
        .unwrap();
    }

    let status = String::from_utf8_lossy(&env.furmi_ok(&["status"]).stdout).into_owned();
    assert!(status.contains("2.0k in / 500 out today"), "{status}");
}

#[test]
fn a_slow_on_finish_does_not_block_other_commands() {
    let env = Env::new("");
    // A bare "origin" whose pre-push hook takes a while stands in for a slow network.
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    let repo = env.repo.path();
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            &origin.path().display().to_string(),
        ],
    );
    let hook = repo.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\nsleep 8\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    env.add("pushy", "echo work > f.txt", &["--on-finish", "push"]);
    env.add("bystander", "true", &["--in", "10h"]);

    env.tick(); // starts it
    wait_for("the agent to exit", Duration::from_secs(30), || {
        env.home.path().join("logs/pushy.1.exit").exists()
    });
    let mut finishing = env.run_once();
    std::thread::sleep(Duration::from_millis(1500)); // now inside the hook

    let started = Instant::now();
    env.furmi_ok(&["cancel", "bystander"]); // needs the home lock
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "blocked behind on_finish"
    );
    assert!(
        finishing.try_wait().unwrap().is_none(),
        "on_finish still running"
    );

    assert!(finishing.wait().unwrap().success());
    assert_eq!(env.field("pushy", "status").as_deref(), Some("done"));
    assert_eq!(
        git(origin.path(), &["branch", "--list", "furmi/pushy"]).trim(),
        "furmi/pushy"
    );
}

/// `furmi done` runs `on_finish` (here: a push whose pre-push hook
/// takes a while) without holding the home lock, so the runner,
/// the dashboard and other commands aren't stalled behind it.
#[test]
fn done_does_not_hold_the_home_lock_while_on_finish_runs() {
    let env = Env::new("");
    // A bare "origin" whose pre-push hook takes a while stands in
    // for a slow network.
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    let repo = env.repo.path();
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            &origin.path().display().to_string(),
        ],
    );
    let hook = repo.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\nsleep 8\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // The agent outlives the tick that starts it, so the task is
    // still `running` afterwards and `furmi done` — not the runner —
    // runs its on_finish.
    env.add(
        "pushy",
        "sleep 2; echo work > f.txt",
        &["--on-finish", "push"],
    );
    env.add("bystander", "true", &["--in", "10h"]);

    env.tick(); // starts it
    wait_for("the agent to exit", Duration::from_secs(30), || {
        env.home.path().join("logs/pushy.1.exit").exists()
    });
    let mut finishing = env.furmi().args(["done", "pushy"]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500)); // now inside the hook

    let started = Instant::now();
    env.furmi_ok(&["cancel", "bystander"]); // needs the home lock
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "blocked behind on_finish"
    );
    assert!(
        finishing.try_wait().unwrap().is_none(),
        "on_finish still running"
    );

    // The window is gone but the task isn't done yet: a runner pass now
    // must not mistake it for an interrupted run and requeue it.
    env.tick();
    assert_eq!(
        env.field("pushy", "status").as_deref(),
        Some("needs_review")
    );
    assert_eq!(env.field("pushy", "attempts").as_deref(), Some("1"));

    assert!(finishing.wait().unwrap().success());
    assert_eq!(env.field("pushy", "status").as_deref(), Some("done"));
    assert_eq!(
        git(origin.path(), &["branch", "--list", "furmi/pushy"]).trim(),
        "furmi/pushy"
    );
}

/// `furmi done` from inside the task's window defers the window kill
/// until after `on_finish`; it must still happen when `on_finish`
/// fails, so the window doesn't outlive the attempt.
#[test]
fn done_kills_the_window_even_when_on_finish_fails() {
    let env = Env::new("");
    // No "origin": the push in on_finish fails.
    env.add(
        "pushy",
        "sleep 2; echo work > f.txt",
        &["--on-finish", "push"],
    );

    env.tick(); // starts it
    wait_for("the agent to exit", Duration::from_secs(30), || {
        env.home.path().join("logs/pushy.1.exit").exists()
    });
    // FURMI_TASK_ID makes `furmi done` believe it runs inside the
    // task's window, so the kill waits until on_finish is over —
    // and on_finish (the push) fails.
    let out = env
        .furmi()
        .env("FURMI_TASK_ID", "pushy")
        .args(["done", "pushy"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(env.field("pushy", "status").as_deref(), Some("failed"));

    // The window was killed even though on_finish failed.
    let windows = Command::new("tmux")
        .args(["list-windows", "-t", "=furmit", "-F", "#{window_name}"])
        .env("TMUX_TMPDIR", env.tmux.path())
        .env_remove("TMUX")
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&windows.stdout);
    assert!(
        !names.lines().any(|w| w == "pushy"),
        "the task's window outlived its failed on_finish: {names}"
    );
}

/// What the fake `gh pr view` reports for the current branch.
enum FakePr {
    /// No PR for the branch (`gh pr view` fails).
    None,
    /// An open PR whose head is the branch's current commit.
    AtHead,
    /// An open PR for an older commit: a stale `furmi/<id>`
    /// branch from an earlier task.
    AtOlderCommit,
    /// A merged PR: closed, so it no longer covers the branch.
    Merged,
}

/// A fake `gh` that answers `pr view` as `pr` says and records
/// `pr create` calls. Returns the directory to put first on `$PATH`.
fn fake_gh(dir: &Path, pr: FakePr) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    // `pr view` prints `<state> <headRefOid>` — the shape `gh
    // pr view --json state,headRefOid --jq ...` prints — or fails
    // when the branch has no PR at all.
    let view = match pr {
        FakePr::None => "exit 1".to_string(),
        FakePr::AtHead => r#"echo "OPEN $(git rev-parse HEAD)""#.to_string(),
        FakePr::AtOlderCommit => {
            r##"echo "OPEN 0000000000000000000000000000000000000000""##.to_string()
        }
        FakePr::Merged => r#"echo "MERGED $(git rev-parse HEAD)""#.to_string(),
    };
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$2\" in\n  view) {view};;\n  create) echo created >> \"{}\";;\nesac\n",
            dir.join("gh-creates.log").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn finish_with_pr(pr: FakePr) -> usize {
    finish_with_pr_prompt(pr, "echo work > f.txt")
}

fn finish_with_pr_prompt(pr: FakePr, prompt: &str) -> usize {
    let env = Env::new("");
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(
        env.repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &origin.path().display().to_string(),
        ],
    );
    let bin = fake_gh(env.home.path(), pr);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    env.add("prtask", prompt, &["--on-finish", "pr"]);

    wait_for("prtask to be archived", Duration::from_secs(60), || {
        ok(env
            .furmi()
            .env("PATH", &path)
            .args(["run", "--once"])
            .output()
            .unwrap());
        env.archived("prtask")
    });
    assert_eq!(env.field("prtask", "status").as_deref(), Some("done"));
    std::fs::read_to_string(env.home.path().join("gh-creates.log"))
        .map(|t| t.lines().count())
        .unwrap_or(0)
}

#[test]
fn on_finish_pr_opens_a_pr_when_there_is_none() {
    assert_eq!(finish_with_pr(FakePr::None), 1);
}

/// A task can legitimately change nothing. There is then no commit to push
/// and no PR to open: `gh pr create` ("No commits between ...") must not
/// turn that into a failed task.
#[test]
fn on_finish_pr_with_nothing_to_commit_archives_as_done() {
    assert_eq!(finish_with_pr_prompt(FakePr::None, "true"), 0);
}

#[test]
fn on_finish_pr_does_not_open_a_second_pr_for_the_branch() {
    assert_eq!(finish_with_pr(FakePr::AtHead), 0);
}

/// A stale `furmi/<id>` branch from an earlier task can have an open
/// PR of its own, pointing at an older commit: that doesn't cover
/// this run's work, so a PR is still opened.
#[test]
fn on_finish_pr_opens_a_pr_for_a_branch_pr_at_an_older_commit() {
    assert_eq!(finish_with_pr(FakePr::AtOlderCommit), 1);
}

#[test]
fn on_finish_pr_opens_a_pr_when_the_branch_pr_was_merged() {
    assert_eq!(finish_with_pr(FakePr::Merged), 1);
}

/// A fake `tmux` that fails its first call with a transient error and
/// delegates to the real one afterwards. Returns the directory to put
/// first on `$PATH`.
fn flaky_tmux(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let real = Command::new("sh")
        .args(["-c", "command -v tmux"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap();
    assert!(!real.is_empty(), "tmux is not on $PATH");
    let tmux = bin.join("tmux");
    std::fs::write(
        &tmux,
        format!(
            "#!/bin/sh\nmarker='{}'\nif [ ! -f \"$marker\" ]; then\n  : > \"$marker\"\n  \
             echo 'tmux: transient failure' >&2\n  exit 1\nfi\nexec '{real}' \"$@\"\n",
            dir.join("flaky-tmux-once").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A tmux hiccup (a transient error, as opposed to the session being
/// genuinely gone) must not be mistaken for a lost window: the healthy
/// running task is left alone and the pass still succeeds.
#[test]
fn a_transient_tmux_error_does_not_requeue_a_running_task() {
    let env = Env::new("");
    env.add("steady", "sleep 300", &["--retries", "0"]);

    env.tick();
    assert_eq!(env.field("steady", "status").as_deref(), Some("running"));
    assert_eq!(env.field("steady", "attempts").as_deref(), Some("1"));

    let bin = flaky_tmux(env.home.path());
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    ok(env
        .furmi()
        .env("PATH", &path)
        .args(["run", "--once"])
        .output()
        .unwrap());

    assert_eq!(env.field("steady", "status").as_deref(), Some("running"));
    assert_eq!(env.field("steady", "attempts").as_deref(), Some("1"));
    assert_eq!(env.field("steady", "interruptions"), None);
    assert!(!env.archived("steady"), "the healthy task was torn down");

    let log = std::fs::read_to_string(env.home.path().join("runner.log")).unwrap();
    assert!(log.contains("transient failure"), "{log}");

    // The tmux error cleared: the window is still there and the queue
    // goes on serving.
    env.tick();
    assert_eq!(env.field("steady", "status").as_deref(), Some("running"));
    assert_eq!(env.field("steady", "attempts").as_deref(), Some("1"));

    env.furmi_ok(&["cancel", "steady"]);
}

// --- crash recovery ------------------------------------------------------------

/// A runner must not keep polling a home that has been removed: with a short
/// poll interval it notices on its next pass and exits cleanly.
#[test]
fn a_runner_stops_shortly_after_its_home_is_removed() {
    let env = Env::with_poll("", "100ms");
    let mut runner = env.runner();
    wait_for("the runner to pass", Duration::from_secs(10), || {
        env.home.path().join("runner.json").exists()
    });

    // Moved away rather than deleted: the live runner can write a heartbeat
    // in the middle of a recursive delete, which then fails with "Directory
    // not empty" (seen on macOS). A rename takes the home away in one step.
    std::fs::rename(env.home.path(), env.tmux.path().join("gone")).unwrap();

    wait_for("the runner to stop", Duration::from_secs(10), || {
        runner.try_wait().unwrap().is_some()
    });
    assert!(
        runner.wait().unwrap().success(),
        "a runner whose home is gone stops cleanly"
    );
}

/// The environment guard kills and reaps a spawned runner when it drops,
/// even while the test still holds the runner's own handle. A panicking test
/// never reaches its `kill`, so this is what keeps `cargo test` from leaving
/// a runner behind.
#[test]
fn the_env_guard_kills_a_spawned_runner_on_drop() {
    let env = Env::new("");
    let mut runner = env.runner();
    wait_for("the runner to pass", Duration::from_secs(10), || {
        env.home.path().join("runner.json").exists()
    });
    let pid = runner.id().to_string();
    assert!(alive(&pid), "the runner started");

    drop(env);

    wait_for(
        "the env guard to kill the runner",
        Duration::from_secs(10),
        || !alive(&pid),
    );
    // The handle is still alive here: the environment, not the handle's own
    // drop, did the killing.
    assert!(
        runner.try_wait().unwrap().is_some(),
        "the runner was reaped"
    );
}

/// `furmi run` killed outright (SIGKILL: no cleanup, no signal
/// handlers) while a task is running, then started again. The
/// tmux server outlives the runner, so the agent keeps going:
/// the new runner must let it finish, not start it again, and
/// the task must end archived, not stuck `running`.
#[test]
fn a_killed_runner_leaves_no_task_stuck_running_or_running_twice() {
    let env = Env::new("");
    env.add(
        "rescue",
        "echo run >> runs.txt; sleep 5",
        &["--retries", "0"],
    );

    let mut runner = env.runner();
    wait_for("the task to start", Duration::from_secs(30), || {
        env.field("rescue", "status").as_deref() == Some("running")
    });

    runner.kill().unwrap(); // SIGKILL, like an OOM kill or a crash
    runner.wait().unwrap();

    // A fresh process takes over the claim (the lock dies with
    // the process) and picks the task back up.
    let mut runner = env.runner();
    wait_for("rescue to be archived", Duration::from_secs(60), || {
        env.archived("rescue")
    });
    runner.kill().unwrap();
    runner.wait().unwrap();

    assert_eq!(env.field("rescue", "status").as_deref(), Some("done"));
    assert_eq!(
        env.field("rescue", "attempts").as_deref(),
        Some("1"),
        "the attempt must not be restarted"
    );
    let runs = std::fs::read_to_string(env.worktree("rescue").join("runs.txt")).unwrap();
    assert_eq!(
        runs.lines().count(),
        1,
        "the agent ran exactly once: {runs:?}"
    );
}

/// A running `furmi run` asked to stop (SIGTERM, as `furmi stop` does) must not
/// touch the task: it exits cleanly, the agent keeps going in its tmux
/// window, and a fresh runner finishes it without a second attempt.
#[test]
fn sigterm_leaves_a_running_task_for_the_next_runner() {
    let env = Env::new("");
    env.add(
        "longrun",
        "echo ran >> runs.txt; sleep 5",
        &["--retries", "0"],
    );

    let mut runner = env.runner();
    wait_for("the task to start", Duration::from_secs(30), || {
        env.field("longrun", "status").as_deref() == Some("running")
    });

    let pid = i32::try_from(runner.id()).unwrap();
    // SAFETY: plain kill(2) on the child we spawned.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    wait_for("the runner to exit", Duration::from_secs(10), || {
        runner.try_wait().unwrap().is_some()
    });
    let status = runner.wait().unwrap();
    assert!(status.success(), "the runner exited badly: {status:?}");

    // Untouched: still running, still the first attempt.
    assert_eq!(env.field("longrun", "status").as_deref(), Some("running"));
    assert_eq!(env.field("longrun", "attempts").as_deref(), Some("1"));

    // A new runner finds the live window and lets it finish.
    let mut runner = env.runner();
    wait_for("longrun to be archived", Duration::from_secs(60), || {
        env.archived("longrun")
    });
    runner.kill().unwrap();
    runner.wait().unwrap();

    assert_eq!(env.field("longrun", "status").as_deref(), Some("done"));
    assert_eq!(env.field("longrun", "attempts").as_deref(), Some("1"));
    let runs = std::fs::read_to_string(env.worktree("longrun").join("runs.txt")).unwrap();
    assert_eq!(runs.lines().count(), 1, "the agent ran once: {runs:?}");
}

/// A running attempt whose exit record is unreadable (hand-edited
/// or corrupted) must not fail the pass: the task stays running
/// while its window lives, and is requeued as an interruption once
/// the window is gone.
#[test]
fn a_corrupt_exit_record_is_ignored_until_the_attempt_ends() {
    let env = Env::new("");
    env.add("stubborn", "sleep 300", &["--retries", "0"]);

    env.tick();
    assert_eq!(env.field("stubborn", "status").as_deref(), Some("running"));

    std::fs::write(env.home.path().join("logs/stubborn.1.exit"), "garbage").unwrap();
    env.tick(); // must not fail on the record
    assert_eq!(env.field("stubborn", "status").as_deref(), Some("running"));
    assert_eq!(env.field("stubborn", "attempts").as_deref(), Some("1"));

    env.tmux_kill_server(); // the attempt is cut short
    env.tick();
    assert_eq!(
        env.field("stubborn", "interruptions").as_deref(),
        Some("1"),
        "a lost window is an interruption, not a failure"
    );

    env.furmi_ok(&["cancel", "stubborn"]);
}

/// Two `furmi run` processes on one home: the second must refuse,
/// and the first keeps serving.
#[test]
fn a_second_runner_process_refuses_to_start() {
    let env = Env::new("");
    let status =
        |env: &Env| String::from_utf8_lossy(&env.furmi_ok(&["status"]).stdout).into_owned();

    let mut runner = env.runner();
    wait_for("the runner to show up", Duration::from_secs(10), || {
        status(&env).contains("runner     running")
    });

    let second = env.furmi().arg("run").output().unwrap();
    assert!(!second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("already running"),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    // The first runner is unaffected, and still runs the queue.
    env.add("served", "true", &[]);
    wait_for("served to be archived", Duration::from_secs(60), || {
        env.archived("served")
    });
    assert_eq!(env.field("served", "status").as_deref(), Some("done"));

    runner.kill().unwrap();
    runner.wait().unwrap();
}

/// Task and schedule files written non-atomically (or edited by
/// hand) so their frontmatter is half-written: the runner skips
/// and reports them, keeps them on disk, and still runs everything
/// else.
#[test]
fn half_written_task_and_schedule_files_are_skipped_and_reported() {
    let env = Env::new("");
    // No closing frontmatter, mid-keyword: what a crash or an
    // interrupted save leaves behind.
    std::fs::write(
        env.home.path().join("tasks/half-task.md"),
        "---\nid: half-task\nrepo: ",
    )
    .unwrap();
    std::fs::write(
        env.home.path().join("schedules/half-schedule.md"),
        "---\nid: half-schedule\ncron: ",
    )
    .unwrap();
    // Complete frontmatter, but a field that isn't allowed.
    std::fs::write(
        env.home.path().join("tasks/typo.md"),
        format!(
            "---\nid: typo\nrepo: {}\nretrs: 1\n---\ntrue\n",
            env.repo.path().display()
        ),
    )
    .unwrap();
    env.add("healthy", "true", &[]);

    // Each pass is a fresh process, and none of them may crash,
    // hang or fail because of the broken files.
    wait_for("healthy to be archived", Duration::from_secs(60), || {
        env.tick();
        env.archived("healthy")
    });
    assert_eq!(env.field("healthy", "status").as_deref(), Some("done"));

    for name in [
        "tasks/half-task.md",
        "schedules/half-schedule.md",
        "tasks/typo.md",
    ] {
        assert!(env.home.path().join(name).exists(), "{name} was dropped");
    }
    let log = std::fs::read_to_string(env.home.path().join("runner.log")).unwrap();
    for name in ["half-task", "half-schedule", "typo"] {
        assert!(log.contains(name), "{name} was not reported:\n{log}");
    }
    assert!(!env.archived("half-task"));
    assert!(!env.archived("typo"));
}

/// The tmux server survives, but the session the tasks run in is
/// gone (killed by hand, or renamed away): the running tasks are
/// requeued as interruptions, not left stuck `running`.
#[test]
fn losing_the_furmi_session_requeues_the_task() {
    let env = Env::new("");
    env.add("orphaned", "sleep 300", &["--retries", "0"]);

    env.tick();
    assert_eq!(env.field("orphaned", "status").as_deref(), Some("running"));

    env.tmux_kill_session();
    env.tick();
    assert_eq!(env.field("orphaned", "status").as_deref(), Some("running"));
    assert_eq!(
        env.field("orphaned", "interruptions").as_deref(),
        Some("1"),
        "a lost session is an interruption"
    );
    assert_eq!(env.field("orphaned", "attempts").as_deref(), Some("2"));
    assert!(
        !env.archived("orphaned"),
        "retries: 0, yet it wasn't failed"
    );

    env.furmi_ok(&["cancel", "orphaned"]);
}

/// The `last_enqueued_at` slot of a schedule, for slot tests.
fn last_enqueued(env: &Env, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(env.home.path().join(format!("schedules/{id}.md"))).ok()?;
    text.lines()
        .skip(1)
        .take_while(|l| *l != "---")
        .find_map(|l| l.strip_prefix("last_enqueued_at: ").map(str::to_string))
}

/// A schedule whose slot is due must fire exactly once for it,
/// even across restarts in the same minute: `last_enqueued_at` is
/// recorded (atomically) before the task is created, so a fresh
/// `furmi run --once` in the same minute finds the slot already
/// taken.
#[test]
fn a_schedule_does_not_fire_twice_for_the_same_slot_after_a_restart() {
    use chrono::SubsecRound;

    let env = Env::new("");
    // Due: one minute ago, truncated to the second.
    let due = (chrono::Local::now().fixed_offset() - chrono::Duration::minutes(1)).trunc_subsecs(0);
    // `allow_overlap`: this is about slots, not about the previous run still
    // going. Without it, two runs that straddle a minute boundary would have
    // the second firing skipped for overlap, and the count below would depend
    // on which side of the boundary the clock happened to be (it was flaky
    // exactly that way on a loaded CI runner).
    std::fs::write(
        env.home.path().join("schedules/minute.md"),
        format!(
            "---\nid: minute\ncron: \"* * * * *\"\nallow_overlap: true\n\
             repo: {}\nretries: 0\n\
             last_enqueued_at: {}\n---\n\nsleep 300\n",
            env.repo.path().display(),
            due.to_rfc3339()
        ),
    )
    .unwrap();

    // Each `run --once` is its own process: a restart.
    env.tick();
    assert_eq!(
        scheduled_tasks(&env, "minute"),
        1,
        "the due slot fires once"
    );
    let first_slot = last_enqueued(&env, "minute");

    env.tick();
    let second_slot = last_enqueued(&env, "minute");
    if second_slot == first_slot {
        assert_eq!(
            scheduled_tasks(&env, "minute"),
            1,
            "the same slot must not fire twice across restarts"
        );
    } else {
        // The minute rolled over between the two runs: the new
        // slot fires, exactly once.
        assert_eq!(
            scheduled_tasks(&env, "minute"),
            2,
            "a new minute fires exactly once"
        );
    }
}

/// A fake `gh` that is not authenticated: neither `pr view` nor `pr create`
/// works. Returns the directory to put first on `$PATH`.
fn fake_gh_unauthenticated(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\nif [ \"$2\" = view ]; then exit 1; fi\n\
         echo 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[test]
fn on_finish_pr_failure_keeps_the_work_and_says_how_to_finish_it() {
    let env = Env::new("");
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(
        env.repo.path(),
        &[
            "remote",
            "add",
            "origin",
            &origin.path().display().to_string(),
        ],
    );
    let bin = fake_gh_unauthenticated(env.home.path());
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    env.add(
        "prfail",
        "echo work > f.txt",
        &["--on-finish", "pr", "--retries", "0"],
    );

    wait_for("prfail to be archived", Duration::from_secs(60), || {
        ok(env
            .furmi()
            .env("PATH", &path)
            .args(["run", "--once"])
            .output()
            .unwrap());
        env.archived("prfail")
    });
    assert_eq!(env.field("prfail", "status").as_deref(), Some("failed"));
    let error = std::fs::read_to_string(env.home.path().join("archive/prfail.md")).unwrap();
    assert!(error.contains("on_finish failed"), "{error}");
    assert!(error.contains("gh auth login"), "{error}");
    assert!(error.contains("furmi/prfail"), "{error}");
    assert!(error.contains("furmi retry prfail"), "{error}");

    // The commit `on_finish` made before `gh` failed is still there.
    let wt = env.worktree("prfail");
    assert_eq!(git(&wt, &["branch", "--show-current"]), "furmi/prfail");
    assert_eq!(
        git(&wt, &["show", "--name-only", "--format=", "HEAD"]),
        "f.txt"
    );
    assert!(
        !git(env.repo.path(), &["branch", "--list", "furmi/prfail"])
            .trim()
            .is_empty(),
        "the branch is kept"
    );
}

#[test]
fn a_pane_that_dies_without_a_status_fails_with_an_explanation() {
    let env = Env::new("");
    // `$PPID` here is `furmi exec`: killing it leaves a dead pane but no
    // `logs/<id>.<attempt>.exit`, which is the production failure this
    // reproduces.
    env.add("selfkill", "kill -9 $PPID", &["--retries", "0"]);

    assert_eq!(env.run_until_archived("selfkill"), "failed");
    assert_eq!(env.field("selfkill", "attempts").as_deref(), Some("6"));
    assert_eq!(env.field("selfkill", "interruptions").as_deref(), Some("5"));
    let error = env.field("selfkill", "error").unwrap();
    assert!(
        error.contains("without recording an exit status"),
        "{error}"
    );
    assert!(error.contains("interrupted 5 times"), "{error}");

    for attempt in 1..=6 {
        assert!(
            !env.home
                .path()
                .join(format!("logs/selfkill.{attempt}.exit"))
                .exists(),
            "attempt {attempt} had no `.exit`, as in the production case"
        );
        let log =
            std::fs::read_to_string(env.home.path().join(format!("logs/selfkill.{attempt}.log")))
                .unwrap();
        assert!(log.contains("attempt interrupted"), "{log}");
    }
}

#[test]
fn a_rate_limit_error_is_retried() {
    let env = Env::new("");
    // The first attempt hits a rate limit; the retry succeeds.
    env.add(
        "limited",
        "if [ -e ran-once ]; then exit 0; fi; touch ran-once; \
         echo 'Error from provider (Console): Rate limit exceeded. Please try again later.' >&2; \
         exit 1",
        &["--retries", "1", "--no-worktree"],
    );

    assert_eq!(env.run_until_archived("limited"), "done");
    assert_eq!(
        env.field("limited", "attempts").as_deref(),
        Some("2"),
        "a rate limit is worth another attempt"
    );
}

#[test]
fn a_provider_error_fails_with_its_reason_and_is_not_retried() {
    let env = Env::new("");
    env.add(
        "provider",
        "printf '\\033[91m\\033[1mError: \\033[0mError from provider (Console): \
         This model is not available in your country\\n' >&2; exit 1",
        &["--retries", "2"],
    );

    assert_eq!(env.run_until_archived("provider"), "failed");
    assert_eq!(
        env.field("provider", "attempts").as_deref(),
        Some("1"),
        "the identical model was not retried"
    );
    assert_eq!(env.field("provider", "exit_code").as_deref(), Some("1"));
    let error = env.field("provider", "error").unwrap();
    assert!(error.contains("not available in your country"), "{error}");
    assert!(error.contains("Retrying the same model"), "{error}");
    assert!(error.contains("then run `furmi retry provider`"), "{error}");
    assert!(
        !error.contains('\u{1b}'),
        "terminal colours were stripped: {error}"
    );
}

#[test]
fn a_successful_run_mentioning_a_provider_error_stays_done() {
    // An agent working on code that handles these errors may print the
    // phrase; only failed attempts are scanned for it.
    let env = Env::new("");
    env.add(
        "mentions",
        "echo 'handled: Error from provider, model not found'; exit 0",
        &[],
    );

    assert_eq!(env.run_until_archived("mentions"), "done");
}

#[test]
fn a_task_whose_agent_binary_is_missing_fails_before_starting() {
    let env = Env::new(
        "[agents.missingbin]\nheadless = [\"furmi-no-such-agent-binary\", \"{prompt}\"]\n\
         interactive = [\"furmi-no-such-agent-binary\", \"{prompt}\"]\n",
    );
    env.add(
        "nobin",
        "do work",
        &["--agent", "missingbin", "--retries", "5"],
    );

    assert_eq!(env.run_until_archived("nobin"), "failed");
    assert_eq!(
        env.field("nobin", "attempts"),
        None,
        "no attempt was made, so no retry either"
    );
    let error = env.field("nobin", "error").unwrap();
    assert!(error.contains("furmi-no-such-agent-binary"), "{error}");
    assert!(error.contains("not on $PATH"), "{error}");
    assert!(error.contains("install it"), "{error}");
}

#[test]
fn a_task_with_an_unconfigured_agent_fails_with_an_explanation() {
    let env = Env::new("");
    // `furmi add` rejects this, but a task written by hand, an agent or a
    // schedule can still name an agent that has no [agents.*] section.
    std::fs::write(
        env.home.path().join("tasks/ghost.md"),
        format!(
            "---\nid: ghost\nrepo: {}\nagent: nosuchagent\n---\n\nwork\n",
            env.repo.path().display()
        ),
    )
    .unwrap();

    assert_eq!(env.run_until_archived("ghost"), "failed");
    let error = env.field("ghost", "error").unwrap();
    assert!(error.contains("unknown agent `nosuchagent`"), "{error}");
    assert!(error.contains("[agents.nosuchagent]"), "{error}");
}

fn count_with_status(env: &Env, ids: &[&str], status: &str) -> usize {
    ids.iter()
        .filter(|id| env.field(id, "status").as_deref() == Some(status))
        .count()
}

#[test]
fn the_per_repo_limit_follows_the_repo_not_the_path_spelling() {
    let env = Env::new("max_parallel_per_repo = 1");
    env.add("in-root", "sleep 300", &["--retries", "0"]);
    // The same repo through a symlink: `furmi add` keeps the path as given,
    // so the two tasks only share a key if it is the repo's identity.
    let links = tempfile::tempdir().unwrap();
    let link = links.path().join("link");
    std::os::unix::fs::symlink(env.repo.path(), &link).unwrap();
    env.add_in(
        &link.display().to_string(),
        "via-link",
        "sleep 300",
        &["--retries", "0"],
    );

    env.tick();

    let tasks = ["in-root", "via-link"];
    assert_eq!(
        count_with_status(&env, &tasks, "running"),
        1,
        "both ran in one repo: {:?} / {:?}",
        env.field("in-root", "status"),
        env.field("via-link", "status")
    );
    assert_eq!(count_with_status(&env, &tasks, "pending"), 1);

    env.furmi_ok(&["cancel", "in-root"]);
    env.furmi_ok(&["cancel", "via-link"]);
}

#[test]
fn two_tasks_without_a_worktree_never_share_a_checkout() {
    let env = Env::new("max_parallel_per_repo = 2");
    env.add("first", "sleep 300", &["--no-worktree", "--retries", "0"]);
    env.add("second", "sleep 300", &["--no-worktree", "--retries", "0"]);

    env.tick();

    let statuses: Vec<_> = ["first", "second"]
        .iter()
        .map(|id| env.field(id, "status").unwrap())
        .collect();
    assert_eq!(
        statuses.iter().filter(|s| *s == "running").count(),
        1,
        "both ran in the same checkout: {statuses:?}"
    );
    assert_eq!(statuses.iter().filter(|s| *s == "pending").count(), 1);

    env.furmi_ok(&["cancel", "first"]);
    env.furmi_ok(&["cancel", "second"]);
}

#[test]
fn a_paused_runner_starts_nothing_and_enqueues_nothing_but_still_finishes_work() {
    let env = Env::new("");
    env.add("already", "true", &[]);
    env.tick(); // starts it (a tmux window)
    assert_eq!(env.field("already", "status").as_deref(), Some("running"));

    let out = env.furmi_ok(&["pause"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Paused"));
    let status = String::from_utf8_lossy(&env.furmi_ok(&["status"]).stdout).into_owned();
    assert!(status.contains("PAUSED"), "{status}");

    env.add("waiting", "true", &[]);
    due_schedule(&env, "");
    // The running task is still reaped and archived while paused...
    let mut finished = false;
    for _ in 0..100 {
        env.tick();
        if env.archived("already") {
            finished = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(finished, "a paused runner must still finish running tasks");
    // ...but nothing else moved.
    assert_eq!(env.field("waiting", "status").as_deref(), Some("pending"));
    assert_eq!(scheduled_tasks(&env, "tick"), 0);

    // (Without the schedule, so its task can't take the one repo slot.)
    std::fs::remove_file(env.home.path().join("schedules/tick.md")).unwrap();
    env.furmi_ok(&["resume"]);
    assert!(!String::from_utf8_lossy(&env.furmi_ok(&["status"]).stdout).contains("PAUSED"));
    env.tick();
    assert_ne!(env.field("waiting", "status").as_deref(), Some("pending"));
    due_schedule(&env, "");
    env.tick();
    assert_eq!(scheduled_tasks(&env, "tick"), 1);
}

#[test]
fn pause_survives_a_runner_restart_and_needs_no_runner() {
    let env = Env::new("");
    env.furmi_ok(&["pause"]);
    assert!(String::from_utf8_lossy(&env.furmi_ok(&["pause"]).stdout).contains("Already"));
    env.add("held", "true", &[]);

    let mut runner = env.runner();
    wait_for("the runner to pass", Duration::from_secs(10), || {
        env.home.path().join("runner.json").exists()
    });
    runner.kill().unwrap();
    runner.wait().unwrap();

    let mut runner = env.runner(); // a fresh process: still paused
    std::thread::sleep(Duration::from_millis(2500));
    runner.kill().unwrap();
    runner.wait().unwrap();
    assert_eq!(env.field("held", "status").as_deref(), Some("pending"));
}

#[test]
fn a_task_waits_for_the_ones_it_runs_after() {
    let env = Env::new("max_parallel_per_repo = 3");
    env.add("first", "exit 1", &["--no-worktree", "--retries", "0"]);
    env.add(
        "second",
        "echo second",
        &["--no-worktree", "--after", "first"],
    );

    // The first fails, so the second keeps waiting instead of running on a
    // result that isn't there.
    assert_eq!(env.run_until_archived("first"), "failed");
    env.tick();
    env.tick();
    assert_eq!(env.field("second", "status").as_deref(), Some("pending"));
    assert!(!env.archived("second"));

    // Trying the first again, and it working, lets the second go.
    std::fs::write(
        env.home.path().join("archive/first.md"),
        std::fs::read_to_string(env.home.path().join("archive/first.md"))
            .unwrap()
            .replace("exit 1", "echo fixed"),
    )
    .unwrap();
    env.furmi_ok(&["retry", "first"]);
    assert_eq!(env.run_until_archived("first"), "done");
    assert_eq!(env.run_until_archived("second"), "done");
}

#[test]
fn a_higher_priority_starts_first() {
    // One slot: whichever starts first is the only one running.
    let env = Env::new("max_parallel = 1");
    env.add("older", "sleep 30", &["--no-worktree"]);
    env.add("urgent", "sleep 30", &["--no-worktree", "--priority", "5"]);
    env.tick();
    assert_eq!(env.field("urgent", "status").as_deref(), Some("running"));
    assert_eq!(env.field("older", "status").as_deref(), Some("pending"));
}

#[test]
fn a_command_task_starts_when_every_agent_slot_is_taken() {
    // One agent slot, taken. A command has slots of its own, so it still starts.
    let env = Env::new("max_parallel = 1\nmax_parallel_per_repo = 1");
    env.add("agent-a", "sleep 30", &[]);
    env.add("agent-b", "sleep 30", &[]);
    add_command(&env, "script", "sleep 30", &[]);
    env.tick();
    assert_eq!(env.field("agent-a", "status").as_deref(), Some("running"));
    assert_eq!(env.field("agent-b", "status").as_deref(), Some("pending"));
    assert_eq!(env.field("script", "status").as_deref(), Some("running"));
}

#[test]
fn command_tasks_respect_their_own_limit_and_do_not_use_the_agent_slots() {
    let env =
        Env::new("max_parallel = 1\nmax_parallel_commands = 1\nmax_parallel_commands_per_repo = 1");
    add_command(&env, "first", "sleep 30", &["--worktree"]);
    add_command(&env, "second", "sleep 30", &["--worktree"]);
    // The agent slot is free: commands never took it.
    env.add("agent", "sleep 30", &[]);
    env.tick();
    assert_eq!(env.field("first", "status").as_deref(), Some("running"));
    assert_eq!(env.field("second", "status").as_deref(), Some("pending"));
    assert_eq!(env.field("agent", "status").as_deref(), Some("running"));
}

#[test]
fn a_setup_command_prepares_the_worktree_once_and_its_failure_fails_the_task() {
    let env = Env::new("");
    std::fs::write(env.repo.path().join(".env"), "KEY=1").unwrap();
    env.add(
        "prepared",
        "cat .env; cat count; exit 1",
        &[
            "--retries",
            "1",
            "--setup",
            r#"cp "$FURMI_REPO/.env" . && echo ran >> count"#,
        ],
    );
    // Two attempts (it always fails), one setup.
    assert_eq!(env.run_until_archived("prepared"), "failed");
    let count = std::fs::read_to_string(env.worktree("prepared").join("count")).unwrap();
    assert_eq!(count, "ran\n");
    let log = std::fs::read_to_string(env.home.path().join("logs/prepared.1.log")).unwrap();
    assert!(
        log.contains("[furmi] setup:") && log.contains("KEY=1"),
        "{log}"
    );

    env.add(
        "broken",
        "echo never",
        &["--retries", "0", "--setup", "exit 3"],
    );
    assert_eq!(env.run_until_archived("broken"), "failed");
    assert_eq!(env.field("broken", "exit_code").as_deref(), Some("1"));
    let log = std::fs::read_to_string(env.home.path().join("logs/broken.1.log")).unwrap();
    assert!(
        log.contains("setup failed") && !log.contains("never"),
        "{log}"
    );
}

#[test]
fn the_queue_is_held_once_todays_token_budget_is_spent() {
    let env = Env::new("daily_token_budget = 100");
    // An "agent" that reports its usage the way claude's JSON output does.
    env.add(
        "spender",
        r#"echo '{"result":"ok","usage":{"input_tokens":80,"output_tokens":40}}'"#,
        &["--no-worktree"],
    );
    assert_eq!(env.run_until_archived("spender"), "done");
    assert_eq!(env.field("spender", "tokens_in").as_deref(), Some("80"));

    env.add("held", "echo held", &["--no-worktree"]);
    env.tick();
    env.tick();
    assert_eq!(env.field("held", "status").as_deref(), Some("pending"));
    let status = String::from_utf8(env.furmi_ok(&["status"]).stdout).unwrap();
    assert!(status.contains("budget"), "{status}");
}

#[test]
fn on_finish_refuses_to_commit_a_new_secret() {
    let env = Env::new("");
    env.add(
        "leaky",
        "echo SECRET=1 > .env.production; echo code > a.txt",
        &["--on-finish", "commit", "--retries", "0"],
    );
    assert_eq!(env.run_until_archived("leaky"), "failed");
    let file = std::fs::read_to_string(env.task_path("leaky").unwrap()).unwrap();
    assert!(
        file.contains(".env.production (looks like a secret)"),
        "{file}"
    );
    // The work is still there, uncommitted, for someone to look at.
    assert!(env.worktree("leaky").join("a.txt").exists());
    let log = git(&env.worktree("leaky"), &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "{log}");
}
