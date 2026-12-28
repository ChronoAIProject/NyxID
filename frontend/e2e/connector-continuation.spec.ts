import { expect, test } from "@playwright/test";

test("a lost session explains the interruption and returns to the same connection for confirmation", async ({ page }) => {
  const id = "8e1fcf2a-e679-4da2-9f54-2d90cd5f0085";
  const path = `/connector-continuation/${id}?recover=1`;
  const endpoint = `/api/v1/providers/callback/continuation/${id}`;
  const account = "owner@example.test";
  let signedIn = false;
  let confirmations = 0;
  let previews = 0;
  // The production SPA suppresses the Referer, including on the form POST.
  await page.route(`**${path}`, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, headers: { ...response.headers(), "Referrer-Policy": "no-referrer" } });
  });
  await page.route("**/api/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    switch (url.pathname) {
      case "/api/v1/public/config":
        return route.fulfill({ json: { social_providers: [], email_auth_enabled: true } });
      case "/api/v1/users/me":
        return route.fulfill(signedIn
          ? { json: { id: "owner", email: account, is_active: true, email_verified: true } }
          : { status: 401, json: { error_code: 1001, message: "Sign in required" } });
      case "/api/v1/auth/login":
        signedIn = true;
        return route.fulfill({ json: { message: "Signed in" } });
      case endpoint:
        previews++;
        expect(signedIn).toBe(true);
        return route.fulfill({ json: { account, provider: "GitHub" } });
      case `${endpoint}/confirm`:
        expect(req.headers()["origin"]).toBe("null");
        expect(req.headers()["referer"]).toBeUndefined();
        confirmations++;
        expect(req.method()).toBe("POST");
        expect(req.postData()).toBe("confirm=true");
        return route.fulfill({ contentType: "text/html", body: "<p>Connection complete</p>" });
      default:
        return route.fulfill({ json: {} });
    }
  });
  await page.goto(path);
  await expect(page.getByText(/couldn’t find an active session/)).toBeVisible();
  expect(previews).toBe(0);
  await page.getByRole("link", { name: "Sign in" }).click();
  await expect(page.getByPlaceholder("you@example.com")).toBeVisible();
  const login = new URL(page.url());
  expect(login.searchParams.get("return_to")).toBe(login.origin + path);
  await page.getByPlaceholder("you@example.com").fill(account);
  await page.getByPlaceholder("Enter your password").fill("ExampleOnly123!");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByRole("heading", { name: `Connect GitHub to ${account}?` })).toBeVisible();
  await expect(page).toHaveURL(login.origin + path);
  expect(confirmations).toBe(0);
  await page.getByRole("button", { name: "Confirm connection" }).click();
  await expect(page.getByText("Connection complete")).toBeVisible();
  expect(confirmations).toBe(1);
});

test("a restored session for another account cannot confirm the pending connection", async ({ page }) => {
  const id = "41916591-c268-46ac-a021-d0ee187ac1f1";
  const path = `/connector-continuation/${id}?recover=1`;
  const endpoint = `/api/v1/providers/callback/continuation/${id}`;
  const calls: string[] = [];
  await page.route("**/api/v1/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/v1/public/config") {
      return route.fulfill({ json: { social_providers: [], email_auth_enabled: true } });
    }
    if (url.pathname === "/api/v1/users/me") {
      return route.fulfill({ json: { id: "other", email: "other@example.test", is_active: true, email_verified: true } });
    }
    if (url.pathname.startsWith(endpoint)) {
      calls.push(url.pathname);
      return route.fulfill({ status: 404, json: { message: "Unavailable" } });
    }
    return route.fulfill({ json: {} });
  });
  await page.goto(`/login?return_to=${encodeURIComponent(path)}`);
  await expect(page.getByRole("heading", { name: "Connection request unavailable" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Open connections" })).toHaveAttribute("href", "/keys?tab=services");
  await expect(page.getByText("Confirm connection")).toHaveCount(0);
  expect(calls).toEqual([endpoint]);
});
