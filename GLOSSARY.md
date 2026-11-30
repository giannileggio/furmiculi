# furmiculi

A queue of coding-agent tasks kept as Markdown files, run unattended on one or
more machines. The words below are the ones to use when talking about it.

## Language

### Work

**Task**:
One Markdown file: a prompt plus the settings that say where and how to run it.
_Avoid_: job, item, ticket, card

**Task id**:
The short name of a task, made of `a-z`, `0-9` and `-`. It is also the task's
file name and the name of its branch.
_Avoid_: slug, key

**Prompt**:
The body of a task file: what the agent is asked to do.
_Avoid_: body, instructions, message

**Draft**:
A task that exists but is not in the queue. The runner ignores it until it is
queued.
_Avoid_: paused, held

**Template**:
A task kept as a starting point for new tasks.
_Avoid_: boilerplate, snippet

**Command task**:
A task that runs a shell command instead of an agent. It has no prompt, agent
or mode.
_Avoid_: script task, shell job

**Scratch**:
A task with no project of its own, which gets an empty folder to work in.
_Avoid_: temp task, sandbox

### Running

**Runner**:
The long-lived process that polls the queue and starts tasks. Without it,
nothing runs.
_Avoid_: daemon, poller, worker, scheduler

**Attempt**:
One execution of a task. A task can have several attempts, one per retry.
_Avoid_: run, try, execution

**Reap**:
What the runner does when an attempt ends: read how it ended and record the
status, exit code and log.
_Avoid_: collect, harvest

**Exec**:
The process inside an attempt's terminal window. It starts the agent, streams
its output, and records how it ended.
_Avoid_: launcher, wrapper

**Agent**:
The coding CLI that does the work of a task, such as Claude Code, opencode or
pi.
_Avoid_: bot, worker, model

**Agent preset**:
The launch settings for one agent, in `[agents.<name>]` in the config. A task
names the preset it uses.
_Avoid_: agent config, profile

**Worktree**:
A git checkout made for one task, so parallel tasks never share files.
_Avoid_: workspace, sandbox, checkout

**Workspace**:
The folder an attempt works in: its worktree, or the shared checkout when the
task does not use a worktree.
_Avoid_: worktree (when you mean the checkout), directory

**Headless**:
A mode where the agent runs without a person. The exit code decides the
outcome.
_Avoid_: batch, unattended, non-interactive

**Interactive**:
A mode where a person works in the agent's session and ends it with done or
fail.
_Avoid_: attached, live

**Needs review**:
The status of an interactive task whose session ended without saying done or
fail.
_Avoid_: unknown, interrupted

**Escape**:
When an agent edits the shared checkout instead of its own worktree, so the
task looks done with nothing committed.
_Avoid_: leak, spill

**Retry**:
A new attempt of the same task after a failure. The retry keeps the task's
branch.
_Avoid_: rerun, redo

**On finish**:
What happens to a task's work when its last attempt succeeds: nothing, commit,
push, or open a PR.
_Avoid_: post-step, hook

### Recurrence

**Schedule**:
A cron rule that creates tasks. The schedule is not the task it creates.
_Avoid_: cron job, recurring task

**Firing**:
One creation of a task from a schedule.
_Avoid_: trigger, run

### Machines and views

**Home**:
The folder that holds a colony's state: its queue, archive, logs, worktrees and
config.
_Avoid_: state folder, data dir

**Node**:
Another machine, registered over SSH, whose tasks this machine can see and
control.
_Avoid_: machine (for the furmi entry), host

**Colony**:
All the nodes one dashboard shows.
_Avoid_: cluster, fleet, farm

**Dashboard**:
The web view of the queue across the colony, where tasks are also added and
managed.
_Avoid_: web UI, panel

**Clean**:
Removing the worktrees, scratch folders, logs and archived files of finished
tasks.
_Avoid_: prune, gc, tidy
