/** Actual compiled issue-local API and provider. All credentials/artifacts stay
 * in the coordinator's private fixture directory; one provider-control owner. */
import { createHash, randomUUID } from "node:crypto";
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { test, expect, type APIRequestContext, type Page } from "@playwright/test";

type Account = { user_id: string; email: string; password: string; access_token: string };
type Fixtures = {
  admin: Account;
  second_person: Account;
  benefits_pending: Account;
  organizations: { admin_owned: string; member_only_for_admin: string };
};
function local(value: string | undefined) {
  if (!value || !["localhost", "127.0.0.1", "[::1]"].includes(new URL(value).hostname))
    throw new Error("Explicit issue-owned loopback origins are required");
  return value.replace(/\/$/, "");
}
const base = process.env.NYXID_WALLET_E2E_ORIGIN?.replace(/\/$/, "") ?? "";
const provider = process.env.NYXID_WALLET_E2E_PROVIDER?.replace(/\/$/, "") ?? "";
function fixtures(): Fixtures {
  const file = process.env.NYXID_WALLET_E2E_CREDENTIALS;
  if (!file) throw new Error("Explicit private fixture credential file is required");
  return JSON.parse(readFileSync(file, "utf8")) as Fixtures;
}
async function json<T>(request: Promise<import("@playwright/test").APIResponse>): Promise<T> {
  const response = await request;
  expect(response.ok(), `HTTP ${response.status()} for ${new URL(response.url()).pathname}`).toBe(true);
  return response.json() as Promise<T>;
}
async function control(request: APIRequestContext, data?: { mode?: "ok" | "outage"; hold?: boolean }) {
  const result = await json<{ mode: string; hold: boolean; calls: { owner?: string; path: string; query: Record<string, string[]> }[] }>(
    data ? request.post(`${provider}/__control`, { data }) : request.get(`${provider}/__control`),
  );
  if (data) appendFileSync(test.info().outputPath("provider-controls.jsonl"), JSON.stringify({ utc: new Date().toISOString(), settings: data, result: { mode: result.mode, hold: result.hold } }) + "\n", { mode: 0o600 });
  return result;
}
async function login(page: Page, account: Account) {
  await json(page.request.post(`${base}/api/v1/auth/login`, {
    data: { email: account.email, password: account.password, client: "web" },
  }));
}
async function billing(page: Page, suffix = "") {
  await page.goto(`${base}/billing${suffix}`);
  const skip = page.getByRole("button", { name: "Skip for now" });
  await expect(skip.or(page.getByRole("heading", { name: "Billing & Usage", exact: true }))).toBeVisible();
  if (await skip.isVisible()) await skip.click();
  await expect(page.getByRole("heading", { name: "Billing & Usage", exact: true })).toBeVisible();
}
async function billingSection(page: Page, section: "billing/benefits" | "billing/topup") {
  await page.locator(`button[data-drawer-page-trigger="${section}"]`).click();
}
function traffic(page: Page) {
  const rows: { path: string; method: string; query: string }[] = [];
  page.on("request", request => {
    const url = new URL(request.url());
    if (url.pathname.startsWith("/api/v1/billing")) rows.push({ path: url.pathname, method: request.method(), query: url.search });
  });
  return rows;
}
async function evidence(page: Page, label: string) {
  await page.screenshot({ path: test.info().outputPath(`${label}.png`), fullPage: true, animations: "disabled" });
  writeFileSync(test.info().outputPath(`${label}-accessibility.yml`), await page.locator("body").ariaSnapshot(), { mode: 0o600 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
}
async function focusRead(page: Page, rows: ReturnType<typeof traffic>) {
  await page.waitForLoadState("networkidle");
  const before = rows.filter(row => row.path.endsWith("/readiness")).length;
  // Chrome automation forces visible/focused pages, including headed sessions.
  // Drive only the browser lifecycle input; HTTP and readiness remain real.
  await page.evaluate(() => {
    const original = Object.getOwnPropertyDescriptor(document, "visibilityState");
    try {
      Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
      window.dispatchEvent(new Event("visibilitychange"));
    } finally {
      if (original) Object.defineProperty(document, "visibilityState", original);
      else Reflect.deleteProperty(document, "visibilityState");
    }
    window.dispatchEvent(new Event("visibilitychange"));
  });
  await expect.poll(() => rows.filter(row => row.path.endsWith("/readiness")).length, { timeout: 2000, intervals: [50] }).toBe(before + 1);
  writeFileSync(test.info().outputPath("focus-driver.json"), JSON.stringify({ driver: "browser visibility lifecycle event injection", realReadinessHTTP: true, immediateDeduplicatedReads: 1, nativeOSWindowActivation: "not claimed" }), { mode: 0o600 });
}

function observeOnly(rows: ReturnType<typeof traffic>) {
  expect(rows.some(row => row.path === "/api/v1/billing/wallet/readiness")).toBe(true);
  expect(rows.filter(row => row.path === "/api/v1/billing/wallet")).toEqual([]);
  expect(rows.filter(row => row.method !== "GET")).toEqual([]);
}
function ownerSnapshot(owner: string, label: string) {
  // Read only, exact issue DB/container. Include setup and owner financial state
  // after setup cleanup, rather than attributing independent worker changes to GET.
  const collections = ["billing_wallet", "billing_ledger", "billing_accounts", "billing_profiles", "billing_tax_profiles", "billing_wallet_refresh_requests", "billing_wallet_setups", "credit_grants", "billing_topup_sessions", "usage_meter"];
  const selector = { $or: [{ owner_id: owner }, { recipient_user_id: owner }, { user_id: owner }, { _id: owner }] };
  const script = `print(EJSON.stringify(${JSON.stringify(collections)}.map(c=>[c,db.getCollection(c).find(${JSON.stringify(selector)}).sort({_id:1}).toArray()])))`;
  const bytes = execFileSync("docker", ["exec", "nyxid-3222-wallet-mongo", "mongosh", "--port", "27222", "nyxid3222_acceptance", "--quiet", "--eval", script]);
  writeFileSync(test.info().outputPath(`${label}.ejson`), bytes, { mode: 0o600 });
  return createHash("sha256").update(bytes).digest("hex");
}

test.beforeEach(async ({ request }) => {
  local(base);
  local(provider);
  const state = await control(request);
  expect(state.mode).toBe("ok");
  expect(state.hold).toBe(false);
  writeFileSync(test.info().outputPath("provider-baseline.json"), JSON.stringify({ utc: new Date().toISOString(), mode: state.mode, hold: state.hold }), { mode: 0o600 });
});
test.afterEach(async ({ request }) => {
  const state = await control(request, { mode: "ok", hold: false });
  expect(state.mode).toBe("ok");
  expect(state.hold).toBe(false);
});

test("pending real benefits, allowance and usage survive bounded pause, reentry and connectivity recovery", async ({ page, request }) => {
  test.setTimeout(90_000);
  const fixture = fixtures();
  await login(page, fixture.benefits_pending);
  const existing = await json<{ allowances: { allowance: { id: string; service_slug: string; quantity: number } }[] }>(page.request.get(`${base}/api/v1/billing/allowances`));
  const administrator = await json<{ access_token: string }>(request.post(`${base}/api/v1/auth/login`, { data: { email: fixture.admin.email, password: fixture.admin.password, client: "cli" } }));
  const catalog = await json<{ entries: { slug: string; name: string }[] }>(page.request.get(`${base}/api/v1/catalog`));
  const targetService = catalog.entries[0]!;
  const allowance = existing.allowances.find(row => row.allowance.service_slug === targetService.slug && row.allowance.quantity === 3600)?.allowance ?? await json<{ id: string }>(request.post(`${base}/api/v1/admin/credits/allowances`, {
    headers: { Authorization: `Bearer ${administrator.access_token}` },
    data: { service_ref: targetService.slug, metric: "requests", quantity: 3600, recurrence: "daily", target_kind: "selected_users", target_user_ids: [fixture.benefits_pending.user_id] },
  }));
  await page.clock.install();
  const rows = traffic(page);
  await billing(page);
  const benefits = page.getByLabel("Current available benefits", { exact: true }).filter({ visible: true });
  const pending = benefits.getByText("Preparing your billing wallet. Setup continues even if you close this page.", { exact: true });
  await expect(pending).toBeVisible();
  await expect(benefits).toContainText("10 credits");
  await billingSection(page, "billing/benefits");
  await expect(page.getByText("Free allowances", { exact: true }).filter({ visible: true }).first()).toBeVisible();
  const data = await json<{ allowances: { allowance: { id: string } }[] }>(page.request.get(`${base}/api/v1/billing/allowances`));
  expect(data.allowances.some(row => row.allowance.id === allowance.id)).toBe(true);
  await expect(page.getByText(targetService.name, { exact: true }).filter({ visible: true }).first()).toBeVisible();
  await expect(page.getByRole("list", { name: "Remaining free usage" })).toContainText("Requests");
  await evidence(page, "pending-benefits-allowance");
  const freeUsage = page.getByRole("list", { name: "Remaining free usage" });
  await freeUsage.scrollIntoViewIfNeeded();
  await expect(freeUsage).toBeInViewport();
  await evidence(page, "pending-allowance-visible");
  await page.getByRole("tab", { name: "Usage", exact: true }).click();
  const usage = await page.request.get(`${base}/api/v1/billing/usage?period=7d`);
  expect(usage.status()).toBe(200);
  await expect(benefits).toContainText("10 credits");
  expect(await json(page.request.get(`${base}/api/v1/billing/wallet/view`))).toBeNull();
  await page.clock.fastForward(120_001);
  await expect(benefits.getByText("Wallet setup is still pending. Automatic checks are paused; check again to refresh.", { exact: true })).toBeVisible();
  await expect(page.getByText("Wallet information could not be loaded. Check your connection and try again.", { exact: true })).toHaveCount(0);
  await evidence(page, "pending-paused");
  await benefits.getByRole("button", { name: "Check again", exact: true }).click();
  await expect(pending).toBeVisible();
  await focusRead(page, rows);
  const marker = randomUUID();
  await page.evaluate(value => { (window as Window & { walletAcceptanceMarker?: string }).walletAcceptanceMarker = value; }, marker);
  await page.getByRole("link", { name: "Dashboard", exact: true }).click();
  await page.clock.fastForward(150_000);
  const beforeReentry = rows.filter(row => row.path.endsWith("/readiness")).length;
  await page.goBack();
  await expect(pending).toBeVisible();
  expect(await page.evaluate(() => (window as Window & { walletAcceptanceMarker?: string }).walletAcceptanceMarker)).toBe(marker);
  expect(rows.filter(row => row.path.endsWith("/readiness")).length).toBeGreaterThan(beforeReentry);
  await page.context().setOffline(true);
  const beforeReconnect = rows.filter(row => row.path.endsWith("/readiness")).length;
  try {
    expect(await page.evaluate(() => navigator.onLine)).toBe(false);
    await benefits.getByRole("button", { name: "Check again", exact: true }).click();
    // Query pauses an observation while the browser is known offline. Cached
    // pending state remains truthful; the transport-error case is tested below.
    await expect(pending).toBeVisible();
    expect(rows.filter(row => row.path.endsWith("/readiness")).length).toBe(beforeReconnect);
    await evidence(page, "actual-browser-offline");
  } finally { await page.context().setOffline(false); }
  await expect.poll(() => rows.filter(row => row.path.endsWith("/readiness")).length, { timeout: 2000, intervals: [50] }).toBe(beforeReconnect + 1);
  await expect(pending).toBeVisible();
  await page.setViewportSize({ width: 390, height: 1000 });
  await evidence(page, "pending-mobile");
  observeOnly(rows);
  writeFileSync(test.info().outputPath("billing-requests.json"), JSON.stringify(rows, null, 2), { mode: 0o600 });
});

test("organization admin setup is explicit and member billing is denied", async ({ page }) => {
  test.setTimeout(90_000);
  const fixture = fixtures();
  await login(page, fixture.admin);
  const org = await json<{ id: string }>(page.request.post(`${base}/api/v1/orgs`, { data: { display_name: `Disposable web billing ${randomUUID()}` } }));
  writeFileSync(test.info().outputPath("fixture-identities.json"), JSON.stringify({ actor: fixture.admin.user_id, admin_owned_org: org.id, member_only_org: fixture.organizations.member_only_for_admin }), { mode: 0o600 });
  const rows = traffic(page);
  await billing(page, `?ownerId=${org.id}`);
  await expect(page.getByRole("button", { name: "Provision Wallet", exact: true })).toBeVisible();
  expect(rows.filter(row => row.method === "POST")).toEqual([]);
  expect(rows.some(row => row.path === "/api/v1/billing/wallet" && new URLSearchParams(row.query).get("owner_id") === org.id)).toBe(true);
  const provision = page.waitForResponse(response => response.url().endsWith("/api/v1/billing/wallet") && response.request().method() === "POST");
  await page.getByRole("button", { name: "Provision Wallet", exact: true }).click();
  const response = await provision;
  expect(response.ok()).toBe(true);
  expect(response.request().postDataJSON()).toEqual({ owner_id: org.id });
  expect((await response.json()).owner_id).toBe(org.id);
  await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible();
  await evidence(page, "organization-explicit-ready");
  await billing(page, `?ownerId=${fixture.organizations.member_only_for_admin}`);
  await expect(page.getByRole("alert").filter({ hasText: "Organization billing is available only to its admins." })).toBeVisible();
  await expect(page.getByRole("button", { name: "Provision Wallet", exact: true })).toHaveCount(0);
  expect((await page.request.get(`${base}/api/v1/billing/wallet?owner_id=${fixture.organizations.member_only_for_admin}`)).status()).toBe(403);
  expect((await page.request.post(`${base}/api/v1/billing/wallet`, { data: { owner_id: fixture.organizations.member_only_for_admin } })).status()).toBe(403);
  await evidence(page, "organization-member-denied");
  writeFileSync(test.info().outputPath("organization-requests.json"), JSON.stringify(rows, null, 2), { mode: 0o600 });
});

test("ready observation is read only, profile save and sync are explicit, and checkout stays unpaid", async ({ page, request }) => {
  // BILLING_OPERATIONS buyer-profile sync retains an uncertain provider claim
  // for 120 real seconds. Wait for it naturally; never edit financial fences.
  test.setTimeout(240_000);
  const email = `web-payment-${randomUUID()}@example.test`;
  const password = `${randomUUID()}-Wallet1!`;
  const created = await json<{ user_id: string }>(page.request.post(`${base}/api/v1/auth/register`, { data: { email, password, display_name: "Web explicit payment fixture" } }));
  await login(page, { email, password, user_id: created.user_id, access_token: "" });
  const rows = traffic(page);
  await billing(page);
  await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible({ timeout: 90_000 });
  await expect.poll(() => execFileSync("docker", ["exec", "nyxid-3222-wallet-mongo", "mongosh", "--port", "27222", "nyxid3222_acceptance", "--quiet", "--eval", `print(db.billing_wallet_setups.countDocuments({owner_id:${JSON.stringify(created.user_id)}}))`], { encoding: "utf8" }).trim()).toBe("0");
  const before = ownerSnapshot(created.user_id, "settled-owner-before");
  const providerBefore = await control(request);
  const ownerCalls = (state: typeof providerBefore) => state.calls.filter(call => call.owner === created.user_id || call.path.includes(created.user_id) || Object.values(call.query).some(values => values.includes(created.user_id)));
  const projections = await Promise.all(Array.from({ length: 8 }, async () => {
    const [rich, minimal] = await Promise.all([
      json<{ status: string; wallet: { owner_id: string; available: string; created: boolean } }>(page.request.get(`${base}/api/v1/billing/wallet/readiness`)),
      json<{ available: string; unit: string }>(page.request.get(`${base}/api/v1/billing/wallet/view`)),
    ]);
    expect(rich.status).toBe("ready");
    expect(rich.wallet).toMatchObject({ owner_id: created.user_id, available: "0", created: false });
    expect(minimal).toMatchObject({ available: "0", unit: "credits" });
  }));
  expect(projections).toHaveLength(8);
  expect(ownerSnapshot(created.user_id, "settled-owner-after")).toBe(before);
  expect(ownerCalls(await control(request))).toEqual(ownerCalls(providerBefore));
  observeOnly(rows);
  await evidence(page, "ready-zero-observation");
  await focusRead(page, rows);
  await billingSection(page, "billing/topup");
  await page.getByLabel("Legal / company name", { exact: true }).fill("Disposable Web Wallet Buyer");
  await control(request, { mode: "outage" });
  try {
    const saved = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/billing/profile" && response.request().method() === "PUT");
    await page.getByRole("button", { name: "Save changes", exact: true }).click();
    const review = page.getByRole("dialog", { name: "Review changes", exact: true });
    await expect(review).toBeVisible();
    await review.getByRole("button", { name: "Save changes", exact: true }).click();
    expect((await saved).ok()).toBe(true);
    await expect(page.getByRole("button", { name: "Retry syncing billing details", exact: true })).toBeVisible();
    await evidence(page, "explicit-profile-sync-pending");
  } finally { await control(request, { mode: "ok", hold: false }); }
  const synced = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/billing/profile/sync" && response.request().method() === "POST");
  await page.getByRole("button", { name: "Retry syncing billing details", exact: true }).click();
  const firstRetry = await synced;
  expect(firstRetry.ok()).toBe(true);
  expect((await firstRetry.json()).lago_sync_status).toBe("pending_retry");
  await expect(page.getByText("Your billing details are saved but not ready for payment. Retry syncing before continuing.", { exact: true })).toBeVisible();
  await expect.poll(() => Number(execFileSync("docker", ["exec", "nyxid-3222-wallet-mongo", "mongosh", "--port", "27222", "nyxid3222_acceptance", "--quiet", "--eval", `const p=db.billing_profiles.findOne({owner_id:${JSON.stringify(created.user_id)}});print(p?.sync_claim_until ? Math.max(0,p.sync_claim_until.getTime()-Date.now()) : 0)`], { encoding: "utf8" }).trim()), { timeout: 125_000, intervals: [1000, 5000] }).toBe(0);
  const recovered = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/billing/profile/sync" && response.request().method() === "POST");
  await page.getByRole("button", { name: "Retry syncing billing details", exact: true }).click();
  const recoveredResponse = await recovered;
  expect(recoveredResponse.ok()).toBe(true);
  expect((await recoveredResponse.json()).lago_sync_status).toBe("synced");
  await expect(page.getByText("Billing details synced", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Add credits", exact: true }).first().click();
  const dialog = page.getByRole("dialog", { name: "Add credits", exact: true });
  await dialog.getByLabel("Or enter credits").fill("20");
  const checkout = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/billing/topup" && response.request().method() === "POST");
  await dialog.getByRole("button", { name: "Continue to payment", exact: true }).click();
  const checkoutResponse = await checkout;
  expect(checkoutResponse.ok()).toBe(true);
  expect(checkoutResponse.request().postDataJSON()).toMatchObject({ amount_credits: 20 });
  const result = await checkoutResponse.json() as { checkout_url: string };
  expect(new URL(result.checkout_url).origin).toBe(provider);
  await expect(page).toHaveURL(result.checkout_url);
  const localCheckout = await json<{ fixture_checkout: boolean; payment_recorded: boolean }>(request.get(result.checkout_url));
  expect(localCheckout).toEqual({ fixture_checkout: true, payment_recorded: false });
  const ready = await json<{ wallet: { balance: string } }>(page.request.get(`${base}/api/v1/billing/wallet/readiness`));
  expect(ready.wallet.balance).toBe("0");
  expect(rows.filter(row => row.path === "/api/v1/billing/wallet")).toEqual([]);
  expect(rows.filter(row => row.path === "/api/v1/billing/topup" && row.method === "POST")).toHaveLength(1);
  writeFileSync(test.info().outputPath("explicit-action-requests.json"), JSON.stringify(rows, null, 2), { mode: 0o600 });
});

test("a delayed real observation times out and revoked cookie auth clears Billing", async ({ page, request }) => {
  test.setTimeout(150_000);
  const email = `web-auth-${randomUUID()}@example.test`;
  const password = `${randomUUID()}-Wallet1!`;
  let release = () => {};
  const gate = new Promise<void>(resolve => { release = resolve; });
  let held = false;
  let delayNext = false;
  try {
    await control(request, { mode: "outage" });
    const a = await json<{ user_id: string }>(page.request.post(`${base}/api/v1/auth/register`, { data: { email, password, display_name: "Web auth isolation fixture" } }));
    await login(page, { ...a, email, password, access_token: "" });
    const rows = traffic(page);
    await billing(page);
    await expect(page.getByRole("button", { name: "Check again", exact: true })).toBeVisible();
    // Fault-injected browser transport delay around an ACTUAL API response.
    // No readiness body/status is replaced; core signup acceptance has no route interception.
    await page.route("**/api/v1/billing/wallet/readiness", async route => {
      if (!delayNext) { await route.continue(); return; }
      delayNext = false;
      const response = await route.fetch();
      expect((await response.json()).wallet).toBeNull();
      held = true;
      await gate;
      if (!route.request().failure()) await route.fulfill({ response });
    });
    delayNext = true;
    await page.getByRole("button", { name: "Check again", exact: true }).click();
    await expect.poll(() => held).toBe(true);
    await expect(page.getByText("Wallet information could not be loaded. Check your connection and try again.", { exact: true })).toBeVisible({ timeout: 17_000 });
    await evidence(page, "per-observation-timeout");
    await control(request, { mode: "ok", hold: false });
    // Revoke the real cookie session outside the mounted app, as with expiry.
    expect((await page.request.post(`${base}/api/v1/auth/logout`, { data: {} })).ok()).toBe(true);
    await page.getByRole("button", { name: "Check again", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Welcome back", exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Available credits", exact: true })).toHaveCount(0);
    observeOnly(rows);
    await evidence(page, "revoked-session-login");
    writeFileSync(test.info().outputPath("revoked-auth-requests.json"), JSON.stringify(rows, null, 2), { mode: 0o600 });
  } finally {
    release();
    await control(request, { mode: "ok", hold: false });
  }
});


test("real UI sign-out and sign-in A to B to A isolates an earlier A response in one document", async ({ page, request }) => {
  test.setTimeout(150_000);
  const email = `web-switch-${randomUUID()}@example.test`;
  const password = `${randomUUID()}-Wallet1!`;
  let release = () => {};
  const gate = new Promise<void>(resolve => { release = resolve; });
  let held = false;
  let delayNext = false;
  try {
    await control(request, { mode: "outage" });
    const a = await json<{ user_id: string }>(page.request.post(`${base}/api/v1/auth/register`, { data: { email, password, display_name: "Web A-B-A fixture" } }));
    await login(page, { ...a, email, password, access_token: "" });
    const rows = traffic(page);
    await billing(page);
    await expect(page.getByRole("button", { name: "Check again", exact: true })).toBeVisible();
    await page.route("**/api/v1/billing/wallet/readiness", async route => {
      if (!delayNext) { await route.continue(); return; }
      delayNext = false;
      const response = await route.fetch();
      expect((await response.json()).wallet).toBeNull();
      held = true;
      await gate;
      if (!route.request().failure()) await route.fulfill({ response });
    });
    delayNext = true;
    await page.getByRole("button", { name: "Check again", exact: true }).click();
    await expect.poll(() => held).toBe(true);
    const marker = randomUUID();
    await page.evaluate(value => { (window as Window & { walletAcceptanceMarker?: string }).walletAcceptanceMarker = value; }, marker);
    async function signOut() {
      const revoked = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/auth/logout" && response.request().method() === "POST", { timeout: 15_000 });
      await page.getByRole("button", { name: /^(User menu|Account menu)$/ }).click();
      await page.getByRole("menuitem", { name: "Log out", exact: true }).click();
      expect((await revoked).ok()).toBe(true);
      await expect(page.getByRole("heading", { name: "Welcome back", exact: true })).toBeVisible();
      // The normal return target intentionally reloads on login. Visit the
      // other public auth route, then mount plain login through browser history
      // so its mount-time return target is fresh. No auth state is injected.
      await page.evaluate(() => {
        history.replaceState(history.state, "", "/register");
      });
      await expect(page.getByRole("heading", { name: "Welcome back", exact: true })).toHaveCount(0);
      await page.evaluate(() => { history.replaceState(history.state, "", "/login"); });
      await expect(page.getByRole("heading", { name: "Welcome back", exact: true })).toBeVisible();
      await expect.poll(() => new URL(page.url()).searchParams.has("return_to")).toBe(false);
      expect(await page.evaluate(() => (window as Window & { walletAcceptanceMarker?: string }).walletAcceptanceMarker)).toBe(marker);
    }
    async function signIn(account: Pick<Account, "email" | "password">) {
      await page.getByRole("textbox", { name: "Email", exact: true }).fill(account.email);
      await page.getByLabel("Password", { exact: true }).fill(account.password);
      const onboarding = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/assistant/nyxagent/onboarding" && response.request().method() === "GET");
      await page.getByRole("button", { name: "Sign in", exact: true }).click();
      const introResponse = await onboarding;
      expect(introResponse.ok()).toBe(true);
      const intro = await introResponse.json() as { show_intro: boolean };
      const menu = page.getByRole("button", { name: "Account menu", exact: true });
      if (intro.show_intro) {
        const skip = page.getByRole("button", { name: "Skip for now" });
        const saved = page.waitForResponse(response => new URL(response.url()).pathname === "/api/v1/assistant/nyxagent/onboarding" && response.request().method() === "PUT");
        await skip.click();
        expect((await saved).ok()).toBe(true);
        await expect(skip).toHaveCount(0);
      }
      await menu.click();
      await page.getByRole("menuitem", { name: "Billing", exact: true }).click();
      await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible({ timeout: 90_000 });
    }
    await signOut();
    await control(request, { mode: "ok", hold: false });
    await signIn(fixtures().second_person);
    expect((await json<{ wallet: { owner_id: string } }>(page.request.get(`${base}/api/v1/billing/wallet/readiness`))).wallet.owner_id).toBe(fixtures().second_person.user_id);
    await expect.poll(async () => {
      const state = await json<{ wallets: Record<string, unknown> }>(request.get(`${provider}/__control`));
      return Boolean(state.wallets[a.user_id]);
    }, { timeout: 90_000 }).toBe(true);
    await page.keyboard.press("Escape");
    await signOut();
    await signIn({ email, password });
    expect((await json<{ wallet: { owner_id: string; available: string } }>(page.request.get(`${base}/api/v1/billing/wallet/readiness`))).wallet).toMatchObject({ owner_id: a.user_id, available: "0" });
    release();
    await expect(page.getByRole("button", { name: "Add credits", exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Check again", exact: true })).toHaveCount(0);
    expect(await page.evaluate(() => (window as Window & { walletAcceptanceMarker?: string }).walletAcceptanceMarker)).toBe(marker);
    observeOnly(rows);
    await evidence(page, "auth-A-B-A-ready");
    writeFileSync(test.info().outputPath("auth-billing-requests.json"), JSON.stringify(rows, null, 2), { mode: 0o600 });
  } finally {
    release();
    await control(request, { mode: "ok", hold: false });
  }
});
