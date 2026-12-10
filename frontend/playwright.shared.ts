import { devices } from "@playwright/test";

export const desktopChrome = devices["Desktop Chrome"];

export const sharedPlaywright = {
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: "list" as const,
};

export function fixtureWebServer(port: number, {
  host = "localhost",
  timeout = 90_000,
  templateOrigins = false,
} = {}) {
  const url = `http://${host}:${port}`;
  return {
    ...(templateOrigins ? { env: {
      VITE_WEBSITE_TEMPLATE_APP_ORIGIN: "https://staging.nyxid.ai",
      VITE_WEBSITE_TEMPLATE_API_ORIGIN: url,
    } } : {}),
    command: `npm run dev -- --config vite.e2e.config.ts --mode test --host ${host} --port ${port} --strictPort`,
    url,
    reuseExistingServer: false,
    timeout,
  };
}
