//! End-to-end tests against the built `furmi` binary.
//!
//! The unit tests under `src/` cover each command's logic directly; these
//! instead go through `Cli::parse` and the real filesystem, to catch
//! problems in argument wiring (flags, conflicts, global `--home`) and in
//! how commands compose through the process boundary (exit codes, stdin,
//! files one command leaves for the next to read).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

mod support;

use support::ChildGuard;

/// A fresh `furmi` invocation against `home`. `$HOME` is also pointed at it, so
/// the global-skill links `furmi init` may touch land inside the temp dir
/// instead of the real user home.
fn furmi(home: &Path) -> Command {
    let mut cmd = Command::new(furmi_bin());
    cmd.env("HOME", home)
        .arg("--home")
        .arg(home)
        .stdin(Stdio::null());
    cmd
}

/// The binary under test. `CARGO_BIN_EXE_furmi` is baked in at compile time,
/// and cargo doesn't rebuild a test just because that path changed, so a test
/// binary built before the checkout moved (it did: see docs/RENAME.md) spawns
/// a path that no longer exists. Fall back to the `furmi` cargo just built
/// next to the deps folder, i.e. `target/debug/deps/<test>` → `target/debug`.
fn furmi_bin() -> std::path::PathBuf {
    let baked = std::path::PathBuf::from(env!("CARGO_BIN_EXE_furmi"));
    if baked.exists() {
        return baked;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("furmi")))
        .filter(|path| path.exists())
        .unwrap_or(baked)
}

fn run(cmd: &mut Command) -> Output {
    cmd.output().expect("spawning furmi")
}

fn ok(out: Output) -> Output {
    assert!(
        out.status.success(),
        "expected success, got {:?}\nstdout: {}\nstderr: {}",
        out.status,
        stdout(&out),
        stderr(&out)
    );
    out
}

fn failed(out: Output) -> Output {
    assert!(
        !out.status.success(),
        "expected failure, got success\nstdout: {}",
        stdout(&out)
    );
    out
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn init(home: &Path) {
    ok(run(furmi(home).args([
        "init",
        "--agent",
        "claude",
        "--no-global-skill",
    ])));
    // These tests drive the dashboard's routes, not its sign-in: the loopback
    // gate has its own tests, which turn it back on.
    trust_local(home, true);
}

/// Sets `[web] trust_local` (a loopback dashboard that asks nobody to sign in).
fn trust_local(home: &Path, trust: bool) {
    let path = home.join("config.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let config = config.replace("\n[web]\ntrust_local = true\n", "");
    let config = if trust {
        format!("{config}\n[web]\ntrust_local = true\n")
    } else {
        config
    };
    std::fs::write(&path, config).unwrap();
}

fn add(home: &Path, repo: &Path, id: &str, prompt: &str) {
    ok(run(furmi(home).args([
        "add",
        "--repo",
        &repo.display().to_string(),
        "--no-worktree",
        "--id",
        id,
        "--prompt",
        prompt,
    ])));
}

#[test]
fn init_creates_the_home_layout() {
    let home = tempfile::tempdir().unwrap();

    let out = ok(run(furmi(home.path()).args([
        "init",
        "--agent",
        "claude",
        "--no-global-skill",
    ])));
    assert!(stdout(&out).contains("wrote"));
    assert!(stdout(&out).contains("initialized"));
    assert!(home.path().join("config.toml").is_file());
    assert!(home.path().join("AGENTS.md").is_file());
    for dir in ["tasks", "schedules", "archive", "logs", "worktrees"] {
        assert!(home.path().join(dir).is_dir(), "missing {dir}/");
    }

    // Re-running keeps the user's config instead of overwriting it.
    let out = ok(run(furmi(home.path()).args([
        "init",
        "--agent",
        "claude",
        "--no-global-skill",
    ])));
    assert!(stdout(&out).contains("kept existing"));
}

#[test]
fn add_ls_and_validate_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    let out = ok(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo.path().display().to_string(),
        "--no-worktree",
        "--id",
        "my-task",
        "--prompt",
        "do the thing",
    ])));
    assert!(stdout(&out).trim_end().ends_with("my-task.md"));

    let out = ok(run(furmi(home.path()).arg("ls")));
    let listing = stdout(&out);
    assert!(listing.contains("my-task"));
    assert!(listing.contains("pending"));

    let out = ok(run(furmi(home.path()).arg("validate")));
    let report = stdout(&out);
    assert!(report.contains("ok"));
    assert!(report.contains("my-task.md"));
    assert!(report.contains("0 with errors"), "{report}");
}

#[test]
fn a_task_can_carry_a_one_line_title() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let task_file = home.path().join("tasks/titled.md");

    ok(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo.path().display().to_string(),
        "--no-worktree",
        "--id",
        "titled",
        "--title",
        "Fix the login redirect",
        "--prompt",
        "Fix the redirect loop after login.\n\nThe cookie expires too early.",
    ])));
    let text = std::fs::read_to_string(&task_file).unwrap();
    assert!(text.contains("title: Fix the login redirect\n"), "{text}");

    // `furmi ls` has a column for it, and shows it.
    let listing = stdout(&ok(run(furmi(home.path()).arg("ls"))));
    assert!(listing.contains("TITLE"), "{listing}");
    assert!(listing.contains("Fix the login redirect"), "{listing}");
    ok(run(furmi(home.path()).args(["validate"])));

    // Changing it later, for any task, waiting or finished.
    ok(run(furmi(home.path()).args([
        "title",
        "titled",
        "A shorter title",
    ])));
    let text = std::fs::read_to_string(&task_file).unwrap();
    assert!(text.contains("title: A shorter title\n"), "{text}");

    // An empty one clears the field: the prompt's first line is shown instead.
    ok(run(furmi(home.path()).args(["title", "titled", ""])));
    let text = std::fs::read_to_string(&task_file).unwrap();
    assert!(!text.contains("title:"), "{text}");
    let listing = stdout(&ok(run(furmi(home.path()).arg("ls"))));
    assert!(
        listing.contains("Fix the redirect loop after login."),
        "{listing}"
    );

    // No such task, and a title that is not one short line.
    let out = failed(run(furmi(home.path()).args(["title", "nope", "Fine"])));
    assert!(stderr(&out).contains("no task `nope`"), "{}", stderr(&out));
    let long = "x".repeat(121);
    let out = failed(run(furmi(home.path()).args(["title", "titled", &long])));
    assert!(stderr(&out).contains("over the 120"), "{}", stderr(&out));
}

#[test]
fn validate_rejects_a_title_that_is_not_one_short_line() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let path = home.path().join("tasks/titled.md");
    let write = |extra: &str| {
        std::fs::write(
            &path,
            format!(
                "---\nid: titled\nrepo: {}\nworktree: false\n{extra}---\n\nDo it.\n",
                repo.path().display()
            ),
        )
        .unwrap();
    };

    write("title: A short line\n");
    ok(run(furmi(home.path()).args(["validate"])));
    for (extra, says) in [
        ("title: \"\"\n", "`title` is empty"),
        (
            "title: |\n  first line\n  second line\n",
            "`title` must be one line",
        ),
    ] {
        write(extra);
        let out = failed(run(furmi(home.path()).args(["validate"])));
        assert!(stdout(&out).contains(says), "{}", stdout(&out));
    }
}

#[test]
fn add_reads_the_prompt_from_stdin() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    let mut child = furmi(home.path())
        .args([
            "add",
            "--repo",
            &repo.path().display().to_string(),
            "--no-worktree",
            "--id",
            "from-stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"  fix the thing  \n")
        .unwrap();
    let out = ok(child.wait_with_output().unwrap());
    assert!(stdout(&out).trim_end().ends_with("from-stdin.md"));

    let body = std::fs::read_to_string(home.path().join("tasks/from-stdin.md")).unwrap();
    assert!(body.trim_end().ends_with("fix the thing"));
}

#[test]
fn add_rejects_an_empty_prompt() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    let out = failed(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo.path().display().to_string(),
        "--no-worktree",
        "--id",
        "empty",
    ])));
    assert!(stderr(&out).contains("prompt is empty"));
}

#[test]
fn add_run_queues_a_command_task_without_asking_for_a_prompt() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    // Not a git repo, and stdin is closed: neither is a command task's concern.
    ok(run(furmi(home.path()).args([
        "add",
        "--repo",
        repo.path().to_str().unwrap(),
        "--run",
        "make backup && echo done",
    ])));
    let file = home.path().join("tasks/make-backup-echo-done.md");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("run: make backup && echo done"), "{text}");
    assert!(!text.contains("agent:"), "{text}");
    assert!(text.trim_end().ends_with("---"), "no body: {text}");

    ok(run(furmi(home.path()).args(["validate"])));
    let ls = stdout(&ok(run(furmi(home.path()).args(["ls"]))));
    assert!(ls.lines().nth(1).unwrap().contains("command"), "{ls}");
}

#[test]
fn run_refuses_what_only_an_agent_task_has() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let repo = repo.path().to_str().unwrap();

    for extra in [
        &["--prompt", "do it"][..],
        &["a prompt"],
        &["--agent", "claude"],
        &["--model", "m"],
        &["--mode", "headless"],
    ] {
        let out = failed(run(furmi(home.path())
            .args(["add", "--repo", repo, "--run", "make"])
            .args(extra)));
        assert!(stderr(&out).contains("cannot be used with"), "{extra:?}");
    }
}

#[test]
fn validate_rejects_a_command_task_with_an_agent_model_mode_or_prompt() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let write = |extra: &str, body: &str| {
        let path = home.path().join("tasks/cmd.md");
        std::fs::write(
            &path,
            format!(
                "---\nid: cmd\nrepo: {}\nrun: make\n{extra}---\n\n{body}\n",
                repo.path().display()
            ),
        )
        .unwrap();
    };

    write("", "");
    ok(run(furmi(home.path()).args(["validate"])));
    for (extra, body, says) in [
        ("agent: claude\n", "", "`agent` can't be set"),
        ("model: m\n", "", "`model` can't be set"),
        ("mode: headless\n", "", "`mode` can't be set"),
        ("", "Also a prompt", "has no prompt"),
    ] {
        write(extra, body);
        let out = failed(run(furmi(home.path()).args(["validate"])));
        assert!(stdout(&out).contains(says), "{}", stdout(&out));
    }
}

#[test]
fn schedule_add_and_edit_take_a_command() {
    let home = tempfile::tempdir().unwrap();
    // A git repo: the edit below asks for a worktree.
    let repo = git_repo();
    init(home.path());

    ok(run(furmi(home.path()).args([
        "schedule",
        "add",
        "--repo",
        repo.path().to_str().unwrap(),
        "--cron",
        "0 3 * * *",
        "--id",
        "backup",
        "--run",
        "make backup",
    ])));
    let path = home.path().join("schedules/backup.md");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("run: make backup"), "{text}");
    ok(run(furmi(home.path()).args(["validate"])));

    ok(run(furmi(home.path()).args([
        "schedule",
        "edit",
        "backup",
        "--run",
        "make full",
        "--worktree",
    ])));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("run: make full"), "{text}");
    assert!(text.contains("worktree: true"), "{text}");
}

#[test]
fn add_rejects_a_missing_repo() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let out = failed(run(furmi(home.path()).args([
        "add",
        "--repo",
        "/no/such/repo",
        "--no-worktree",
        "--prompt",
        "x",
    ])));
    assert!(stderr(&out).contains("does not exist"));
}

#[test]
fn add_rejects_a_duplicate_id() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "dup", "first");

    let out = failed(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo.path().display().to_string(),
        "--no-worktree",
        "--id",
        "dup",
        "--prompt",
        "second",
    ])));
    assert!(stderr(&out).contains("already exists"));
}

#[test]
fn cancel_then_retry_via_cli() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "t1", "do it");

    ok(run(furmi(home.path()).args(["cancel", "t1"])));
    let archived = stdout(&ok(run(furmi(home.path()).args(["ls", "--archive"]))));
    assert!(archived.contains("t1") && archived.contains("cancelled"));
    let pending = stdout(&ok(run(furmi(home.path()).arg("ls"))));
    assert!(pending.contains("(none)"));

    ok(run(furmi(home.path()).args(["retry", "t1"])));
    let pending = stdout(&ok(run(furmi(home.path()).arg("ls"))));
    assert!(pending.contains("t1") && pending.contains("pending"));
    let archived = stdout(&ok(run(furmi(home.path()).args(["ls", "--archive"]))));
    assert!(archived.contains("(none)"));
}

#[test]
fn logs_reads_a_saved_attempt_via_the_cli() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "t1", "do it");

    let out = failed(run(furmi(home.path()).args(["logs", "t1"])));
    assert!(stderr(&out).contains("hasn't started"));

    // Fake a finished attempt: bump `attempts` on the task file and write
    // the log `furmi run` would have saved.
    let task_path = home.path().join("tasks/t1.md");
    let content = std::fs::read_to_string(&task_path).unwrap();
    std::fs::write(
        &task_path,
        content.replacen("---\n", "---\nattempts: 1\n", 1),
    )
    .unwrap();
    std::fs::write(home.path().join("logs/t1.1.log"), "hello from the agent\n").unwrap();

    let out = stdout(&ok(run(furmi(home.path()).args(["logs", "t1"]))));
    assert_eq!(out, "hello from the agent\n");

    let out = failed(run(furmi(home.path()).args([
        "logs",
        "t1",
        "--attempt",
        "2",
    ])));
    assert!(stderr(&out).contains("1 attempt"));
}

#[test]
fn commands_that_need_existing_state_fail_clearly_before_init() {
    let home = tempfile::tempdir().unwrap();

    let out = failed(run(furmi(home.path()).args(["done", "some-task"])));
    assert!(stderr(&out).contains("not initialized"));
}

#[test]
fn update_refuses_to_replace_an_install_it_did_not_make() {
    // No install receipt: this binary came from `cargo install` or a build, so
    // there is no install to replace and nothing to compare versions against.
    // The test's home has none, and neither may the environment point at one.
    let home = tempfile::tempdir().unwrap();
    for args in [
        vec!["update"],
        vec!["update", "--check"],
        vec!["update", "--to", "0.1.0"],
    ] {
        let out = failed(run(furmi(home.path())
            .args(&args)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("AXOUPDATER_CONFIG_PATH")));
        let err = stderr(&out);
        assert!(
            err.contains("wasn't installed by the release installer"),
            "{}: {err}",
            args.join(" ")
        );
        assert!(
            err.contains("cargo install") && err.contains("/releases"),
            "says what to do instead: {err}"
        );
    }
}

#[test]
fn first_use_sets_everything_up() {
    let home = tempfile::tempdir().unwrap();

    let out = ok(run(furmi(home.path()).arg("ls")));
    assert!(stderr(&out).contains("First run"));
    assert!(!stdout(&out).contains("First run"));
    assert!(home.path().join("config.toml").is_file());
    assert!(home.path().join("tasks").is_dir());

    // The second time it's just the listing.
    let out = ok(run(furmi(home.path()).arg("ls")));
    assert!(!stderr(&out).contains("First run"));
}

/// A throwaway git repository.
fn git_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(repo.path())
        .status()
        .expect("running git");
    assert!(status.success());
    repo
}

#[test]
fn add_needs_no_flags_inside_a_repo() {
    let home = tempfile::tempdir().unwrap();
    let repo = git_repo();
    init(home.path());

    let out = ok(run(furmi(home.path())
        .current_dir(repo.path())
        .args(["add", "Fix the login redirect"])));
    assert!(
        stdout(&out)
            .trim_end()
            .ends_with("fix-the-login-redirect.md")
    );

    let task =
        std::fs::read_to_string(home.path().join("tasks/fix-the-login-redirect.md")).unwrap();
    let repo_name = repo.path().file_name().unwrap().to_str().unwrap();
    assert!(task.contains(repo_name), "{task}");
    assert!(task.contains("Fix the login redirect"));
}

#[test]
fn add_outside_a_repo_says_what_to_do() {
    let home = tempfile::tempdir().unwrap();
    let not_a_repo = tempfile::tempdir().unwrap();
    init(home.path());

    let out = failed(run(furmi(home.path())
        .current_dir(not_a_repo.path())
        .args(["add", "Fix it"])));
    let err = stderr(&out);
    assert!(err.contains("isn't inside a git repository"), "{err}");
    assert!(err.contains("--repo"), "{err}");
}

#[test]
fn the_prompt_is_positional_or_a_flag_but_not_both() {
    let home = tempfile::tempdir().unwrap();
    let repo = git_repo();
    init(home.path());

    ok(run(furmi(home.path())
        .current_dir(repo.path())
        .args(["add", "--prompt", "via flag", "--id", "flagged"])));
    failed(run(furmi(home.path()).current_dir(repo.path()).args([
        "add",
        "positional",
        "--prompt",
        "and flag",
    ])));
}

#[test]
fn bare_furmi_explains_how_to_start() {
    let home = tempfile::tempdir().unwrap();

    let out = stdout(&ok(run(&mut furmi(home.path()))));
    assert!(out.contains("furmi add"), "{out}");
    assert!(out.contains("furmi start"), "{out}");
    // It only explains: nothing gets created.
    assert!(!home.path().join("tasks").exists());

    init(home.path());
    let out = stdout(&ok(run(&mut furmi(home.path()))));
    assert!(out.contains("runner"), "{out}");
    assert!(out.contains("furmi start"), "{out}");
}

#[test]
fn ls_watch_refreshes_until_killed() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "watched", "do it");

    let mut child = furmi(home.path())
        .args(["ls", "--watch", "--interval", "20ms"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    child.kill().unwrap();
    let out = child.wait_with_output().unwrap();

    let text = stdout(&out);
    assert!(
        text.matches("watched").count() >= 2,
        "expected multiple refreshes, got:\n{text}"
    );
    assert!(text.contains("\x1B[2J\x1B[H"));
}

/// A raw HTTP request over TCP (no HTTP client dependency). `ip` is where to
/// connect; `host` is the Host header sent. Retries the connection until the
/// server is up, and panics if it never comes up within a few seconds.
fn http_at(
    ip: &str,
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> String {
    use std::io::Read as _;
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpStream::connect((ip, port)) {
            Ok(mut stream) => {
                let mut req = format!(
                    "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    req.push_str(&format!("{k}: {v}\r\n"));
                }
                write!(stream, "{req}\r\n{body}").unwrap();
                let mut resp = String::new();
                stream.read_to_string(&mut resp).unwrap();
                return resp;
            }
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => panic!("could not connect to {ip}:{port}: {e}"),
        }
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> String {
    http_at("127.0.0.1", port, method, path, host, headers, body)
}

fn http_get(port: u16, path: &str) -> String {
    http(port, "GET", path, "127.0.0.1", &[], "")
}

/// A POST as the dashboard page itself would send it.
fn http_post(port: u16, token: &str, path: &str, body: &str) -> String {
    http(
        port,
        "POST",
        path,
        &format!("127.0.0.1:{port}"),
        &[
            ("X-Furmi-Token", token),
            ("Origin", &format!("http://127.0.0.1:{port}")),
            ("Content-Type", "application/json"),
        ],
        body,
    )
}

/// The per-run token `furmi web` embeds in the dashboard page.
fn page_token(port: u16) -> String {
    let index = http_get(port, "/");
    let marker = "name=\"furmi-token\" content=\"";
    let start = index.find(marker).expect("token meta tag") + marker.len();
    index[start..start + 32].to_string()
}

#[test]
fn web_actions_mutate_tasks_through_the_api() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");

    let port = 18338u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port); // also waits for the server to come up

    let cancel = http_post(port, &token, "/api/tasks/w1/cancel", "");
    assert!(cancel.starts_with("HTTP/1.1 200"), "{cancel}");
    assert!(cancel.contains("\"ok\":true"));

    let state = http_get(port, "/api/state");
    assert!(state.contains("\"cancelled\":1"));
    assert!(state.contains("\"pending\":0"));

    let retry = http_post(port, &token, "/api/tasks/w1/retry", "");
    assert!(retry.starts_with("HTTP/1.1 200"), "{retry}");
    let state = http_get(port, "/api/state");
    assert!(state.contains("\"pending\":1"));

    let bad = http_post(port, &token, "/api/tasks/w1/fail", "");
    assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");
    assert!(bad.contains("\"error\""));

    let logs = http_get(port, "/api/tasks/w1/logs");
    assert!(logs.starts_with("HTTP/1.1 404"), "{logs}");
    assert!(logs.contains("hasn't started"));

    child.kill().unwrap();
    child.wait().unwrap();
}

/// A stand-in for `ssh` in a test: `furmi` runs this instead (through
/// `FURMI_SSH`) and it answers what `furmi node call` on another machine would
/// print, marker included.
const FAKE_NODE_SSH: &str = r#"#!/bin/sh
case "$*" in
  *"/logs"*)
    printf '\001furmi 200\n%s' '{"log":"hello-from-the-other-machine\n","truncated":false}'
    ;;
  *"/api/state"*)
    printf '\001furmi 200\n%s' '{"counts":{"done":1},"queue":[],"running":[],"archive":[{"id":"demo-task"}],"schedules":[]}'
    ;;
  *)
    printf '\001furmi 404\n%s' '{"error":"not here"}'
    ;;
esac
"#;

#[test]
fn another_machines_log_stream_is_served_from_that_machine() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let ssh = home.path().join("fake-ssh");
    std::fs::write(&ssh, FAKE_NODE_SSH).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        home.path().join("nodes.toml"),
        "[[node]]\nname = \"box\"\nssh = \"box\"\n",
    )
    .unwrap();

    let port = 18350u16;
    let mut child = furmi(home.path())
        .env("FURMI_SSH", &ssh)
        .args(["web", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _token = page_token(port); // also waits for the server to come up

    // This used to be answered here, with "invalid id `demo-task@box`": the
    // node's own logs endpoint is what has the log.
    let stream = http_get(port, "/api/tasks/demo-task%40box/logs/stream?tail=1000");

    assert!(stream.starts_with("HTTP/1.1 200"), "{stream}");
    assert!(stream.contains("hello-from-the-other-machine"), "{stream}");
    assert!(stream.contains("event: end"), "{stream}");
    assert!(!stream.contains("invalid id"), "{stream}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_refuses_cross_site_and_rebound_requests() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");

    let port = 18339u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);
    let path = "/api/tasks/w1/cancel";
    let own_host = format!("127.0.0.1:{port}");

    // A page on another site: no token it could have read.
    let forged = http(
        port,
        "POST",
        path,
        &own_host,
        &[("Origin", "http://evil.example")],
        "",
    );
    assert!(forged.starts_with("HTTP/1.1 403"), "{forged}");
    // Right token but a foreign Origin.
    let origin = http(
        port,
        "POST",
        path,
        &own_host,
        &[("X-Furmi-Token", &token), ("Origin", "http://evil.example")],
        "",
    );
    assert!(origin.starts_with("HTTP/1.1 403"), "{origin}");
    // Wrong token.
    let wrong = http(
        port,
        "POST",
        path,
        &own_host,
        &[("X-Furmi-Token", "nope")],
        "",
    );
    assert!(wrong.starts_with("HTTP/1.1 403"), "{wrong}");
    // DNS rebinding: the browser sends the attacker's hostname.
    let rebound = http(port, "GET", "/api/state", "evil.example", &[], "");
    assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");
    let rebound_page = http(port, "GET", "/", &format!("evil.example:{port}"), &[], "");
    assert!(rebound_page.starts_with("HTTP/1.1 403"), "{rebound_page}");
    assert!(!rebound_page.contains(&token));

    // None of that touched the task.
    let state = http_get(port, "/api/state");
    assert!(state.contains("\"pending\":1"), "{state}");
    // The real thing still works.
    let ok = http_post(port, &token, path, "");
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");

    child.kill().unwrap();
    child.wait().unwrap();
}

/// The raw HTTP helper talks to `127.0.0.1`; the remote-mode test binds the
/// real listener on `0.0.0.0` — an address that is *not* a "loopback name",
/// so `furmi web` runs it in serving-other-machines mode — and connects through
/// `127.0.0.1`, which every platform routes, so the test can exercise every
/// gate without a second machine. (`127.0.0.2`, an earlier attempt at a
/// local-but-unloopback address, is routed on Linux but not on macOS.)
const TEST_TOKEN: &str = "d3adb33fc0ffeecad3adb33fc0ffeeca";

/// Duplicated token-file plumbing has one home: write `TEST_TOKEN` to a
/// 0600 file a test can point `--token-file` at.
fn write_token_file(home: &Path) -> std::path::PathBuf {
    let token_file = home.join("web-token");
    let mut file = std::fs::File::create(&token_file).unwrap();
    writeln!(file, "{TEST_TOKEN}").unwrap();
    let mut perms = std::fs::metadata(&token_file).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o600);
    std::fs::set_permissions(&token_file, perms).unwrap();
    token_file
}

/// What `furmi web --setup` saves is all a plain `furmi web` needs: no flags,
/// no questions, and the same gates as the flags would have set up.
#[test]
fn web_follows_the_web_section_in_config() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");

    let token_file = write_token_file(home.path());
    let port = 18444u16;
    let config_path = home.path().join("config.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(
        &config_path,
        format!(
            "{config}\nlisten = \"0.0.0.0:{port}\"\nallowed_hosts = [\"toolnet.example\"]\n\
             token_file = \"{}\"\n",
            token_file.display()
        ),
    )
    .unwrap();

    let mut child = furmi(home.path())
        .args(["web", "--no-open"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Serving other machines, gated exactly as with the flags.
    let page = http_at(
        "127.0.0.1",
        port,
        "GET",
        &format!("/?token={TEST_TOKEN}"),
        "toolnet.example",
        &[],
        "",
    );
    // The token is traded for a session and the browser sent on without it.
    assert!(page.starts_with("HTTP/1.1 303"), "{page}");
    let denied = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example",
        &[],
        "",
    );
    assert!(denied.starts_with("HTTP/1.1 401"), "{denied}");
    // ...and a Host outside the saved list is still refused.
    let rebound = http_at("127.0.0.1", port, "GET", "/", "evil.example", &[], "");
    assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");

    child.kill().unwrap();
    child.wait().unwrap();
}

/// `--allowed-host '*'`: the address is served under whatever name a browser
/// happens to use, and the token is still what gates it.
#[test]
fn web_can_serve_any_host_when_asked_to() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");
    let token_file = write_token_file(home.path());
    let port = 18446u16;

    let mut child = furmi(home.path())
        .args([
            "web",
            "--no-open",
            "--listen",
            &format!("0.0.0.0:{port}"),
            "--token-file",
            &token_file.display().to_string(),
            "--allowed-host",
            "*",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Whatever name the browser sends is accepted...
    for host in [
        "box.ts.net",
        &format!("100.64.0.10:{port}"),
        "ledger.internal",
    ] {
        let denied = http_at("127.0.0.1", port, "GET", "/api/state", host, &[], "");
        assert!(denied.starts_with("HTTP/1.1 401"), "{host}: {denied}");
        let ok = http_at(
            "127.0.0.1",
            port,
            "GET",
            "/api/state",
            host,
            &[("Authorization", &format!("Bearer {TEST_TOKEN}"))],
            "",
        );
        assert!(ok.starts_with("HTTP/1.1 200"), "{host}: {ok}");
    }

    child.kill().unwrap();
    child.wait().unwrap();
}

/// A browser refused for want of the token gets a page it can act on: the box
/// to paste it into, the command that prints it, and no secret in the HTML.
/// A cookie that outlived its session is a different story, and is dropped.
#[test]
fn web_refuses_a_browser_with_a_page_that_says_how_to_get_in() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let token_file = write_token_file(home.path());
    let port = 18448u16;

    let mut child = furmi(home.path())
        .args([
            "web",
            "--no-open",
            "--listen",
            &format!("0.0.0.0:{port}"),
            "--token-file",
            &token_file.display().to_string(),
            "--allowed-host",
            "toolnet.example",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let html = [("Accept", "text/html,application/xhtml+xml")];
    let first = http_at("127.0.0.1", port, "GET", "/", "toolnet.example", &html, "");
    assert!(first.starts_with("HTTP/1.1 401"), "{first}");
    assert!(first.contains("text/html"), "{first}");
    assert!(first.contains("Paste the dashboard token"), "{first}");
    assert!(first.contains("name=\"token\""), "{first}");
    // The command that prints it, on the box serving the page.
    assert!(first.contains("cat ~/web-token"), "{first}");
    // And the one that prints a link, naming this home as it isn't the default.
    assert!(first.contains("--home ~/ open --print"), "{first}");
    // The form posts back to the page that was asked for.
    assert!(first.contains("action=\"/\""), "{first}");
    // Never the secret itself.
    assert!(!first.contains(TEST_TOKEN), "{first}");
    // A dead session is said out loud, and thrown away.
    let expired = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/",
        "toolnet.example",
        &[("Cookie", "furmi_session=gone"), ("Accept", "text/html")],
        "",
    );
    assert!(expired.starts_with("HTTP/1.1 401"), "{expired}");
    assert!(expired.contains("Session expired"), "{expired}");
    assert!(
        expired.contains("furmi_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
        "{expired}"
    );
    // A deep link keeps its place: the form posts back to that page.
    let deep = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/tasks/w1",
        "toolnet.example",
        &html,
        "",
    );
    assert!(deep.contains("action=\"/tasks/w1\""), "{deep}");
    // Asking for a name the dashboard doesn't answer to lists the ones it does.
    let wrong_host = http_at("127.0.0.1", port, "GET", "/", "evil.example", &html, "");
    assert!(wrong_host.starts_with("HTTP/1.1 403"), "{wrong_host}");
    assert!(wrong_host.contains("evil.example"), "{wrong_host}");
    assert!(wrong_host.contains("toolnet.example"), "{wrong_host}");
    assert!(!wrong_host.contains(TEST_TOKEN), "{wrong_host}");
    // A CLI (no `text/html` in Accept) still gets the line it can read.
    let plain = http_at("127.0.0.1", port, "GET", "/", "toolnet.example", &[], "");
    assert!(plain.starts_with("HTTP/1.1 401"), "{plain}");
    assert!(plain.contains("unauthorized"), "{plain}");
    // (The page's artwork is served without a session too, so the refusal can
    // be decorated; `web::auth`'s own tests hold that line.)

    child.kill().unwrap();
    child.wait().unwrap();
}

/// The three ways in that save pasting the token again: `open --print`, a
/// browser that asks to stay signed in, and a link that adds a device.
#[test]
fn web_remote_remembers_a_browser_and_adds_devices_by_link() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let token_file = write_token_file(home.path());
    let port = 18449u16;
    let host = format!("toolnet.example:{port}");
    let serve = || {
        furmi(home.path())
            .args(["web", "--no-open", "--listen", &format!("0.0.0.0:{port}")])
            .arg("--token-file")
            .arg(&token_file)
            .args(["--allowed-host", "toolnet.example"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut child = serve();
    let form = [("Content-Type", "application/x-www-form-urlencoded")];
    let post = |path: &str, body: &str| http(port, "POST", path, &host, &form, body);
    let state = |cookie: &str| http(port, "GET", "/api/state", &host, &[("Cookie", cookie)], "");
    let session = |response: &str| cookie_of(response, "furmi_session").expect("a session cookie");

    let short = post("/", &format!("token={TEST_TOKEN}"));
    assert!(short.contains("Max-Age=900"), "{short}");
    let kept = post(
        "/",
        &format!("username=furmi+dashboard&token={TEST_TOKEN}&remember=1"),
    );
    assert!(kept.contains("Max-Age=2592000"), "{kept}");
    let (short, kept) = (session(&short), session(&kept));

    // The link `open --print` gives is the one this dashboard answers to.
    let printed = ok(run(furmi(home.path()).args(["open", "--print"])));
    assert_eq!(
        stdout(&printed).trim(),
        format!("http://{host}/?token={TEST_TOKEN}")
    );
    // Without --print the token stays off the terminal.
    let told = ok(run(furmi(home.path()).arg("open")));
    assert!(!stdout(&told).contains(TEST_TOKEN), "{}", stdout(&told));

    // A signed-in page makes a device link, with the token it was served.
    let invite = |cookie: &str| {
        let page = http(port, "GET", "/", &host, &[("Cookie", cookie)], "");
        let marker = "name=\"furmi-token\" content=\"";
        let start = page.find(marker).expect("token meta tag") + marker.len();
        let made = http(
            port,
            "POST",
            "/api/session/invite",
            &host,
            &[
                ("Cookie", cookie),
                ("X-Furmi-Token", &page[start..start + 32]),
            ],
            "{}",
        );
        assert!(made.starts_with("HTTP/1.1 200"), "{made}");
        assert!(!made.contains(TEST_TOKEN), "{made}");
        let json: serde_json::Value =
            serde_json::from_str(made.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert!(json["qr"].as_str().unwrap().contains("<svg"), "{json}");
        let url = json["url"].as_str().unwrap();
        let code = url
            .strip_prefix(&format!("http://{host}/?pair="))
            .unwrap_or_else(|| panic!("{url}"));
        (code.to_string(), json["may_remember"] == true)
    };
    // Nobody without a session gets one.
    let anonymous = post("/api/session/invite", "{}");
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");

    // A short session's link makes a short session, whatever the form asks.
    let (code, may_remember) = invite(&short);
    assert!(!may_remember);
    let html = [("Accept", "text/html")];
    let path = format!("/?pair={code}");
    // Opening it (twice, as a link preview would) doesn't use it up.
    for _ in 0..2 {
        let opened = http(port, "GET", &path, &host, &html, "");
        assert!(opened.contains("Sign in this device"), "{opened}");
        assert!(!opened.contains("furmi_session="), "{opened}");
    }
    let joined = post("/", &format!("pair={code}&remember=1"));
    assert!(joined.starts_with("HTTP/1.1 303"), "{joined}");
    assert!(joined.contains("Max-Age=900"), "{joined}");
    assert!(state(&session(&joined)).starts_with("HTTP/1.1 200"));
    let again = post("/", &format!("pair={code}"));
    assert!(again.starts_with("HTTP/1.1 401"), "{again}");
    assert!(again.contains("no longer works"), "{again}");

    // A remembered session's link can be remembered too.
    let (code, may_remember) = invite(&kept);
    assert!(may_remember);
    let joined = post("/", &format!("pair={code}&remember=1"));
    assert!(joined.contains("Max-Age=2592000"), "{joined}");

    // A restart keeps the remembered browser and drops the short one.
    child.kill().unwrap();
    child.wait().unwrap();
    let mut child = serve();
    let after = state(&kept);
    assert!(after.starts_with("HTTP/1.1 200"), "{after}");
    assert!(state(&short).starts_with("HTTP/1.1 401"));

    // A new token ends it.
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::write(&token_file, "a-different-token-of-decent-length\n").unwrap();
    let mut child = serve();
    let rotated = state(&kept);
    assert!(rotated.starts_with("HTTP/1.1 401"), "{rotated}");

    child.kill().unwrap();
    child.wait().unwrap();
}

/// A second `furmi web` on a busy address doesn't just fail: it knows whose
/// dashboard holds it, says so, and takes over when told to.
#[test]
fn web_takes_over_an_address_its_own_dashboard_holds() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let port = 18445u16;
    let port_arg = port.to_string();

    let mut first = furmi(home.path())
        .args(["web", "--no-open", "--port", &port_arg])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let page = http_get(port, "/");
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");

    // No terminal to ask, so the second one explains, naming the dashboard and
    // how to take over.
    let out = run(furmi(home.path()).args(["web", "--no-open", "--port", &port_arg]));
    assert!(!out.status.success(), "should have refused");
    let err = stderr(&out);
    assert!(err.contains("--replace"), "{err}");
    assert!(err.contains(&format!("pid {}", first.id())), "{err}");

    // With --replace it stops the first and serves instead.
    let mut second = furmi(home.path())
        .args(["web", "--no-open", "--replace", "--port", &port_arg])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let page = http_get(port, "/");
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    // The dashboard it replaced is gone, not merely unbound.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if first.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the first dashboard is still running"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    second.kill().unwrap();
    second.wait().unwrap();
}

#[test]
fn web_refuses_a_non_loopback_listen_without_a_token() {
    let home = tempfile::tempdir().unwrap();

    // No token: it must not start, and it must say why.
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--listen", "127.0.0.2:18442"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "still running: the server should refuse to start"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(!status.success(), "should exit non-zero");
    let err = String::from_utf8_lossy(&child.wait_with_output().unwrap().stderr).into_owned();
    assert!(err.contains("--token-file"), "{err}");
    assert!(err.contains("token"), "{err}");
    assert!(err.contains("--setup"), "{err}");

    // A token but no allowlist: same refusal, for the Host header's sake.
    let token_file = write_token_file(home.path());

    let out = run(furmi(home.path()).args([
        "web",
        "--no-open",
        "--listen",
        "127.0.0.2:18442",
        "--token-file",
        &token_file.display().to_string(),
    ]));
    let err = stderr(&out);
    assert!(!out.status.success(), "should exit non-zero");
    assert!(err.contains("--allowed-host"), "{err}");
}

#[test]
fn web_remote_mode_gates_every_route_on_the_bearer_token() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");

    let token_file = write_token_file(home.path());

    let port = 18443u16;
    let mut child = furmi(home.path())
        .args([
            "web",
            "--no-open",
            "--listen",
            &format!("0.0.0.0:{port}"),
            "--token-file",
            &token_file.display().to_string(),
            // A bare entry (any port) and an entry with a port, so both
            // allowlist behaviors get a workout.
            "--allowed-host",
            "toolnet.example",
            "--allowed-host",
            &format!("tools.example:{port}"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // First load: the token in the URL is traded for a session cookie and a
    // redirect to the same page without it.
    let exchange = http_at(
        "127.0.0.1",
        port,
        "GET",
        &format!("/tasks/w1?x=1&token={TEST_TOKEN}"),
        "toolnet.example",
        &[],
        "",
    );
    assert!(exchange.starts_with("HTTP/1.1 303"), "{exchange}");
    assert!(exchange.ends_with("\r\n\r\n"), "bodyless: {exchange}");
    assert!(
        exchange.contains("Location: /tasks/w1?x=1\r\n"),
        "{exchange}"
    );
    assert!(
        !exchange.contains(&format!("furmi_token={TEST_TOKEN}")),
        "{exchange}"
    );
    assert!(exchange.contains("HttpOnly"), "{exchange}");
    assert!(exchange.contains("SameSite=Strict"), "{exchange}");
    assert!(exchange.contains("Max-Age=900"), "{exchange}");
    assert!(!exchange.contains("Secure"), "{exchange}");
    let session = exchange
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: furmi_session="))
        .and_then(|v| v.split(';').next())
        .unwrap_or_else(|| panic!("no session cookie: {exchange}"))
        .to_string();
    assert_ne!(session, TEST_TOKEN);
    let cookie = format!("other=1; furmi_session={session}");
    // Behind a TLS proxy the cookie is Secure.
    let proxied = http_at(
        "127.0.0.1",
        port,
        "GET",
        &format!("/?token={TEST_TOKEN}"),
        "toolnet.example",
        &[("X-Forwarded-Proto", "https")],
        "",
    );
    assert!(proxied.contains("; Secure"), "{proxied}");

    // The redirect target loads on the cookie alone; the page carries the
    // session's own token, never the master one.
    let page = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/tasks/w1?x=1",
        "toolnet.example",
        &[("Cookie", &cookie)],
        "",
    );
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("Furmiculi"));
    assert!(!page.contains(TEST_TOKEN), "{page}");
    // ...which re-arms the cookie, and retires the old 30-day one.
    assert!(page.contains("Set-Cookie: furmi_session="), "{page}");
    assert!(
        page.contains("furmi_token=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
        "{page}"
    );
    let page_token = page
        .lines()
        .find_map(|l| l.split("name=\"furmi-token\" content=\"").nth(1))
        .and_then(|r| r.split('"').next())
        .unwrap_or_else(|| panic!("no page token: {page}"))
        .to_string();
    assert_ne!(page_token, TEST_TOKEN);
    // The page token authorizes a POST made with the cookie...
    let origin = format!("http://toolnet.example:{port}");
    let post = http_at(
        "127.0.0.1",
        port,
        "POST",
        "/api/runner/stop",
        "toolnet.example",
        &[
            ("Cookie", &cookie),
            ("Origin", &origin),
            ("X-Furmi-Token", &page_token),
        ],
        "",
    );
    assert!(!post.starts_with("HTTP/1.1 40"), "{post}");
    // ...but not without it, nor with a made-up one.
    for headers in [
        vec![("Cookie", cookie.as_str()), ("Origin", origin.as_str())],
        vec![
            ("Cookie", cookie.as_str()),
            ("Origin", origin.as_str()),
            ("X-Furmi-Token", "made-up"),
        ],
    ] {
        let post = http_at(
            "127.0.0.1",
            port,
            "POST",
            "/api/runner/stop",
            "toolnet.example",
            &headers,
            "",
        );
        assert!(post.starts_with("HTTP/1.1 403"), "{post}");
    }
    // The old cookie, holding the master token, opens nothing now.
    let legacy = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/",
        "toolnet.example",
        &[("Cookie", &format!("furmi_token={TEST_TOKEN}"))],
        "",
    );
    assert!(legacy.starts_with("HTTP/1.1 401"), "{legacy}");
    let wrong_cookie = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/",
        "toolnet.example",
        &[("Cookie", "furmi_session=not-a-session")],
        "",
    );
    assert!(wrong_cookie.starts_with("HTTP/1.1 401"), "{wrong_cookie}");

    // Without the bearer or a cookie: every route refuses, including one a
    // page visits less.
    for route in [
        "/",
        "/api/state",
        "/api/doctor",
        "/api/agents",
        "/api/tasks/w1",
    ] {
        let denied = http_at("127.0.0.1", port, "GET", route, "toolnet.example", &[], "");
        assert!(denied.starts_with("HTTP/1.1 401"), "{route}: {denied}");
        assert!(!denied.contains(TEST_TOKEN));
    }
    let denied_post = http_at(
        "127.0.0.1",
        port,
        "POST",
        "/api/tasks/w1/cancel",
        "toolnet.example",
        &[
            ("X-Furmi-Token", TEST_TOKEN),
            ("Origin", "http://toolnet.example"),
        ],
        "",
    );
    assert!(denied_post.starts_with("HTTP/1.1 401"), "{denied_post}");

    // A wrong bearer is just as dead.
    let wrong = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example",
        &[("Authorization", "Bearer nope")],
        "",
    );
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");

    let bearer = format!("Bearer {TEST_TOKEN}");

    // A Host off the allowlist: refused even with the right token.
    let bad_host = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "evil.example",
        &[("Authorization", &bearer)],
        "",
    );
    assert!(bad_host.starts_with("HTTP/1.1 403"), "{bad_host}");
    // A bare entry matches any port; a port-bearing entry must match exactly.
    let bare_entry = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example:65000",
        &[("Authorization", &bearer)],
        "",
    );
    assert!(bare_entry.starts_with("HTTP/1.1 200"), "{bare_entry}");
    let port_mismatch = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "tools.example:1",
        &[("Authorization", &bearer)],
        "",
    );
    assert!(port_mismatch.starts_with("HTTP/1.1 403"), "{port_mismatch}");

    // With the right bearer and Host, every route works.
    let state = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example",
        &[("Authorization", &bearer)],
        "",
    );
    assert!(state.starts_with("HTTP/1.1 200"), "{state}");
    assert!(state.contains("\"w1\""));
    assert!(state.contains("\"pending\":1"));
    for route in ["/", "/api/doctor", "/api/agents", "/api/tasks/w1"] {
        let got = http_at(
            "127.0.0.1",
            port,
            "GET",
            route,
            "toolnet.example",
            &[("Authorization", &bearer)],
            "",
        );
        assert!(got.starts_with("HTTP/1.1 200"), "{route}: {got}");
    }

    // The POST checks stay on top of the bearer gate.
    let without_furmi_token = http_at(
        "127.0.0.1",
        port,
        "POST",
        "/api/tasks/w1/cancel",
        "toolnet.example",
        &[
            ("Authorization", &bearer),
            ("Origin", "http://toolnet.example"),
        ],
        "",
    );
    assert!(
        without_furmi_token.starts_with("HTTP/1.1 403"),
        "{without_furmi_token}"
    );
    let foreign_origin = http_at(
        "127.0.0.1",
        port,
        "POST",
        "/api/tasks/w1/cancel",
        "toolnet.example",
        &[
            ("Authorization", &bearer),
            ("X-Furmi-Token", TEST_TOKEN),
            ("Origin", "http://evil.example"),
        ],
        "",
    );
    assert!(
        foreign_origin.starts_with("HTTP/1.1 403"),
        "{foreign_origin}"
    );
    let ok = http_at(
        "127.0.0.1",
        port,
        "POST",
        "/api/tasks/w1/cancel",
        "toolnet.example",
        &[
            ("Authorization", &bearer),
            ("X-Furmi-Token", TEST_TOKEN),
            ("Origin", "http://toolnet.example"),
        ],
        "",
    );
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_survives_a_corrupt_task_file() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");
    std::fs::write(home.path().join("tasks/broken.md"), "not a task").unwrap();

    let port = 18340u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    http_get(port, "/");

    let state = http_get(port, "/api/state");
    assert!(state.starts_with("HTTP/1.1 200"), "{state}");
    assert!(state.contains("\"w1\""));
    assert!(state.contains("broken.md"), "reported as invalid: {state}");
    assert!(state.contains("\"invalid\":1"));

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_serves_the_dashboard_and_state() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "w1", "do it");

    let port = 18337u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let index = http_get(port, "/");
    assert!(index.starts_with("HTTP/1.1 200"));
    assert!(index.contains("Furmiculi"));

    let state = http_get(port, "/api/state");
    assert!(state.starts_with("HTTP/1.1 200"));
    assert!(state.contains("\"w1\""));
    assert!(state.contains("\"pending\":1"));

    let missing = http_get(port, "/nope");
    assert!(missing.starts_with("HTTP/1.1 404"));

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_new_task_form_queues_a_task() {
    let home = tempfile::tempdir().unwrap();
    let repo = git_repo();
    init(home.path());

    let port = 18341u16;
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--port", &port.to_string()])
        .current_dir(repo.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);

    // Started inside a repo, so the form suggests it.
    let repo_name = repo.path().file_name().unwrap().to_str().unwrap();
    let state = http_get(port, "/api/state");
    assert!(state.contains("\"form\""), "{state}");
    assert!(state.contains(repo_name), "{state}");

    let form = serde_json::json!({
        "prompt": "Tidy up the README\n\nMore detail here.",
        "repo": repo.path(),
        "start": "1h",
        "on_finish": "commit",
        "agent": "claude",
    })
    .to_string();
    let made = http_post(port, &token, "/api/tasks", &form);
    assert!(made.starts_with("HTTP/1.1 200"), "{made}");
    assert!(made.contains("\"id\":\"tidy-up-the-readme\""), "{made}");

    let task = std::fs::read_to_string(home.path().join("tasks/tidy-up-the-readme.md")).unwrap();
    assert!(task.contains("on_finish: commit"), "{task}");
    assert!(task.contains("created_by: web"), "{task}");
    assert!(task.contains("scheduled_at"), "{task}");
    assert!(task.contains("More detail here."), "{task}");
    assert!(http_get(port, "/api/state").contains("\"pending\":1"));

    // Mistakes come back as a message the form can show, not a stack trace.
    for (bad, expect) in [
        (
            r#"{"prompt":"  ","repo":"/tmp","agent":"claude"}"#,
            "prompt is empty",
        ),
        (
            r#"{"prompt":"x","repo":"","agent":"claude"}"#,
            "choose the repository",
        ),
        (
            r#"{"prompt":"x","repo":"/no/such/dir","agent":"claude"}"#,
            "does not exist",
        ),
        (
            r#"{"prompt":"x","repo":"/tmp","start":"soonish"}"#,
            "can't start after",
        ),
        (r#"not json"#, "couldn't read the form"),
    ] {
        let out = http_post(port, &token, "/api/tasks", bad);
        assert!(out.starts_with("HTTP/1.1 400"), "{bad}: {out}");
        assert!(out.contains(expect), "{bad}: {out}");
        assert!(!out.contains("invalid task"), "{bad}: {out}");
    }

    // Like every POST, it needs the page's token.
    let out = http(
        port,
        "POST",
        "/api/tasks",
        &format!("127.0.0.1:{port}"),
        &[("Content-Type", "application/json")],
        &form,
    );
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");

    child.kill().unwrap();
    child.wait().unwrap();
}

/// `--detach` re-runs the command in a child whose argv is the dashboard's for
/// as long as it serves, so `--token` there would undo what `--token-file`
/// keeps out of `ps`: the pair is refused before anything is served, pointing
/// at the file. `--token` in the foreground is still the operator's call.
#[test]
fn web_refuses_a_token_on_the_command_line_when_detaching() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    for cmd in ["web", "start"] {
        let out = failed(run(furmi(home.path()).args([
            cmd,
            "--detach",
            "--no-open",
            "--listen",
            "0.0.0.0:18447",
            "--token",
            TEST_TOKEN,
            "--allowed-host",
            "toolnet.example",
        ])));
        let err = stderr(&out);
        assert!(err.contains("--token-file"), "{cmd}: {err}");
        assert!(err.contains("--detach"), "{cmd}: {err}");
        // The refusal names the way out, never the secret.
        assert!(!err.contains(TEST_TOKEN), "{cmd}: {err}");
        assert!(!stdout(&out).contains("Dashboard:"), "{cmd}");
    }
    // Both gave up before forking anything: nothing is serving, nothing was
    // left in a log file.
    assert!(!home.path().join(".web.lock").exists());

    // In the foreground the token on the command line still works.
    let port = 18447u16;
    let mut child = furmi(home.path())
        .args([
            "web",
            "--no-open",
            "--listen",
            &format!("0.0.0.0:{port}"),
            "--token",
            TEST_TOKEN,
            "--allowed-host",
            "toolnet.example",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let page = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example",
        &[("Authorization", &format!("Bearer {TEST_TOKEN}"))],
        "",
    );
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn start_detached_serves_in_the_background_until_stop() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18348u16;
    let port_arg = port.to_string();
    let out = ok(run(
        furmi(home.path()).args(["start", "--detach", "--port", &port_arg])
    ));
    let text = stdout(&out);
    assert!(text.contains("Dashboard: http://127.0.0.1:18348"), "{text}");
    assert!(text.contains("in the background"), "{text}");
    assert!(text.contains("Runner started"), "{text}");

    // The command has returned; the dashboard it left behind still answers.
    assert!(http_get(port, "/api/state").contains("\"alive\":true"));
    let status = wait_for_runner(home.path(), true);
    assert!(status.contains("running (pid"), "{status}");
    assert!(status.contains("dashboard  running (pid"), "{status}");

    // A second one finds the first instead of stacking another.
    let again = stdout(&ok(run(
        furmi(home.path()).args(["start", "--detach", "--port", &port_arg])
    )));
    assert!(again.contains("already serving"), "{again}");

    // `furmi stop` ends the dashboard and the runner it began.
    let stopped = stdout(&ok(run(furmi(home.path()).arg("stop"))));
    assert!(stopped.contains("Stopped the dashboard"), "{stopped}");
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));
}

#[test]
fn start_detached_starts_the_runner_a_serving_dashboard_lacks() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18349u16;
    let port_arg = port.to_string();
    // `furmi web` serves without a runner; `furmi start` on top of it is the
    // natural next move, and used to say "already serving" and do nothing.
    ok(run(
        furmi(home.path()).args(["web", "--detach", "--port", &port_arg])
    ));
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));

    let again = stdout(&ok(run(
        furmi(home.path()).args(["start", "--detach", "--port", &port_arg])
    )));
    assert!(again.contains("already serving"), "{again}");
    assert!(again.contains("Runner started"), "{again}");

    let status = wait_for_runner(home.path(), true);
    assert!(status.contains("running (pid"), "{status}");

    ok(run(furmi(home.path()).arg("stop")));
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));
}

#[test]
fn start_runs_the_runner_and_the_dashboard_together() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18342u16;
    let mut child = furmi(home.path())
        .args(["start", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    page_token(port); // waits for the dashboard

    // The runner comes up a moment after the page does.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        let status = stdout(&ok(run(furmi(home.path()).arg("status"))));
        // The runner's own line: the dashboard's says "running (pid" too.
        if status.contains("runner     running (pid") || std::time::Instant::now() > deadline {
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(status.contains("runner     running (pid"), "{status}");
    assert!(http_get(port, "/api/state").contains("\"alive\":true"));

    // Ctrl-C reaches both in a terminal; here, stop each by hand.
    let runner_pid = wait_for_new_pid(home.path(), "runner", "");
    child.kill().unwrap();
    child.wait().unwrap();
    // Checked: nothing else would stop a runner this misses.
    let killed = Command::new("kill").arg(runner_pid).status().unwrap();
    assert!(killed.success(), "{killed}");
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));
}

/// The heartbeat (`runner.json`) is first written after a runner's first pass,
/// so until then it is missing, or still the previous runner's. The pid has to
/// come from the lock the live one holds.
#[test]
fn status_gives_the_pid_of_the_runner_holding_the_lock() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    // A runner that has claimed the home and not finished a pass yet.
    let mut lock = std::fs::File::create(home.path().join(".runner.lock")).unwrap();
    lock.try_lock().unwrap();
    std::io::Write::write_all(&mut lock, b"4242").unwrap();

    assert_eq!(status_pid(home.path(), "runner").as_deref(), Some("4242"));

    std::fs::write(
        home.path().join("runner.json"),
        r#"{"pid":1111,"started_at":"2026-01-01T00:00:00+00:00","last_tick_at":null}"#,
    )
    .unwrap();
    assert_eq!(status_pid(home.path(), "runner").as_deref(), Some("4242"));
    let json = stdout(&ok(run(furmi(home.path()).args(["status", "--json"]))));
    assert!(json.contains("\"pid\": 4242"), "{json}");
    assert!(!json.contains("1111"), "{json}");
}

/// Waits until `furmi status` reports the runner as `up` (or not), up to five
/// seconds.
fn wait_for_runner(home: &Path, up: bool) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let status = stdout(&ok(run(furmi(home).arg("status"))));
        if status.contains("running (pid") == up || std::time::Instant::now() > deadline {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The pid `furmi status` gives on the line starting with `what`, if it says
/// that one is running.
fn status_pid(home: &Path, what: &str) -> Option<String> {
    let status = stdout(&ok(run(furmi(home).arg("status"))));
    let line = status.lines().find(|l| l.starts_with(what))?;
    let (_, rest) = line.split_once("running (pid ")?;
    Some(rest.split(')').next()?.to_string())
}

/// Waits for `furmi status` to report a `what` other than `old`, and returns it.
fn wait_for_new_pid(home: &Path, what: &str, old: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match status_pid(home, what) {
            Some(pid) if pid != old => return pid,
            _ if std::time::Instant::now() > deadline => {
                panic!("no new {what} replaced pid {old}")
            }
            _ => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}

#[test]
fn restart_with_nothing_running_says_how_to_start() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let out = stdout(&ok(run(furmi(home.path()).arg("restart"))));
    assert!(out.contains("Nothing is running"), "{out}");
    assert!(status_pid(home.path(), "dashboard").is_none());
}

#[test]
fn restart_replaces_the_dashboard_and_the_runner_on_the_same_port() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18351u16;
    ok(run(furmi(home.path()).args([
        "start",
        "--detach",
        "--port",
        &port.to_string(),
    ])));
    let status = wait_for_runner(home.path(), true);
    // Each says which version it is running, and it is this one.
    let version = format!("[furmi {}]", env!("CARGO_PKG_VERSION"));
    assert_eq!(status.matches(&version).count(), 2, "{status}");
    let dashboard = status_pid(home.path(), "dashboard").unwrap();
    let runner = wait_for_new_pid(home.path(), "runner", "");

    let out = stdout(&ok(run(furmi(home.path()).arg("restart"))));
    assert!(out.contains("Stopped the dashboard"), "{out}");

    assert_ne!(
        wait_for_new_pid(home.path(), "dashboard", &dashboard),
        dashboard
    );
    assert_ne!(wait_for_new_pid(home.path(), "runner", &runner), runner);
    let state = http_get(port, "/api/state");
    assert!(
        state.contains(&format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION"))),
        "{state}"
    );

    ok(run(furmi(home.path()).arg("stop")));
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));
}

#[test]
fn restart_keeps_the_start_flags_but_not_the_token() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let token_file = write_token_file(home.path());

    let port = 18352u16;
    // `furmi web` began no runner, so a restart mustn't begin one either.
    ok(run(furmi(home.path()).args([
        "web",
        "--detach",
        "--listen",
        &format!("0.0.0.0:{port}"),
        "--token-file",
        token_file.to_str().unwrap(),
        "--allowed-host",
        "toolnet.example",
    ])));
    let dashboard = status_pid(home.path(), "dashboard").unwrap();
    let lock = std::fs::read_to_string(home.path().join(".web.lock")).unwrap();
    assert!(lock.contains("toolnet.example"), "{lock}");
    assert!(!lock.contains(TEST_TOKEN), "{lock}");

    ok(run(furmi(home.path()).arg("restart")));
    wait_for_new_pid(home.path(), "dashboard", &dashboard);

    // Same address, same allowed host, same token.
    let page = http_at(
        "127.0.0.1",
        port,
        "GET",
        "/api/state",
        "toolnet.example",
        &[("Authorization", &format!("Bearer {TEST_TOKEN}"))],
        "",
    );
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(status_pid(home.path(), "runner").is_none());

    ok(run(furmi(home.path()).arg("stop")));
}

#[test]
fn restart_refuses_a_dashboard_it_cant_start_again_and_leaves_it_serving() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18353u16;
    let mut child = furmi(home.path())
        .args([
            "web",
            "--no-open",
            "--listen",
            &format!("0.0.0.0:{port}"),
            "--token",
            TEST_TOKEN,
            "--allowed-host",
            "toolnet.example",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let get = || {
        http_at(
            "127.0.0.1",
            port,
            "GET",
            "/api/state",
            "toolnet.example",
            &[("Authorization", &format!("Bearer {TEST_TOKEN}"))],
            "",
        )
    };
    assert!(get().starts_with("HTTP/1.1 200"));

    let err = stderr(&failed(run(furmi(home.path()).arg("restart"))));
    assert!(err.contains("--token-file"), "{err}");
    assert!(!err.contains(TEST_TOKEN), "{err}");
    assert!(get().starts_with("HTTP/1.1 200"));
    assert!(child.try_wait().unwrap().is_none(), "the dashboard stopped");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn stop_stops_a_runner_and_is_calm_when_there_is_none() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let out = stdout(&ok(run(furmi(home.path()).arg("stop"))));
    assert!(out.contains("isn't running"), "{out}");

    // A runner as `furmi run` would leave it, in the background. The guard
    // kills it if an assertion below panics before `furmi stop` does.
    let mut runner = ChildGuard::spawn(
        furmi(home.path())
            .arg("run")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .unwrap();
    assert!(wait_for_runner(home.path(), true).contains("running (pid"));

    let out = stdout(&ok(run(furmi(home.path()).arg("stop"))));
    assert!(out.contains("Stopped the runner"), "{out}");
    runner.wait().unwrap(); // it really exited
    assert!(wait_for_runner(home.path(), false).contains("NOT running"));

    let out = stdout(&ok(run(furmi(home.path()).arg("stop"))));
    assert!(out.contains("isn't running"), "{out}");
}

#[test]
fn web_can_start_and_stop_the_runner_and_run_the_setup_check() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18343u16;
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);
    assert!(http_get(port, "/api/state").contains("\"alive\":false"));

    let started = http_post(port, &token, "/api/runner/start", "");
    assert!(started.starts_with("HTTP/1.1 200"), "{started}");
    assert!(started.contains("\"started\":true"), "{started}");
    assert!(http_get(port, "/api/state").contains("\"alive\":true"));
    // Pressing it again is harmless.
    let again = http_post(port, &token, "/api/runner/start", "");
    assert!(again.contains("\"started\":false"), "{again}");

    let stopped = http_post(port, &token, "/api/runner/stop", "");
    assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
    assert!(http_get(port, "/api/state").contains("\"alive\":false"));

    // Same token rule as every other POST.
    let no_token = http(
        port,
        "POST",
        "/api/runner/start",
        &format!("127.0.0.1:{port}"),
        &[],
        "",
    );
    assert!(no_token.starts_with("HTTP/1.1 403"), "{no_token}");

    let doctor = http_get(port, "/api/doctor");
    assert!(doctor.starts_with("HTTP/1.1 200"), "{doctor}");
    assert!(doctor.contains("config.toml is valid"), "{doctor}");
    assert!(doctor.contains("\"level\":\"ok\""), "{doctor}");
    // Whether a runner is up is the dashboard's own banner, not a check.
    assert!(!doctor.contains("runner"), "{doctor}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_edits_waiting_tasks_and_refuses_started_ones() {
    let home = tempfile::tempdir().unwrap();
    let repo = git_repo();
    init(home.path());
    add(home.path(), repo.path(), "w1", "first draft");

    let port = 18344u16;
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);

    let detail = http_get(port, "/api/tasks/w1");
    assert!(detail.starts_with("HTTP/1.1 200"), "{detail}");
    assert!(detail.contains("first draft"), "{detail}");
    assert!(detail.contains("\"on_finish\":\"none\""), "{detail}");

    let form = serde_json::json!({
        "prompt": "second draft",
        "repo": repo.path(),
        "start": "2h",
        "on_finish": "push",
    })
    .to_string();
    let out = http_post(port, &token, "/api/tasks/w1/edit", &form);
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let task = std::fs::read_to_string(home.path().join("tasks/w1.md")).unwrap();
    assert!(
        task.contains("second draft") && !task.contains("first draft"),
        "{task}"
    );
    assert!(
        task.contains("on_finish: push") && task.contains("scheduled_at"),
        "{task}"
    );

    // Mistakes are explained, and the file stays as it was.
    let bad = serde_json::json!({ "prompt": "  ", "repo": repo.path() }).to_string();
    let out = http_post(port, &token, "/api/tasks/w1/edit", &bad);
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains("prompt is empty"),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("tasks/w1.md")).unwrap(),
        task
    );

    // Once it's no longer waiting, it can't be edited.
    http_post(port, &token, "/api/tasks/w1/cancel", "");
    let out = http_post(port, &token, "/api/tasks/w1/edit", &form);
    assert!(out.starts_with("HTTP/1.1 400"), "{out}");
    assert!(http_get(port, "/api/tasks/w1").starts_with("HTTP/1.1 404"));

    // Same token rule as everything else that changes things.
    let out = http(
        port,
        "POST",
        "/api/tasks/w1/edit",
        &format!("127.0.0.1:{port}"),
        &[],
        &form,
    );
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_manages_schedules_end_to_end() {
    let home = tempfile::tempdir().unwrap();
    let repo = git_repo();
    init(home.path());

    let port = 18345u16;
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);
    let form = |prompt: &str, cron: &str| {
        serde_json::json!({ "prompt": prompt, "repo": repo.path(), "cron": cron, "on_finish": "pr" })
            .to_string()
    };

    let out = http_post(
        port,
        &token,
        "/api/schedules",
        &form("Update deps\n\nThen test", "0 9 * * 1-5"),
    );
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("\"id\":\"update-deps\""),
        "{out}"
    );
    let file = std::fs::read_to_string(home.path().join("schedules/update-deps.md")).unwrap();
    assert!(
        file.contains("cron: 0 9 * * 1-5") || file.contains("cron: '0 9 * * 1-5'"),
        "{file}"
    );
    assert!(
        file.contains("on_finish: pr") && file.contains("Then test"),
        "{file}"
    );

    let state = http_get(port, "/api/state");
    assert!(state.contains("\"schedules\":1"), "{state}");
    assert!(state.contains("\"summary\":\"Update deps\""), "{state}");
    assert!(state.contains("\"enabled\":true"), "{state}");

    let detail = http_get(port, "/api/schedules/update-deps");
    assert!(
        detail.contains("\"cron\":\"0 9 * * 1-5\"") && detail.contains("Then test"),
        "{detail}"
    );

    let out = http_post(
        port,
        &token,
        "/api/schedules/update-deps/edit",
        &form("Update deps weekly", "0 8 * * 1"),
    );
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(http_get(port, "/api/schedules/update-deps").contains("0 8 * * 1"));

    let out = http_post(
        port,
        &token,
        "/api/schedules/update-deps/edit",
        &form("x", "every night"),
    );
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains("invalid cron"),
        "{out}"
    );

    http_post(port, &token, "/api/schedules/update-deps/pause", "");
    assert!(http_get(port, "/api/state").contains("\"enabled\":false"));
    http_post(port, &token, "/api/schedules/update-deps/resume", "");
    assert!(http_get(port, "/api/state").contains("\"enabled\":true"));

    let out = http_post(port, &token, "/api/schedules/update-deps/delete", "");
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(!home.path().join("schedules/update-deps.md").exists());
    let out = http_post(port, &token, "/api/schedules/update-deps/delete", "");
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains("no schedule"),
        "{out}"
    );

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_lists_agents_and_sets_the_default() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18346u16;
    let mut child = furmi(home.path())
        .args(["web", "--no-open", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);

    let agents = http_get(port, "/api/agents");
    assert!(agents.starts_with("HTTP/1.1 200"), "{agents}");
    for name in ["claude", "codex", "gemini", "hermes", "opencode", "pi"] {
        assert!(agents.contains(&format!("\"name\":\"{name}\"")), "{agents}");
    }
    assert!(agents.contains("npm install -g @openai/codex"), "{agents}");
    assert!(agents.contains("\"is_default\":true"), "{agents}"); // claude, from init

    let out = http_post(port, &token, "/api/agents/default", r#"{"agent":"codex"}"#);
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(config.contains("agent = \"codex\""), "{config}");
    assert!(!config.contains("agent = \"claude\""), "{config}");

    let out = http_post(
        port,
        &token,
        "/api/agents/default",
        r#"{"agent":"nonesuch"}"#,
    );
    assert!(
        out.starts_with("HTTP/1.1 400") && out.contains("unknown agent"),
        "{out}"
    );
    let out = http(
        port,
        "POST",
        "/api/agents/default",
        &format!("127.0.0.1:{port}"),
        &[],
        r#"{"agent":"pi"}"#,
    );
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn furmi_agents_lists_installs_and_picks_the_default() {
    let home = tempfile::tempdir().unwrap();
    // A PATH with nothing on it: no agent is installed.
    let bare = |home: &Path| {
        let mut cmd = furmi(home);
        cmd.env("PATH", "");
        cmd
    };

    let out = stdout(&ok(run(bare(home.path()).arg("agents"))));
    assert!(
        out.contains("AGENT") && out.contains("HOW TO INSTALL"),
        "{out}"
    );
    assert!(
        out.contains("npm install -g @anthropic-ai/claude-code"),
        "{out}"
    );
    assert!(out.contains("not installed"), "{out}");
    assert!(
        out.contains("needs Node.js") || out.contains("it needs Node.js"),
        "{out}"
    );
    // First use set the home up, and found nothing to default to.
    assert!(home.path().join("config.toml").is_file());

    let out = stdout(&ok(run(bare(home.path()).args(["agents", "use", "codex"]))));
    assert!(out.contains("`codex` is now the default"), "{out}");
    assert!(
        out.contains("isn't installed yet") && out.contains("@openai/codex"),
        "{out}"
    );
    let out = stdout(&ok(run(bare(home.path()).arg("agents"))));
    assert!(out.contains("not installed (default)"), "{out}");

    let out = failed(run(bare(home.path()).args(["agents", "use", "nonesuch"])));
    assert!(stderr(&out).contains("unknown agent"), "{}", stderr(&out));
}

#[test]
fn furmi_models_prints_each_agents_list_and_explains_an_empty_one() {
    let home = tempfile::tempdir().unwrap();
    let models = home.path().join("models.txt");
    std::fs::write(&models, "p/one\np/two\n").unwrap();
    // pi and opencode are overridden so the listing never runs a real CLI.
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            r#"[defaults]
agent = "asks"

[agents.asks]
headless = ["cat", "{{prompt}}"]
interactive = ["cat", "{{prompt}}"]
model_args = ["--model", "{{model}}"]
model = "asks/default"
models_cmd = ["cat", "{path}"]

[agents.mute]
headless = ["cat", "{{prompt}}"]
interactive = ["cat", "{{prompt}}"]
models_cmd = ["cat", "{path}"]

[agents.pi]
headless = ["cat", "{{prompt}}"]
interactive = ["cat", "{{prompt}}"]
models_cmd = ["cat", "{path}"]

[agents.opencode]
headless = ["cat", "{{prompt}}"]
interactive = ["cat", "{{prompt}}"]
models_cmd = ["cat", "{path}"]
"#,
            path = models.display()
        ),
    )
    .unwrap();

    // Every configured agent, with the list its CLI named and a reason for
    // the ones that have none.
    let out = stdout(&ok(run(furmi(home.path()).arg("models"))));
    assert!(out.contains("asks") && out.contains("  p/one"), "{out}");
    assert!(out.contains("  p/two"), "{out}");
    assert!(out.contains("asked just now"), "{out}");
    assert!(out.contains("its default is asks/default"), "{out}");
    assert!(out.contains("no `model_args`"), "{out}");
    assert!(
        out.contains("claude") && out.contains("no `models_cmd` in config.toml"),
        "{out}"
    );
    let cache = std::fs::read_to_string(home.path().join("models-cache.json")).unwrap();
    assert!(cache.contains("asks") && cache.contains("p/one"), "{cache}");

    // One agent, from the answer just cached.
    let out = stdout(&ok(run(
        furmi(home.path()).args(["models", "--agent", "asks"])
    )));
    assert!(out.contains("from the cache"), "{out}");
    assert!(out.contains("  p/one"), "{out}");
    assert!(!out.contains("mute"), "{out}");

    let out = failed(run(
        furmi(home.path()).args(["models", "--agent", "nonesuch"])
    ));
    assert!(stderr(&out).contains("unknown agent"), "{}", stderr(&out));
}

#[test]
fn furmi_models_refresh_asks_again_and_rewrites_the_cache() {
    let home = tempfile::tempdir().unwrap();
    let models = home.path().join("models.txt");
    std::fs::write(&models, "p/old\n").unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            r#"[agents.asks]
headless = ["cat", "{{prompt}}"]
interactive = ["cat", "{{prompt}}"]
models_cmd = ["cat", "{path}"]
"#,
            path = models.display()
        ),
    )
    .unwrap();
    let cache = home.path().join("models-cache.json");
    let list = |extra: &[&str]| {
        let mut cmd = furmi(home.path());
        cmd.arg("models").arg("--agent").arg("asks").args(extra);
        stdout(&ok(run(&mut cmd)))
    };

    assert!(list(&[]).contains("  p/old"));
    // The CLI changes its answer; the cached one stands until --refresh.
    std::fs::write(&models, "p/new\n").unwrap();
    let out = list(&[]);
    assert!(
        out.contains("from the cache") && out.contains("  p/old"),
        "{out}"
    );

    let out = list(&["--refresh"]);
    assert!(
        out.contains("asked just now") && out.contains("  p/new"),
        "{out}"
    );
    assert!(!out.contains("p/old"), "{out}");
    let saved = std::fs::read_to_string(&cache).unwrap();
    assert!(
        saved.contains("p/new") && !saved.contains("p/old"),
        "{saved}"
    );
}

/// A stand-in for `ssh` that runs the remote command here, as if the other
/// machine were this one with its own furmi home: it skips ssh's options and
/// the target, then hands the command to `sh`.
fn fake_ssh(dir: &Path, name: &str, peer_home: &Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\ntarget=$1\nshift\n{body}\n"
        )
        .replace("PEER", &peer_home.display().to_string()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn via(home: &Path, ssh: &Path) -> Command {
    let mut cmd = furmi(home);
    let bin = furmi_bin();
    let path = format!(
        "{}:{}",
        bin.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    cmd.env("FURMI_SSH", ssh).env("PATH", path);
    cmd
}

#[test]
fn a_node_is_reached_over_ssh_and_only_saved_when_it_answers() {
    let hub = tempfile::tempdir().unwrap();
    let peer = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    init(hub.path());
    init(peer.path());
    let ssh = fake_ssh(
        tools.path(),
        "ssh",
        peer.path(),
        "FURMI_HOME=PEER exec sh -c \"$1\"",
    );

    let out = ok(run(
        via(hub.path(), &ssh).args(["node", "add", "box", "me@box"])
    ));
    assert!(stdout(&out).contains("added box"), "{}", stdout(&out));
    let out = ok(run(via(hub.path(), &ssh).args(["node", "ls"])));
    assert!(
        stdout(&out).contains("box") && stdout(&out).contains("online"),
        "{}",
        stdout(&out)
    );

    // The peer's own answer, in-process, behind the marker.
    let out = ok(run(via(peer.path(), &ssh).args([
        "node",
        "call",
        "GET",
        "/api/state?local=1",
    ])));
    let text = stdout(&out);
    let (_, rest) = text.split_once("\u{1}furmi ").expect("the marker");
    assert!(rest.starts_with("200\n{"), "{rest}");

    // Nothing a hub can ask for gets past the dashboard's own routes.
    let out = failed(run(via(peer.path(), &ssh).args([
        "node",
        "call",
        "GET",
        "/etc/passwd",
    ])));
    assert!(stderr(&out).contains("isn't something"), "{}", stderr(&out));
    let out = failed(run(via(peer.path(), &ssh).args([
        "node",
        "call",
        "POST",
        "/api/tasks/x%40other/cancel",
    ])));
    assert!(stderr(&out).contains("isn't something"), "{}", stderr(&out));

    // A machine that can't be reached is not saved.
    let down = fake_ssh(
        tools.path(),
        "down",
        peer.path(),
        "echo 'no route' >&2; exit 255",
    );
    let out = failed(run(
        via(hub.path(), &down).args(["node", "add", "gone", "gone"])
    ));
    assert!(stderr(&out).contains("no route"), "{}", stderr(&out));
    let out = ok(run(via(hub.path(), &ssh).args(["node", "ls"])));
    assert!(!stdout(&out).contains("gone"), "{}", stdout(&out));

    // And one without furmi says so.
    let bare = fake_ssh(
        tools.path(),
        "bare",
        peer.path(),
        "echo 'sh: furmi: not found' >&2; exit 127",
    );
    let out = failed(run(
        via(hub.path(), &bare).args(["node", "add", "bare", "bare"])
    ));
    assert!(
        stderr(&out).contains("isn't installed there"),
        "{}",
        stderr(&out)
    );

    ok(run(furmi(hub.path()).args(["node", "rm", "box"])));

    // --furmi says how to start furmi there; this ssh only knows `docker exec`.
    let docker = fake_ssh(
        tools.path(),
        "docker",
        peer.path(),
        "case \"$1\" in *'docker exec -i pod furmi'*) ;; *) echo 'no such container' >&2; exit 1;; esac\n\
         cmd=$(printf '%s' \"$1\" | sed 's/docker exec -i pod //')\nFURMI_HOME=PEER exec sh -c \"$cmd\"",
    );
    let out = failed(run(
        via(hub.path(), &docker).args(["node", "add", "pod", "me@box"])
    ));
    assert!(
        stderr(&out).contains("no such container"),
        "{}",
        stderr(&out)
    );
    ok(run(via(hub.path(), &docker).args([
        "node",
        "add",
        "pod",
        "me@box",
        "--furmi",
        "docker exec -i pod furmi",
    ])));
    let out = ok(run(via(hub.path(), &docker).args(["node", "ls"])));
    assert!(
        stdout(&out).contains("docker exec -i pod furmi") && stdout(&out).contains("online"),
        "{}",
        stdout(&out)
    );

    // A nodes.toml from before ssh nodes is replaced by `add`, not a dead end.
    std::fs::write(
        hub.path().join("nodes.toml"),
        "[[node]]\nname = \"old\"\nurl = \"http://old:7433\"\ntoken = \"t\"\n",
    )
    .unwrap();
    let out = ok(run(
        via(hub.path(), &ssh).args(["node", "add", "box", "me@box"])
    ));
    assert!(stderr(&out).contains("old nodes.toml"), "{}", stderr(&out));
    let out = ok(run(via(hub.path(), &ssh).args(["node", "ls"])));
    assert!(!stdout(&out).contains("old"), "{}", stdout(&out));
}

fn schedule(home: &Path, args: &[&str]) -> Output {
    run(furmi(home).arg("schedule").args(args))
}

#[test]
fn schedule_lifecycle() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let repo = repo.path().display().to_string();
    init(home.path());

    let out = ok(schedule(
        home.path(),
        &[
            "add",
            "--cron",
            "0 2 * * *",
            "--repo",
            &repo,
            "--id",
            "nightly",
            "--no-worktree",
            "--model",
            "m1",
            "--allow-overlap",
            "--prompt",
            "update deps",
        ],
    ));
    let file = home.path().join("schedules/nightly.md");
    assert!(stdout(&out).trim_end().ends_with("nightly.md"));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("allow_overlap: true") && text.contains("model: m1"));

    // A second one with the same id, or an invalid cron, is refused.
    let out = failed(schedule(
        home.path(),
        &[
            "add",
            "--cron",
            "0 3 * * *",
            "--repo",
            &repo,
            "--id",
            "nightly",
            "x",
        ],
    ));
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));
    let out = failed(schedule(
        home.path(),
        &[
            "add",
            "--cron",
            "every night",
            "--repo",
            &repo,
            "--no-worktree",
            "x",
        ],
    ));
    assert!(stderr(&out).contains("invalid cron"), "{}", stderr(&out));

    assert!(stdout(&ok(schedule(home.path(), &["ls"]))).contains("nightly"));

    // Edit changes only what was given; the model stays.
    ok(schedule(
        home.path(),
        &[
            "edit",
            "nightly",
            "--cron",
            "0 4 * * *",
            "--no-allow-overlap",
        ],
    ));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("0 4 * * *") && text.contains("model: m1"));
    assert!(!text.contains("allow_overlap"));
    assert!(text.contains("update deps"));
    failed(schedule(home.path(), &["edit", "nightly"]));
    failed(schedule(
        home.path(),
        &["edit", "nightly", "--cron", "nope"],
    ));

    ok(schedule(home.path(), &["pause", "nightly"]));
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("enabled: false")
    );
    ok(schedule(home.path(), &["resume", "nightly"]));
    assert!(
        !std::fs::read_to_string(&file)
            .unwrap()
            .contains("enabled: false")
    );
    assert!(stdout(&ok(run(furmi(home.path()).arg("validate")))).contains("0 with errors"));

    ok(schedule(home.path(), &["delete", "nightly"]));
    assert!(!file.exists());
    let out = failed(schedule(home.path(), &["pause", "nightly"]));
    assert!(stderr(&out).contains("no schedule `nightly`"));
    failed(schedule(home.path(), &["delete", "../x"]));
}

#[test]
fn a_draft_waits_for_furmi_queue_and_the_runner_ignores_it() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    ok(run(furmi(home.path()).args([
        "add",
        "--draft",
        "--repo",
        repo.path().to_str().unwrap(),
        "--no-worktree",
        "--id",
        "later",
        "--prompt",
        "look this over first",
    ])));
    let file = home.path().join("tasks/later.md");
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("status: draft")
    );
    let ls = stdout(&ok(run(furmi(home.path()).arg("ls"))));
    assert!(ls.contains("draft"), "{ls}");

    // A pass of the runner leaves it exactly as it was.
    let before = std::fs::read_to_string(&file).unwrap();
    ok(run(furmi(home.path()).args(["run", "--once"])));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    ok(run(
        furmi(home.path()).args(["queue", "later", "--in", "2h"])
    ));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("status: pending"), "{text}");
    assert!(text.contains("scheduled_at:"), "{text}");
    failed(run(furmi(home.path()).args(["queue", "later"])));
}

#[test]
fn cancelling_a_draft_discards_it() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    ok(run(furmi(home.path()).args([
        "add",
        "--draft",
        "--repo",
        repo.path().to_str().unwrap(),
        "--no-worktree",
        "--id",
        "nope",
        "--prompt",
        "never mind",
    ])));
    ok(run(furmi(home.path()).args(["cancel", "nope"])));
    assert!(!home.path().join("tasks/nope.md").exists());
    assert!(!home.path().join("archive/nope.md").exists());
}

#[test]
fn duplicate_copies_a_task_into_a_draft() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "original", "do the thing");

    ok(run(furmi(home.path()).args([
        "duplicate",
        "original",
        "--as",
        "again",
    ])));
    let text = std::fs::read_to_string(home.path().join("tasks/again.md")).unwrap();
    assert!(text.contains("status: draft"), "{text}");
    assert!(text.contains("do the thing"), "{text}");
    failed(run(furmi(home.path()).args(["duplicate", "missing"])));
}

#[test]
fn templates_are_listed_saved_used_and_deleted() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let repo_arg = repo.path().to_str().unwrap();

    // The starters arrive with `furmi init`.
    let ls = stdout(&ok(run(furmi(home.path()).args(["template", "ls"]))));
    assert!(ls.contains("fix-failing-test"), "{ls}");
    assert!(ls.contains("(you choose)"), "{ls}");

    // A task becomes a template, and a template becomes a task in any project.
    add(
        home.path(),
        repo.path(),
        "weekly-check",
        "run the weekly check",
    );
    ok(run(furmi(home.path()).args([
        "template",
        "save",
        "weekly-check",
    ])));
    let ls = stdout(&ok(run(furmi(home.path()).args(["template", "ls"]))));
    assert!(ls.contains("weekly-check"), "{ls}");

    ok(run(furmi(home.path()).args([
        "add",
        "--template",
        "review-the-diff",
        "--repo",
        repo_arg,
        "--no-worktree",
        "--draft",
        "--id",
        "from-starter",
    ])));
    let text = std::fs::read_to_string(home.path().join("tasks/from-starter.md")).unwrap();
    assert!(text.contains("status: draft"), "{text}");
    assert!(
        text.contains("Review the changes on the current branch"),
        "{text}"
    );
    assert!(text.contains("on_finish: none"), "{text}");

    // What is given replaces what the template says.
    ok(run(furmi(home.path()).args([
        "add",
        "--template",
        "review-the-diff",
        "--repo",
        repo_arg,
        "--no-worktree",
        "--on-finish",
        "commit",
        "--id",
        "changed",
        "--prompt",
        "my own words",
    ])));
    let text = std::fs::read_to_string(home.path().join("tasks/changed.md")).unwrap();
    assert!(text.contains("on_finish: commit"), "{text}");
    assert!(text.contains("my own words"), "{text}");

    failed(run(furmi(home.path()).args([
        "add",
        "--template",
        "nope",
        "--id",
        "x",
    ])));
    ok(run(furmi(home.path()).args([
        "template",
        "delete",
        "weekly-check",
    ])));
    failed(run(furmi(home.path()).args([
        "template",
        "delete",
        "weekly-check",
    ])));
    ok(run(furmi(home.path()).arg("validate")));
}

/// The `Set-Cookie` value for `name` in a raw response, as `name=value`.
fn cookie_of(response: &str, name: &str) -> Option<String> {
    response.lines().find_map(|line| {
        let value = line
            .strip_prefix("Set-Cookie: ")
            .or_else(|| line.strip_prefix("set-cookie: "))?;
        let pair = value.split(';').next()?.trim();
        (pair.starts_with(&format!("{name}=")) && pair.len() > name.len() + 1)
            .then(|| pair.to_string())
    })
}

#[test]
fn web_on_loopback_asks_a_browser_to_sign_in_once() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    trust_local(home.path(), false);
    add(home.path(), repo.path(), "w1", "do it");

    let port = 18391u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let host = format!("127.0.0.1:{port}");

    // Anything on the machine can connect, but not read the queue or the page
    // (and so not the token a POST needs).
    let state = http_get(port, "/api/state");
    assert!(state.starts_with("HTTP/1.1 401"), "{state}");
    assert!(!state.contains("w1"), "{state}");
    let page = http(port, "GET", "/", &host, &[("Accept", "text/html")], "");
    assert!(page.starts_with("HTTP/1.1 401"), "{page}");
    assert!(page.contains("furmi open"), "{page}");
    assert!(!page.contains("furmi-token"), "{page}");

    // `furmi open --print` is the way in: the address with the secret, which
    // lives in a file only its owner can read.
    let link = stdout(&ok(run(furmi(home.path()).args(["open", "--print"]))));
    let token = link.trim().rsplit_once("?token=").expect("a token link").1;
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join(".local-token"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }
    let traded = http(
        port,
        "GET",
        &format!("/?token={token}"),
        &host,
        &[("Accept", "text/html")],
        "",
    );
    assert!(traded.starts_with("HTTP/1.1 303"), "{traded}");
    assert!(!traded.contains(token), "the token must not be echoed");
    let cookie = cookie_of(&traded, "furmi_session").expect("a session cookie");

    // With the cookie the page and the queue are there, and the page's own
    // token lets it act.
    let page = http(port, "GET", "/", &host, &[("Cookie", &cookie)], "");
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("script-src 'nonce-"), "{page}");
    let marker = "name=\"furmi-token\" content=\"";
    let at = page.find(marker).unwrap() + marker.len();
    let page_token = &page[at..at + 32];
    assert_ne!(page_token, token, "the page gets its session's token");
    let state = http(port, "GET", "/api/state", &host, &[("Cookie", &cookie)], "");
    assert!(state.contains("\"w1\""), "{state}");
    let paused = http(
        port,
        "POST",
        "/api/runner/pause",
        &host,
        &[("Cookie", &cookie), ("X-Furmi-Token", page_token)],
        "",
    );
    assert!(paused.starts_with("HTTP/1.1 200"), "{paused}");

    // The form on the refusal page posts the token instead of putting it in
    // the address; a wrong one is told so.
    let form = [("Content-Type", "application/x-www-form-urlencoded")];
    let wrong = http(port, "POST", "/", &host, &form, "token=nope");
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
    assert!(wrong.contains("isn't right"), "{wrong}");
    let right = http(port, "POST", "/", &host, &form, &format!("token={token}"));
    assert!(right.starts_with("HTTP/1.1 303"), "{right}");
    assert!(cookie_of(&right, "furmi_session").is_some(), "{right}");

    // Signing out ends the session on the server, not just in the browser.
    let out = http(
        port,
        "POST",
        "/api/session/end",
        &host,
        &[("Cookie", &cookie), ("X-Furmi-Token", page_token)],
        "{}",
    );
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let after = http(port, "GET", "/api/state", &host, &[("Cookie", &cookie)], "");
    assert!(after.starts_with("HTTP/1.1 401"), "{after}");

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn web_refuses_a_form_that_is_too_big_instead_of_cutting_it_short() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());

    let port = 18392u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);

    // A prompt of 60 KB, well past the old 16 KB cut, is a task like any other.
    let long = "x".repeat(60 * 1024);
    let form =
        serde_json::json!({ "prompt": long, "scratch": true, "agent": "claude", "draft": true });
    let made = http_post(port, &token, "/api/tasks", &form.to_string());
    assert!(
        made.starts_with("HTTP/1.1 200"),
        "{}",
        &made[made.len().saturating_sub(300)..]
    );

    let huge = "x".repeat(2 * 1024 * 1024);
    let form = serde_json::json!({ "prompt": huge, "repo": repo.path(), "draft": true });
    let refused = http_post(port, &token, "/api/tasks", &form.to_string());
    assert!(
        refused.starts_with("HTTP/1.1 413"),
        "{}",
        &refused[..200.min(refused.len())]
    );

    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_prompt_may_start_with_a_dash_but_a_mistyped_flag_is_not_a_prompt() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let repo_arg = repo.path().display().to_string();

    ok(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo_arg,
        "--no-worktree",
        "--id",
        "list",
        "- first\n- second",
    ])));
    ok(run(furmi(home.path()).args([
        "add",
        "--repo",
        &repo_arg,
        "--no-worktree",
        "--id",
        "opt",
        "--prompt",
        "- first",
    ])));
    let file = std::fs::read_to_string(home.path().join("tasks/list.md")).unwrap();
    assert!(file.contains("- first\n- second"), "{file}");

    let out = failed(run(
        furmi(home.path()).args(["add", "--repo", &repo_arg, "--drfat"])
    ));
    assert!(
        stderr(&out).contains("unexpected argument '--drfat'"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_new_home_is_private_and_doctor_flags_one_that_is_not() {
    use std::os::unix::fs::PermissionsExt;
    let parent = tempfile::tempdir().unwrap();
    let home = parent.path().join("fresh");
    init(&home);
    let mode = std::fs::metadata(&home).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "{mode:o}");

    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = run(furmi(&home).arg("doctor"));
    assert!(stdout(&out).contains("chmod 700"), "{}", stdout(&out));
}

#[test]
fn ls_and_status_can_be_read_by_a_script() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    add(home.path(), repo.path(), "a-task", "do it");

    let ls = stdout(&ok(run(furmi(home.path()).args(["ls", "--json"]))));
    let tasks: serde_json::Value = serde_json::from_str(&ls).expect(&ls);
    assert_eq!(tasks[0]["id"], "a-task");
    assert_eq!(tasks[0]["status"], "pending");
    assert_eq!(tasks[0]["priority"], 0);
    // No title yet: the listing falls back to the prompt's first line.
    assert_eq!(tasks[0]["title"], serde_json::Value::Null);

    let status = stdout(&ok(run(furmi(home.path()).args(["status", "--json"]))));
    let status: serde_json::Value = serde_json::from_str(&status).expect(&status);
    assert_eq!(status["runner"]["running"], false);
    assert_eq!(status["queue"]["pending"], 1);
    assert_eq!(status["archive"]["done"], 0);
}

#[test]
fn completions_and_the_grouped_help_are_there() {
    let home = tempfile::tempdir().unwrap();
    let script = stdout(&ok(run(furmi(home.path()).args(["completions", "bash"]))));
    assert!(
        script.contains("_furmi"),
        "{}",
        &script[..200.min(script.len())]
    );
    let help = stdout(&ok(run(furmi(home.path()).arg("--help"))));
    for heading in [
        "Everyday:",
        "One task:",
        "Repeating and reusing:",
        "Set up and look after:",
    ] {
        assert!(help.contains(heading), "{help}");
    }
}

#[test]
fn a_schedule_can_be_run_now_and_stays_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    init(home.path());
    let repo_arg = repo.path().display().to_string();
    ok(run(furmi(home.path()).args([
        "schedule",
        "add",
        "--cron",
        "0 3 * * *",
        "--repo",
        &repo_arg,
        "--no-worktree",
        "--id",
        "nightly",
        "tidy up",
    ])));
    let before = std::fs::read_to_string(home.path().join("schedules/nightly.md")).unwrap();
    let out = stdout(&ok(run(
        furmi(home.path()).args(["schedule", "run", "nightly"])
    )));
    assert!(out.contains("Queued `nightly-"), "{out}");
    let tasks: Vec<_> = std::fs::read_dir(home.path().join("tasks"))
        .unwrap()
        .collect();
    assert_eq!(tasks.len(), 1);
    let file = std::fs::read_to_string(tasks[0].as_ref().unwrap().path()).unwrap();
    assert!(file.contains("created_by: schedule:nightly"), "{file}");
    assert_eq!(
        std::fs::read_to_string(home.path().join("schedules/nightly.md")).unwrap(),
        before
    );
    failed(run(furmi(home.path()).args(["schedule", "run", "nope"])));
}

#[test]
fn web_settings_permissions_and_notifications_round_trip_through_config() {
    let home = tempfile::tempdir().unwrap();
    init(home.path());
    let port = 18393u16;
    let mut child = furmi(home.path())
        .args(["web", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let token = page_token(port);

    // claude is a real preset here, so it asks how far it may go; the answer
    // is kept in [unattended] and nothing else in config.toml is lost.
    let before = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let agents = http_get(port, "/api/agents");
    assert!(agents.contains("\"unattended\":\"unset\""), "{agents}");
    let allowed = http_post(
        port,
        &token,
        "/api/agents/allow",
        r#"{"agent":"claude","level":"edits"}"#,
    );
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
    let after = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    assert!(
        after.contains("[unattended]\nclaude = \"edits\""),
        "{after}"
    );
    assert!(
        after.starts_with(before.trim_end()),
        "the rest of config.toml is kept"
    );
    let refused = http_post(
        port,
        &token,
        "/api/agents/allow",
        r#"{"agent":"claude","level":"everything"}"#,
    );
    assert!(refused.starts_with("HTTP/1.1 400"), "{refused}");

    let saved = http_post(
        port,
        &token,
        "/api/notify",
        r#"{"on":["failed"],"ntfy_url":"https://ntfy.example","ntfy_topic":"t","telegram_chat_id":""}"#,
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    let settings = http_get(port, "/api/settings");
    assert!(settings.contains("\"ntfy_topic\":\"t\""), "{settings}");
    assert!(settings.contains("\"failed\""), "{settings}");
    // Nothing secret is ever in what the page can read.
    assert!(
        !settings.to_lowercase().contains("token\":\""),
        "{settings}"
    );

    let bad = http_post(
        port,
        &token,
        "/api/notify",
        r#"{"on":["failed"],"ntfy_url":"ftp://x","ntfy_topic":"t"}"#,
    );
    assert!(bad.starts_with("HTTP/1.1 400"), "{bad}");

    // A browser that asks for an address that isn't there gets a page.
    let missing = http(
        port,
        "GET",
        "/nope",
        &format!("127.0.0.1:{port}"),
        &[("Accept", "text/html")],
        "",
    );
    assert!(
        missing.starts_with("HTTP/1.1 404") && missing.contains("Back to the dashboard"),
        "{missing}"
    );

    child.kill().unwrap();
    child.wait().unwrap();
}
