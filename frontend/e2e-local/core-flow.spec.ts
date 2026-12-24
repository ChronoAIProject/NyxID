import { randomUUID } from "node:crypto";
import { expect, test, type APIResponse } from "@playwright/test";

async function checkedJson(response: APIResponse) {
  expect(response.ok(), `${response.status()} ${new URL(response.url()).pathname}`).toBe(true);
  return response.json();
}

test("password login, custom service connection, persistent readback, deletion and logout", async ({
  page, request, context, baseURL,
}) => {
  const setupSecret = process.env.NYXID_CORE_E2E_SETUP_SECRET;
  const endpoint = process.env.NYXID_CORE_E2E_ENDPOINT;
  const isLoopback = (origin: string | undefined) => Boolean(origin && /^http:\/\/127\.0\.0\.1:\d+$/.test(origin));
  if (!baseURL || !isLoopback(baseURL) || !endpoint || !isLoopback(endpoint) || !setupSecret) {
    throw new Error("Run the disposable core backend harness (see docs/TEST_COVERAGE_PLAN.md)");
  }

  // Only traffic to this run's Vite proxy may leave the browser. API setup
  // uses the same local origin and refuses redirects.
  await context.route("**/*", (route) => {
    const url = new URL(route.request().url());
    if (url.origin === baseURL) return route.continue();
    if (url.hostname === "fonts.googleapis.com") {
      return route.fulfill({ contentType: "text/css", body: "" });
    }
    return route.abort();
  });
  await page.addInitScript(() => localStorage.setItem("nyxid.language", "en"));

  const admin = {
    email: `admin-${randomUUID()}@example.test`,
    password: `${randomUUID()}-Admin1!`,
    display_name: "E2E bootstrap",
  };
  await checkedJson(await request.post("/api/v1/auth/setup", {
    headers: { Authorization: `Bearer ${setupSecret}` },
    data: admin,
    maxRedirects: 0,
  }));
  const adminLogin = await checkedJson(await request.post("/api/v1/auth/login", {
    data: { email: admin.email, password: admin.password, client: "cli" },
    maxRedirects: 0,
  }));
  const person = {
    email: `person-${randomUUID()}@example.test`,
    password: `${randomUUID()}-Person1!`,
    display_name: "E2E person",
    role: "user",
  };
  const user = await checkedJson(await request.post("/api/v1/admin/users", {
    data: person,
    headers: { Authorization: `Bearer ${adminLogin.access_token}` },
    maxRedirects: 0,
  }));
  expect(user.is_admin).toBe(false);

  await test.step("log in through the browser and complete onboarding", async () => {
    await page.goto("/login?enable_email=true&return_to=%2Fkeys");
    await page.locator('input[type="email"]').fill(person.email);
    await page.locator('input[type="password"]').fill(person.password);
    const login = page.waitForResponse(
      (response) => response.request().method() === "POST" &&
        new URL(response.url()).pathname === "/api/v1/auth/login",
    );
    await page.locator('form:has(input[type="password"]) button[type="submit"]').click();
    expect((await login).ok()).toBe(true);
    await expect(page).not.toHaveURL(/\/login(?:\?|$)/);
    await page.goto("/keys");
    const skip = page.getByRole("button", { name: "Skip for now", exact: true });
    const connect = page.getByRole("button", { name: "Connect Service", exact: true }).first();
    await expect(skip.or(connect).first()).toBeVisible();
    if (await skip.isVisible()) await skip.click();
    await expect(connect).toBeVisible();
    const profile = await checkedJson(await page.request.get("/api/v1/users/me", { maxRedirects: 0 }));
    expect(profile.id).toBe(user.id);
  });

  await test.step("retired chat routes are absent and assistant readiness still works", async () => {
    const readiness = await checkedJson(await page.request.get("/api/v1/assistant/readiness"));
    expect(typeof readiness.nyxagent.enabled).toBe("boolean");
    for (const [method, path] of [
      ["GET", "conversations"],
      ["GET", "conversations/nyxid-chat-old"],
      ["DELETE", "conversations/nyxid-chat-old"],
      ["GET", "conversations/nyxid-chat-old/state"],
      ["GET", "wire-logs/old"],
      ["POST", "chat"],
      ["POST", "completions"],
    ] as const) {
      const response = await page.request.fetch(`/api/v1/assistant/${path}`, { method, maxRedirects: 0 });
      expect(response.status(), `${method} ${path}`).toBe(404);
    }
  });

  await test.step("old chat links and Telegram onboarding stay inside NyxID", async () => {
    const retired: string[] = [];
    const observe = (request: import("@playwright/test").Request) => {
      const url = new URL(request.url());
      if (url.hostname.endsWith(".aevatar.ai") || url.hostname === "api.telegram.org" ||
          /\/api\/v1\/(assistant\/(conversations|chat|completions|wire-logs)|proxy\/s\/aevatar)\b/.test(url.pathname)) {
        retired.push(url.hostname);
      }
    };
    page.on("request", observe);
    await page.goto("/assistant?c=nyxid-chat-old");
    await expect(page.getByRole("heading", { name: "Chat unavailable here" })).toBeVisible();
    await page.getByRole("link", { name: "New chat", exact: true }).click();
    await expect(page.locator("[data-composer-textbox]")).toBeVisible();
    await page.goto("/nyxbot/onboarding?step=channel&channel=telegram");
    const setup = page.getByRole("link", { name: "Connect channel", exact: true });
    // The disposable server has no Telegram manager credentials.
    await expect(setup).toHaveAttribute("href", "/channel-bots/connect/telegram?onboarding=nyxbot");
    await setup.click();
    await expect(page).toHaveURL(/\/channel-bots\/connect\/telegram\?onboarding=nyxbot/);
    await expect(page.getByRole("button", { name: "Connect bot", exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { name: /Telegram/i }).first()).toBeVisible();
    page.off("request", observe);
    expect(retired).toEqual([]);
    await page.goto("/keys");
  });

  const label = `E2E service ${randomUUID().slice(0, 8)}`;
  // The runner owns this local endpoint. No external provider credentials
  // or account are required.
  const keyId = await test.step("connect a custom service and read it after a full reload", async () => {
    await page.getByRole("button", { name: "Connect Service", exact: true }).first().click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("button", { name: "Custom Endpoint", exact: true }).click();
    await dialog.getByRole("button", { name: "Next: Enter Credentials" }).click();
    await dialog.locator("#add-key-label").fill(label);
    await dialog.locator("#add-key-endpoint").fill(endpoint);
    await dialog.locator("#add-key-credential").fill("synthetic-e2e-credential");
    const create = page.waitForResponse(
      (response) => response.request().method() === "POST" &&
        new URL(response.url()).pathname === "/api/v1/keys",
    );
    await dialog.getByRole("button", { name: "Connect Service", exact: true }).click();
    const response = await create;
    expect(response.ok()).toBe(true);
    const key = await response.json();
    expect(key.label).toBe(label);
    expect(key.endpoint_url).toBe(endpoint);
    const createdId: string = key.id;
    expect(createdId).toBeTruthy();
    await expect(dialog.getByRole("heading", { name: /Service .* connected/ })).toBeVisible();
    await dialog.getByRole("button", { name: "Maybe later" }).click();
    await expect(dialog).toHaveCount(0);
    await page.goto(`/keys/${createdId}`);
    await expect(page.getByText(label, { exact: true }).first()).toBeVisible();
    await page.reload();
    await expect(page.getByText(label, { exact: true }).first()).toBeVisible();
    const persisted = await checkedJson(await page.request.get(`/api/v1/keys/${createdId}`, { maxRedirects: 0 }));
    expect(persisted.id).toBe(createdId);
    expect(persisted.label).toBe(label);
    expect(persisted.endpoint_url).toBe(endpoint);
    return createdId;
  });

  await test.step("delete the persisted service through the UI", async () => {
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Delete service" });
    const deletion = page.waitForResponse(
      (response) => response.request().method() === "DELETE" &&
        new URL(response.url()).pathname === `/api/v1/keys/${keyId}`,
    );
    await dialog.getByRole("button", { name: "Delete", exact: true }).click();
    expect((await deletion).ok()).toBe(true);
    await expect(page).toHaveURL(/\/keys(?:\?|$)/);
    const listing = await checkedJson(await page.request.get("/api/v1/keys", { maxRedirects: 0 }));
    expect(listing.keys.some((key: { id: string }) => key.id === keyId)).toBe(false);
  });

  await test.step("log out and verify the session is cleared on re-entry", async () => {
    await page.getByRole("button", { name: "User menu" }).first().click();
    const logout = page.waitForResponse(
      (response) => response.request().method() === "POST" &&
        new URL(response.url()).pathname === "/api/v1/auth/logout",
    );
    await page.getByRole("menuitem", { name: "Log out" }).click();
    expect((await logout).ok()).toBe(true);
    await page.goto("/keys");
    await expect(page).toHaveURL(/\/login(?:\?|$)/);
    expect((await page.request.get("/api/v1/users/me", { maxRedirects: 0 })).status()).toBe(401);
  });
});
