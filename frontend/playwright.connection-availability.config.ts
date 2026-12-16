import { defineConfig } from "@playwright/test";
import base from "./playwright.config";
import { fixtureWebServer } from "./playwright.shared";

const port = 4635;
export default defineConfig({
  ...base,
  testMatch: "composer-connection-availability.spec.ts",
  workers: 1,
  use: { ...base.use, baseURL: `http://localhost:${port}` },
  webServer: fixtureWebServer(port, { templateOrigins: true }),
});
