import { expect, test, type Page } from "@playwright/test";
import { join } from "node:path";
import { composerInput, sendMessage, stopButton } from "./helpers";

const workspace = "wsp_00000000000000000000000000";
const map = `/assistant/workspaces?mock=1&workspace=${workspace}&map=team`;

declare global {
  interface Window {
    __nyxApp?: { authStore: typeof import("../src/stores/auth-store").useAuthStore };
    __nyxQueryClient: import("@tanstack/react-query").QueryClient;
    workspaceChatTest: {
      streams: number; live: number; reads: number; turns: number;
      update: () => void;
    };
  }
}

async function enableWorkspace(page: Page, { approval = false, setup = false } = {}) {
  await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
  await page.evaluate(({ workspace, approval, setup }) => {
    const { authStore } = window.__nyxApp!;
    const user = authStore.getState().user!;
    const original = globalThis.__nyxidAssistantHttpMock!;
    const place = { id: workspace, name: "Release room", state: "active", role: "owner", entered: true,
      revision: 1, owner: { type: "person", id: user.id } };
    const member = "mem_00000000000000000000000000";
    const department = "dep_00000000000000000000000000";
    const as_of = "0000000000000000001";
    const agents = ["NyxBot", "Research"].map((name, index) => ({
      id: "agt_0000000000000000000000000" + index, name, enabled: true, connected: true, state: "active",
      runtime_id: "rtm_00000000000000000000000000", owner: { type: "member", id: member },
      department_ids: index ? [department] : [], department_count: index, capabilities: [], description: index ? "Release checks" : "",
      active_runs: 0, chat: { agent: "00000000-0000-4000-8000-00000000000" + (index + 1), kind: index ? "specialist" : "nyxbot" },
    }));
    let stream: ReadableStreamDefaultController<Uint8Array>;
    const encode = (event: string) => new TextEncoder().encode(`event: ${event}\ndata: none\n\n`);
    const stats = window.workspaceChatTest = {
      streams: 0, live: 0, reads: 0, turns: 0,
      update() {
        agents[1]!.description = "Review ready";
        stream.enqueue(encode("capacity"));
      },
    };
    globalThis.__nyxidAssistantHttpMock = async request => {
      const url = new URL(request.endpoint, location.origin);
      if (url.pathname.endsWith("/workspaces/events")) {
        stats.streams++;
        return new Response(new ReadableStream({ start(controller) {
          stream = controller;
          stream.enqueue(encode("live"));
        } }), { headers: { "content-type": "text/event-stream" } });
      }
      if (url.pathname.endsWith("/workspaces/proposals/pending")) return Response.json({ proposals: [] });
      if (url.pathname.endsWith("/workspaces")) {
        switch (url.searchParams.get("view")) {
          case "mine": return Response.json({ workspaces: setup ? [] : [place], organizations: {}, can_create_for: [] });
          case "workspace": return Response.json(place);
          case "identity": return Response.json(member);
          case "team": return Response.json({
            agents, as_of, coordinator: agents[0]!.id, partial: false,
            departments: [{ id: department, name: "Engineering", person: false, leader: agents[1]!.id }],
          });
          case "agents": return Response.json({ items: [
            ...Array.from({ length: 15 }, (_, i) => ({
              ...agents[0], id: "agt_000000000000000000000000" + (10 + i), name: "Worker " + (i + 1),
            })), ...agents,
          ] });
          default: return Response.json({ items: [], as_of });
        }
      }
      if (url.pathname.endsWith("/live")) stats.live++;
      if (url.pathname.endsWith("/turns")) stats.turns++;
      const response = await original(request);
      if (request.init.method === "GET" && /\/conversations\/nyxa-[a-f0-9]+$/.test(url.pathname)) {
        stats.reads++;
        if (approval && response?.ok) {
          const body = await response.json();
          const review = {
            id: "review", status: "pending", service_slug: "google-sheets", service_name: "Google Sheets",
            summary: "Update the release checklist", approval_mode: "per_request", agent_key_prefix: "nyxid_ag_test",
            created_at: new Date().toISOString(), expires_at: new Date(Date.now() + 600000).toISOString(),
          };
          return Response.json({ ...body, approvals: [review], approval_history: [review] });
        }
      }
      return response;
    };
    authStore.setState({ user: { ...user, display_name: "Demo", email: "", capabilities: {
      ...user.capabilities, enabled_features: [...(user.capabilities?.enabled_features ?? []), "assistant:workspaces", ...(setup ? ["assistant:workspace-setup"] : [])],
    } } });
  }, { workspace, approval, setup });
  await expect(page.getByRole("heading", { name: setup ? "No workspaces yet" : "Release room", includeHidden: true })).toBeAttached();
}

test.beforeEach(async ({ page }) => {
  await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
  await page.route("**/api/v1/assistant/nyxagent/action-cards?**", route => route.fulfill({ json: { cards: [], next_cursor: null } }));
  await page.route("**/api/v1/assistant/nyxagent/machines?**", route => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/credit-notice?**", route => route.fulfill({ body: "null", contentType: "application/json" }));
  await page.addInitScript(() => {
    globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true, partialText: "Checking the list" };
  });
});

const research = (page: Page) => page.getByRole("button", { name: "Chat with Research" });
const panel = (page: Page) => page.getByRole("dialog", { name: "Workspace chat" });
const target = (page: Page) => new URL(page.url()).searchParams.get("chat");

test("the map stays live while the shared thread streams, then Escape and Back return to the last opener", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 950 });
  await page.goto(map, { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  await page.getByRole("button", { name: "Zoom in" }).click();
  const zoom = await page.locator("output").textContent();
  await expect(research(page)).toBeVisible();
  expect(await page.evaluate(() => window.workspaceChatTest.reads)).toBe(0);
  expect(await page.evaluate(() => performance.getEntriesByType("resource").some(entry => entry.name.includes("workspace-chat-panel")))).toBe(false);
  const starts = await page.evaluate(() => {
    const { streams, live } = window.workspaceChatTest;
    return { streams, live };
  });
  expect(starts.streams).toBeGreaterThan(0);
  await research(page).press("Enter");
  await expect(panel(page).getByText(/Found 3 urgent issues/)).toBeVisible();
  const id = target(page)!;
  expect(id).toMatch(/^nyxa-/);
  await sendMessage(page, "Check the list");
  await expect(stopButton(page)).toBeVisible();
  await expect(panel(page).getByText("Checking the list")).toBeVisible();
  await page.evaluate(() => window.workspaceChatTest.update());
  await expect(page.getByText("Review ready")).toBeVisible();
  await expect(panel(page).getByText("Working on it: Check the list")).toBeVisible();
  await composerInput(page).fill("Keep these notes");
  await page.keyboard.press("Escape");
  await expect(panel(page)).toHaveCount(0);
  await expect(research(page)).toBeFocused();
  expect(target(page)).toBeNull();
  expect(await page.locator("output").textContent()).toBe(zoom);
  await research(page).click();
  await expect(composerInput(page)).toHaveText("Keep these notes");
  const bot = page.getByRole("button", { name: "Chat with NyxBot" });
  await bot.click({ timeout: 4000 });
  await expect(panel(page).getByText("What is on my calendar today?")).toBeVisible();
  await expect(composerInput(page)).toHaveText("");
  await composerInput(page).fill("Only for the coordinator");
  await research(page).click();
  await expect(composerInput(page)).toHaveText("Keep these notes");
  expect(target(page)).toBe(id);
  await page.goBack();
  await expect(panel(page)).toHaveCount(0);
  await expect(research(page)).toBeFocused();
  expect(target(page)).toBeNull();
  expect(await page.evaluate(() => {
    const { streams, live, turns } = window.workspaceChatTest;
    return { streams, live, turns };
  })).toEqual({ ...starts, turns: 1 });
  const newReads = await page.evaluate(async () => {
    const client = window.__nyxQueryClient;
    const { reads } = window.workspaceChatTest;
    await client.invalidateQueries({ queryKey: ["assistant", "nyxagent", window.__nyxApp!.authStore.getState().user!.id, "history"] });
    return window.workspaceChatTest.reads - reads;
  });
  expect(newReads).toBe(0);
  await bot.click({ timeout: 4000 });
  await expect(composerInput(page)).toHaveText("Only for the coordinator");
  await composerInput(page).fill("Continue on the full page");
  const fullId = target(page);
  await panel(page).getByRole("link", { name: "Open in full page" }).click();
  await expect(panel(page)).toHaveCount(0);
  await expect(composerInput(page)).toHaveText("Continue on the full page");
  expect(new URL(page.url()).searchParams.get("c")).toBe(fullId);
});

for (const width of [1440, 390]) test.describe(`${width}px`, () => {
  test.use({ isMobile: width === 390, hasTouch: width === 390, viewport: { width, height: width === 390 ? 844 : 950 } });
  for (const theme of ["light", "dark"]) test(`approval, reload, close and shared link in ${theme}`, async ({ page }) => {
    await page.addInitScript(mode => {
      localStorage.setItem("nyxid.theme", JSON.stringify({ state: { mode, motion: "reduce" }, version: 2 }));
    }, theme);
    await page.goto(map, { waitUntil: "domcontentloaded" });
    await enableWorkspace(page, { approval: true });
    await research(page).click();
    const chat = panel(page);
    await expect(chat.getByText("Update the release checklist").first()).toBeVisible();
    await expect(chat.getByRole("button", { name: "Approve", exact: true })).toBeEnabled();
    await expect(composerInput(page)).toBeInViewport();
    if (width === 390) expect((await chat.boundingBox())!.height).toBe(844);
    if (process.env.NYX_REVIEW_SHOTS) {
      await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, `${theme}-${width}.png`), animations: "disabled" });
    }
    const url = page.url();
    await chat.getByRole("button", { name: "Close chat" }).click();
    await expect(research(page)).toBeFocused();
    await research(page).click();
    await expect(page).toHaveURL(url);
    await page.reload({ waitUntil: "domcontentloaded" });
    await enableWorkspace(page, { approval: true });
    await expect(chat.getByText("Update the release checklist").first()).toBeVisible();
    expect(page.url()).toBe(url);
    await page.goBack();
    await expect(chat).toHaveCount(0);
    await expect(research(page)).toBeFocused();
    expect(target(page)).toBeNull();
    // Arrive from a different location so a missing workspace history entry
    // cannot be masked by the preceding visit.
    await page.goto(map + "&tree=true", { waitUntil: "domcontentloaded" });
    await page.goto(url, { waitUntil: "domcontentloaded" });
    await enableWorkspace(page);
    await expect(chat.getByText(/Found 3 urgent issues/)).toBeVisible();
    await page.goBack();
    await expect(chat).toHaveCount(0);
    await expect(research(page)).toBeFocused();
    expect(target(page)).toBeNull();
    expect(new URL(page.url()).searchParams.has("tree")).toBe(false);
  });
});

test("a first message adopts a durable specialist thread without adding a Back step", async ({ page }) => {
  await page.goto(map, { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  await page.evaluate(() => {
    const original = globalThis.__nyxidAssistantHttpMock!;
    globalThis.__nyxidAssistantHttpMock = async request => {
      const url = new URL(request.endpoint, location.origin);
      if (url.pathname.endsWith("/conversations") && url.searchParams.get("agent_id")?.endsWith("2") &&
          !window.workspaceChatTest.turns) return Response.json({ conversations: [], next_cursor: null });
      return original(request);
    };
  });
  await research(page).click();
  await expect(composerInput(page)).toBeVisible();
  expect(target(page)).toBe("agent:00000000-0000-4000-8000-000000000002");
  await composerInput(page).fill("A new draft");
  await page.keyboard.press("Escape");
  await expect(research(page)).toBeFocused();
  await research(page).click();
  await expect(composerInput(page)).toHaveText("A new draft");
  await composerInput(page).press("Enter");
  await expect(panel(page).getByText("Working on it: A new draft")).toBeVisible();
  expect(target(page)).toMatch(/^nyxa-/);
  await page.goBack();
  await expect(research(page)).toBeFocused();
  expect(target(page)).toBeNull();
});

test("phone chat offers connections, sends an attachment and stops a running reply", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(map, { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  await page.evaluate(() => {
    globalThis.__nyxidAssistantHttpFaults = { ...globalThis.__nyxidAssistantHttpFaults, progressStallMs: 8000 };
  });
  await research(page).click();
  const chat = panel(page);
  await expect(chat.getByText(/Found 3 urgent issues/)).toBeVisible();
  await chat.getByRole("button", { name: "Add context" }).click();
  const menu = page.getByRole("menu", { name: "Add context" });
  await expect(menu.getByRole("menuitem", { name: "Use a connection" })).toBeVisible();
  const chooser = page.waitForEvent("filechooser");
  await menu.getByRole("menuitem", { name: "Attach files" }).click();
  await (await chooser).setFiles({ name: "checks.md", mimeType: "text/markdown", buffer: Buffer.from("# Checks") });
  await expect(chat.getByRole("list", { name: "Attachments", exact: true }).getByRole("status")).toHaveText("Ready");
  await sendMessage(page, "Check these notes");
  await expect(chat.getByText("Checking the list")).toBeVisible();
  await stopButton(page).click();
  await expect(stopButton(page)).toHaveCount(0);
  await expect(chat.getByText("checks.md").first()).toBeVisible();
  await expect(composerInput(page)).toBeEnabled();
  await composerInput(page).fill("Continue here");
  await page.setViewportSize({ width: 844, height: 390 });
  await expect(chat).toHaveCSS("height", "366px");
  await expect(composerInput(page)).toBeInViewport();
  await expect(composerInput(page)).toHaveText("Continue here");
  await page.keyboard.press("Escape");
  await expect(research(page)).toBeFocused();
});

test("a stale agent link never falls back to a different chat", async ({ page }) => {
  await page.goto(map + "&chat=agent:withdrawn", { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  await expect(panel(page).getByText("Chat access is restricted.")).toBeVisible();
  await expect(composerInput(page)).toHaveCount(0);
  expect(await page.evaluate(() => window.workspaceChatTest.reads)).toBe(0);
  await page.goBack();
  await expect(research(page)).toBeVisible();
  expect(target(page)).toBeNull();
});

for (const width of [390, 1440]) test(`an agent list keeps its search and scroll position at ${width}px`, async ({ page }) => {
  await page.setViewportSize({ width, height: 844 });
  await page.goto(map.replace("&map=team", ""), { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  const search = page.getByRole("searchbox", { name: "Search by title or key" });
  await search.fill("Release");
  await search.press("Enter");
  await expect(page.getByText("No matching work items.")).toBeVisible();
  await research(page).scrollIntoViewIfNeeded();
  const position = () => page.locator(".shell-page-content").evaluate(el => el.scrollTop);
  const y = await position();
  expect(y).toBeGreaterThan(0);
  await research(page).click();
  await expect(panel(page).getByText(/Found 3 urgent issues/)).toBeVisible();
  if (width === 1440 && process.env.NYX_REVIEW_SHOTS) {
    await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, "list-1440.png"), animations: "disabled" });
  }
  await page.goBack();
  await expect(research(page)).toBeFocused();
  await expect(search).toHaveValue("Release");
  expect(await position()).toBe(y);
});

test("the setup draft stays private and editable through close and full page", async ({ page }) => {
  await page.goto("/assistant/workspaces?mock=1", { waitUntil: "domcontentloaded" });
  await enableWorkspace(page, { setup: true });
  const start = page.getByRole("button", { name: "Set up with NyxBot" });
  await start.click();
  await expect(composerInput(page)).toContainText("Help me set up a workspace");
  expect(target(page)).toBe("setup");
  await composerInput(page).fill("A private plan");
  await page.keyboard.press("Escape");
  await expect(start).toBeFocused();
  await start.click();
  await expect(composerInput(page)).toHaveText("A private plan");
  await panel(page).getByRole("link", { name: "Open in full page" }).click();
  await expect(panel(page)).toHaveCount(0);
  await expect(composerInput(page)).toHaveText("A private plan");
  expect(new URL(page.url()).searchParams.get("from")).toBe("workspaces");
  expect(await page.evaluate(() => window.workspaceChatTest.turns)).toBe(0);
});

test("revoked use hides a cached transcript and keeps the restriction and details in the panel", async ({ page }) => {
  await page.goto(map, { waitUntil: "domcontentloaded" });
  await enableWorkspace(page);
  await research(page).click();
  const reply = panel(page).getByText(/Found 3 urgent issues/);
  await expect(reply).toBeVisible();
  await page.evaluate(async () => {
    const original = globalThis.__nyxidAssistantHttpMock!;
    globalThis.__nyxidAssistantHttpMock = async request => {
      const response = await original(request);
      if (!request.endpoint.includes("/agents?") || !response?.ok) return response;
      const body = await response.json();
      for (const agent of body.agents) if (agent.kind === "specialist") agent.can_use = false;
      return Response.json(body);
    };
    const client = window.__nyxQueryClient;
    await client.invalidateQueries({ queryKey: ["assistant", "nyxagent", window.__nyxApp!.authStore.getState().user!.id, "agents"] });
  });
  await expect(panel(page).getByText("Chat access is restricted.")).toBeVisible();
  await expect(panel(page).getByRole("button", { name: "Agent details" })).toBeVisible();
  await expect(reply).toHaveCount(0);
  await expect(composerInput(page)).toHaveCount(0);
  await page.goBack();
  await expect(research(page)).toBeFocused();
});
