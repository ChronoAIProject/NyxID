import { defineConfig } from "@playwright/test";
import { desktopChrome, fixtureWebServer, sharedPlaywright } from "./playwright.shared";

const port = 4687;
export default defineConfig({
  testDir: "./e2e",
  testMatch: "pricing-alignment.spec.ts",
  workers: 1,
  ...sharedPlaywright,
  timeout: 60_000,
  use: { baseURL: `http://127.0.0.1:${port}`, trace: "retain-on-failure" },
  projects: [{ name: "chromium", use: { ...desktopChrome } }],
  webServer: fixtureWebServer(port, { host: "127.0.0.1" }),
});
