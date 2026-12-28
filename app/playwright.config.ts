import { defineConfig } from "@playwright/test";
// One app window at a time: Slipstream hands a second launch to the window already open.
export default defineConfig({ testDir: "e2e", workers: 1, timeout: 60_000, expect: { timeout: 15_000 }, reporter: "list", outputDir: "../test-results" });
