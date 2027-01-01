// The dashboard as a thing you work in: what a row says about a task, the view
// behind a click, the search box, the keyboard, and the two ways it adapts
// (narrow screens, dark mode).
import * as fs from "node:fs";
import * as path from "node:path";
import { createdId, expect, openDashboard, row, tab, test, type Forge } from "./fixtures";

/** Rewrites a waiting task's file: status, plus any extra front matter. */
function rewrite(forge: Forge, id: string, status: string, extra: string[] = []) {
  const file = forge.taskFile(id)!;
  const text = fs
    .readFileSync(file, "utf8")
    .replace(/^status: .*$/m, `status: ${status}`)
    .replace(/^(status: .*)$/m, (m) => [m, ...extra].join("\n"));
  fs.writeFileSync(file, text);
}

/** Moves a waiting task into the archive as a finished one. */
function finish(forge: Forge, id: string, extra: string[] = []) {
  const from = forge.taskFile(id)!;
  const to = path.join(forge.home, "archive", `${id}.md`);
  rewrite(forge, id, "done", ["finished_at: 2026-10-25T10:00:00+02:00", ...extra]);
  fs.renameSync(from, to);
}

/**
 * Moves a waiting task into the archive as a failed one, with the reason the
 * runner would have written into its file. One attempt, so the log it printed
 * is `logs/<id>.1.log`, the file the log drawer reads.
 */
function fail(forge: Forge, id: string, error: string) {
  finish(forge, id, ["attempts: 1", `error: ${error}`]);
  const file = path.join(forge.home, "archive", `${id}.md`);
  fs.writeFileSync(file, fs.readFileSync(file, "utf8").replace(/^status: .*$/m, "status: failed"));
}

test.describe("with the runner off", () => {
  test("a row carries the ask under the id, and the id copies from the row", async ({ page, forge }) => {
    forge.add("fix-login", "Fix the redirect loop after login, and add a test for it");
    await openDashboard(page, forge);

    // The first line of the prompt, so two tasks in one repo can be told apart.
    await expect(row(page, "fix-login").locator(".summary")).toHaveText(
      "Fix the redirect loop after login, and add a test for it",
    );

    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await row(page, "fix-login").locator(".copy").click({ force: true });
    await expect(page.locator("#toast")).toHaveText("Copied");
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("fix-login");
  });

  test("a task's title is what a row and the task's view show", async ({ page, forge }) => {
    forge.add(
      "fix-login",
      "Fix the redirect loop after login, and add a test for it",
      "--title",
      "Fix the login redirect loop",
    );
    forge.add("docs-typo", "Fix a typo in the README");
    await openDashboard(page, forge);

    // Its own line, not the prompt's first line, when it has one...
    await expect(row(page, "fix-login").locator(".summary")).toHaveText("Fix the login redirect loop");
    // ...and the prompt's first line when it doesn't.
    await expect(row(page, "docs-typo").locator(".summary")).toHaveText("Fix a typo in the README");

    // The view is headed by it, with the id under it.
    await row(page, "fix-login").locator(".summary").click();
    await expect(page.locator("#task-title .title")).toHaveText("Fix the login redirect loop");
    await expect(page.locator("#task-title .id")).toContainText("fix-login");
    await page.locator("#task-close").click();

    // A waiting task's form carries it, and an emptied box takes it away.
    await row(page, "fix-login").getByRole("button", { name: "Edit" }).click();
    await expect(page.locator("#f-title")).toHaveValue("Fix the login redirect loop");
    await page.locator("#f-title").fill("A better title");
    await page.locator("#f-submit").click();
    await expect(row(page, "fix-login").locator(".summary")).toHaveText("A better title");
    expect(fs.readFileSync(forge.taskFile("fix-login")!, "utf8")).toContain("title: A better title");

    await row(page, "fix-login").getByRole("button", { name: "Edit" }).click();
    await page.locator("#f-title").fill("");
    await page.locator("#f-submit").click();
    await expect(row(page, "fix-login").locator(".summary")).toHaveText(
      "Fix the redirect loop after login, and add a test for it",
    );
    expect(fs.readFileSync(forge.taskFile("fix-login")!, "utf8")).not.toContain("title:");

    // A new task queued from the form keeps the title it was given.
    await page.locator("#new-task-open").click();
    await page.locator("#f-title").fill("  A one-line title  ");
    await page.locator("#f-prompt").fill("echo hello");
    await page.locator("#f-repo").fill(forge.repo);
    await page.locator("#f-submit").click();
    const id = await createdId(page, "Queued");
    expect(fs.readFileSync(forge.taskFile(id)!, "utf8")).toContain("title: A one-line title");
    await expect(row(page, id).locator(".summary")).toHaveText("A one-line title");
  });

  test("the search box narrows the tables, and Esc gives them back", async ({ page, forge }) => {
    forge.add("fix-login", "Fix the redirect loop");
    forge.add("docs-typo", "Fix a typo in the README");
    await openDashboard(page, forge);
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(2);

    // Every word has to match, over the id, the ask, the repo, the agent.
    await page.locator("#search").fill("typo");
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(1);
    await expect(row(page, "docs-typo")).toBeVisible();
    await page.locator("#search").fill("typo login");
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(0);
    await expect(page.locator("#panel-queue")).toContainText("No tasks matching");

    // Esc clears the search rather than leaving you stranded in an empty list.
    await page.locator("#search").press("Escape");
    await expect(page.locator("#search")).toHaveValue("");
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(2);

    // The toolbar's way out clears it too.
    await page.locator("#search").fill("login");
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(1);
    await page.locator("#toolbar-clear").click();
    await expect(page.locator("#search")).toHaveValue("");
    await expect(page.locator("#panel-queue tbody tr")).toHaveCount(2);

    // "/" jumps to the box from anywhere on the page.
    await page.locator("body").click({ position: { x: 5, y: 5 } });
    await page.keyboard.press("/");
    await expect(page.locator("#search")).toBeFocused();
  });

  test("a model the task didn't pin says where the name came from", async ({ page, forge }) => {
    // Pinned on the task (the stub agent takes no --model flag, so say it in
    // the file, the way a task written by hand would).
    forge.add("pinned", "true");
    rewrite(forge, "pinned", "pending", ["model: claude-sonnet-4"]);
    forge.add("reported", "true");
    finish(forge, "reported", ["model_used: opencode-go/deepseek-v4.1-flash"]);
    await openDashboard(page, forge);

    // Set on the task: it reads like any other cell.
    const pinned = row(page, "pinned").locator("td").nth(3).locator(".sub");
    await expect(pinned).toHaveText("claude-sonnet-4");
    await expect(pinned.locator(".model-inferred")).toHaveCount(0);
    // Set on the task: no footnote needed, the brand mark says the rest.
    await expect(pinned.locator(".mark-text")).toHaveAttribute("title", "Claude");

    // Reported by the agent: dimmed, with the provenance on hover.
    await tab(page, "archive").click();
    const reported = row(page, "reported").locator("td").nth(3).locator(".sub");
    await expect(reported).toHaveText("opencode-go/deepseek-v4.1-flash");
    await expect(reported.locator(".mark-text")).toHaveClass(/model-inferred/);
    await expect(reported.locator(".mark-text")).toHaveAttribute(
      "title",
      /What the agent itself said it ran with/,
    );
    // The provider in front doesn't hide the family: this is a DeepSeek model,
    // not an OpenCode one.
    await expect(reported.locator(".mark-text")).toHaveAttribute("title", /^DeepSeek/);
  });

  test("a run from before furmi kept its model still says what it ran on", async ({ page, forge }) => {
    // No `model_used` in the file (it predates the field); the log is the only
    // place left that names the model, and the task view goes and reads it.
    forge.add("old-run", "true");
    finish(forge, "old-run");
    fs.writeFileSync(
      path.join(forge.home, "logs", "old-run.1.log"),
      '{"type":"message_end","message":{"role":"assistant","provider":"opencode-go","model":"deepseek-v4.1-flash","usage":{"input":10}}}\n',
    );

    await openDashboard(page, forge);
    await tab(page, "archive").click();
    await expect(row(page, "old-run").locator("td").nth(3).locator(".sub")).toHaveText("-");
    await row(page, "old-run").click();
    const model = page.locator("#task-body dd").nth(5);
    await expect(model).toContainText("opencode-go/deepseek-v4.1-flash");
    await expect(model.locator(".mark-text")).toHaveAttribute("title", /Read out of the run's saved log/);
  });

  test("a row opens the task: the whole ask, the workspace, and its buttons", async ({ page, forge }) => {
    forge.add("big-ask", "First line of the ask\n\nand the rest of it, which the table hasn't room for");
    await openDashboard(page, forge);

    await row(page, "big-ask").click();
    const view = page.locator("#task-body");
    await expect(page.locator("#task-overlay")).toBeVisible();
    await expect(view.locator(".prompt")).toContainText("which the table hasn't room for");
    await expect(view).toContainText("no separate worktree");

    // The same buttons the row has, plus the log.
    await expect(view.getByRole("button", { name: "Edit" })).toBeVisible();
    await expect(view.getByRole("button", { name: "Drop it" })).toBeVisible();
    await view.getByRole("button", { name: "Output" }).click();
    await expect(page.locator("#logs-overlay")).toBeVisible();
    // The log closes back to the task it came from, not to the table.
    await page.locator("#logs-close").click();
    await expect(page.locator("#logs-overlay")).toBeHidden();
    await expect(page.locator("#task-overlay")).toBeVisible();

    await page.locator("#task-close").click();
    await expect(page.locator("#task-overlay")).toBeHidden();
  });

  test("j/k walk the table, Enter opens, Esc backs out", async ({ page, forge }) => {
    forge.add("aaa", "first");
    forge.add("bbb", "second");
    await openDashboard(page, forge);

    await page.keyboard.press("j");
    await expect(page.locator("#panel-queue tr.selected")).toHaveCount(1);
    await expect(row(page, "aaa")).toHaveClass(/selected/);
    await page.keyboard.press("j");
    await expect(row(page, "bbb")).toHaveClass(/selected/);
    // The highlight stops at the end rather than wrapping around.
    await page.keyboard.press("j");
    await expect(row(page, "bbb")).toHaveClass(/selected/);
    await page.keyboard.press("k");
    await expect(row(page, "aaa")).toHaveClass(/selected/);

    await page.keyboard.press("Enter");
    await expect(page.locator("#task-body")).toContainText("first");
    await page.keyboard.press("Escape");
    await expect(page.locator("#task-overlay")).toBeHidden();

    // "o" goes straight to the log from the highlighted row.
    await page.keyboard.press("o");
    await expect(page.locator("#logs-overlay")).toBeVisible();
    await page.locator("#logs-close").click();

    // Digits are the tabs; "?" lists all of this.
    await page.keyboard.press("4");
    await expect(tab(page, "schedules")).toHaveClass(/active/);
    await page.keyboard.press("?");
    await expect(page.locator("#keys-overlay")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator("#keys-overlay")).toBeHidden();
  });

  test("the theme follows the system until you pick one, and the pick is kept", async ({ page, forge }) => {
    await forge.add("aaaa", "true");
    await openDashboard(page, forge);

    // Following the system: no choice recorded, nothing set on the document.
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Auto");
    expect(await page.evaluate(() => document.documentElement.dataset.theme)).toBeUndefined();

    // Auto -> Light -> Dark -> Auto, and the page really changes colour.
    await page.locator("#theme-toggle").click();
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Light");
    expect(await page.evaluate(() => getComputedStyle(document.body).backgroundColor)).toBe(
      "rgb(251, 246, 238)",
    );
    await page.locator("#theme-toggle").click();
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Dark");
    expect(await page.evaluate(() => getComputedStyle(document.body).backgroundColor)).toBe(
      "rgb(26, 20, 17)",
    );
    await expect(page.locator("#logo")).toHaveAttribute("src", "/logo-dark.png");

    // The ant in the header is the README's logo, carried in the binary: it
    // loads (so the page's policy allows its own images). The header is dark in
    // both themes, so it is always the light-on-dark artwork.
    const logo = page.locator("#logo");
    const mark = await page.request.get(`${forge.url}/logo-dark.png`);
    expect(mark.status()).toBe(200);
    expect(mark.headers()["content-type"]).toBe("image/png");
    expect((await mark.body()).subarray(1, 4).toString()).toBe("PNG");
    await expect(logo).toHaveAttribute("src", "/logo-dark.png");
    expect(await logo.evaluate((img) => img.naturalWidth)).toBe(160);

    // A reload still knows; the choice is on this machine, in this browser.
    await page.reload();
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Dark");
    await page.locator("#theme-toggle").click();
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Auto");
    await expect(page.locator("#logo")).toHaveAttribute("src", "/logo-dark.png");
    await page.reload();
    await expect(page.locator("#theme-toggle")).toHaveText("Theme: Auto");
  });

  test("a narrow screen turns rows into labelled cards", async ({ page, forge }) => {
    forge.add("narrow", "true");
    await page.setViewportSize({ width: 420, height: 780 });
    await openDashboard(page, forge);

    await expect(page.locator("#panel-queue thead")).toBeHidden();
    const cells = row(page, "narrow").locator("td");
    await expect(cells.nth(2)).toHaveAttribute("data-label", "Project");
    // The buttons are still there, with nothing to label them.
    await expect(row(page, "narrow").getByRole("button", { name: "Drop it" })).toBeVisible();
    // The stats and the toolbar still fit.
    await expect(page.locator("#toolbar")).toBeVisible();
    await expect(page.locator("#search")).toBeVisible();
  });
});

test.describe("with the runner on", () => {
  test.use({ runner: true });

  test("a running task's log follows the agent as it writes", async ({ page, forge }) => {
    forge.add(
      "chatters",
      "for i in 1 2 3 4 5 6 7 8 9 10 11 12; do echo tick-$i; sleep 1; done",
    );
    await openDashboard(page, forge);

    await tab(page, "running").click();
    await expect(row(page, "chatters").locator(".badge")).toHaveText("Working");
    await row(page, "chatters").getByRole("button", { name: "Output" }).click();

    const body = page.locator("#logs-body");
    await expect(body).toContainText("tick-2");
    // No reopening, no reload: the same open view picks up the next lines.
    await expect(body).toContainText("tick-5", { timeout: 15_000 });
    await expect(page.locator("#logs-live")).toBeVisible();
  });
});

test.describe("with the runner off", () => {
  test("the end of a long log is shown, saying that is what it is", async ({ page, forge }) => {
    forge.add("firehose", "true");
    // A finished-looking run with a log far longer than the page will fetch,
    // so the view has to ask for the tail of it.
    rewrite(forge, "firehose", "running", ["attempts: 1", "started_at: 2026-10-25T10:00:00+02:00"]);
    const log = path.join(forge.home, "logs", "firehose.1.log");
    fs.mkdirSync(path.dirname(log), { recursive: true });
    fs.writeFileSync(log, `first-line-of-the-log\n${"x".repeat(300_000)}\nlast-line-of-the-log\n`);

    await openDashboard(page, forge);
    await tab(page, "running").click();
    await row(page, "firehose").getByRole("button", { name: "Output" }).click();

    await expect(page.locator("#logs-body")).toContainText("last-line-of-the-log");
    await expect(page.locator("#logs-body")).not.toContainText("first-line-of-the-log");
    await expect(page.locator("#logs-cut")).toBeVisible();
  });

  test("Copy prompt hands an agent everything the page knows about a failed task", async ({
    page,
    forge,
  }) => {
    forge.add("fix-login", "Fix the redirect loop after login");
    fail(forge, "fix-login", "exited with status 1");
    const log = path.join(forge.home, "logs", "fix-login.1.log");
    fs.mkdirSync(path.dirname(log), { recursive: true });
    fs.writeFileSync(log, "why-it-failed: the login post returns 405\nlast-line-of-the-log\n");

    await openDashboard(page, forge);
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await page.locator("#search").fill("login");

    // From the header, over the list: the facts the page holds, and no task
    // block, since nothing is in focus.
    await page.locator("#prompt-copy").click();
    await expect(page.locator("#toast")).toHaveText("Copied a prompt");
    const list = await page.evaluate(() => navigator.clipboard.readText());
    const version = await page.locator("#version").textContent();
    expect(version).not.toBe("");
    expect(list).toContain(version!);
    expect(list).toContain("~/home"); // where the queue lives
    expect(list).toContain("search “login”"); // what was narrowed
    expect(list).not.toContain("### fix-login");
    expect(list.trimEnd().endsWith("What went wrong:")).toBe(true);

    // With the task and its log open, the prompt carries the task and the end
    // of the log. The key, because an open drawer covers the header's button.
    await tab(page, "archive").click();
    await row(page, "fix-login").click();
    await page.locator("#task-body").getByRole("button", { name: "Output" }).click();
    await expect(page.locator("#logs-body")).toContainText("last-line-of-the-log");
    await page.keyboard.press("p");
    // The write is async: wait for the clipboard itself, not for the click.
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toContain("### fix-login");

    const text = await page.evaluate(() => navigator.clipboard.readText());
    expect(text).toContain(version!);
    expect(text).toContain("### fix-login");
    expect(text).toContain("exited with status 1");
    // The task's repo reads with `~` for the fixture's $HOME, as every table does.
    expect(text).toContain("~/repo");
    expect(text).toContain("why-it-failed: the login post returns 405");
    expect(text.trimEnd().endsWith("What went wrong:")).toBe(true);
    // Nothing secret: the dashboard's own token stays out of it.
    const token = await page.evaluate(() => TOKEN);
    expect(token).not.toBe("");
    expect(text).not.toContain(token);
  });

  test("Copy prompt drops terminal escapes and keeps a log's own code block inside its fence", async ({
    page,
    forge,
  }) => {
    forge.add("tricky-log", "Fix the parser");
    fail(forge, "tricky-log", "exited with status 1");
    const log = path.join(forge.home, "logs", "tricky-log.1.log");
    fs.mkdirSync(path.dirname(log), { recursive: true });
    // What an agent's tools really print: an OSC that renames the terminal
    // window, colour around a line, then a code block of their own. The title
    // and the colours are the terminal's, and the ``` must not close the fence
    // the prompt opens for the log.
    fs.writeFileSync(
      log,
      "\x1b]0;agent-window-title\x07\x1b[31mred-line\x1b[0m\n```\ncode-the-agent-printed\n```\n",
    );

    await openDashboard(page, forge);
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await tab(page, "archive").click();
    await row(page, "tricky-log").click();
    await page.locator("#task-body").getByRole("button", { name: "Output" }).click();
    await expect(page.locator("#logs-body")).toContainText("code-the-agent-printed");
    await page.keyboard.press("p");
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toContain("code-the-agent-printed");

    const text = await page.evaluate(() => navigator.clipboard.readText());
    expect(text).not.toContain("\x1b");
    expect(text).not.toContain("agent-window-title");
    expect(text).toContain("red-line"); // the line, without its colour
    // Four backticks around a log whose own longest run is three, so its block
    // stays inside the fence instead of ending it.
    expect(text).toContain("\n````text\n");
    expect(text).toContain("```\ncode-the-agent-printed\n```");
  });
});
