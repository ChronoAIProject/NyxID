import { defineConfig } from "@playwright/test";
import base from "./playwright.config";
const port = Number(process.env.NYXID_SKILLSET_E2E_PORT ?? 4793);
export default defineConfig({
  ...base,
  workers: 1,
  use: { ...base.use, baseURL: `http://localhost:${port}` },
  webServer: { command: `npm run dev -- --config vite.e2e.config.ts --mode test --port ${port} --strictPort`, url: `http://localhost:${port}`, reuseExistingServer: false, timeout: 120_000 },
});
