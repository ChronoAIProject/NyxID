import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { defineConfig } from "@playwright/test";
import { desktopChrome, sharedPlaywright } from "./playwright.shared";

const fixture = JSON.parse(readFileSync(process.env.NYXID_SSO_FIXTURE_FILE!, "utf8"));

export default defineConfig({
  ...sharedPlaywright,
  testDir: "./e2e-browser-sso",
  fullyParallel: false,
  outputDir: join(dirname(process.env.NYXID_SSO_FIXTURE_FILE!), "playwright-results"),
  workers: 1,
  timeout: 60_000,
  use: {
    ...desktopChrome,
    trace: "off",
    launchOptions: {
      executablePath: process.env.NYXID_CHROME_EXECUTABLE,
      args: [
        `--host-resolver-rules=MAP ${fixture.site} 127.0.0.1, MAP *.${fixture.site} 127.0.0.1`,
        `--ignore-certificate-errors-spki-list=${fixture.spki}`,
      ],
    },
  },
});
