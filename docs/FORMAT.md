# File formats

All state lives under one folder: `$FURMI_HOME`, default `~/.furmiculi`.

```
~/.furmiculi/
  config.toml    user preferences and defaults
  tasks/         queue: one <id>.md per task
  schedules/     recurring task templates: one <id>.md per schedule
  templates/     tasks to start new tasks from: one <id>.md per template
  archive/       finished tasks, moved out of tasks/
  logs/          <id>.<attempt>.log (the task's output), .exit (exit status)
                 and .usage (token usage, if the agent reports it) per run
  worktrees/     <id>/: the git worktree a task runs in (kept until `furmi clean`)
  scratch/       <id>/: the empty folder of a task with no project (`furmi add
                 --scratch`); kept until `furmi clean`
  runner.log     what `furmi run` did, appended (moved to runner.log.1 past 5 MB)
  runner.json    `furmi run`'s heartbeat: pid, start and last pass (see `furmi status`)
  AGENTS.md      guide for any agent opened in this folder
  CLAUDE.md, GEMINI.md   `@AGENTS.md`, for agents that don't read AGENTS.md
  FORMAT.md      this document
  .agents/skills/furmi-tasks/SKILL.md   how an agent creates and edits tasks
  .claude/skills/furmi-tasks            link to it, for agents with their own skill folder
```

Open any coding agent in this folder and ask it to "add a task to..." or
"every night, ...": the `furmi-tasks` skill tells it how. `furmi init` keeps your
`AGENTS.md`, `CLAUDE.md` and `GEMINI.md` if they exist, and rewrites
`FORMAT.md` and the skill so they match the installed `furmi`.

`furmi init` also offers to make the skill available in every project (or pass
`--global-skill` / `--no-global-skill`): it links `~/.agents/skills/furmi-tasks`,
and `~/.claude/skills/furmi-tasks` if `~/.claude` exists, to this folder's skill.
Agents can then queue tasks from inside any repo ("queue a task for this
repo..."). Once linked, every `furmi init` keeps the links pointing here.

Tasks and schedules are Markdown files with a YAML frontmatter block. The
**body is the prompt** given to the agent (a [command task](#command-tasks) has
no agent and no body). Unknown frontmatter keys are
errors, so typos don't silently fall back to defaults. Run `furmi validate` after
editing any file.

## Task — `tasks/<id>.md`

```markdown
---
id: fix-login-redirect
title: Fix the redirect loop after login
repo: ~/Projects/myapp
branch: fix/login-redirect
on_finish: pr
retries: 3
scheduled_at: 2026-09-28T02:00:00+02:00
---

Fix the redirect loop after login when the session cookie has expired.
Add a regression test.
```

### Fields you write

| Field          | Required | Default (config `[defaults]`) | Meaning |
|----------------|----------|-------------------------------|---------|
| `id`           | yes      | —                 | `a-z`, `0-9`, `-`, max 64 chars. Must equal the file name without `.md`. |
| `title`        | no       | —                 | One short line saying what the task is doing, for listings — see below. |
| `repo`         | yes      | —                 | Folder the task runs in: absolute, or starting with `~`. A task with no project has `scratch/<id>` here, with `worktree: false` and `on_finish: none`. |
| `branch`       | no       | `furmi/<id>` if `worktree` | Branch to work on. |
| `worktree`     | no       | `true`            | Run in a dedicated git worktree for the branch. `false` runs in your own checkout — see below. |
| `agent`        | no       | chosen at `furmi init` | Name of an agent in `config.toml` `[agents.*]`. |
| `model`        | no       | the agent's own   | Model id, in the form that agent's CLI expects. |
| `mode`         | no       | `headless`        | `headless`: non-interactive, exit code decides the outcome. `interactive`: a live session that finishes with `furmi done` / `furmi fail`. |
| `on_finish`    | no       | `none`            | `none` \| `commit` \| `push` \| `pr`. For `pr`, the pull request reads the file `.furmi-pr.md` if the agent left one in its working folder (furmi removes it before committing); otherwise it reads the prompt. |
| `retries`      | no       | `1`               | Extra attempts after a failure. |
| `retry_delay`  | no       | `5m`              | Wait between attempts (`30s`, `5m`, `1h`...). |
| `timeout`      | no       | `2h`              | Per attempt. |
| `run`          | no       | —                 | A shell command to run instead of an agent — see [Command tasks](#command-tasks). |
| `base`         | no       | the repo's checked-out branch | What a new branch starts from: a branch, tag or commit. One on a remote (`origin/main`) is fetched first. Only matters when the branch is made; a retry keeps its branch. |
| `setup`        | no       | —                 | A shell command run in the task's workspace before its first attempt (`npm ci`, copy an untracked `.env`). `$FURMI_REPO` is the project's folder. Its output is the top of the attempt's log, and its failure fails the attempt. |
| `after`        | no       | —                 | Ids of tasks that must have finished as `done` before this one starts. One that failed keeps this waiting (the dashboard says why); `furmi retry` on it lets both go on. |
| `priority`     | no       | `0`               | Higher starts first among waiting tasks that are ready. |
| `scheduled_at` | no       | now               | Don't start before this RFC 3339 time. |
| `created_by`   | no       | —                 | Free text: `cli`, `agent`, `schedule:<id>`... |
| `remote`       | no       | —                 | Written by furmi: the repo's `origin` as `host/owner/name` (`github.com/me/app`), so another machine can find its own clone. Absent without an `origin`. |
| `created_at`   | no       | —                 | RFC 3339; set by `furmi add`. |

`title` is the line `furmi ls` puts in its `TITLE` column and the one a
dashboard row shows above the id: what the task is doing, in the words you
would use to tell it apart from the next one. One line, at most 120 chars, no
line breaks. Without it, the first line of the prompt is shown instead, so
tasks written before titles existed read fine. Set it later with `furmi title
<id> "<text>"` (any task, waiting or finished; an empty text takes it away), in
the dashboard's form, or in the file, then `furmi validate`.

### Fields furmiculi writes

Don't edit these by hand. Use `furmi` commands to change the status.

| Field         | Meaning |
|---------------|---------|
| `status`      | `draft` → `pending` → `running` → `done` \| `failed` \| `cancelled` \| `needs_review` (a task starts as `pending`, or as `draft` if saved for review) |
| `attempts`    | Attempts started so far. |
| `interruptions` | Attempts cut short from outside (tmux or the machine went away). They are requeued at once and don't count against `retries`, up to 5 times. |
| `auto_requeues` | Times housekeeping requeued the task after a failure caused by the machine (tmux gone, agent not installed). Capped by `[housekeeping] max_requeues`. |
| `started_at`, `finished_at` | RFC 3339. |
| `exit_code`   | Headless mode and command tasks only. |
| `tmux_window` | Where the task is or was running. |
| `error`       | Last failure reason. |
| `tokens_in`, `tokens_out` | Token usage summed over attempts, if the agent's headless mode reports it (built in for `claude`). |
| `pr_url`      | The pull request `on_finish: pr` opened, once it has. |
| `model_used`  | The model the agent said it ran with (out of the same output as the usage above), `provider/model` when it names both. Only when the task pins no `model` does it differ from a name you chose: it is how a finished task records what it actually cost. A task that ran before this was kept has none — the dashboard reads the model out of the attempt's log when you open the task instead. |

`needs_review` means an interactive session ended without signalling
`furmi done` or `furmi fail`.

### Changing the status by hand

| Command | Works on | Effect |
|---------|----------|--------|
| `furmi done [id]`   | running, needs_review, failed | Ends the session if running, runs `on_finish`, archives as `done` (or `failed` if `on_finish` fails). |
| `furmi fail [id] [-r reason]` | running, needs_review | Ends the session if running, archives as `failed` without retrying. |
| `furmi cancel [id]` | draft, pending, running | Ends the session if running, archives as `cancelled`; a draft is deleted instead. `on_finish` doesn't run. |
| `furmi retry <id>`  | failed, cancelled, needs_review | Moves it back to `tasks/` as `pending`, to start as soon as possible in the same worktree. |
| `furmi queue <id>`  | draft | Makes it `pending`, so the runner picks it up. `--at` / `--in` set a start time. |
| `furmi attach [id]` | running | Opens the task's tmux window, or the whole session without an id. |

`id` defaults to `$FURMI_TASK_ID`, so inside a task's window a plain `furmi done`
works: run it in the agent's shell, or ask the agent to run it.
Ending a session saves its output to the attempt's log first.

`furmi logs <id> [--attempt N]` prints that output: the live tmux pane for a
task still running, else `logs/<id>.<attempt>.log` (the latest attempt by
default). A headless agent's stdout and stderr are streamed to that file as
they arrive (up to 64 MB per attempt), so the whole log survives tmux dying.
Interactive sessions' logs are captured from the tmux pane when they end.

`furmi clean` removes `worktrees/<id>` of archived `done` tasks (`--all`: any
archived task, and worktrees with no task file; `--older-than 7d`: only
tasks finished that long ago; `-n`: dry run). It never removes a worktree
with uncommitted changes, and never deletes branches.

A worktree git can't inspect — one whose owning repo moved or was deleted —
is kept too (`kept <id>: can't inspect: …`), because its uncommitted work
can't be checked and would be lost with it. `furmi clean --remove-broken`
removes those worktrees anyway; the branch survives either way.

It also removes `scratch/<id>` (the folder of a task made with `furmi add
--scratch`), but only for `done` tasks, or folders with no task file under
`--all`. Nothing there is committed, so a failed, cancelled or needs_review
task's folder is always kept: look at it and delete it by hand.

`furmi clean --archive` also deletes the archived task file and its
`logs/<id>.*` files, for any task whose worktree is already gone (or never
had one). This loses that task's history from `furmi ls --archive`/`furmi web`
for good, so it's off by default; combine it with `--all --older-than` to
prune old history without touching anything recent.

`attempts` keeps counting across `furmi retry`, so earlier logs are kept. That
also means automatic retries aren't renewed: if the retried attempt fails,
the task is `failed` unless `retries` still covers the new count.

A failed attempt (non-zero exit, signal, timeout, or a start error such as a
worktree that can't be created) goes back to `pending` with `scheduled_at`
pushed out by `retry_delay` while retries remain; then it's `failed`. A task
that doesn't pass `furmi validate` when its turn comes is failed without
running. `timeout` applies to headless tasks only (an interactive session
waits for a human). The attempt enforces it itself, counting from when the
agent started: at the deadline the agent's process group gets SIGTERM and,
5 seconds later, SIGKILL. The log keeps what was written so far, and the
attempt is recorded as `timed out after <timeout>` with no exit code — even
if no runner is left to reap it. The runner enforces the same timeout too,
which covers an attempt whose `furmi exec` died before it could. If
`on_finish` fails after the agent succeeded, the task is `failed` without a
retry; its worktree keeps the work. `on_finish: pr` doesn't open a second PR
if the branch already has one, so `furmi done` can be re-run after a partial
failure.

A running task whose tmux window is gone without an exit record (a reboot,
a killed tmux server) is *interrupted*, not failed: it goes back to
`pending` at once and starts again, in the same worktree, without using up a
retry (see `interruptions`).

`prompt` is passed to the agent as a single command-line argument, so it
must stay under 100,000 bytes (`furmi validate` and `furmi add` check this): put
long specifications in a file in the repo and point the prompt at it.

With `worktree: true`, an existing `worktrees/<id>` is reused only if it's
really a worktree of the task's repo. With `worktree: false`, `furmi` refuses to
switch the repo's branch while it has uncommitted changes — and then runs in
that checkout itself: the agent edits the files you may be editing, and its
`on_finish` commits everything in the checkout under the task's message,
including edits you made there meanwhile. Avoid `worktree: false` for long or
unattended tasks; the runner logs a warning and the paths it commits.

The agent runs with `FURMI_HOME` and `FURMI_TASK_ID` set.

### Command tasks

A task with `run` runs that shell command instead of an agent. It has no body,
and `agent`, `model` and `mode` are errors on it (`furmi validate` and `furmi add`
check this):

```markdown
---
id: nightly-backup
repo: ~/Projects/myapp
run: ./scripts/backup.sh && echo "backed up"
timeout: 30m
---
```

`furmi add --run "<command>"` writes one. It goes through `sh -c` in the task's
folder, with `FURMI_HOME` and `FURMI_TASK_ID` set and stdin closed (nobody is
there to answer, so a command that reads input gets EOF), and is otherwise an
ordinary headless run: the same logs, `.exit` record, `timeout`, `retries`,
`retry_delay` and `on_finish`. Exit status 0 is success. A retried attempt runs
the whole command again, so make it safe to repeat or set `retries: 0`. `run`
must stay under 100,000 bytes, like a prompt.

What differs from an agent task:

- `worktree` defaults to `false`, whatever `[defaults]` says: the command runs
  in the `repo` folder itself, which needn't be a git repository, and no branch
  is switched. As with any `worktree: false` task, only one runs per checkout
  at a time. Set `worktree: true` (`--worktree`) for a checkout of its own.
- `on_finish` defaults to `none`, whatever `[defaults]` says, so a default
  meant for agents doesn't commit your checkout after a backup script. Set it on
  the task and it applies, with the command as the commit message.
- Its output is not read for token usage, a model or provider errors. A failed
  command is always retried while `retries` allow.

`furmi ls` and the dashboard show `command` where an agent's name would be, and
the command where a prompt would be (its `title` there, if it has one, else the
command's first line). The dashboard edits a waiting one's command
but doesn't offer creating one; use `furmi add --run`.

## Drafts

A **draft** is a task saved for review: `furmi add --draft`, `furmi duplicate
<id>`, or "Save as draft" in the dashboard. It is an ordinary task file in
`tasks/` with `status: draft`, and `furmi run` never starts it. Edit it like a
pending task (the dashboard form, or the file then `furmi validate`), and
`furmi queue <id>` (the dashboard's Queue button) makes it `pending`.
`furmi cancel <id>` on a draft discards it: the file is deleted, not archived,
since nothing ran. The dashboard lists drafts under Drafts, apart from the
waiting tasks.

`furmi duplicate <id>` copies any task, waiting or finished, into a new draft
(`--as <id>` names it): the prompt and options only, none of how the original
ran. A task with no project copies as one with no project, with a folder of
its own.

## Template — `templates/<id>.md`

A template is a task to start new tasks from. It is written like a task, with
`id` and the same options (`title`, `repo`, `branch`, `worktree`, `agent`,
`model`, `mode`, `on_finish`, `retries`, `retry_delay`, `timeout`, `run`), and
the body is the prompt. A title written on a template becomes the new task's
title. It has no status, times or cron, and nothing ever runs it. Two
differences from a task:

| Field         | Required | Meaning |
|---------------|----------|---------|
| `repo`        | no       | Left out, whoever uses the template chooses the project. |
| `description` | no       | One line saying what it is for, shown in listings. |

| Command | Effect |
|---------|--------|
| `furmi template ls`            | List templates. |
| `furmi template show <id>`     | Print a template's file. |
| `furmi template save <task> [--id name]` | Save a task, waiting or finished, as a template. Never overwrites one. |
| `furmi template delete <id>`   | Delete it. Tasks made from it stay. |
| `furmi add --template <id>`    | A new task from it. The prompt and options are the template's, and anything given on the command line replaces them. `--draft` saves it for review. |

The dashboard's Templates page lists them, starts a task from one in its New
task form (the form shows the options the template sets, and an empty one is
left to `[defaults]`), edits one (its description, prompt, project, agent and
what happens at the end; options the form doesn't show, such as `model`,
`branch`, `mode` or `retries`, are kept), writes a new one from scratch, and
saves any task as a template from its detail view. A template can also be
written by hand: put the file in `templates/` and run `furmi validate`.

The first time furmi runs in a home with no `templates/` folder, it creates
one with a few starter templates. Delete or change them freely: they aren't
written again.

## Schedule — `schedules/<id>.md`

A schedule has `id` plus the same `title`/`repo`/`branch`/`worktree`/`agent`/
`model`/`mode`/`on_finish`/`retries`/`retry_delay`/`timeout`/`run` fields as a
task, so it can queue [command tasks](#command-tasks) too (no body, then). Its
`title` is what `furmi ls --schedules` and the dashboard show; without one,
the first line of its prompt is shown. It has
no `scheduled_at`, `created_by` or `created_at`: each firing sets those on
the task it creates. It also adds:

| Field              | Required | Meaning |
|--------------------|----------|---------|
| `cron`             | yes      | 5-field cron expression in local time, e.g. `"0 2 * * *"`. Quote it. |
| `enabled`          | no       | Default `true`. |
| `allow_overlap`    | no       | Default `false`: a firing is skipped while the previous task from this schedule is still in `tasks/` (pending or running), so a slow task isn't joined by a pile of copies. |
| `last_enqueued_at` | —        | Written by furmiculi. |

```markdown
---
id: nightly-deps
cron: "0 2 * * *"
repo: ~/Projects/myapp
on_finish: pr
---

Update dependencies, run the test suite, and fix any breakage.
```

```markdown
---
id: nightly-backup
cron: "0 3 * * *"
repo: ~/Projects/myapp
run: ./scripts/backup.sh
---
```

`furmi schedule add|edit|pause|resume|delete|ls` writes and changes these files
for you, with the same checks as `furmi validate` (pausing sets `enabled:
false`); prefer it to editing by hand.

Each time the schedule fires, `furmi run` creates a task `<id>-<YYYYMMDD-HHMM>`
in `tasks/` with the schedule's fields and prompt and sets
`created_by: schedule:<id>`. The first time `furmi run` sees a schedule it only
records `last_enqueued_at`; it fires from then on. Firings missed while
`furmi run` wasn't running collapse into one task, not one per missed slot.
`furmi run` logs a warning when a schedule's last 3 runs all failed, and
`furmi status` lists schedules whose last 2 did.

## Config — `config.toml`

`furmi init` writes a `config.toml` with every default, commented, and asks
which agent tasks use by default (or detects the only one on `$PATH`, or
takes `--agent`). Presets are built in for `claude`, `codex`, `gemini`,
`hermes`, `opencode` and `pi`; add an `[agents.<name>]` table for any other
CLI agent:

```toml
[agents.aider]
headless = ["aider", "--yes-always", "--message", "{prompt}"]
interactive = ["aider", "--message", "{prompt}"]
model_args = ["--model", "{model}"]   # appended only when a model is set
model = "sonnet"                      # optional: this agent's default model
models_cmd = ["aider", "--list-models"]  # optional: what the form offers
```

`headless` and `interactive` are argv lists with `{prompt}` and `{id}`
placeholders. No shell is involved, so prompts need no quoting. A task's
`model` (else the agent's `model`) fills `{model}` in `model_args`; with
neither, nothing is added and the agent picks its own model. A `headless` line
with neither `{prompt}` nor `{prompt_file}` (a file the prompt is written to) is
refused when the config is read — the agent would run with nothing to do. An
`interactive` line may take none: that agent opens a UI of its own.

`models_cmd` is how the dashboard asks the agent which models it can run, for
the **Model** box in its task form: it runs the command (20 seconds at most)
and reads the answer, one name per line already as `provider/model`
(`opencode models`) or a table whose first two columns are the provider and the
model (`pi --list-models`). The presets fill it in only where the CLI has
such a command — pi and opencode. The answer is kept for an hour in
`models-cache.json` beside the tasks, and a failing command falls back to the
last answer it gave. `furmi models` prints the same answers from a terminal
(`--agent pi`, `--refresh` to ask again and rewrite the cache; deleting the
file clears it). Without `models_cmd` the box still takes any model you type.

### Letting agents work unattended

A headless run can't answer an agent's permission prompts, so an agent that asks
before editing stops at its first question and the task changes nothing.
`[unattended]` says what to answer for each preset that asks:

```toml
[unattended]
claude = "edits"   # edits | all | ask
```

| Level   | claude | codex | gemini |
|---------|--------|-------|--------|
| `edits` | `--permission-mode acceptEdits` | `--full-auto` | `--approval-mode auto_edit` |
| `all`   | `--dangerously-skip-permissions` | `--dangerously-bypass-approvals-and-sandbox` | `--yolo` |
| `ask`   | nothing added | nothing added | nothing added |

The flags are added to the end of a headless run only (an interactive session
has you to answer). If an agent's own `headless` line already carries an
approval flag, that line is taken as your answer and nothing is added.
`furmi init` asks, `furmi agents allow <agent> <level>` and the dashboard's
Setup change it, and `furmi doctor` warns while a preset that asks has no
answer. hermes' one-shot `-z` and pi don't ask; opencode reads its permissions
from its own config.

`{prompt_file}` in an agent's argv is the path of a 0600 file holding the prompt,
for a launcher that would rather read it than take it on its command line,
where `ps` shows it: `headless = ["sh", "-c", "claude -p < {prompt_file}"]`.

### More `[defaults]` and `[runner]` settings

```toml
[defaults]
base = "origin/main"     # what a new branch starts from, fetched first
setup = "npm ci"         # run in each workspace before the first attempt
commit_guard = true      # on_finish won't commit a new .env, key or 10 MB file

[runner]
strip_env = ["GITHUB_TOKEN"]   # variables tasks don't inherit
daily_token_budget = 5000000   # hold the queue past this many tokens today
```

Tasks never inherit `FURMI_NTFY_TOKEN` or `FURMI_TELEGRAM_BOT_TOKEN`; `strip_env`
names more. The budget counts the tokens (in and out) of tasks that finished
today, local time, so only agents that report usage count; running tasks finish,
and the queue starts again at midnight. A new file that looks like a secret
(`.env*`, `*.pem`, `*.key`, `id_rsa`, `.npmrc`, `credentials.json`, ... — not
`.example`) or is over 10 MB makes `on_finish` fail instead of committing it: the
work stays in the worktree for you to look at.

### The dashboard

```toml
[web]
configured = true                    # the setup questions have been answered
listen = "0.0.0.0:7433"              # optional: default 127.0.0.1:7433
allowed_hosts = ["box.tailnet.ts.net"]  # the Host headers browsers send; ["*"] = any
token_file = "~/.furmiculi/web-token"   # 0600, shared secret
trust_local = false                  # true: a loopback dashboard asks nobody to sign in
```

On loopback the dashboard asks each browser to sign in once with a file only you
can read (`~/.furmiculi/.local-token`): `furmi start` opens the browser already
signed in and `furmi open` does it for a dashboard that is running. A browser
stays signed in for 30 days; the sessions are kept in `.web-sessions` (0600) so
a restart doesn't end them. Any program on the machine can reach a loopback
port, and the page can queue work that runs as you, which is why it asks;
`trust_local = true` turns that off.

Where `furmi web` and `furmi start` serve from, and how they guard it. Nothing
here means loopback only, which is the default and needs no secret. A
non-loopback `listen` refuses to start with an empty `allowed_hosts` or no
`token_file`, and every request then needs `Authorization: Bearer` with that
file's contents (the first page load may pass it as `?token=` instead, which is
the link `furmi open --print` prints, and gets a cookie for later ones). The first interactive `furmi web` asks the
questions and writes this table — including `configured = true` on its own
when the answer is "this machine only", so it never asks twice; `furmi web
--setup` asks again. Flags override the table per setting. A table without
`configured` (hand-written, say) is never asked about.

With `-d`/`--detach` (`furmi start -d`, `furmi web -d`) the dashboard serves
from its own process group, logging to `web.log` in the data folder, so the
shell that started it can close: everything the foreground run would print is
printed before the command returns. A token for a non-loopback bind has to
come from `token_file`/`--token-file` here: `--token` is refused with
`--detach`, since the backgrounded child would carry the secret in its
command line. `furmi stop` stops it (and the runner,
when `furmi start` began one), and `furmi status` says whether one is serving
and where. For a dashboard that also survives reboots, `furmi service
systemd|launchd` prints units that do that.

### Token usage and the model that ran

`furmi` records what a headless run's stdout reports as `tokens_in`,
`tokens_out` and `model_used` on the task (`furmi ls` shows both; the
dashboard shows the model in the list, the tokens in the task view and their
totals, with how many tasks reported any, in the Stats view;
`furmi status` totals the day's tokens). Cost is deliberately not recorded:
on a subscription plan the figure an agent prints is an API-equivalent
estimate, not what you pay. Two shapes are understood:

- one JSON object with a `usage` field — what `claude --output-format json`
  prints at the end of a run;
- an event stream, one JSON object per line, whose finished assistant
  messages each report their own usage — what `pi --mode json` prints. Those
  turns are summed into one total, and an `error`/`aborted` stop reason there
  counts as a failed run, as does a reply cut off at the model's output limit
  (`length`): that mode exits 0 either way, so the stream is the only place a
  failure is reported.

The `claude` and `pi` presets ask for those flags. Other agents report
nothing unless their own headless flags produce one of the two shapes, and a
task run through them keeps only its own `model:` field. Interactive mode
never reports usage: it keeps a real terminal for the human running it.
