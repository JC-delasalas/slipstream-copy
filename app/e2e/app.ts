// Runs the real Slipstream.exe and connects Playwright to its window. Files really are copied.
// Only the system file pickers are stood in for, because they sit outside the page.
import { chromium, test as base, type Page } from "@playwright/test";
import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const exe = process.env.SLIPSTREAM_EXE ?? join(process.env.CARGO_TARGET_DIR ?? "../target", "release/Slipstream.exe");
const freePort = () => new Promise<number>((ok) => { const s = createServer().listen(0, "127.0.0.1", () => { const p = (s.address() as { port: number }).port; s.close(() => ok(p)); }); });

export class App {
  page!: Page;
  errors: string[] = [];
  private child?: ChildProcess;
  constructor(readonly dir: string) {}
  path(...p: string[]) { return join(this.dir, ...p); }

  file(name: string, data: string | number) {
    const p = this.path(name);
    mkdirSync(dirname(p), { recursive: true });
    writeFileSync(p, typeof data === "number" ? randomBytes(data) : data);
    return p;
  }

  async start(...args: string[]) {
    if (!existsSync(exe)) throw new Error(`Build the app first: ${exe} is missing`);
    if (execFileSync("tasklist", ["/FI", "IMAGENAME eq Slipstream.exe", "/NH"], { encoding: "utf8" }).includes("Slipstream.exe")) throw new Error("Close Slipstream before running these tests");
    const port = await freePort();
    this.child = spawn(exe, args, { env: { ...process.env, SLIPSTREAM_DATA: this.path("data"), WEBVIEW2_USER_DATA_FOLDER: this.path("webview"), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` }, stdio: "ignore" });
    for (let i = 0; ; i++) {
      try {
        const browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`);
        const page = browser.contexts()[0]?.pages()[0];
        if (page) { this.page = page; break; }
        await browser.close();
      } catch (e) { if (i > 80) throw e; }
      await new Promise((r) => setTimeout(r, 250));
    }
    this.page.on("pageerror", (e) => this.errors.push(e.message));
    this.page.on("console", (m) => { if (m.type() === "error") this.errors.push(m.text()); });
    await this.page.getByRole("heading", { name: "Transfers" }).waitFor();
  }

  /** Opens a second copy, the way Explorer does. */
  again(...args: string[]) { spawn(exe, args, { stdio: "ignore" }); }

  /** Answers the next system dialogs with this value. */
  async answer(dialog: "open" | "save" | "message", value: unknown) {
    const at = new RegExp(`plugin(%3A|:)dialog(%7C|\\|)${dialog}`, "i");
    await this.page.unroute(at);
    await this.page.route(at, (r) => r.fulfill({ status: 200, contentType: "application/json", headers: { "Tauri-Response": "ok", "Access-Control-Allow-Origin": "*", "Access-Control-Expose-Headers": "*" }, body: JSON.stringify(value) }));
  }

  async choose(from: string[], to: string[]) {
    await this.answer("open", from);
    await this.page.getByRole("region", { name: "From" }).getByRole("button", { name: "Add folder" }).click();
    await this.page.getByRole("region", { name: "From" }).getByRole("listitem").first().waitFor();
    await this.answer("open", to);
    await this.page.getByRole("region", { name: "To", exact: true }).getByRole("button", { name: "Add folder" }).click();
    await this.page.getByRole("region", { name: "To", exact: true }).getByRole("listitem").nth(to.length - 1).waitFor();
  }

  /** Ends the process at once, like a crash or power cut. */
  async kill() {
    const c = this.child;
    this.child = undefined;
    if (!c || c.exitCode !== null) return;
    const gone = new Promise((r) => c.once("exit", r));
    execFileSync("taskkill", ["/PID", String(c.pid), "/T", "/F"], { stdio: "ignore" });
    await gone;
  }
}

export const test = base.extend<{ app: App }>({
  app: async ({}, use, info) => {
    const app = new App(mkdtempSync(join(tmpdir(), "slipstream-e2e-")));
    await use(app);
    if (info.status !== info.expectedStatus && app.page) await app.page.screenshot({ path: info.outputPath("failure.png") }).catch(() => {});
    await app.kill();
    rmSync(app.dir, { recursive: true, force: true, maxRetries: 20, retryDelay: 250 });
    base.expect(app.errors, "errors in the app window").toEqual([]);
  },
});
export { expect } from "@playwright/test";
