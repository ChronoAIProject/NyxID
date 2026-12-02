import { expect, test, type Page } from "@playwright/test";
import { composerInput, sendButton } from "./helpers";

// OAuth fixtures perform several full navigations through the dev module graph.
test.describe.configure({ timeout: 90_000 });
import { fixture, research, claims, owner, threadId } from "./support/skill-template";

async function openWelcome(page: Page, title = "Strengthen a research paper") {
  await page.getByRole("link", { name: `Try this · ${title}` }).click();
  const dialog = page.getByRole("dialog", { name: "Log in or create an account" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("region", { name: "Selected template" }).getByRole("heading")).toHaveText(title);
}

test("a landing template targets staging and opens the selected NyxBot sign-in preview", async ({ page }) => {
  const state = await fixture(page, { signedIn: false });
  const stagingRequests: string[] = [];
  // Exercise the outbound staging link without making live account requests.
  await page.route("https://staging.nyxid.ai/testing/welcome?*", (route) => {
    stagingRequests.push(route.request().url());
    const target = new URL(route.request().url());
    return route.fulfill({ status: 302, headers: { location: new URL(`${target.pathname}${target.search}`, new URL(page.url()).origin).href } });
  });
  await page.goto("/?code=TEST-1234");
  const template = page.locator(`[data-template="${claims.slug}"]`);
  await expect(template).toHaveAttribute("href", `https://staging.nyxid.ai/testing/welcome?skill=${claims.slug}&code=TEST-1234`);
  await template.click();
  await expect(page.getByRole("dialog", { name: "Log in or create an account" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Selected template" })).toContainText("Audit research claims");
  expect(stagingRequests).toHaveLength(1);
  expect(state.launches).toEqual([]);
  expect(state.agentReads).toEqual([]);
  expect(state.previewRequests).toEqual([]);
});

test("an unavailable session check offers retry without treating the visitor as signed out", async ({ page }) => {
  const state = await fixture(page, { signedIn: false });
  await page.route("**/api/v1/users/me", (route) => route.fulfill({ status: 503, json: { error: "oauth_authority_unavailable", error_code: 12900, message: "Unavailable" } }));
  await page.goto(`/testing/welcome?skill=${research.slug}`);
  await expect(page.getByRole("alert")).toHaveText("Your session cannot be verified right now.");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(state.launches).toEqual([]);
  state.restoreSession();
  await page.unroute("**/api/v1/users/me");
  await page.getByRole("button", { name: "Try again", exact: true }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toHaveLength(1);
});

test("returning to ordinary login in the app restores its layout and theme", async ({ page }) => {
  await fixture(page, { signedIn: false });
  await page.goto("/testing");
  await openWelcome(page);
  const selectedAuth = new URL(page.url());
  await page.evaluate(async () => {
    const app = (window as unknown as { __nyxApp: { router: { navigate: (options: { to: string; search: object }) => Promise<void> } } }).__nyxApp;
    await app.router.navigate({ to: "/login", search: {} });
  });
  await expect(page).toHaveURL(/\/login$/);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.locator(".public-auth")).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/theme-(?:light|dark)/);
  await expect(page.locator("html")).not.toHaveClass(/assistant-display/);
  await page.evaluate(async (search) => {
    const app = (window as unknown as { __nyxApp: { router: { navigate: (options: { to: string; search: object }) => Promise<void> } } }).__nyxApp;
    await app.router.navigate({ to: "/login", search });
  }, Object.fromEntries(selectedAuth.searchParams));
  await expect(page.getByRole("dialog", { name: "Log in or create an account" })).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/assistant-display/);
  await expect(page.locator("html")).toHaveClass(/theme-(?:light|dark)/);
});

test("a signed-out template opens real authentication over NyxBot without any private work", async ({ page }, testInfo) => {
  const state = await fixture(page, { signedIn: false });
  await page.goto("/testing");
  const opener = page.getByRole("link", { name: "Try this · Strengthen a research paper" });
  await opener.focus();
  await opener.press("Enter");
  const dialog = page.getByRole("dialog", { name: "Log in or create an account" });
  await expect(dialog).toBeVisible();
  await expect(page.locator("[data-template-preview]")).toHaveAttribute("data-template-preview", research.slug);
  await expect(page.locator("[data-template-preview] h1")).toHaveText("NyxBot");
  await expect(page.locator("[data-template-preview] section > div")).toHaveCount(7);
  await expect(page.locator("[data-template-preview] textarea")).toBeDisabled();
  await expect(dialog.getByRole("button", { name: "Continue with Google" })).toBeVisible();
  await page.keyboard.press("Tab");
  expect(await dialog.evaluate((element) => element.contains(document.activeElement))).toBe(true);
  await page.screenshot({ path: testInfo.outputPath("nyxbot-template-auth-desktop.png") });
  const url = page.url();
  await page.keyboard.press("Escape");
  await expect(page).toHaveURL(/\/testing$/);
  await expect(dialog).toHaveCount(0);
  await expect(opener).toBeFocused();
  await page.goForward();
  await expect(dialog).toBeVisible();
  await page.goBack();
  await expect(opener).toBeFocused();

  const direct = await page.context().newPage();
  await fixture(direct, { signedIn: false });
  await direct.setViewportSize({ width: 375, height: 812 });
  await direct.goto(url);
  const directDialog = direct.getByRole("dialog", { name: "Log in or create an account" });
  await expect(directDialog).toBeVisible();
  await direct.reload();
  await expect(directDialog).toBeVisible();
  await direct.screenshot({ path: testInfo.outputPath("nyxbot-template-auth-mobile.png") });
  expect(await directDialog.evaluate((element) => element.getBoundingClientRect().width)).toBeLessThanOrEqual(375);
  await directDialog.getByRole("button", { name: "Close" }).click();
  await expect(direct).toHaveURL(new RegExp(`/testing\\?skill=${research.slug}$`));
  await expect(direct.getByRole("link", { name: "Try this · Strengthen a research paper" })).toBeFocused();
  expect(state.agentReads).toEqual([]);
  expect(state.previewRequests).toEqual([]);
  expect(state.launches).toEqual([]);
  expect(state.writes).toEqual([]);
  expect(state.turns).toEqual([]);
});

test("new social accounts confirm their display name before the selected workflow starts", async ({ page }) => {
  const state = await fixture(page, { signedIn: false, confirmName: true });
  await page.goto("/testing?code=TEST-1234");
  await openWelcome(page);
  await page.getByRole("button", { name: "Sign up", exact: true }).click();
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page.getByRole("heading", { name: "Choose your NyxID display name" })).toBeVisible({ timeout: 15_000 });
  expect(state.launches).toEqual([]);
  await page.getByRole("textbox", { name: "Display name" }).fill("New owner");
  await page.getByRole("button", { name: "Save and continue" }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible({ timeout: 15_000 });
  await expect(composerInput(page)).toBeEmpty();
  expect(state.launches[0]?.slug).toBe(research.slug);
  expect(state.turns).toEqual([]);
});

test("leaving a template setup for ordinary login opens the regular NyxBot home", async ({ page }) => {
  const state = await fixture(page, { signedIn: false, callbackPath: "/" });
  await page.goto("/testing");
  await openWelcome(page);
  await page.getByRole("button", { name: "Close" }).click();
  await expect(page).toHaveURL(/\/testing$/);
  expect((await page.context().cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(0);
  await openWelcome(page);
  await expect(page).toHaveURL(/\/login\?/);
  await expect(page).toHaveURL(/\/login\?return_to=/);
  await page.goBack();
  await expect(page).toHaveURL(/\/testing$/);
  await page.goto("/login");
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page).toHaveURL(/\/assistant$/);
  await expect(composerInput(page)).toBeVisible({ timeout: 15_000 });
  expect(state.previewRequests).toEqual([]);
  expect(state.writes).toEqual([]);
  expect(state.turns).toEqual([]);
  await composerInput(page).fill("A regular NyxBot chat");
  await sendButton(page).click();
  await expect.poll(() => state.turns[0]?.text).toBe("A regular NyxBot chat");
});

test("returning from an abandoned provider clears the fallback before a later session is restored", async ({ page }) => {
  const state = await fixture(page, { signedIn: false, pauseAtProvider: true });
  await page.goto("/testing");
  await openWelcome(page);
  await expect(page).toHaveURL(/\/login\?/);
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page.getByRole("heading", { name: "Provider sign-in" })).toBeVisible();
  await page.goBack();
  await expect(page.getByRole("button", { name: "Continue with Google" })).toBeVisible();
  // The account is signed in from another tab while this tab is idle on Login.
  state.restoreSession();
  await page.goto("/");
  await expect(page).toHaveURL(/\/assistant$/);
  await expect(composerInput(page)).toBeVisible({ timeout: 15_000 });
  expect(state.previewRequests).toEqual([]);
  expect(state.writes).toEqual([]);
});

for (const [label, path, callbackPath] of [
  ["Create an account", "/register", undefined],
  ["Create an account", "/register", "/"],
  ["Log in", "/login", "/"],
  ["Log in", "/login", "/zh"],
  ["Log in", "/login", "/assistant"],
] as const) {
  test(`a guest can ${label.toLowerCase()} and open the private chat via ${callbackPath ?? "the explicit return"}`, async ({ page }) => {
    const state = await fixture(page, { signedIn: false, callbackPath });
    await page.goto(`/testing?skill=${research.slug}&code=TEST-1234`);
    await expect(page.getByRole("link", { name: /Try this ·/ })).toHaveCount(15);
    await openWelcome(page);
    await expect(page.locator("[data-template-preview] section > div")).toHaveCount(7);
    expect(state.launches).toEqual([]);
    expect(state.agentReads).toEqual([]);
    expect(state.writes).toEqual([]);
    if (label === "Create an account") await page.getByRole("button", { name: "Sign up", exact: true }).click();
    await expect(page).toHaveURL(new RegExp(path + "\\?"));
    const auth = new URL(page.url());
    const returnTo = new URL(auth.searchParams.get("return_to")!);
    expect(returnTo.origin).toBe(auth.origin);
    expect(returnTo.pathname).toBe("/assistant");
    expect(returnTo.searchParams.get("skill")).toBe(research.slug);
    expect(returnTo.searchParams.get("skillSetup")).toMatch(/^[0-9a-f]{32}$/);
    expect(auth.searchParams.get("code")).toBe("TEST-1234");
    const cookie = (await page.context().cookies()).find(({ name }) => name === `nyxid_skill_setup_${returnTo.searchParams.get("skillSetup")}`);
    expect(cookie).toMatchObject({ domain: auth.hostname, sameSite: "Lax", value: research.slug });
    const remainingSeconds = cookie!.expires - Date.now() / 1000;
    expect(remainingSeconds).toBeGreaterThan(1740);
    expect(remainingSeconds).toBeLessThanOrEqual(1800);
    await page.getByRole("button", { name: "Continue with Google" }).click();
    await expect(page.getByText("Please share your draft.")).toBeVisible({ timeout: 15_000 });
    await page.getByText("Workflow overview", { exact: true }).click();
    const overview = page.getByRole("region", { name: "Skill overview" });
    await expect(overview.getByText("Published skill", { exact: true })).toBeVisible();
    await expect(overview.getByText(`Ornn skill · v${research.version}`, { exact: true })).toBeVisible();
    await expect(overview.getByText("Share the draft, outline, or sections you want reviewed.")).toHaveCount(0);
    await expect(composerInput(page)).toBeEmpty();
    if (path === "/register") expect(state.socialRequests[0]?.searchParams.get("invite_code")).toBe("TEST-1234");
    expect(state.launches).toEqual([{ slug: research.slug, setupId: returnTo.searchParams.get("skillSetup") }]);
    expect(state.writes).toEqual([]);
    expect(state.turns).toEqual([]);
    expect((await page.context().cookies()).find(({ name }) => name === cookie?.name)).toBeUndefined();

    await page.reload();
    await expect(page.getByText("Please share your draft.")).toBeVisible({ timeout: 15_000 });
    await page.getByText("Workflow overview", { exact: true }).click();
    await expect(overview).toBeVisible();
    await expect(composerInput(page)).toBeEmpty();
    expect(state.launches).toHaveLength(1);
    await composerInput(page).fill("Here is my draft.");
    await sendButton(page).click();
    await expect.poll(() => state.turns[0]?.text).toBe("Here is my draft.");
  });
}

test("two tabs preserve separate selections and neither can claim the other tab’s setup", async ({ page, context }) => {
  const otherTab = await context.newPage();
  const first = await fixture(page, { signedIn: false, callbackPath: "/" });
  const second = await fixture(otherTab, { signedIn: false, callbackPath: "/assistant" });
  await Promise.all([page.goto("/testing"), otherTab.goto("/testing")]);
  await openWelcome(page);
  await openWelcome(otherTab, "Audit research claims");
  await expect(page).toHaveURL(/\/login\?/);
  await expect(otherTab).toHaveURL(/\/login\?/);
  const destination = (tab: Page) => new URL(new URL(tab.url()).searchParams.get("return_to")!);
  expect(destination(page).searchParams.get("skillSetup")).not.toBe(destination(otherTab).searchParams.get("skillSetup"));
  expect((await context.cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(2);

  await page.getByRole("button", { name: "Continue with Google" }).click();
  await page.getByText("Workflow overview", { exact: true }).click();
  await expect(page.getByRole("region", { name: "Skill overview" }).getByRole("heading", { name: "Strengthen a research paper" })).toBeVisible({ timeout: 15_000 });
  await expect.poll(() => first.launches[0]?.slug).toBe(research.slug);
  await otherTab.getByRole("button", { name: "Continue with Google" }).click();
  await otherTab.getByText("Workflow overview", { exact: true }).click();
  await expect(otherTab.getByRole("region", { name: "Skill overview" }).getByRole("heading", { name: "Audit research claims" })).toBeVisible({ timeout: 15_000 });
  await expect.poll(() => second.launches[0]?.slug).toBe(claims.slug);
  expect(first.turns).toEqual([]);
  expect(second.turns).toEqual([]);
  expect((await context.cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(0);
});

test("a callback with an explicit unrelated chat preserves that destination", async ({ page }) => {
  const state = await fixture(page, { signedIn: false, callbackPath: `/assistant?c=${threadId}` });
  await page.goto("/testing");
  await openWelcome(page);
  await expect(page).toHaveURL(/\/login\?/);
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page).toHaveURL(new RegExp(`/assistant\\?c=${threadId}$`));
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.previewRequests).toEqual([]);
  expect(state.writes).toEqual([]);
  expect((await page.context().cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(0);
});

test("an existing session selects a template on the welcome page and can retry a revision conflict", async ({ page }) => {
  const state = await fixture(page, { conflict: true });
  await page.goto(`/testing?skill=${claims.slug}`);
  await expect(page.getByRole("heading", { level: 2 }).first()).toHaveText("Audit research claims");
  await page.getByRole("link", { name: "Try this · Audit research claims" }).click();
  await expect(page.getByRole("alert")).toContainText("Your skills changed");
  expect(state.turns).toEqual([]);
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toHaveLength(2);
  expect(state.launches[0]).toEqual(state.launches[1]);
  expect(state.launches[0]?.slug).toBe(claims.slug);
  expect(state.writes).toEqual([]);
  expect(state.turns).toEqual([]);
  await page.goBack();
  await expect(page).toHaveURL(/\/testing/);
  expect(state.launches).toHaveLength(2);
  expect(state.turns).toEqual([]);
});

test("a choice made while the session is restoring uses the restored account", async ({ page }) => {
  const profile = Promise.withResolvers<void>();
  const state = await fixture(page, { profileGate: profile.promise });
  try {
    await page.goto("/testing");
    await page.getByRole("link", { name: "Try this · Strengthen a research paper" }).click();
    await expect(page.locator("[data-template-preview]")).toBeVisible();
    expect(state.launches).toEqual([]);
  } finally {
    profile.resolve();
  }
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toHaveLength(1);
  expect(state.turns).toEqual([]);
});

test("a direct chat link keeps its template through sign-in and waits for explicit Start", async ({ page }) => {
  const state = await fixture(page, { signedIn: false });
  const destination = `/assistant?skill=${claims.slug}`;
  await page.goto(destination);
  await expect(page).toHaveURL(/\/login\?/);
  const login = new URL(page.url());
  expect(login.searchParams.get("return_to")).toBe(login.origin + destination);
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page).toHaveURL(login.origin + destination);
  await expect(page.getByRole("button", { name: "Start skill" })).toBeEnabled();
  expect(state.launches).toEqual([]);
  await page.getByRole("button", { name: "Start skill" }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches[0]?.slug).toBe(claims.slug);
  expect(state.turns).toEqual([]);
});

test("a reload after a lost launch response recovers the same conversation", async ({ page }) => {
  const state = await fixture(page, { loseLaunchResponse: true });
  await page.goto(`/assistant?skill=${research.slug}`);
  await page.getByRole("button", { name: "Start skill" }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  await page.reload();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toHaveLength(1);
  expect(state.turns).toEqual([]);
});

test("an account-bound legacy gallery URL starts in the regular chat", async ({ page }) => {
  const state = await fixture(page);
  const skillSetup = "b".repeat(32);
  await page.addInitScript(({ owner, skill, skillSetup }) => {
    sessionStorage.setItem("nyxid:skill-template-draft", JSON.stringify({ owner, skill, skillSetup }));
  }, { owner, skill: research.slug, skillSetup });
  await page.goto(`/assistant?skill=${research.slug}&skillSetup=${skillSetup}`);
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toEqual([{ slug: research.slug, setupId: skillSetup }]);
  expect(state.turns).toEqual([]);
});

test("a verified package outline and publisher appear inside the conversation", async ({ page }) => {
  const state = await fixture(page, { outline: true });
  await page.goto(`/assistant?skill=${research.slug}`);
  await page.getByRole("button", { name: "Start skill" }).click();
  await page.getByText("Workflow overview", { exact: true }).click();
  await expect(page.getByText("Review the argument before polishing the prose.")).toBeVisible();
  await expect(page.getByText("By Research Team")).toBeVisible();
  await expect(page.getByRole("list", { name: "Steps" })).toContainText("Inspect the argument");
  await expect(composerInput(page)).toBeEmpty();
  expect(state.launches).toHaveLength(1);
  expect(state.turns).toEqual([]);
});

test("a queued launch survives reload and can be cancelled", async ({ page }) => {
  const state = await fixture(page, { queued: true });
  await page.goto(`/assistant?skill=${research.slug}`);
  await page.getByRole("button", { name: "Start skill" }).click();
  await expect(page.getByText("Waiting for NyxBot to start the skill…")).toBeVisible();
  await page.reload();
  await expect(page.getByText("Waiting for NyxBot to start the skill…")).toBeVisible();
  await page.getByRole("button", { name: "Cancel skill start" }).click();
  await expect(page.getByText("Skill start cancelled.")).toBeVisible();
  expect(state.launches).toHaveLength(1);
  expect(state.turns).toEqual([]);
});

for (const scenario of [
  { name: "denied access", options: { launchError: 403 }, message: "Check your Ornn access" },
  { name: "a different digest", options: { badPreview: true }, message: "does not match" },
  { name: "a disabled pin", options: { existing: { disabled: true } }, message: "Your skills changed" },
  { name: "a different version", options: { existing: { version: "1.0" } }, message: "Your skills changed" },
  { name: "a full skills list", options: { skillCount: 16 }, message: "Your skills changed" },
]) {
  test(`a launch reports ${scenario.name}`, async ({ page }) => {
    const state = await fixture(page, scenario.options);
    await page.goto(`/assistant?skill=${research.slug}`);
    await page.getByRole("button", { name: "Start skill" }).click();
    await expect(page.getByRole("alert")).toContainText(scenario.message);
    expect(state.launches).toHaveLength(1);
    expect(state.writes).toEqual([]);
    expect(state.turns).toEqual([]);
  });
}

test("an unavailable engine keeps the selection visible", async ({ page }) => {
  const state = await fixture(page, { unavailable: true });
  await page.goto(`/assistant?skill=${research.slug}`);
  await expect(page.getByText("Enable NyxBot to use this template.")).toBeVisible();
  expect(state.launches).toEqual([]);
  expect(state.turns).toEqual([]);
});

test("a token-shaped deep link cannot launch a skill by itself", async ({ page }) => {
  const state = await fixture(page);
  await page.goto(`/assistant?skill=${research.slug}&skillSetup=${"a".repeat(32)}`);
  await expect(page.getByRole("button", { name: "Start skill" })).toBeEnabled();
  expect(state.launches).toEqual([]);
  expect(state.turns).toEqual([]);
});

test("an expired setup reaches the selected preview without launching", async ({ page }) => {
  const state = await fixture(page, { signedIn: false });
  await page.goto("/testing");
  await openWelcome(page);
  await expect(page).toHaveURL(/\/login\?/);
  await page.evaluate(() => {
    const key = "nyxid:skill-template-setup";
    const setup = JSON.parse(sessionStorage.getItem(key)!);
    sessionStorage.setItem(key, JSON.stringify({ ...setup, expiresAt: Date.now() - 1 }));
  });
  await page.getByRole("button", { name: "Continue with Google" }).click();
  await expect(page.getByRole("button", { name: "Start skill" })).toBeEnabled();
  expect(state.launches).toEqual([]);
  expect((await page.context().cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(0);
});

test("a setup made in one account does not launch after the session changes", async ({ page }) => {
  const state = await fixture(page);
  await page.goto("/testing");
  const destination = await page.evaluate(() => {
    const skill = "research-paper-writing-rigor";
    const skillSetup = "a".repeat(32);
    sessionStorage.setItem("nyxid:skill-template-setup", JSON.stringify({
      owner: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", skill, skillSetup, expiresAt: Date.now() + 30_000,
    }));
    document.cookie = `nyxid_skill_setup_${skillSetup}=${skill}; Path=/; SameSite=Lax`;
    return `/assistant?${new URLSearchParams({ skill, skillSetup })}`;
  });
  await page.goto(destination);
  await expect(page.getByRole("button", { name: "Start skill" })).toBeEnabled();
  expect(state.launches).toEqual([]);
  expect((await page.context().cookies()).filter(({ name }) => name.startsWith("nyxid_skill_setup_"))).toHaveLength(0);
});

for (const [name, destination] of [
  ["another route", "/dashboard"],
  ["an unknown template", "/assistant?skill=unknown"],
  ["a conflicting selector", `/assistant?skill=${research.slug}&draft=true`],
  ["a foreign origin", `https://example.invalid/assistant?skill=${research.slug}`],
]) {
  test(`a restored registration session does not hand off to ${name}`, async ({ page }) => {
    const profile = Promise.withResolvers<void>();
    await fixture(page, { profileGate: profile.promise });
    try {
      await page.goto(`/register?${new URLSearchParams({ return_to: destination })}`);
      await expect(page.getByRole("button", { name: "Continue with Google" })).toBeVisible();
    } finally {
      profile.resolve();
    }
    await expect(page.getByRole("link", { name: "NyxID" })).toHaveAttribute("href", "/dashboard");
    await expect(page).toHaveURL(/\/register\?/);
  });
}

test("a legacy generic conflict retains Skills management and idempotent retry", async ({ page }) => {
  const state = await fixture(page, { launchError: 409 });
  await page.goto(`/assistant?skill=${research.slug}`);
  await page.getByRole("button", { name: "Start skill", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Check its pinned version");
  await expect(page.getByRole("link", { name: "Manage NyxBot skills" })).toBeVisible();
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.getByText("Please share your draft.")).toBeVisible();
  expect(state.launches).toHaveLength(2);
  expect(state.launches[0]).toEqual(state.launches[1]);
});
