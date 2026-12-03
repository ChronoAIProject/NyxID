import { test, expect } from "@playwright/test";

// Real local stack only; credentials come from the issue driver's environment.
test("managed APEX metadata and disable saves preserve signed authentication", async ({ page, request }) => {
  const origin = process.env.NYXID_APEX_UI_ORIGIN ?? "http://127.0.0.1:31697";
  const backend = process.env.NYXID_APEX_BACKEND_ORIGIN ?? "http://127.0.0.1:31690";
  const provider = process.env.NYXID_APEX_PROVIDER_ID;
  const password = process.env.NYXID_APEX_ADMIN_PASSWORD;
  expect(new URL(origin).hostname).toBe("127.0.0.1");
  expect(new URL(backend).hostname).toBe("127.0.0.1");
  expect(provider).toBeTruthy();
  expect(password).toBeTruthy();
  await page.route("**/*", (route) => {
    const host = new URL(route.request().url()).hostname;
    // Keep the isolated journey offline while satisfying Vite's stylesheet
    // preload. No backend/API or application module is intercepted.
    if (host === "fonts.googleapis.com") {
      return route.fulfill({ status: 200, contentType: "text/css", body: "" });
    }
    return host === "127.0.0.1" || host === "localhost" ? route.continue() : route.abort();
  });
  await page.addInitScript(() => localStorage.setItem("nyxid.language", "en"));
  await page.goto(origin + "/login?enable_email=true");
  await page.locator('input[type="email"]').fill("admin@apex-fixture.test");
  await page.locator('input[type="password"]').fill(password!);
  await page.locator('form:has(input[type="password"]) button[type="submit"]').click();
  await expect(page).not.toHaveURL(/\/login(?:\?|$)/);
  for (const edit of ["metadata", "disable"] as const) {
    await page.goto(`${origin}/providers/${provider}/edit`);
    if (edit === "metadata") {
      const skipped = page.waitForResponse((response) => response.request().method() === "POST" && response.url().endsWith("/api/v1/users/me/onboarding/complete"));
      await page.getByRole("button", { name: "Skip for now", exact: true }).click();
      expect((await skipped).status()).toBe(200);
      await expect(page.getByRole("button", { name: "Skip for now", exact: true })).toHaveCount(0);
    }
    const name = page.getByLabel("Name", { exact: true });
    await expect(name).toBeVisible();
    await expect(page.getByLabel("Token endpoint authentication:", { exact: true })).toHaveCount(0);
    if (edit === "metadata") {
      await name.fill("Managed APEX browser metadata");
    } else {
      const active = page.getByRole("switch", { name: "Active", exact: true });
      await expect(active).toBeChecked();
      await active.click();
    }
    await page.getByRole("button", { name: "Save Changes", exact: true }).click();
    const saved = page.waitForResponse((response) => response.request().method() === "PUT" && response.url().endsWith(`/api/v1/providers/${provider}`));
    await page.getByRole("button", { name: "Confirm changes", exact: true }).click();
    const response = await saved;
    expect(response.status()).toBe(200);
    const payload = response.request().postDataJSON();
    expect(payload).toEqual(edit === "metadata" ? { name: "Managed APEX browser metadata" } : { is_active: false });
    expect(payload).not.toHaveProperty("token_endpoint_auth_method");
    const current = await page.request.get(`${origin}/api/v1/providers/${provider}`);
    expect(current.status()).toBe(200);
    const value = await current.json();
    expect(value.token_endpoint_auth_method).toBe("private_key_jwt");
    expect(value.name).toBe("Managed APEX browser metadata");
    expect(value.is_active).toBe(edit === "metadata");
  }
  const jwks = await request.get(`${backend}/.well-known/apex/${provider}/jwks.json`);
  expect(jwks.status()).toBe(404);
});
