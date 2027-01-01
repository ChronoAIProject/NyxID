import { expect, test, type Page } from "@playwright/test";
import type { AssistantHttpMockHandler } from "../src/lib/assistant/assistant-http";

const id = "66973522-e335-4028-98a3-ebeb9f9ee537";
const account = {
  id: "owner", email: "owner@example.test", is_active: true, email_verified: true,
  capabilities: { enabled_features: [
    "assistant:workspace-requests", "assistant:nyxagent-engine", "assistant:workspaces", "assistant:workspace-setup",
  ] },
};
const app = "Team planner";
const deadline = () => new Date(Date.now() + 86_400_000).toISOString();
const base = "/api/v1/assistant/nyxagent/workspaces/";
const request = () => ({
  id, status: "waiting", expires_at: deadline(), digest: "first",
  requester: { kind: "app", id: "planner", name: app },
  requests: [{
    operation: "createDepartment", workspace_name: "Design", workspace_id: "wsp_00000000000000000000000000",
    body: { name: "Editorial" }, status: "not_sent",
  }],
});
const empty = { services: [], machines: [], skills: [] };
const agent = { ref: "lead", name: "Editor", kind: "new_specialist", job: "Review articles", access: "department" };
const plan = () => ({
  proposal_id: id, conversation_id: "thread", turn_id: "turn", version: 2, current_version: 2,
  digest: "second", status: "draft", expires_at: deadline(), prepared_by: app,
  audience: { id: "wsp_00000000000000000000000000", name: "Design" }, payer: "owner",
  plan: { workspace_id: "wsp_00000000000000000000000000", goal: "", departments: [],
    agents: [{ ...agent, department_id: "editorial", tools: "read" }] },
  agents: [{ ...agent, id: null, ready: true, payer: "owner", assigners: [], existing: empty, added: empty,
    sharing: { description: agent.job, show_model: false, show_skills: false, tools: "read" },
    department: { id: "editorial", name: "Editorial" } }],
  changes: [], confirmed_agents: [], can_approve: false, confirm_team: true, create_ready: true,
});

function newWorkspace() {
  const member = { ref: "chief", id: "bot", kind: "nyxbot", job: "Coordinate" };
  return {
    ...plan(), audience: { id: account.id, name: "Only you" }, daily_starts: 39,
    plan: { name: "Editorial", key_prefix: "ED", coordinator: member.ref, goal: "", departments: [], agents: [member] },
    agents: [{ ...member, name: "Editor", ready: true, payer: account.id, assigners: [], added: empty, existing: empty }],
  };
}

async function setup(page: Page) {
  const writes: unknown[] = [];
  const state = {
    signedIn: true, readError: 0, error: 0, closes: 0, registered: true,
    request: { ...request(), return_to: undefined as string | undefined },
    plan: plan(), team: undefined as ReturnType<typeof newWorkspace> | undefined, writes, reads: [] as string[],
  };
  await page.exposeFunction("recordClose", () => { state.closes++; });
  await page.addInitScript(() => {
    window.close = () => void Reflect.get(window, "recordClose")();
  });
  await page.context().route("**/api/v1/**", route => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/api/v1/users/me") return state.signedIn
      ? route.fulfill({ json: account }) : route.fulfill({ status: 401, json: {} });
    if (path === "/api/v1/public/config") return route.fulfill({ json: { email_auth_enabled: true, social_providers: [] } });
    if (path === "/api/v1/auth/mfa/verify") {
      state.signedIn = true;
      return route.fulfill({ status: 204 });
    }
    if (!path.startsWith(base)) return route.fulfill({ json: {} });
    const isPlan = path.startsWith(base + "proposals/");
    if (route.request().method() === "POST") {
      writes.push({ path, body: route.request().postDataJSON() });
      if (state.error) return route.fulfill({ status: state.error, json: {} });
      if (isPlan) return route.fulfill({ json: { ...(state.team ?? state.plan), status: "approved", confirm_team: false,
        create_ready: false, progress: { status: path.endsWith("/stop") ? "stopped" : "running",
          start_goal: false, workspace_id: null, steps: [] } } });
      const sharing = ["shareSpecialist", "changeSpecialistTools"].includes(state.request.requests[0]!.operation);
      state.request.status = route.request().postDataJSON().decision === "decline" ? "declined" : sharing ? "saved" : "sending";
      if (sharing) {
        Object.assign(state.request, { digest: undefined });
        return route.fulfill({ json: { ...state.request, approved_digest: route.request().postDataJSON().digest } });
      }
    } else {
      state.reads.push(path);
      if (state.readError) return route.fulfill({ status: state.readError, json: {} });
    }
    return route.fulfill({ json: isPlan ? state.team ?? state.plan :
      { ...state.request, return_to: state.registered ? state.request.return_to : undefined } });
  });
  return state;
}

const path = (kind: string) => "/assistant/review/" + kind + "/" + id;

for (const [kind, choice, action, body] of [
  ["requests", "Approve", "decide", { decision: "approve", digest: "first" }],
  ["requests", "Decline", "decide", { decision: "decline" }],
  ["plans", "Create and share", "create", { version: 2, digest: "second", confirm_team: true, confirm_coordinator: true, confirm_hire_access: true, start_goal: false }],
  ["plans", "Decline", "stop", { version: 2, digest: "second", draft_only: true }],
] as const) {
  test(kind + " saves " + choice + " before trying to close", async ({ page }) => {
    const state = await setup(page);
    await page.setViewportSize({ width: kind === "plans" ? 360 : 480, height: kind === "plans" ? 844 : 640 });
    await page.goto(path(kind) + "?popup=1");
    await expect(page.getByText(account.email)).toBeVisible();
    await expect(page.getByText(app, { exact: false })).toBeVisible();
    await expect(page.getByText("Editorial", { exact: false })).toBeVisible();
    if (kind === "plans") await expect(page.getByText("Read work and agents", { exact: true })).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    const button = page.getByRole("button", { name: choice, exact: true });
    await button.scrollIntoViewIfNeeded();
    await expect(button).toBeEnabled();
    expect(state.closes).toBe(0);
    await page.screenshot({ path: test.info().outputPath(kind + ".png"), animations: "disabled" });
    await button.click();
    await expect(page.getByText("Done. You can close this window.")).toBeVisible();
    expect(state.writes).toEqual([{ path: base + (kind === "plans" ? "proposals/" : "requests/") + id + "/" + action, body }]);
    await expect.poll(() => state.closes).toBe(1);
  });
}

function specialistRequest(operation: string) {
  const share = operation === "shareSpecialist";
  return {
    operation, workspace_name: "Design", workspace_id: "wsp_00000000000000000000000000",
    agent_name: "editor", agent_id: "00000000-0000-4000-8000-000000000001", model: "Chat", mode: "nyxmode",
    current: share ? null : { access: "department", tools: "read" },
    body: { tools: "read_and_create", ...(share && { access: "owner" }) },
  };
}

for (const operation of ["shareSpecialist", "changeSpecialistTools"]) {
  for (const width of [480, 360]) {
    test(`${operation} at ${width}px asks for a fresh press and waits for confirmation`, async ({ page }) => {
      const state = await setup(page);
      const share = operation === "shareSpecialist";
      Object.assign(state.request, { requests: [specialistRequest(operation)] });
      await page.setViewportSize({ width, height: 640 });
      await page.goto(path("requests") + "?popup=1");
      await expect(page.getByRole("heading", { name: share ? "Share a specialist" : "Change workspace tools" })).toBeVisible();
      const article = page.getByRole("article");
      await expect(article).toContainText(share ? "Only me" : "Only the workspace tools will change.");
      await expect(article).toContainText("You pay for its runs.");
      await expect(article).toContainText("assign parts of its tasks to other agents");
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      const approve = page.getByRole("button", { name: "Approve" });
      await expect(approve).toBeDisabled();
      await page.screenshot({ path: test.info().outputPath(`${operation}-${width}.png`), animations: "disabled" });
      await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
      await expect(approve).toBeEnabled();
      await expect(page.locator("[data-review-actions]")).toContainText("editor");
      await page.screenshot({ path: test.info().outputPath(`${operation}-${width}-decision.png`), animations: "disabled" });
      expect(state.writes).toEqual([]);
      await approve.click();
      await expect(page.getByText(/Saved. Waiting for the workspace/)).toBeVisible();
      await expect.poll(() => state.closes).toBe(1);
      expect(state.writes).toEqual([{ path: base + "requests/" + id + "/decide", body: { decision: "approve", digest: "first" } }]);
      state.request.status = "active";
      await expect(page.getByText("Active", { exact: true })).toBeVisible();
    });
  }
}

test("a private preview lets the owner switch specialists before approval", async ({ page }) => {
  const state = await setup(page);
  const choices = [{ id: "one", name: "editor" }, { id: "two", name: "writer" }];
  const share = specialistRequest("shareSpecialist");
  Object.assign(state.request, { digest: undefined, requests: [{
    operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
    body: share.body, choices,
  }] });
  await page.route("**/requests/*/decide", route => {
    const input = route.request().postDataJSON();
    state.writes.push(input);
    const chosen = choices.find(c => c.id === input.agent_id);
    if (chosen) Object.assign(state.request, { digest: chosen.id, requests: [{
      ...share, agent_id: chosen.id, agent_name: chosen.name, choices,
    }] });
    else Object.assign(state.request, { digest: undefined, status: "saved", requests: [{
      ...share, agent_id: choices[1]!.id, agent_name: choices[1]!.name,
    }] });
    return route.fulfill({ json: { ...state.request, approved_digest: input.digest } });
  });
  await page.setViewportSize({ width: 360, height: 640 });
  await page.goto(path("requests") + "?popup=1");
  const picker = page.getByRole("combobox");
  const approve = page.getByRole("button", { name: "Approve" });
  for (const choice of choices) {
    await picker.selectOption(choice.id);
    await expect(page.getByRole("heading", { name: choice.name + " · Design" })).toBeVisible();
    await expect(picker).toHaveValue(choice.id);
    await expect(approve).toBeDisabled();
  }
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await approve.click();
  await expect.poll(() => state.closes).toBe(1);
  expect(state.writes).toEqual([{ decision: "preview", agent_id: "one" },
    { decision: "preview", agent_id: "two" }, { decision: "approve", digest: "two" }]);
});

test("a picked specialist with unverified sharing details triggers a warning", async ({ page }) => {
  const state = await setup(page);
  const share = specialistRequest("shareSpecialist");
  const choices = [{ id: share.agent_id, name: share.agent_name }];
  Object.assign(state.request, { digest: undefined, requests: [{
    operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
    body: share.body, choices,
  }] });
  await page.route("**/requests/*/decide", route => route.fulfill({
    json: { ...state.request, requests: [{ ...share, choices }] },
  }));
  await page.goto(path("requests"));
  const picker = page.getByRole("combobox");
  await expect(picker).toHaveValue("");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await picker.selectOption(share.agent_id);
  await expect(page.getByRole("heading", { name: "editor · Design" })).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("Couldn’t verify the sharing details");
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Reload" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Decline" })).toBeVisible();
});

test("declining in a second window shows the saved decision without closing", async ({ page }) => {
  const state = await setup(page);
  await page.setViewportSize({ width: 480, height: 640 });
  Object.assign(state.request, { requests: [specialistRequest("shareSpecialist")] });
  await page.route("**/requests/*/decide", route => {
    expect(route.request().postDataJSON()).toEqual({ decision: "decline" });
    Object.assign(state.request, { status: "saved", digest: undefined });
    return route.fulfill({ json: state.request });
  });
  await page.goto(path("requests") + "?popup=1");
  const decline = page.getByRole("button", { name: "Decline" });
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(decline).toBeEnabled();
  await decline.click();
  await expect(page.getByText(/Saved. Waiting for the workspace/)).toBeVisible();
  await expect(page.getByRole("article")).toBeVisible();
  expect(state.closes).toBe(0);
});

test("sign-in resumes only the local review and mode, without deciding", async ({ page }) => {
  const state = await setup(page);
  state.signedIn = false;
  const review = path("plans") + "?popup=1";
  await page.goto(review + "&return_to=https://other.example");
  await page.waitForURL(url => url.pathname === "/login");
  const login = new URL(page.url());
  expect(login.searchParams.get("return_to")).toBe(login.origin + review);
  expect(state.reads).toEqual([]);
  login.searchParams.set("mfa", "required");
  await page.goto(login.href);
  await page.locator('input[name="code"]').fill("123456");
  await page.getByRole("button", { name: "Verify", exact: true }).click();
  await expect(page.getByRole("button", { name: "Create and share" })).toBeVisible();
  expect(state.writes).toEqual([]);
  expect(state.closes).toBe(0);
});

for (const [kind, method] of [
  ["requests", "password"], ["plans", "MFA"], ["requests", "social MFA"], ["plans", "browser SSO"],
] as const) {
  test(kind + " full-page Back returns to the app after " + method, async ({ page }) => {
    const state = await setup(page);
    state.signedIn = false;
    if (kind === "plans") state.team = newWorkspace();
    await page.route("**/api/v1/auth/login", route => {
      if (method === "MFA") return route.fulfill({ status: 401, json: { error_code: 2002, message: "MFA required" } });
      state.signedIn = true;
      return route.fulfill({ json: {} });
    });
    await page.route("**/api/v1/public/config", route => route.fulfill({ json: {
      email_auth_enabled: true, social_providers: ["google"], browser_sso_enabled: true,
    } }));
    await page.route(/\/api\/v1\/auth\/(social\/google|browser-sso\/start)\?/, route => {
      const target = new URL(route.request().url()).searchParams.get("return_to")!;
      state.signedIn = method === "browser SSO";
      const params = new URLSearchParams({ return_to: target });
      if (!state.signedIn) params.set("mfa", "required");
      return route.fulfill({ status: 302, headers: { location: "/login?" + params } });
    });
    await page.route("https://app.example/start", route => route.fulfill({ body: "Connected app" }));
    await page.goto("https://app.example/start");
    await page.goto(path(kind));
    if (method === "social MFA") await page.getByRole("button", { name: "Continue with Google" }).click();
    else if (method === "browser SSO") await page.getByRole("link", { name: /Continue with .* production/ }).click();
    else {
      await page.getByPlaceholder("you@example.com").fill(account.email);
      await page.getByPlaceholder("Enter your password").fill("sign-in fixture");
      await page.getByRole("button", { name: "Sign in", exact: true }).click();
    }
    if (method.endsWith("MFA")) {
      await page.locator('input[name="code"]').fill("123456");
      await page.getByRole("button", { name: "Verify", exact: true }).click();
    }
    await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
    const decline = page.getByRole("button", { name: "Decline", exact: true });
    await expect(decline).toBeEnabled();
    await decline.click();
    await page.getByRole("button", { name: "Back", exact: true }).click();
    await expect(page).toHaveURL("https://app.example/start");
    expect(state.writes).toHaveLength(1);
    expect(state.closes).toBe(0);
  });
}

test("reviewing one card leaves unrelated pinned sessions alone", async ({ page }) => {
  await setup(page);
  await page.addInitScript(({ ownerId, key }) => {
    localStorage.setItem("nyxid.cma-session", JSON.stringify({
      version: 3, state: { ownerId, pinned: { [key]: true }, minimised: {} },
    }));
  }, { ownerId: account.id, key: id + ":agt_example" });
  const unrelated: string[] = [];
  page.on("request", request => {
    if (request.url().includes("/cma-sessions?")) unrelated.push(request.url());
  });
  await page.goto(path("requests"));
  await expect(page.getByRole("button", { name: "Approve" })).toBeEnabled();
  expect(unrelated).toEqual([]);
});

test.describe("phone review", () => {
  test.use({ hasTouch: true, isMobile: true, viewport: { width: 360, height: 720 } });
  for (const [language, operation, title, tools, payer, decline] of [
    ["zh-CN", "shareSpecialist", "共享专家", "查看和创建工作", "运行费用由你支付", "拒绝"],
    ["zh-TW", "changeSpecialistTools", "變更工作區工具", "檢視和建立工作", "執行費用由你支付", "拒絕"],
  ] as const) {
    test(language + " names the specialist, tools and payer on a phone", async ({ page }) => {
      const state = await setup(page);
      Object.assign(state.request, { requests: [specialistRequest(operation)] });
      await page.addInitScript(value => localStorage.setItem("nyxid.language", value), language);
      await page.goto(path("requests"));
      await expect(page.getByRole("heading", { name: title })).toBeVisible();
      const article = page.getByRole("article");
      for (const label of ["editor", tools, payer]) await expect(article).toContainText(label);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= 360)).toBe(true);
      await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
      const button = page.getByRole("button", { name: decline, exact: true });
      await expect(button).toBeEnabled();
      await button.tap();
      await expect.poll(() => state.writes).toEqual([{ path: base + "requests/" + id + "/decide", body: { decision: "decline" } }]);
    });
  }
  for (const [language, kind, decision, result] of [
    ["zh-CN", "requests", "拒绝", "已拒绝"],
    ["zh-TW", "plans", "拒絕", "已停止"],
  ] as const) {
    test(language + " shows a full page and takes a fresh tap", async ({ page }) => {
      const state = await setup(page);
      await page.addInitScript(value => localStorage.setItem("nyxid.language", value), language);
      await page.goto(path(kind));
      const button = page.getByRole("button", { name: decision, exact: true });
      await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
      await expect(button).toBeEnabled();
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= 360)).toBe(true);
      await button.tap();
      await expect(page.getByText(result, { exact: true })).toBeVisible();
      expect(state.writes).toHaveLength(1);
      expect(state.closes).toBe(0);
    });
  }
});

for (const kind of ["requests", "plans"]) {
  test(kind + " hides another account’s card", async ({ page }) => {
    const state = await setup(page);
    state.readError = 404;
    await page.goto(path(kind));
    await expect(page.getByRole("heading", { name: "Page not found" })).toBeVisible();
    expect(state.reads).toEqual([base + (kind === "plans" ? "proposals/" : "requests/") + id]);
    await expect(page.getByText(app, { exact: false })).toHaveCount(0);
  });
}

test("expired and already decided requests never close a popup or offer a decision", async ({ page }) => {
  const state = await setup(page);
  state.request.status = "expired";
  state.request.expires_at = new Date(Date.now() - 1).toISOString();
  await page.goto(path("requests") + "?popup=1");
  await expect(page.getByText("Expired", { exact: true })).toBeVisible();
  await expect(page.getByRole("button")).toHaveCount(0);
  state.request.status = "declined";
  state.request.return_to = "https://app.example/back";
  await page.reload();
  await expect(page.getByText("Declined", { exact: true })).toBeVisible();
  await expect(page.getByRole("button")).toHaveCount(0);
  expect(state.writes).toEqual([]);
  expect(state.closes).toBe(0);
});

test("a failed save stays open and the changed digest needs another press", async ({ page }) => {
  const state = await setup(page);
  state.error = 412;
  await page.goto(path("requests") + "?popup=1");
  const approve = page.getByRole("button", { name: "Approve" });
  await expect(approve).toBeEnabled();
  state.request.digest = "changed";
  state.request.requests[0]!.body.name = "Proofreading";
  await approve.click();
  await expect(page.getByText("Proofreading")).toBeVisible();
  await expect(approve).toBeEnabled();
  expect(state.writes).toHaveLength(1);
  expect(state.closes).toBe(0);
  state.error = 0;
  await approve.press("Enter");
  await expect(page.getByText("Done. You can close this window.")).toBeVisible();
  expect(state.writes[1]).toMatchObject({ body: { decision: "approve", digest: "changed" } });
});

test("a browser rejecting close still leaves the saved decision on Done", async ({ page }) => {
  const state = await setup(page);
  await page.goto(path("requests") + "?popup=1");
  await page.evaluate(() => { window.close = () => { throw new DOMException("Close unavailable"); }; });
  await page.getByRole("button", { name: "Approve", exact: true }).click();
  await expect(page.getByText("Done. You can close this window.")).toBeVisible();
  expect(state.writes).toHaveLength(1);
});

test("requires visible details and a fresh press after focus, clipping or movement", async ({ page }) => {
  const state = await setup(page);
  await page.goto(path("requests") + "?popup=1");
  const approve = page.getByRole("button", { name: "Approve" });
  await expect(approve).toBeEnabled();
  await approve.evaluate(button => button.click());
  await page.evaluate(() => window.postMessage("approve", location.origin));
  await approve.hover();
  await page.evaluate(() => window.dispatchEvent(new Event("resize")));
  await page.mouse.down();
  await expect(approve).toBeEnabled();
  await page.mouse.up();
  await approve.focus();
  await page.evaluate(() => window.dispatchEvent(new Event("blur")));
  await page.keyboard.down("Enter");
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(approve).toBeEnabled();
  await page.keyboard.down("Enter");
  await page.keyboard.up("Enter");
  await approve.hover();
  await page.mouse.down();
  await page.evaluate(() => window.dispatchEvent(new Event("resize")));
  await page.mouse.up();
  await expect(approve).toBeEnabled();
  await approve.hover();
  await page.mouse.down();
  await approve.evaluate(button => { button.style.translate = "0 6px"; });
  await page.mouse.up();
  await page.setViewportSize({ width: 360, height: 90 });
  await approve.scrollIntoViewIfNeeded();
  await expect(approve).toBeDisabled();
  expect(state.writes).toEqual([]);
  await page.setViewportSize({ width: 360, height: 740 });
  await approve.scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await approve.press("Space");
  await expect(page.getByText("Done. You can close this window.")).toBeVisible();
  expect(state.writes).toHaveLength(1);
});

for (const target of ["registered", "revoked", "none"]) {
  test("full page return with " + target + " address", async ({ page }) => {
    const state = await setup(page);
    const address = "https://app.example/back?view=team";
    if (target !== "none") state.request.return_to = address;
    await page.route("https://app.example/**", route => route.fulfill({ body: "Connected app" }));
    await page.goto("https://app.example/start");
    await page.goto(path("requests") + "?return_to=https://other.example");
    const decline = page.getByRole("button", { name: "Decline" });
    await expect(decline).toBeEnabled();
    await decline.click();
    await expect(page.getByText("Declined", { exact: true })).toBeVisible();
    expect(state.closes).toBe(0);
    if (target === "none") {
      await page.getByRole("button", { name: "Back", exact: true }).click();
      await expect(page).toHaveURL("https://app.example/start");
    } else {
      state.registered = target === "registered";
      await page.getByRole("button", { name: "Return to the connected app" }).click();
      if (state.registered) await expect(page).toHaveURL(address);
      else {
        await expect(page.getByText("The return address is unavailable.")).toBeVisible();
        expect(new URL(page.url()).pathname).toBe(path("requests"));
      }
    }
  });
}

test("a connected app checks the receipt address and falls back on a phone, a blocked popup or a legacy receipt", async ({ page, context }) => {
  const origin = "https://identity.example:8443";
  const windowUrl = origin + path("requests");
  const url = origin + "/assistant/workspace-requests/" + id;
  await context.route(/^https:\/\//, route => route.fulfill({ contentType: "text/html", body: "<button>Review</button>" }));
  async function prepare(target?: string, phone = false) {
    await page.goto("https://app.example/");
    await page.addScriptTag({ path: "../docs/examples/workspace-review.js" });
    await page.evaluate(args => {
      const openReview = Reflect.get(window, "openWorkspaceReview");
      document.querySelector("button")!.onclick = () => openReview(args.receipt, "requests", args.origin, args.phone);
    }, { receipt: { id, url, window_url: target }, phone, origin });
  }
  await prepare(windowUrl);
  const opened = context.waitForEvent("page");
  await page.getByRole("button").click();
  const popup = await opened;
  await expect(popup).toHaveURL(windowUrl + "?popup=1");
  await popup.close();
  await prepare();
  await page.getByRole("button").click();
  await expect(page).toHaveURL(url);
  await prepare(windowUrl, true);
  await page.getByRole("button").click();
  await expect(page).toHaveURL(windowUrl);
  await prepare(windowUrl);
  await page.evaluate(() => { window.open = () => null; });
  await page.getByRole("button").click();
  await expect(page).toHaveURL(windowUrl);
  for (const bad of [windowUrl.replace(":8443", ""), windowUrl + "-other", windowUrl.replace("requests", "plans")]) {
    await prepare(bad);
    const failure = page.waitForEvent("pageerror");
    await page.getByRole("button").click();
    expect((await failure).message).toContain("Unexpected review");
    await expect(page).toHaveURL("https://app.example/");
  }
});

test("closing early or framing the review makes no decision, then a saved press closes a real popup", async ({ page }) => {
  const state = await setup(page);
  await page.route("**/review-demo", route => route.fulfill({ contentType: "text/html", body:
    `<a target="_blank" href="${path("requests")}?popup=1">Review</a><iframe src="${path("requests")}"></iframe>` }));
  await page.goto("/review-demo");
  await expect(page.frameLocator("iframe").getByRole("heading", { name: "Page not found" })).toBeVisible();
  expect(state.reads).toEqual([]);
  async function open() {
    const opened = page.context().waitForEvent("page");
    await page.getByRole("link").click();
    const popup = await opened;
    await expect(popup.getByText(account.email)).toBeVisible();
    return popup;
  }
  await (await open()).close();
  expect(state.writes).toEqual([]);
  const popup = await open();
  const closed = popup.waitForEvent("close");
  const decline = popup.getByRole("button", { name: "Decline" });
  await decline.scrollIntoViewIfNeeded();
  await decline.click();
  await closed;
  expect(state.writes).toHaveLength(1);
});

test("a new team keeps each access confirmation and the coordinator decision", async ({ page }) => {
  const state = await setup(page);
  const service = base + "proposals/" + id;
  const member = { ref: "editor", kind: "new_specialist", name: "Editor", job: "Review articles" };
  const team = {
    ...plan(), confirm_team: false, daily_starts: 200,
    audience: { id: account.id, name: "Only you" },
    plan: { name: "Editorial", key_prefix: "ED", coordinator: member.ref, goal: "", departments: [], agents: [member] },
    agents: [{ ...member, id: null, ready: true, payer: account.id, assigners: [], added: empty, existing: empty }],
    confirmed_agents: [] as string[],
  };
  await page.route("**" + service + "**", route => {
    if (route.request().method() === "POST") {
      state.writes.push(route.request().postDataJSON());
      if (route.request().url().endsWith("/confirm")) {
        team.confirmed_agents = [member.ref];
        team.can_approve = true;
      } else {
        return route.fulfill({ json: { ...team, status: "approved", create_ready: false,
          progress: { status: "running", start_goal: false, workspace_id: null, steps: [] } } });
      }
    }
    return route.fulfill({ json: team });
  });
  await page.goto(path("plans") + "?popup=1");
  await page.getByRole("button", { name: "Review access" }).click();
  const confirm = page.getByRole("button", { name: "Confirm access" });
  await confirm.scrollIntoViewIfNeeded();
  await confirm.click();
  await page.getByRole("button", { name: "Review approval" }).click();
  const create = page.getByRole("button", { name: "Create workspace" });
  await expect(create).toBeDisabled();
  expect(state.closes).toBe(0);
  await page.getByRole("checkbox", { name: /Editor as coordinator/ }).check();
  await create.click();
  await expect(page.getByText("Done. You can close this window.")).toBeVisible();
  expect(state.writes).toEqual([
    { version: 2, digest: "second", agent_ref: member.ref },
    { version: 2, digest: "second", confirm_coordinator: true, start_goal: false },
  ]);
});

test("a plan decided in another tab or past its deadline stays open without controls", async ({ page }) => {
  const state = await setup(page);
  state.plan.expires_at = new Date(Date.now() - 1000).toISOString();
  await page.goto(path("plans") + "?popup=1");
  await expect(page.getByText(/This draft expired/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Decline" })).toHaveCount(0);
  for (const can_return of [false, true]) {
    await page.route("**" + base + "proposals/" + id, route => route.fulfill({ json: {
      ...plan(), status: "approved", confirm_team: false, create_ready: false, can_return,
      progress: { status: "running", start_goal: false, workspace_id: null, steps: [] },
    } }), { times: 1 });
    await page.reload();
    await expect(page.getByText("Approved", { exact: true })).toBeVisible();
    await expect(page.getByRole("button")).toHaveCount(0);
  }
  expect(state.closes).toBe(0);
  expect(state.writes).toEqual([]);
});

for (const reason of ["needs_review", "refresh_required"]) {
  test("new workspace refresh replaces a stale draft for " + reason, async ({ page }) => {
    const state = await setup(page);
    const team = newWorkspace();
    const service = base + "proposals/" + id;
    await page.route("**" + service, route => route.fulfill({ json: {
      ...team, confirm_team: false, [reason]: true,
    } }));
    await page.route("**" + service + "/edit", route => {
      state.writes.push(route.request().postDataJSON());
      state.team = { ...team, version: 3, current_version: 3, digest: "third" };
      return route.fulfill({ json: { ...state.team, agents: [{ ...team.agents[0], mode: "autopilot" }] } });
    });
    await page.goto(path("plans") + "?popup=1");
    await page.getByRole("button", { name: "Refresh review" }).click();
    await expect(page.getByText(/this agent can use its permissions/)).toBeVisible();
    await expect(page.getByText(app, { exact: false })).toBeVisible();
    await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
    const create = page.getByRole("button", { name: "Create workspace", exact: true });
    await expect(create).toBeEnabled();
    expect(state.writes).toEqual([expect.objectContaining({
      version: 2, digest: "second", refresh_only: true, plan: expect.objectContaining({ name: "Editorial" }),
    })]);
    expect(state.closes).toBe(0);
    await create.click();
    await expect(page.getByText("Done. You can close this window.")).toBeVisible();
    expect(state.writes[1]).toMatchObject({ path: service + "/create", body: { version: 3, digest: "third", confirm_team: true } });
  });
}

test("an older server cannot turn a refresh into a private edit", async ({ page }) => {
  const state = await setup(page);
  const service = base + "proposals/" + id;
  await page.route("**" + service, route => route.fulfill({ json: {
    ...newWorkspace(), confirm_team: false, refresh_required: true,
  } }));
  await page.route("**" + service + "/edit", route => {
    state.writes.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid", path: "goal", reason: "invalid_value" } });
  });
  await page.goto(path("plans") + "?popup=1");
  const refresh = page.getByRole("button", { name: "Refresh review" });
  await refresh.click();
  await expect(page.getByRole("alert")).toHaveText("We couldn’t refresh this plan. Try again in a moment.");
  await expect(refresh).toBeEnabled();
  expect(state.writes).toEqual([expect.objectContaining({ refresh_only: true })]);
  expect(state.closes).toBe(0);
});

for (const target of ["hire", "new workspace"]) {
  test(target + " decline keeps the draft for a guarded retry on an older server", async ({ page }) => {
    const state = await setup(page);
    if (target === "new workspace") state.team = newWorkspace();
    state.error = 400;
    await page.goto(path("plans") + "?popup=1");
    const decline = page.getByRole("button", { name: "Decline", exact: true });
    await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
    await expect(decline).toBeEnabled();
    await decline.click();
    await expect(page.getByRole("alert")).toHaveText("We couldn’t decline this plan. Try again in a moment.");
    await expect(page.getByText(app, { exact: false })).toBeVisible();
    expect(state.closes).toBe(0);
    expect(state.writes).toHaveLength(1);
    state.error = 0;
    await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
    await expect(decline).toBeEnabled();
    await decline.click();
    await expect(page.getByText("Done. You can close this window.")).toBeVisible();
    const stop = { path: base + "proposals/" + id + "/stop", body: { version: 2, digest: "second", draft_only: true } };
    expect(state.writes).toEqual([stop, stop]);
  });
}

test("a changed plan requires reloading the latest version before another decision", async ({ page }) => {
  const state = await setup(page);
  state.error = 412;
  await page.goto(path("plans") + "?popup=1");
  const approve = page.getByRole("button", { name: "Create and share" });
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await approve.click();
  const reload = page.getByRole("button", { name: "Reload" });
  await expect(reload).toBeVisible();
  await expect(approve).toHaveCount(0);
  expect(state.closes).toBe(0);
  state.plan.digest = "third";
  state.plan.version = state.plan.current_version = 3;
  state.plan.agents[0]!.department.name = "Production";
  state.error = 0;
  await reload.click();
  await expect(page.getByText(/Production/)).toBeVisible();
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  expect(state.writes).toHaveLength(1);
  await approve.press("Enter");
  await expect(page.getByText("Done. You can close this window.")).toBeVisible();
  expect(state.writes[1]).toMatchObject({ body: { version: 3, digest: "third" } });
});

for (const registered of [true, false]) {
  test("plan return checks the " + (registered ? "registered" : "revoked") + " address on click", async ({ page }) => {
    const state = await setup(page);
    const address = "https://app.example/back?view=team";
    const service = base + "proposals/" + id;
    await page.route("https://app.example/**", route => route.fulfill({ body: "Connected app" }));
    await page.route("**" + service + "/stop", route => route.fulfill({ json: {
      ...state.plan, status: "approved", confirm_team: false, create_ready: false, can_return: true,
      progress: { status: "stopped", start_goal: false, workspace_id: null, steps: [] },
    } }));
    await page.route("**" + service + "/return", route => route.fulfill(registered
      ? { json: { return_to: address } } : { status: 400, json: {} }));
    await page.goto(path("plans") + "?return_to=https://other.example");
    await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
    const decline = page.getByRole("button", { name: "Decline" });
    await expect(decline).toBeEnabled();
    await decline.click();
    await expect(page.getByText("Stopped", { exact: true })).toBeVisible();
    expect(state.closes).toBe(0);
    await page.getByRole("button", { name: "Return to the connected app" }).click();
    if (registered) await expect(page).toHaveURL(address);
    else {
      await expect(page.getByText("The return address is unavailable.")).toBeVisible();
      expect(new URL(page.url()).pathname).toBe(path("plans"));
    }
  });
}

async function twoWindows(page: Page) {
  const context = page.context();
  const state = await setup(page);
  const share = specialistRequest("shareSpecialist");
  const choices = [{ id: "a", name: "editor" }, { id: "b", name: "writer" }];
  const selected = (choice: typeof choices[number]) => ({ ...share, agent_id: choice.id, agent_name: choice.name });
  const saved = { ...request(), status: "saved", digest: undefined, requests: [selected(choices[1]!)] };
  const approved: string[] = [];
  await context.route("**/requests/*/decide", route => {
    const body = route.request().postDataJSON();
    if (body.decision === "preview") {
      const choice = choices.find(c => c.id === body.agent_id)!;
      Object.assign(state.request, { digest: choice.id, requests: [{ ...selected(choice), choices }] });
      return route.fulfill({ json: state.request });
    }
    approved.push(body.digest);
    Object.assign(state.request, saved);
    return route.fulfill({ json: approved.length === 1 ? { ...saved, approved_digest: body.digest } : saved });
  });
  await page.route("**/review-demo", route => route.fulfill({ contentType: "text/html",
    body: `<a target="_blank" href="${path("requests")}?popup=1">Review</a>` }));
  await page.goto("/review-demo");
  async function choose(choice: typeof choices[number]) {
    const opened = context.waitForEvent("page");
    await page.getByRole("link").click();
    const popup = await opened;
    await popup.setViewportSize({ width: 360, height: 480 });
    await popup.getByRole("combobox").selectOption(choice.id);
    await expect(popup.getByRole("heading", { name: choice.name + " · Design" })).toBeVisible();
    return popup;
  }
  Object.assign(state.request, { digest: undefined, requests: [{
    operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
    body: share.body, choices,
  }] });
  const editor = await choose(choices[0]!);
  await editor.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(editor.getByRole("button", { name: "Approve" })).toBeEnabled();
  return { editor, writer: await choose(choices[1]!), approved };
}

test("a second window changing the preview sends the first back to the new details", async ({ page }) => {
  const { editor, writer, approved } = await twoWindows(page);
  await expect(writer.getByRole("combobox")).toHaveValue("b");
  await expect(editor.getByRole("combobox")).not.toBeInViewport();
  await editor.bringToFront();
  await editor.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(editor.getByRole("combobox")).toHaveValue("b");
  await expect(editor.getByRole("alert")).toContainText("The review has changed");
  await expect(editor.getByRole("combobox")).toBeInViewport();
  const approve = editor.getByRole("button", { name: "Approve" });
  await expect(approve).toBeDisabled();
  expect(approved).toEqual([]);
  const actions = editor.locator("[data-review-actions]");
  await actions.scrollIntoViewIfNeeded();
  await expect(actions).toContainText("writer");
  await expect(approve).toBeEnabled();
  expect(approved).toEqual([]);
  await approve.click();
  await expect.poll(() => approved).toEqual(["b"]);
});

test("two windows keep the saved writer visible when the editor window also approves", async ({ page }) => {
  const { editor, writer, approved } = await twoWindows(page);
  const closed = writer.waitForEvent("close");
  await writer.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(writer.getByRole("button", { name: "Approve" })).toBeEnabled();
  await writer.getByRole("button", { name: "Approve" }).click();
  await expect.poll(() => approved).toEqual(["b"]);
  await closed;
  await editor.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(editor.getByRole("button", { name: "Approve" })).toBeEnabled();
  await editor.getByRole("button", { name: "Approve" }).click();
  await expect(editor.getByText("Already decided: writer")).toBeVisible();
  await expect(editor.getByRole("article")).toContainText("writer");
  expect(approved).toEqual(["b", "a"]);
  expect(editor.isClosed()).toBe(false);
});

test("focus returns to a changed setup computer before a fresh approval", async ({ page }) => {
  const state = await setup(page);
  const connection = {
    operation: "putConnection", status: "not_sent", workspace_id: "team", runtime_id: { external_id: "desk" },
    runtime: { source: "owned", id: "one", name: "Studio" }, body: { scopes: ["workspace_read"] },
  };
  Object.assign(state.request, { requests: [connection, ...state.request.requests] });
  await page.setViewportSize({ width: 360, height: 640 });
  await page.goto(path("requests") + "?popup=1");
  const actions = page.locator("[data-review-actions]");
  const approve = page.getByRole("button", { name: "Approve" });
  await actions.scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await expect(page.getByText("Studio", { exact: true })).not.toBeInViewport();
  connection.runtime = { source: "owned", id: "two", name: "Workshop" };
  state.request.digest = "second";
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText("Workshop", { exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("The review has changed");
  await expect(page.getByText("Workshop", { exact: true })).toBeInViewport();
  await expect(approve).toBeDisabled();
  await actions.scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  expect(state.writes).toEqual([]);
  await approve.click();
  await expect.poll(() => state.writes).toEqual([
    { path: base + "requests/" + id + "/decide", body: { decision: "approve", digest: "second" } },
  ]);
});

test("focus keeps unchanged details in place but returns to a changed model", async ({ page }) => {
  const state = await setup(page);
  const share = specialistRequest("changeSpecialistTools");
  Object.assign(state.request, { requests: [share] });
  await page.setViewportSize({ width: 360, height: 640 });
  await page.goto(path("requests"));
  const actions = page.locator("[data-review-actions]");
  await actions.scrollIntoViewIfNeeded();
  const approve = page.getByRole("button", { name: "Approve" });
  await expect(approve).toBeEnabled();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect.poll(() => state.reads.length).toBe(2);
  await expect(approve).toBeEnabled();
  await expect(actions).toBeInViewport();
  await expect(page.getByRole("alert")).toHaveCount(0);
  share.model = "Research";
  state.request.digest = "changed";
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText("Model · Research")).toBeInViewport();
  await expect(page.getByRole("alert")).toBeInViewport();
  await expect(approve).toBeDisabled();
  expect(state.writes).toEqual([]);
});

test("the ordinary request link requires a fresh press on settled details after a change", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { requests: [specialistRequest("shareSpecialist")] });
  await page.setViewportSize({ width: 480, height: 640 });
  await page.addInitScript(() => {
    let fixture: AssistantHttpMockHandler;
    Object.defineProperty(window, "__nyxidAssistantHttpMock", {
      set: (handler: AssistantHttpMockHandler) => { fixture = handler; },
      get: (): AssistantHttpMockHandler => request =>
        request.endpoint.includes("/workspaces/requests/") ? undefined : fixture?.(request),
    });
  });
  await page.goto("/assistant/workspace-requests/" + id);
  const approve = page.getByRole("button", { name: "Approve", exact: true });
  await expect(approve).toBeDisabled();
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await approve.evaluate(button => button.click());
  expect(state.writes).toEqual([]);
  state.error = 412;
  state.request.digest = "new";
  Object.assign(state.request.requests[0]!, { agent_name: "writer", agent_id: "b" });
  await approve.click();
  await expect(page.getByRole("heading", { name: "writer · Design" })).toBeVisible();
  await expect(approve).toBeDisabled();
  expect(state.writes).toHaveLength(1);
  state.error = 0;
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  await approve.press("Space");
  await expect.poll(() => state.writes[1]).toMatchObject({ body: { decision: "approve", digest: "new" } });
  expect(state.closes).toBe(0);
});

test("a mixed refusal shows the saved restriction and the rejected widening", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { status: "failed", reason_code: "registration_refused", digest: undefined, requests: [{
    ...specialistRequest("shareSpecialist"), current: { access: "owner", tools: "read" },
    body: { access: "workspace", tools: "off" }, retained: { access: "owner", tools: "off" },
  }] });
  await page.goto(path("requests") + "?popup=1");
  const article = page.getByRole("article");
  await expect(article).toContainText("Saved in NyxID");
  await expect(article).toContainText("Workspace tools · Receive work only");
  await expect(article).toContainText("Who can assign work · Only me");
  await expect(article).toContainText("Not applied · Everyone in this workspace");
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
});

test("a refused first share leaves the specialist unshared", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { status: "failed", reason_code: "registration_refused", digest: undefined,
    requests: [specialistRequest("shareSpecialist")] });
  await page.goto(path("requests"));
  const article = page.getByRole("article");
  await expect(article).toContainText("Not shared with this workspace");
  await expect(article).toContainText("Not applied");
  await expect(article).not.toContainText("Saved in NyxID");
});

test("a paused specialist remains visible but cannot be picked among many choices", async ({ page }) => {
  const state = await setup(page);
  const share = specialistRequest("shareSpecialist");
  const choices = Array.from({ length: 80 }, (_, i) => ({ id: String(i), name: "Editor " + i }));
  Object.assign(choices[0]!, { unavailable: true });
  Object.assign(choices[1]!, { unavailable: true, reason_code: "model_unavailable" });
  Object.assign(state.request, { digest: undefined, requests: [{
    operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
    body: share.body, choices,
  }] });
  await page.setViewportSize({ width: 360, height: 640 });
  await page.goto(path("requests"));
  await expect(page.getByRole("option", { name: "Editor 0 (not available now)" })).toBeDisabled();
  await expect(page.getByRole("option", { name: "Editor 1 (model unavailable)" })).toBeDisabled();
  await expect(page.getByRole("option", { name: "Editor 79" })).toBeEnabled();
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
  expect(state.writes).toEqual([]);
});

test("a paused named specialist explains why the review must wait", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { digest: undefined, requests: [{
    ...specialistRequest("changeSpecialistTools"), unavailable: true,
  }] });
  await page.goto(path("requests"));
  await expect(page.getByText(/This specialist is switched off/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Reload" })).toBeVisible();
});

test("a waiting review asks once at its deadline and again on focus", async ({ page }) => {
  const state = await setup(page);
  const share = specialistRequest("shareSpecialist");
  Object.assign(state.request, { expires_at: new Date(Date.now() - 1).toISOString(), requests: [share] });
  await page.goto(path("requests") + "?popup=1");
  await expect.poll(() => state.reads.length).toBe(2);
  await expect(page.getByText("Waiting for your decision")).toBeVisible();
  await expect(page.getByText("Expired", { exact: true })).toHaveCount(0);
  Object.assign(state.request, { status: "active", digest: undefined });
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText("Active", { exact: true })).toBeVisible();
  expect(state.reads).toHaveLength(3);
  expect(state.closes).toBe(0);
});

test("a fast clock keeps checking every 30 seconds until the server expires the review", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { expires_at: new Date(Date.now() - 60_000).toISOString(),
    requests: [specialistRequest("shareSpecialist")] });
  await page.clock.install();
  await page.goto(path("requests") + "?popup=1");
  await expect.poll(() => state.reads.length).toBe(2);
  await expect(page.getByText("Waiting for your decision")).toBeVisible();
  await page.clock.fastForward(30_000);
  await expect.poll(() => state.reads.length).toBe(3);
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(page.getByRole("button", { name: "Approve" })).toBeEnabled();
  Object.assign(state.request, { status: "expired", digest: undefined });
  await page.clock.fastForward(30_000);
  await expect(page.getByText("Expired", { exact: true })).toBeVisible();
  await page.clock.fastForward(60_000);
  expect(state.reads).toHaveLength(4);
  expect(state.writes).toEqual([]);
});

for (const status of [404, 503]) {
  test(`a failed deadline check (${status}) stops polling and focus checks until reload`, async ({ page }) => {
    const state = await setup(page);
    state.request.expires_at = new Date(Date.now() - 60_000).toISOString();
    await page.clock.install();
    await page.goto(path("requests"));
    await expect.poll(() => state.reads.length).toBe(2);
    await expect(page.getByRole("button", { name: "Approve" })).toBeEnabled();
    state.readError = status;
    await page.clock.fastForward(30_000);
    const reload = page.getByRole("button", { name: "Reload" });
    await expect(status === 404 ? page.getByRole("heading", { name: "Page not found" }) : reload).toBeVisible();
    await page.clock.fastForward(30_000);
    await page.evaluate(() => {
      window.dispatchEvent(new Event("focus"));
      document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
    });
    await page.clock.fastForward(30_000);
    expect(state.reads).toHaveLength(3);
    state.readError = 0;
    state.request.status = "expired";
    if (status === 404) await page.reload();
    else await reload.click();
    await expect(page.getByText("Expired", { exact: true })).toBeVisible();
    expect(state.reads).toHaveLength(4);
  });
}

test("a fast clock still allows one approval after the server confirms waiting", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { expires_at: new Date(Date.now() - 60_000).toISOString(),
    requests: [specialistRequest("shareSpecialist")] });
  await page.goto(path("requests") + "?popup=1");
  await expect.poll(() => state.reads.length).toBe(2);
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await page.getByRole("button", { name: "Approve" }).click();
  await expect.poll(() => state.closes).toBe(1);
  expect(state.writes).toEqual([{ path: base + "requests/" + id + "/decide", body: { decision: "approve", digest: "first" } }]);
});

test("a focus check keeps the preview visible and replaces an unavailable pick", async ({ page }) => {
  const state = await setup(page);
  const share = specialistRequest("shareSpecialist");
  const writer = { id: "b", name: "writer" };
  const editor = { id: share.agent_id, name: share.agent_name };
  Object.assign(state.request, { requests: [{ ...share, choices: [editor, writer] }] });
  await page.setViewportSize({ width: 360, height: 640 });
  await page.goto(path("requests"));
  const approve = page.getByRole("button", { name: "Approve" });
  await page.locator("[data-review-actions]").scrollIntoViewIfNeeded();
  await expect(approve).toBeEnabled();
  const scroll = await page.evaluate(() => window.scrollY);
  let resume!: () => void;
  const pending = new Promise<void>(resolve => { resume = resolve; });
  await page.route("**/requests/" + id, async route => {
    await pending;
    await route.fulfill({ json: { ...request(), digest: undefined, requests: [{
      operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
      body: share.body, choices: [{ ...editor, unavailable: true }, writer],
    }] } });
  });
  const check = page.waitForRequest("**/requests/" + id, { timeout: 5000 });
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await check;
  await expect(approve).toBeDisabled();
  await expect(page.getByRole("article")).toContainText("editor");
  expect(await page.evaluate(() => window.scrollY)).toBe(scroll);
  resume();
  await expect(approve).toHaveCount(0);
  await expect(page.getByRole("option", { name: /editor/ })).toBeDisabled();
  await expect(page.getByRole("option", { name: "writer" })).toBeEnabled();
  expect(state.writes).toEqual([]);
});

test("an ended session hides the specialist and decision controls", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { requests: [specialistRequest("shareSpecialist")] });
  await page.goto(path("requests") + "?popup=1");
  await expect(page.getByRole("article")).toContainText("editor");
  state.signedIn = false;
  await page.evaluate(() => window.dispatchEvent(new StorageEvent("storage", { key: "nyxid:assistant-account", newValue: "" })));
  await expect(page.getByRole("article")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
  expect(state.writes).toEqual([]);
});

test("an unknown specialist status offers no decision", async ({ page }) => {
  const state = await setup(page);
  Object.assign(state.request, { status: "unknown", requests: [specialistRequest("shareSpecialist")] });
  await page.goto(path("requests"));
  await expect(page.getByRole("alert")).toContainText("Could not load the workspace requests.");
  await expect(page.getByRole("button", { name: "Approve" })).toHaveCount(0);
  expect(state.writes).toEqual([]);
});

for (const [language, heading, picker, fallback, empty] of [
  ["zh-CN", "共享专家", "选择专家", "已连接的应用", "没有可共享的专家。"],
  ["zh-TW", "共用專家", "選擇專家", "已連線的應用程式", "沒有可共用的專家。"],
] as const) {
  test(language + " localizes the picker and connected app even when the list becomes empty", async ({ page }) => {
    const state = await setup(page);
    const share = specialistRequest("shareSpecialist");
    const choices = [{ id: "a", name: "editor" }];
    state.request.requester.name = "";
    Object.assign(state.request, { digest: undefined, requests: [{
      operation: share.operation, workspace_id: share.workspace_id, workspace_name: share.workspace_name,
      body: share.body, choices,
    }] });
    await page.addInitScript(value => localStorage.setItem("nyxid.language", value), language);
    await page.goto(path("requests"));
    await expect(page.getByRole("heading", { name: heading })).toBeVisible();
    await expect(page.getByRole("combobox")).toContainText(picker);
    await expect(page.getByText(fallback, { exact: false })).toBeVisible();
    choices.length = 0;
    await page.reload();
    await expect(page.getByText(empty)).toBeVisible();
    await expect(page.getByRole("combobox")).toHaveCount(0);
    expect(state.writes).toEqual([]);
  });
}
