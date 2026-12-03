/** Real compiled backend + issue-owned provider only. Run with the coordinated
 * exclusive browser/provider slot; never use this against a shared deployment. */
import { randomUUID } from "node:crypto";
import { appendFileSync } from "node:fs";
import { test, expect } from "@playwright/test";

const origin = process.env.NYXID_WALLET_E2E_ORIGIN;
const provider = process.env.NYXID_WALLET_E2E_PROVIDER;
function loopback(value: string | undefined): string {
  if (!value || !["127.0.0.1", "localhost", "[::1]"].includes(new URL(value).hostname))
    throw new Error("Wallet acceptance requires an explicit issue-owned loopback URL.");
  return value.replace(/\/$/, "");
}

test("fresh signup observes durable setup, survives closing the browser, and recovers to ready zero", async ({ page, request, browser }) => {
  test.setTimeout(240_000);
  const base = loopback(origin);
  const providerBase = loopback(provider);
  const initial = await request.get(`${providerBase}/__control`);
  expect(initial.ok()).toBe(true);
  const control = await initial.json();
  expect(control.mode).toBe("ok");
  expect(control.hold).toBe(false);
  async function changeProvider(mode: "ok" | "outage") {
    const response = await request.post(`${providerBase}/__control`, { data: { mode, hold: false } });
    expect(response.ok()).toBe(true);
    appendFileSync(test.info().outputPath("provider-controls.jsonl"), JSON.stringify({ utc: new Date().toISOString(), mode, hold: false }) + "\n", { mode: 0o600 });
  }
  const email = `web-wallet-${randomUUID()}@example.test`;
  const password = `${randomUUID()}-Wallet1!`;
  const traffic: { path: string; method: string }[] = [];
  const observe = (url: string, method: string) => {
    const path = new URL(url).pathname;
    if (path.startsWith("/api/v1/billing")) traffic.push({ path, method });
  };
  page.on("request", req => observe(req.url(), req.method()));
  try {
    await changeProvider("outage");
    const signup = await page.request.post(`${base}/api/v1/auth/register`, {
      data: { email, password, display_name: "Web wallet acceptance" },
    });
    expect(signup.ok()).toBe(true);
    const { user_id: userId } = await signup.json();
    const login = await page.request.post(`${base}/api/v1/auth/login`, { data: { email, password, client: "web" } });
    expect(login.ok()).toBe(true);
    await page.goto(`${base}/billing`);
    const skip = page.getByRole("button", { name: "Skip for now" });
    await expect(skip.or(page.getByRole("heading", { name: "Billing & Usage", exact: true }))).toBeVisible();
    if (await skip.isVisible()) await skip.click();
    await expect(page.getByText(/Preparing your billing wallet|Wallet setup is temporarily unavailable/)).toBeVisible();
    await expect(page.getByRole("button", { name: "Provision Wallet" })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Check again" })).toBeVisible();
    await expect(page.getByRole("dialog", { name: "Add credits" })).toHaveCount(0);
    const pending = await page.request.get(`${base}/api/v1/billing/wallet/readiness`);
    expect((await pending.json()).wallet).toBeNull();
    const native = await page.request.get(`${base}/api/v1/billing/wallet/view`);
    expect(await native.json()).toBeNull();
    await page.screenshot({ path: test.info().outputPath("wallet-pending.png"), fullPage: true });
    await expect.poll(async () => {
      const response = await page.request.get(`${base}/api/v1/billing/wallet/readiness`);
      expect(response.ok()).toBe(true);
      return (await response.json()).status;
    }, { timeout: 30_000 }).toBe("failed");
    await expect(page.getByText("Wallet setup is temporarily unavailable. Setup will retry automatically.", { exact: true })).toBeVisible({ timeout: 15_000 });
    await page.screenshot({ path: test.info().outputPath("wallet-provider-failed.png"), fullPage: true });
    await changeProvider("ok");
    // The mounted client must advance from pending using read-only refreshes.
    await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible({ timeout: 90_000 });
    expect((await (await page.request.get(`${base}/api/v1/billing/wallet/readiness`)).json()).status).toBe("ready");
    // A second account completes without login or any wallet read.
    await changeProvider("outage");
    const secondEmail = `web-headless-${randomUUID()}@example.test`;
    const secondPassword = `${randomUUID()}-Wallet1!`;
    const secondSignup = await request.post(`${base}/api/v1/auth/register`, {
      data: { email: secondEmail, password: secondPassword, display_name: "Headless wallet acceptance" },
    });
    expect(secondSignup.ok()).toBe(true);
    const { user_id: secondId } = await secondSignup.json();
    const storage = await page.context().storageState();
    await page.close();
    await changeProvider("ok");
    // Watch only the issue-owned provider state while no client reads billing.
    await expect.poll(async () => {
      const state = await (await request.get(`${providerBase}/__control`)).json();
      return Boolean(state.wallets[secondId]);
    }, { timeout: 90_000 }).toBe(true);
    const context = await browser.newContext({ storageState: storage });
    try {
      const reopened = await context.newPage();
      reopened.on("request", req => observe(req.url(), req.method()));
      await reopened.goto(`${base}/billing`);
      await expect(reopened.getByRole("button", { name: "Add credits", exact: true })).toBeVisible({ timeout: 90_000 });
      const ready = await context.request.get(`${base}/api/v1/billing/wallet/readiness`);
      const result = await ready.json();
      expect(result.status).toBe("ready");
      expect(result.wallet.owner_id).toBe(userId);
      expect(result.wallet.available).toBe("0");
      expect(result.wallet.created).toBe(false);
      await expect(reopened.getByRole("heading", { name: "Available credits" })).toBeVisible();
      await expect(reopened.getByLabel("Current available benefits", { exact: true }).filter({ visible: true }).locator('p[title="0"]')).toHaveText("0 credits");
      expect(traffic.some(row => row.path === "/api/v1/billing/wallet/readiness")).toBe(true);
      expect(traffic.filter(row => row.path === "/api/v1/billing/wallet")).toEqual([]);
      expect(traffic.filter(row => row.method !== "GET")).toEqual([]);
      await reopened.screenshot({ path: test.info().outputPath("wallet-ready-zero.png"), fullPage: true });
      await test.info().attach("billing-requests.json", { body: JSON.stringify(traffic, null, 2), contentType: "application/json" });
      for (const account of [
        { email: secondEmail, password: secondPassword, id: secondId },
        { email, password, id: userId },
      ]) {
        const revoked = reopened.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/auth/logout" && response.request().method() === "POST", { timeout: 15_000 });
        await reopened.getByRole("button", { name: "User menu" }).click();
        await reopened.getByRole("menuitem", { name: "Log out" }).click();
        expect((await revoked).ok()).toBe(true);
        await expect(reopened.getByRole("heading", { name: "Available credits" })).toHaveCount(0);
        const switched = await context.request.post(`${base}/api/v1/auth/login`, {
          data: { email: account.email, password: account.password, client: "web" },
        });
        expect(switched.ok()).toBe(true);
        await reopened.goto(`${base}/billing`);
        const switchedSkip = reopened.getByRole("button", { name: "Skip for now" });
        await expect(switchedSkip.or(reopened.getByRole("heading", { name: "Billing & Usage", exact: true }))).toBeVisible();
        if (await switchedSkip.isVisible()) await switchedSkip.click();
        await expect(reopened.getByRole("button", { name: "Add credits", exact: true })).toBeVisible();
        const observed = await context.request.get(`${base}/api/v1/billing/wallet/readiness`);
        expect((await observed.json()).wallet.owner_id).toBe(account.id);
      }
    } finally { await context.close(); }
  } finally {
    await changeProvider("ok");
  }
});
