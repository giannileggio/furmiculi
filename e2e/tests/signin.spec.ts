import { test, expect, type Page } from "@playwright/test";
import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";

// A dashboard serving other machines, reached the way another machine would:
// by an address that isn't loopback, over plain HTTP. That is not a "secure
// context", so `navigator.clipboard` doesn't exist there, which the other
// specs (all on 127.0.0.1) can't show.

const FURMI_BIN =
  process.env.FURMI_BIN ?? path.resolve(__dirname, "../../target/debug/furmi");
const TOKEN = "e2e-dashboard-token-of-decent-length";
const ADDRESS = Object.values(os.networkInterfaces())
  .flatMap((i) => i ?? [])
  .find((i) => i.family === "IPv4" && !i.internal)?.address;

test.skip(!ADDRESS, "this machine has no address but loopback");

let home: string;
let child: ChildProcess;
let url: string;

test.beforeEach(async () => {
  home = fs.mkdtempSync(path.join(os.tmpdir(), "furmi-signin-"));
  const env = { ...process.env, HOME: home };
  execFileSync(FURMI_BIN, ["--home", home, "init", "--agent", "claude", "--no-global-skill"], { env });
  const tokenFile = path.join(home, "web-token");
  fs.writeFileSync(tokenFile, `${TOKEN}\n`, { mode: 0o600 });
  child = spawn(
    FURMI_BIN,
    ["--home", home, "web", "--no-open", "--listen", "0.0.0.0:0", "--token-file", tokenFile, "--allowed-host", "*"],
    { env, stdio: ["ignore", "pipe", "pipe"] },
  );
  let output = "";
  url = await new Promise<string>((resolve, reject) => {
    const read = (chunk: Buffer) => {
      output += chunk;
      const port = /^Dashboard: http:\/\/0\.0\.0\.0:(\d+)/m.exec(output)?.[1];
      if (port) resolve(`http://${ADDRESS}:${port}`);
    };
    child.stdout!.on("data", read);
    child.stderr!.on("data", read);
    child.on("exit", () => reject(new Error(`the dashboard exited: ${output}`)));
  });
});

test.afterEach(() => {
  child.kill();
  fs.rmSync(home, { recursive: true, force: true });
});

/** What is on the clipboard, found the only way such a page allows: pasting. */
async function pasted(page: Page): Promise<string> {
  await page.evaluate(() => {
    const box = document.createElement("textarea");
    box.id = "paste-probe";
    (document.querySelector(".overlay.active .modal") ?? document.body).append(box);
    box.focus();
  });
  await page.keyboard.press("ControlOrMeta+V");
  const text = await page.locator("#paste-probe").inputValue();
  await page.locator("#paste-probe").evaluate((el) => el.remove());
  return text;
}

async function signIn(page: Page, remember: boolean) {
  await page.goto(url);
  await page.getByLabel("Paste the dashboard token").fill(TOKEN);
  if (remember) await page.getByLabel(/Keep this browser signed in/).check();
  await page.getByRole("button", { name: "Open" }).click();
  await expect(page.locator("#setup-open")).toBeVisible();
}

test("the sign-in page copies its commands over plain HTTP", async ({ page }) => {
  await page.goto(url);
  expect(await page.evaluate(() => window.isSecureContext)).toBe(false);
  const buttons = page.getByRole("button", { name: "Copy" });
  await expect(buttons).toHaveCount(2);
  await buttons.first().click();
  await expect(page.locator(".copy").first()).toHaveText("Copied");
  expect(await pasted(page)).toMatch(/^furmi --home .* open --print$/);
  await buttons.last().click();
  expect(await pasted(page)).toMatch(/^cat .*web-token$/);
});

test("a signed-in browser adds another device by link", async ({ page, browser }) => {
  await signIn(page, true);
  const [cookie] = await page.context().cookies();
  expect(cookie.expires - Date.now() / 1000).toBeGreaterThan(29 * 86400);

  await page.locator("#setup-open").click();
  await page.getByRole("button", { name: "Add a device" }).click();
  await expect(page.locator("#device-url")).toContainText(`${url}/?pair=`);
  const link = await page.locator("#device-url").innerText();
  expect(link).not.toContain(TOKEN);
  await expect(page.locator("#device-qr")).toBeVisible();
  expect(await page.locator("#device-qr").evaluate((i: HTMLImageElement) => i.naturalWidth)).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Copy link" }).click();
  await expect(page.locator("#toast")).toHaveText("Copied the link");
  expect(await pasted(page)).toBe(link);
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/setup.png` });

  const phone = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const other = await phone.newPage();
  await other.goto(link);
  if (process.env.SHOTS) await other.screenshot({ path: `${process.env.SHOTS}/pair.png` });
  await other.getByRole("button", { name: "Sign in this device" }).click();
  await expect(other.locator("#setup-open")).toBeVisible();
  expect(other.url()).not.toContain("pair=");
  if (process.env.SHOTS) {
    const fresh = await (await browser.newContext()).newPage();
    await fresh.goto(link);
    await expect(fresh.getByText("That link no longer works").first()).toBeVisible();
    await fresh.goto(url);
    await fresh.screenshot({ path: `${process.env.SHOTS}/signin.png`, fullPage: true });
  }
  await phone.close();
});
