import { defineConfig } from "@playwright/test";
import { desktopChrome, sharedPlaywright } from "../playwright.shared";

// Only the disposable-stack runner sets this origin. Keep the existing
// issue-specific suites available through their original configuration.
const coreOrigin = process.env.NYXID_CORE_E2E_ORIGIN;
if (coreOrigin && !/^http:\/\/127\.0\.0\.1:\d+$/.test(coreOrigin)) {
  throw new Error("Core E2E requires the disposable loopback stack");
}

// Local backend only; intentionally separate from the HTTP-fixture E2E suite.
// Start Vite with BACKEND_URL and FRONTEND_URL matching that backend, then:
// NYXID_LOCAL_AUTH_ORIGIN=http://127.0.0.1:3122 pnpm exec playwright test --config e2e-local/playwright.config.ts
export default defineConfig({
  ...sharedPlaywright,
  testDir: ".",
  ...(coreOrigin
    ? {
        testMatch: "core-flow.spec.ts",
        outputDir: process.env.NYXID_CORE_E2E_RESULTS ?? "../test-results/core-backend/playwright",
      }
    : { testIgnore: "core-flow.spec.ts" }),
  workers: 1,
  timeout: 45_000,
  use: {
    ...(coreOrigin ? desktopChrome : {}),
    headless: true,
    viewport: { width: 1200, height: 1000 },
    ...(coreOrigin ? {
      baseURL: coreOrigin,
      locale: "en-US",
      serviceWorkers: "block",
      trace: "retain-on-failure",
      screenshot: "only-on-failure",
    } : {}),
  },
});
