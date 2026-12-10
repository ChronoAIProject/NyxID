import { defineConfig } from "@playwright/test";
import { desktopChrome, sharedPlaywright } from "./playwright.shared";
export default defineConfig({
  ...sharedPlaywright,
  testDir: "./e2e-public",
  fullyParallel: false,
  workers: 1,
  timeout: 45000,
  reporter: [
    ["list"],
    ["json", { outputFile: "dist/public-browser-results.json" }],
  ],
  use: {
    baseURL: process.env.PUBLIC_TEST_ORIGIN || "http://127.0.0.1:4188",
    ...desktopChrome,
    contextOptions: { reducedMotion: "reduce" },
    trace: "retain-on-failure",
  },
});
