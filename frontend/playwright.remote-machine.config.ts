import { defineConfig } from "@playwright/test";
import { desktopChrome, sharedPlaywright } from "./playwright.shared";
export default defineConfig({
  ...sharedPlaywright,
  testDir: "./e2e",
  testMatch: "remote-machines.spec.ts",
  workers: 1,
  timeout: 30000,
  outputDir: process.env.P4_E2E_OUTPUT_DIR ?? "./test-results/remote-machines",
  use: {
    baseURL: "http://localhost:4627",
    ...desktopChrome,
    channel: process.env.P4_E2E_CHANNEL ?? "chrome",
    serviceWorkers: "block",
    trace: "off",
    screenshot: "off",
  },
  webServer: {
    command:
      "BACKEND_URL=http://127.0.0.1:9 npm run dev -- --mode test --host localhost --port 4627 --strictPort",
    url: "http://localhost:4627",
    reuseExistingServer: false,
    timeout: 60000,
  },
});
