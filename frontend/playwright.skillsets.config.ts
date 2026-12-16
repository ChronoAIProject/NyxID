import { defineConfig } from "@playwright/test";
import base from "./playwright.config";
import { fixtureWebServer } from "./playwright.shared";
const port = Number(process.env.NYXID_SKILLSET_E2E_PORT ?? 4793);
export default defineConfig({
  ...base,
  workers: 1,
  use: { ...base.use, baseURL: `http://localhost:${port}` },
  webServer: fixtureWebServer(port, { timeout: 120_000 }),
});
