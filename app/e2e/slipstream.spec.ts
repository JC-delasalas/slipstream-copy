import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { expect, test } from "./app";

const same = (a: string, b: string) => expect(readFileSync(a).equals(readFileSync(b)), `${b} matches ${a}`).toBe(true);

test("starts empty, with nothing to press by mistake", async ({ app }) => {
  await app.start();
  await expect(app.page.getByText("Nothing has been copied yet.")).toBeVisible();
  await expect(app.page.getByRole("button", { name: "Copy files" })).toBeDisabled();
  await expect(app.page.getByText(/^Version \d+\.\d+\.\d+$/)).toBeVisible();
});

test("copies a folder to two places and checks both", async ({ app }) => {
  const a = app.file("src/a.bin", 3_000_000), b = app.file("src/deep/ünï 文件.txt", "hello"), c = app.file("src/empty.txt", "");
  await app.start();
  await app.choose([app.path("src")], [app.path("one"), app.path("two")]);
  await app.page.getByRole("button", { name: "Preview" }).click();
  await expect(app.page.getByText(/to write: 6 new|to write: 3 new/)).toBeVisible();
  await app.page.getByRole("button", { name: "Copy files" }).click();
  await expect(app.page.getByText("all copies match")).toBeVisible();
  for (const d of ["one", "two"]) {
    same(a, app.path(d, "src/a.bin"));
    same(b, app.path(d, "src/deep/ünï 文件.txt"));
    same(c, app.path(d, "src/empty.txt"));
  }
});

test("a second run skips what is already there", async ({ app }) => {
  app.file("src/a.txt", "a");
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByRole("button", { name: "Copy files" }).click();
  await app.page.getByRole("button", { name: "Run again" }).click();
  await expect(app.page.getByText("1 already there")).toBeVisible();
});

test("pause holds, resume finishes", async ({ app }) => {
  const f = app.file("src/big.bin", 60_000_000);
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByText("More options").click();
  await app.page.getByLabel("Speed limit (MB/s)").fill("10");
  await app.page.getByRole("button", { name: "Copy files" }).click();
  await app.page.getByRole("button", { name: "Pause" }).click();
  const status = app.page.getByText(/^Paused at/);
  await expect(status).toBeVisible();
  await app.page.waitForTimeout(1000);
  const held = await status.textContent();
  await app.page.waitForTimeout(2000);
  expect(await status.textContent()).toBe(held);
  expect(existsSync(app.path("out/src/big.bin")), "an unfinished file must not carry its real name").toBe(false);
  await app.page.getByRole("button", { name: "Resume" }).click();
  await app.page.getByRole("combobox", { name: "Limit" }).selectOption("none");
  await expect(app.page.getByText("all copies match")).toBeVisible();
  same(f, app.path("out/src/big.bin"));
});

test("continues after the app is killed", async ({ app }) => {
  const f = app.file("src/big.bin", 400_000_000);
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByText("More options").click();
  await app.page.getByLabel("Speed limit (MB/s)").fill("50");
  await app.page.getByRole("button", { name: "Copy files" }).click();
  await expect(app.page.getByRole("progressbar")).toBeVisible();
  await app.page.waitForTimeout(5000);
  await app.kill();
  expect(existsSync(app.path("out/src/big.bin"))).toBe(false);
  await app.start();
  await expect(app.page.getByText("Slipstream closed before this finished.")).toBeVisible();
  await app.page.getByRole("button", { name: "Continue" }).click();
  await expect(app.page.getByText("was already there from last time")).toBeVisible();
  await expect(app.page.getByText("all copies match")).toBeVisible({ timeout: 40_000 });
  same(f, app.path("out/src/big.bin"));
  expect(readdirSync(app.path("out/src"))).toEqual(["big.bin"]);
});

test("mirror asks before removing, and sets the extras aside", async ({ app }) => {
  app.file("src/keep.txt", "keep");
  app.file("out/extra.txt", "extra");
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByText("Mirror", { exact: true }).click();
  const go = app.page.getByRole("button", { name: "Mirror files" });
  await app.answer("message", "Cancel");
  await go.click();
  await expect(app.page.getByText("1 extra item to remove")).toBeVisible();
  await app.page.waitForTimeout(500);
  expect(existsSync(app.path("out/extra.txt")), "cancel changes nothing").toBe(true);
  expect(existsSync(app.path("out/keep.txt"))).toBe(false);
  await app.answer("message", "Mirror");
  await go.click();
  await expect(app.page.getByText("all copies match")).toBeVisible();
  expect(existsSync(app.path("out/extra.txt"))).toBe(false);
  expect(readFileSync(app.path("out/keep.txt"), "utf8")).toBe("keep");
  const aside = readdirSync(app.path("out/.slip-removed"), { recursive: true }).map(String);
  expect(aside.some((p) => p.endsWith("extra.txt")), "the extra file is kept aside").toBe(true);
});

test("move deletes the original only after copying it", async ({ app }) => {
  app.file("src/a.txt", "moved");
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByText("Move", { exact: true }).click();
  await app.page.getByRole("button", { name: "Move files" }).click();
  await expect(app.page.getByText("all copies match")).toBeVisible();
  expect(readFileSync(app.path("out/src/a.txt"), "utf8")).toBe("moved");
  expect(existsSync(app.path("src/a.txt"))).toBe(false);
});

test("saved checksums catch a file that changes later", async ({ app }) => {
  app.file("src/a.txt", "good");
  app.file("src/b.txt", "fine");
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByRole("button", { name: "Copy files" }).click();
  const sums = app.path("out/checksums.xxh3"), report = app.path("report.html");
  await app.answer("save", sums);
  await app.page.getByRole("button", { name: "Save checksums" }).click();
  await expect(app.page.getByText(`Saved to ${sums}`)).toBeVisible();
  await app.answer("save", report);
  await app.page.getByRole("button", { name: "Save report" }).click();
  await expect(app.page.getByText(`Saved to ${report}`)).toBeVisible();
  expect(readFileSync(report, "utf8")).toContain("a.txt");
  await app.answer("open", sums);
  const check = app.page.getByRole("button", { name: "Check files against a checksum file" });
  await check.click();
  await expect(app.page.getByText("2 files match, 0 changed")).toBeVisible();
  writeFileSync(app.path("out/src/a.txt"), "baad");
  await check.click();
  await expect(app.page.getByText("1 file match, 1 changed")).toBeVisible();
});

test("saved jobs survive a restart", async ({ app }) => {
  app.file("src/a.txt", "a");
  await app.start();
  await app.choose([app.path("src")], [app.path("out")]);
  await app.page.getByRole("button", { name: "Save job" }).click();
  await app.page.getByLabel("Name for this job").fill("Nightly");
  await app.page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(app.page.getByLabel("Saved jobs")).toBeVisible();
  await app.kill();
  await app.start();
  await app.page.getByLabel("Saved jobs").selectOption("Nightly");
  await expect(app.page.getByRole("button", { name: "Copy files" })).toBeEnabled();
});

test("files opened from Explorer land in the window already open", async ({ app }) => {
  const a = app.file("first file.txt", "1"), b = app.file("second.txt", "2");
  await app.start(a);
  const from = app.page.getByRole("region", { name: "From" }).getByRole("listitem");
  await expect(from).toHaveCount(1);
  app.again(b);
  await expect(from).toHaveCount(2);
});

test("says so when a copy cannot work", async ({ app }) => {
  app.file("src/a.txt", "a");
  await app.start();
  await app.choose([app.path("src")], [app.path("src/inside")]);
  await app.page.getByRole("button", { name: "Copy files" }).click();
  await expect(app.page.locator(".bad")).toContainText("Choose a destination outside the source");
  expect(existsSync(app.path("src/inside/src/inside"))).toBe(false);
});

test("the Explorer entry can be turned on and off", async ({ app }) => {
  const key = (k: string) => { try { return execFileSync("reg", ["query", `HKCU\\Software\\Classes\\${k}\\shell\\Slipstream\\command`, "/ve"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }); } catch { return ""; } };
  test.skip(key("*") !== "", "already turned on for this user");
  await app.start();
  const box = app.page.getByLabel(/when I right-click files/);
  await box.click();
  await expect(box).toBeChecked();
  for (const k of ["*", "Directory"]) expect(key(k)).toMatch(/"[^"]+Slipstream\.exe" "%1"/);
  await box.click();
  await expect(box).not.toBeChecked();
  for (const k of ["*", "Directory"]) expect(key(k)).toBe("");
});
