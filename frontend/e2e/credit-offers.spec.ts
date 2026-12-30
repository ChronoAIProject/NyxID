import { expect, test, type Page } from "@playwright/test";
import { mockDashboard } from "./managed-onboarding-fixtures";

const id = crypto.randomUUID();
const path = `/credits/offers/${id}`;
const detail = `/billing/offers/${id}`;
const email = "user@example.test";
const password = crypto.randomUUID() + "Aa1";
const person = {
  id: crypto.randomUUID(),
  role: "user",
  social_provider: "github",
  email,
  email_verified: true,
};
const view = {
  id,
  title: "Welcome credits",
  amount: "1",
  version: 1,
  restricted: false,
  starts_at: "2026-01-01T00:00:00.000Z",
  ends_at: "2099-01-01T00:00:00.000Z",
  expiry: { days: 1 },
  receipt: null,
};

async function fixture(page: Page, mfa = false) {
  let signedIn = false;
  let receipt = null as null | {
    id: string;
    pending: boolean;
    expires_at: string;
  };
  const calls = {
    claims: [] as unknown[],
    reads: [] as string[],
    registration: "",
    resend: "",
  };
  await page.route("**/api/v1/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const endpoint = url.pathname.slice("/api/v1".length);
    if (request.method() === "GET" && endpoint.startsWith("/billing/offers"))
      calls.reads.push(endpoint);
    if (endpoint === "/users/me")
      return route.fulfill(
        signedIn
          ? { json: person }
          : { status: 401, json: { error_code: 1001, message: "Sign in" } },
      );
    if (endpoint === "/public/config")
      return route.fulfill({
        json: {
          email_auth_enabled: true,
          invite_code_required: false,
          social_providers: ["github"],
        },
      });
    if (endpoint === "/billing/offers")
      return route.fulfill({
        json: { enabled: true, refills: false, items: [] },
      });
    if (
      (endpoint === detail && request.method() === "GET") ||
      (endpoint === `${detail}/claim` && request.method() === "POST")
    ) {
      if (request.method() === "POST") {
        calls.claims.push(request.postDataJSON());
        receipt = {
          id: crypto.randomUUID(),
          pending: false,
          expires_at: view.ends_at,
        };
      }
      return route.fulfill({
        json: {
          ...view,
          receipt,
          state: receipt ? "claimed" : signedIn ? "claimable" : "signed_out",
        },
      });
    }
    if (endpoint === "/auth/social/github") {
      signedIn = true;
      const target = url.searchParams.get("return_to");
      expect(target).toBe(url.origin + path);
      return route.fulfill({
        status: 302,
        headers: {
          Location: `/register?confirm_name=provider&return_to=${encodeURIComponent(target!)}`,
        },
      });
    }
    if (endpoint === "/auth/register") {
      calls.registration = request.postDataJSON().offer_id;
      return route.fulfill({ json: { email_verification_enabled: true } });
    }
    if (endpoint === "/auth/resend-verification") {
      calls.resend = request.postDataJSON().offer_id;
      return route.fulfill({ json: {} });
    }
    if (endpoint === "/auth/verify-email") return route.fulfill({ json: {} });
    if (endpoint === "/auth/login" && mfa)
      return route.fulfill({
        status: 401,
        json: {
          error: "mfa_required",
          error_code: 2002,
          message: "MFA required",
          session_token: crypto.randomUUID(),
        },
      });
    if (endpoint === "/auth/login" || endpoint === "/auth/mfa/verify") {
      signedIn = true;
      return route.fulfill({ json: {} });
    }
    return route.fulfill({ status: 404, json: {} });
  });
  return calls;
}

async function startRegistration(page: Page) {
  await page.goto(path);
  await page.getByRole("link", { name: "Sign in to claim" }).click();
  await page.getByRole("button", { name: "Sign up" }).click();
  await expect(page).toHaveURL((url) => url.pathname === "/register");
}

async function claimOnce(
  page: Page,
  calls: Awaited<ReturnType<typeof fixture>>,
) {
  const button = page.getByRole("button", { name: "Claim", exact: true });
  await expect(button).toBeEnabled();
  await expect(page).toHaveURL((url) => url.pathname === path);
  expect((await button.boundingBox())?.height).toBeGreaterThanOrEqual(44);
  expect(calls.reads).toEqual([detail, detail]);
  await page.reload();
  await expect(button).toBeEnabled();
  expect(calls.reads).toEqual([detail, detail, detail]);
  expect(calls.claims).toEqual([]);
  await button.click();
  const receipt = page.getByText("You’ve claimed these credits.");
  await expect(receipt).toBeVisible();
  expect(calls.reads).toEqual([detail, detail, detail]);
  await page.reload();
  await expect(receipt).toBeVisible();
  expect(calls.reads).toEqual([detail, detail, detail, detail]);
  expect(calls.claims).toEqual([{ version: view.version }]);
}

test("an invalid offer link shows a 404 without reading offers", async ({
  page,
}) => {
  const calls = await fixture(page);
  await page.goto("/credits/offers/not-a-uuid");
  await expect(
    page.getByRole("heading", { name: "Offer not found" }),
  ).toBeVisible();
  await expect(page.getByText("404", { exact: true })).toBeVisible();
  expect(calls.reads).toEqual([]);
  expect(calls.claims).toEqual([]);
});

test("social sign-up returns directly to the offer", async ({ page }) => {
  const calls = await fixture(page);
  await startRegistration(page);
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await claimOnce(page, calls);
});

test("an email link on a fresh device preserves the offer through sign-in and verification", async ({
  page,
  browser,
  baseURL,
}, testInfo) => {
  const original = await fixture(page);
  await startRegistration(page);
  await page.getByRole("button", { name: "Continue with Email" }).click();
  await page.getByLabel("Full Name").fill("Account");
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByLabel("Confirm Password").fill(password);
  await page.getByRole("button", { name: "Create Account" }).click();
  await expect.poll(() => original.registration).toBe(id);
  await page.getByRole("button", { name: "Resend verification email" }).click();
  await expect.poll(() => original.resend).toBe(id);
  expect(original.reads).toEqual([detail]);
  expect(original.claims).toEqual([]);

  const device = await browser.newPage({
    baseURL,
    viewport: { width: 390, height: 844 },
  });
  try {
    const calls = await fixture(device, true);
    await device.goto(
      `/verify-email/confirm#token=${"ab".repeat(32)}&offer_id=${original.registration}&return_to=/other`,
    );
    await device.getByRole("button", { name: "Verify email" }).click();
    const login = device.getByRole("link", { name: "Sign in to claim" });
    await expect(login).toBeVisible();
    expect((await login.boundingBox())?.height).toBeGreaterThanOrEqual(44);
    await expect(device.getByRole("alert")).toHaveCount(0);
    expect(
      await device.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await testInfo.attach("offer", {
      body: await device.screenshot({ path: testInfo.outputPath("offer.png") }),
      contentType: "image/png",
    });
    await login.click();
    await device.getByLabel("Email", { exact: true }).fill(email);
    await device.getByLabel("Password", { exact: true }).fill(password);
    await device.getByRole("button", { name: "Sign in", exact: true }).click();
    await device.getByLabel("Authenticator code").fill("123456");
    await device.getByRole("button", { name: "Verify", exact: true }).click();
    await claimOnce(device, calls);
  } finally {
    await device.close();
  }
});

test("an admin can copy the public link and its QR code", async ({
  page,
  context,
}, testInfo) => {
  await mockDashboard(page, { enabledFeatures: ["experimental:billing"] });
  const offer = {
    id,
    version: view.version,
    state: "active",
    title: view.title,
    amount: view.amount,
    starts_at: view.starts_at,
    ends_at: view.ends_at,
    expiry: view.expiry,
    count: 0,
    created_at: view.starts_at,
    audience: "both",
    join_at: view.starts_at,
    max_claims: 1,
    all_services: true,
    service_refs: [],
    service_limits: [],
  };
  await page.route("**/api/v1/billing/offers", (route) =>
    route.fulfill({ json: { enabled: true, refills: false, items: [] } }),
  );
  await page.route("**/api/v1/admin/credits/offers", (route) =>
    route.fulfill({ json: { items: [offer], next: null } }),
  );
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/admin/credits?tab=offers");
  await page.evaluate(() => {
    const policy = document.createElement("meta");
    policy.httpEquiv = "Content-Security-Policy";
    policy.content = "connect-src 'self'";
    document.head.appendChild(policy);
  });
  await page.getByRole("button", { name: "Share", exact: true }).click();
  await page.getByRole("button", { name: "Copy Offer link" }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(new URL(path, page.url()).href);
  await expect(page.getByRole("img", { name: "Offer QR code" })).toBeVisible();
  await page.getByRole("button", { name: "Copy QR code" }).click();
  await expect
    .poll(() =>
      page.evaluate(async () =>
        (await navigator.clipboard.read()).flatMap((item) => item.types),
      ),
    )
    .toContain("image/png");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  await expect(page.getByLabel("Credits per claim")).toHaveValue(view.amount);
  await testInfo.attach("editor", {
    body: await page.screenshot({
      path: testInfo.outputPath("editor.png"),
      animations: "disabled",
    }),
    contentType: "image/png",
  });
});
