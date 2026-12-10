import { expect, type Page } from "@playwright/test";
import fs from "node:fs";
import { test } from "../e2e/production-policy-fixture";

const machinePath = "/assistant/machines?machine=fixture-machine&section=overview";
const shellId = "#nyxid-boot-shell";
const languages = ["en", "zh-CN", "zh-TW"];
const manifest = JSON.parse(fs.readFileSync("dist/.vite/manifest.json", "utf8")) as
  Record<string, { file: string }>;
const main = `**/${manifest["index.html"]!.file}`;
const appEntry = `**/${manifest["src/app-entry.tsx"]!.file}`;
const publicEntry = `**/${manifest["src/features/public-site/bootstrap.tsx"]!.file}`;

function documentRequests(page: Page) {
  const urls: string[] = [];
  page.on("request", (request) => {
    if (!request.isNavigationRequest() || request.frame() !== page.mainFrame()) return;
    const url = new URL(request.url());
    urls.push(url.pathname + url.search);
  });
  return urls;
}

async function expectBootShell(page: Page) {
  const shell = page.locator(`#root > ${shellId}`);
  await expect(shell).toHaveCount(1);
  await expect(shell.getByRole("heading", { name: "NyxID" })).toBeVisible();
  const status = shell.getByRole("status");
  await expect(status).toHaveAttribute("aria-live", "polite");
  const retry = shell.getByRole("link", { name: "Retry 重试 重試" });
  await expect(retry).toHaveAttribute("href", "");
  for (const language of languages) {
    await expect(status.locator(`[lang="${language}"]`)).toBeVisible();
    await expect(retry.locator(`[lang="${language}"]`)).toBeVisible();
  }
  return retry;
}

test("wrong-MIME entry leaves a keyboard Retry that reloads the document", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  let responses = 0;
  let apiRequests = 0;
  const navigations = documentRequests(page);
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.startsWith("/api/")) apiRequests++;
  });
  await page.route(main, (route) => {
    responses++;
    return route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>Fixture</title>" });
  });
  const rejected = page.waitForEvent("console", (event) => event.type() === "error" &&
    /module script.*MIME type.*text\/html/i.test(event.text()));
  const response = await page.goto(`${machinePath}#fixture`);
  expect(response?.headers()["content-security-policy"]).toContain("script-src-attr 'none'");
  await rejected;
  const retry = await expectBootShell(page);

  // Compare the same observation window as the incident reproduction.
  await new Promise<void>((resolve) => setTimeout(resolve, 17_000));
  await expect(retry).toBeVisible();
  expect(navigations).toEqual([machinePath]);
  expect(responses).toBe(1);
  expect(apiRequests).toBe(0);

  await page.keyboard.press("Tab");
  await expect(retry).toBeFocused();
  await expect(retry).not.toHaveCSS("outline-style", "none");
  await Promise.all([
    page.waitForEvent("domcontentloaded"),
    page.keyboard.press("Enter"),
  ]);
  await expect(page).toHaveURL((url) => url.pathname + url.search === machinePath && !url.hash);
  await expect(retry).toBeVisible();
  expect(navigations).toEqual([machinePath, machinePath]);
  expect(responses).toBe(2);
  expect(apiRequests).toBe(0);

  await page.unroute(main);
  await retry.click();
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.locator(shellId)).toHaveCount(0);
  expect(navigations.filter((url) => url === machinePath)).toHaveLength(3);
});

test("an aborted entry leaves the static shell visible", async ({ page }) => {
  let aborted = false;
  await page.route(main, (route) => {
    aborted = true;
    return route.abort();
  });
  await page.goto(machinePath);
  expect(aborted).toBe(true);
  await expectBootShell(page);
});

test("the shell remains until the first React commit", async ({ page }) => {
  let resume!: () => void;
  const ready = new Promise<void>((resolve) => { resume = resolve; });
  await page.route(appEntry, async (route) => { await ready; await route.continue(); });
  const requested = page.waitForRequest(appEntry);
  await page.goto(machinePath, { waitUntil: "commit" });
  await requested;
  try {
    await expectBootShell(page);
  } finally {
    resume();
  }
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.locator(shellId)).toHaveCount(0);
});

test("manual navigation after lazy-entry exhaustion keeps automatic recovery capped", async ({ page }) => {
  const navigations = documentRequests(page);
  const boots: string[] = [];
  page.on("console", (event) => {
    if (event.text().startsWith("[public-boot] Entry unavailable")) boots.push(event.text());
  });
  await page.route(appEntry, (route) => route.fulfill({ status: 404, body: "Missing fixture asset" }));
  await page.goto(machinePath, { waitUntil: "commit" });
  await expect.poll(() => boots.length).toBe(1);
  const retry = await expectBootShell(page);
  expect(navigations).toEqual([machinePath, machinePath]);
  await expect(page.getByText("NyxID could not load interactive controls.")).toHaveCount(0);

  await retry.click();
  await expect.poll(() => boots.length).toBe(2);
  await expect(retry).toBeVisible();
  await expect(page.getByText("NyxID could not load interactive controls.")).toHaveCount(0);
  expect(navigations).toEqual([machinePath, machinePath, machinePath]);
});

test.describe("without JavaScript", () => {
  test.use({ javaScriptEnabled: false });

  test("keeps emergency copy and native Retry visible", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const navigations = documentRequests(page);
    await page.goto(`${machinePath}#fixture`);
    const retry = await expectBootShell(page);
    for (const language of languages)
      await expect(page.locator(`${shellId} noscript [lang="${language}"]`)).toBeVisible();
    await retry.focus();
    await Promise.all([page.waitForEvent("domcontentloaded"), page.keyboard.press("Enter")]);
    await expect(page).toHaveURL((url) => url.pathname + url.search === machinePath && !url.hash);
    expect(navigations).toEqual([machinePath, machinePath]);
    await expect(retry).toBeVisible();
  });

  test("public pages show prerendered English and Chinese content", async ({ page }) => {
    for (const [path, language] of [["/pricing", "en"], ["/zh/pricing", "zh-CN"]]) {
      await page.goto(path!);
      await expect(page.locator("html")).toHaveAttribute("lang", language!);
      await expect(page.locator('#root[data-public-render="v1"] main h1')).toBeVisible();
      await expect(page.locator(shellId)).toHaveCount(0);
    }
  });
});

test("the public theme control works after hydration", async ({ page }) => {
  const hydrationErrors: string[] = [];
  page.on("console", (event) => {
    if (event.text().startsWith("[public-hydration]")) hydrationErrors.push(event.text());
  });
  await page.goto("/pricing");
  const toggle = page.locator("#root .public-theme-toggle").filter({ visible: true }).first();
  const initial = await toggle.getAttribute("aria-label");
  expect(initial).toMatch(/Switch to (day|night) mode/);
  await toggle.click();
  await expect(toggle).not.toHaveAttribute("aria-label", initial!);
  await expect(page.locator(shellId)).toHaveCount(0);
  expect(hydrationErrors).toEqual([]);
});

test("a failed public entry retains public content and its existing notice", async ({ page }) => {
  await page.route(publicEntry, (route) => route.fulfill({ status: 404, body: "Missing fixture asset" }));
  await page.goto("/pricing", { waitUntil: "commit" });
  await expect(page.locator('#root[data-public-render="v1"] main h1')).toBeVisible();
  const notice = page.getByRole("alert").filter({ hasText: "NyxID could not load interactive controls." });
  await expect(notice).toHaveCount(1);
  await expect(notice.getByRole("button", { name: "Retry" })).toBeVisible();
  await expect(page.locator(shellId)).toHaveCount(0);
});
