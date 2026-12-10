import { defineConfig } from "@playwright/test";
import { desktopChrome, fixtureWebServer, sharedPlaywright } from "./playwright.shared";

/**
 * E2E harness for the assistant chat flows (docs/chat/07-testing-and-gaps.md).
 *
 * Runs the real app in Vite dev mode against the assistant HTTP fixture boundary
 * (`/assistant?mock=1` — see src/lib/assistant/assistant-http-fixtures.ts). No
 * backend or auth is required: the fixture route seeds a mock user and serves
 * deterministic history JSON, control responses, and chunked SSE streams.
 *
 * Dedicated strict port so parallel worktrees racing for :3000 can never serve
 * a different checkout to these tests (see reference_vite_worktree_collision).
 *
 * One command: `npm run test:e2e` (from frontend/).
 */
const PORT = Number(process.env.NYXID_E2E_PORT ?? 4611);

export default defineConfig({
  testDir: "./e2e",
  // This suite exercises actual HTTP clients with its dedicated development-mode server.
  testIgnore: ["**/platform-personal.spec.ts", "**/platform-setups.spec.ts"],
  fullyParallel: true,
  workers: 3,
  ...sharedPlaywright,
  timeout: 45_000,
  use: {
    baseURL: `http://localhost:${String(PORT)}`,
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { ...desktopChrome } }],
  webServer: fixtureWebServer(PORT, { templateOrigins: true }),
});
