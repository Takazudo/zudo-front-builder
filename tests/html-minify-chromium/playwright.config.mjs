import { defineConfig } from "@playwright/test";
import { join } from "node:path";
import { engineProject } from "../webkit-token/engine.mjs";

const REPO_ROOT = process.cwd();
export const ON_PORT = 4341;
export const OFF_PORT = 4342;

// Consumes the two builds `html_minify_build` preserves under
// target/html-minify-chromium/{on,off} (#5194).
export default defineConfig({
  testDir: REPO_ROOT,
  testMatch: "tests/html-minify-chromium/*.chromium.spec.mjs",
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: "list",
  outputDir: join(REPO_ROOT, "test-results", "html-minify-chromium"),
  use: { trace: "on-first-retry" },
  projects: [engineProject],
  webServer: [
    {
      command: `node tests/html-minify-chromium/serve.mjs ${ON_PORT} on`,
      url: `http://127.0.0.1:${ON_PORT}/`,
      reuseExistingServer: false,
      cwd: REPO_ROOT,
      timeout: 15_000,
    },
    {
      command: `node tests/html-minify-chromium/serve.mjs ${OFF_PORT} off`,
      url: `http://127.0.0.1:${OFF_PORT}/`,
      reuseExistingServer: false,
      cwd: REPO_ROOT,
      timeout: 15_000,
    },
  ],
});
