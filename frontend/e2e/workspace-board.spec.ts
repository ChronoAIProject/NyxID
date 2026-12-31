import { expect, test, type Page } from "@playwright/test";

const workspace = "wsp_00000000000000000000000000";
const id = (kind: string, n: number) => kind + "_" + String(n).padStart(26, "0");
const room = "Release studio · Veröffentlichungsvorbereitungen · 产品研发与质量保障";
const agent = "Veröffentlichungsqualitätsverantwortliche für die Betriebssicherheit";
const chinese = "核对夜间发布前最后一次完整的支付及退款流程，特别注意跨时区的订单";
const german = "Datenschutzfolgenabschätzungsdokumentation für die Produktveröffentlichung in allen Niederlassungen";
type Scenario = "owner" | "viewer" | "stopped" | "visitor" | "refused" | "moving" | "outage" | "next" | "many" | "lost";

declare global {
  interface Window {
    boardProbe: { calls: string[]; change: () => void; recover: () => void };
  }
}

async function open(page: Page, scenario: Scenario = "owner", language = "en") {
  await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
  await page.route("**/api/v1/assistant/nyxagent/**", route => route.fulfill({ json: null }));
  await page.addInitScript(lang => {
    localStorage.setItem("nyxid.language", lang);
    globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true };
  }, language);
  await page.goto("/assistant/workspaces?mock=1&board=1&workspace=" + workspace, { waitUntil: "domcontentloaded" });
  await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
  await page.evaluate(({ workspace, scenario, room, agent, german, chinese }) => {
    const { authStore } = window.__nyxApp!;
    const user = authStore.getState().user!;
    const original = globalThis.__nyxidAssistantHttpMock!;
    const id = (kind: string, n: number) => kind + "_" + String(n).padStart(26, "0");
    const now = Date.now();
    const member = id("mem", 1);
    const other = id("mem", 2);
    const runtime = id("rtm", 1);
    const visitor = scenario === "visitor" || scenario === "refused";
    const place = { id: workspace, name: room, state: "active", role: scenario === "viewer" ? "viewer" : "owner",
      entered: true, revision: 1, owner: { type: "person", id: user.id }, nyxid_runtime: runtime,
      stopped: scenario === "stopped" ? { at: new Date(now).toISOString(), reason: "Maintenance" } : undefined };
    const departments = ["Qualitätssicherungsabteilung und Betriebsüberwachung", "研发与技术支持部门", "Design", "Sales"]
      .map((name, i) => ({ name, id: id("dep", i), state: "active", revision: 1, members: [], description: "", routing: "open" }));
    const agents = Array.from({ length: 28 }, (_, i) => ({
      id: id("agt", i), name: i === 0 ? agent : i === 1 ? "数字化体验设计与发布质量保障专员" : "Agent " + i,
      department_ids: [id("dep", Math.floor(i / 7))], department_count: 1, active_runs: 0,
      enabled: true, connected: true, state: "active", capabilities: [], runtime_id: runtime,
      owner: { type: "member", id: i % 2 ? other : member },
    }));
    const states = ["backlog", "queued", "working", "waiting", "in_review", "completed", "failed"];
    const items = Array.from({ length: 60 }, (_, i) => {
      const n = i + 1;
      const status = n === 17 && scenario === "owner" ? "waiting" : n === 6 ? "canceled" : n === 7 ? "rejected" : n === 60 ? "unknown" : states[i % 7]!;
      const parent = n === 3 ? 1 : n === 10 ? 999 : n % 6 === 0 ? n - 1 : undefined;
      const dep = id("dep", Math.floor(i % 28 / 7));
      const time = new Date(now - n * 60000).toISOString();
      return {
        id: id("wrk", n), key: "PRE-" + n, title: "Task " + n + " · " + (i % 2 ? chinese : german),
        goal: "Check the release", status, revision: 1, updated_at: time, department_id: dep,
        parent_id: parent && id("wrk", parent), root_id: id("wrk", parent ?? n),
        assignee: n === 3 || n === 17 ? { type: "department", id: dep } : { type: "agent", id: id("agt", i % 28) },
        closed_at: ["failed", "rejected", "canceled", "completed"].includes(status) ? time : undefined,
        holds: n === 2 ? ["limit"] : [], blocked_by: [], acceptance_criteria: [],
        waiting_for: n === 4 || n === 11 ? { type: "asks" } : undefined,
        local_working: n === 17 && scenario !== "stopped" || undefined, service_wait: n === 17 && !visitor && scenario === "owner" ? { item: id("wrk", n), agent: id("agt", 15), service: "Build service", since: time } : undefined,
      };
    });
    if (scenario === "many" || scenario === "next") {
      for (let n = 61; n <= 185; n++) items.push({ ...items[2]!, id: id("wrk", n), key: "PRE-" + n, title: "Task " + n });
    }
    let broken = true;
    let sequence = 1;
    let send: (event: string) => void = () => {};
    const calls: string[] = [];
    window.boardProbe = { calls, change: () => send("changed"), recover: () => { broken = false; } };
    globalThis.__nyxidAssistantHttpMock = request => {
      const url = new URL(request.endpoint, location.origin);
      const pos = () => String(sequence).padStart(19, "0");
      if (url.pathname.endsWith("/workspaces/events")) {
        calls.push("stream");
        return new Response(new ReadableStream({ start(controller) {
          send = event => {
            sequence++;
            controller.enqueue(new TextEncoder().encode("event: " + event + "\ndata: " + pos() + "\n\n"));
          };
          send("live");
        } }), { headers: { "content-type": "text/event-stream" } });
      }
      if (!url.pathname.endsWith("/workspaces")) return original(request);
      const params = url.searchParams;
      const view = params.get("view")!;
      const start = Number(params.get("cursor"));
      const status = params.get("status");
      calls.push(request.init.method === "POST" ? "write" : status ?? view);
      const as_of = pos();
      if (view === "mine") return Response.json({ workspaces: visitor ? [] : [place], organizations: {}, can_create_for: [] });
      if (scenario === "refused" || (scenario === "lost" && !broken && status === "working")) return Response.json({ error: "refused" }, { status: 403 });
      switch (view) {
        case "workspace": return Response.json(place);
        case "identity": return Response.json(visitor ? null : member);
        case "agents": return Response.json({ items: agents });
        case "members": return Response.json({ items: [{ id: member, display_name: "Sam" }, { id: other, display_name: "Rosa" }] });
        case "departments": return Response.json({ items: departments });
        case "team": return Response.json({
          as_of, partial: false, departments: start ? [] : departments.map(d => ({ ...d, person: false })),
          agents: agents.slice(start, start ? 28 : 26).map((a, i) => i || start ? a : { ...a, active_runs: 1, work: [items[2]] }),
          next_cursor: start ? null : "26",
        });
        case "waits": return Response.json({ as_of, items: [4, 11].map(n => ({
          item: id("wrk", n), kind: "question", to: { type: "member", id: n === 4 ? member : other },
        })) });
        case "item": return Response.json(items.find(i => i.id === params.get("item")));
        case "work": {
          if (broken && status === "working" && (scenario === "outage" || (scenario === "next" && start))) {
            return Response.json({ error: "unavailable" }, { status: 503 });
          }
          const rows = items.filter(i => !status || status === i.status).reverse();
          if (scenario === "moving" && status === "completed") rows.unshift({ ...items[2]!, status, revision: 2 });
          return Response.json({ items: rows.slice(start, start + 30), as_of,
            next_cursor: start + 30 < rows.length ? String(start + 30) : null });
        }
        default: return Response.json({ items: [], as_of });
      }
    };
    authStore.setState({ user: { ...user, capabilities: {
      ...user.capabilities, enabled_features: [...(user.capabilities?.enabled_features ?? []), "assistant:workspaces"],
    } } });
  }, { workspace, scenario, room, agent, german, chinese });
}

const task = (page: Page, n: number) => page.locator('section li a[href*="' + id("wrk", n) + '"]');
const lanes = (page: Page) => page.locator("section[aria-labelledby]").filter({ has: page.locator("h2") });

for (const language of ["en", "zh-CN"]) {
  for (const [width, height] of [[1440, 900], [1024, 768], [390, 844]] as const) {
    test("layout " + width + " " + language, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await open(page, "owner", language);
      await expect(task(page, 3)).toBeVisible();
      await expect(lanes(page)).toHaveCount(width < 768 ? 1 : 6);
      const phone = width < 768;
      const zh = language === "zh-CN";
      const screenshot = (suffix = "") => page.screenshot({ path: "/tmp/board-" + width + "-" + language + suffix + ".png" });
      const checkFit = async () => {
        expect(await page.evaluate(() => Math.max(document.body.scrollWidth, document.documentElement.scrollWidth))).toBe(width);
        const boxes = await lanes(page).evaluateAll(elements => elements.map(el => {
          const rect = el.getBoundingClientRect();
          const cards = [...el.querySelectorAll("li")];
          const clipped = [...el.querySelectorAll("bdi, p, time, li, h2")].some(n => n.scrollWidth > n.clientWidth + 1);
          const overlap = cards.some((c, i) => i && c.getBoundingClientRect().top < cards[i-1]!.getBoundingClientRect().bottom);
          return { left: rect.left, right: rect.right, clipped, overlap };
        }));
        for (const [i, box] of boxes.entries()) {
          expect(box.clipped || box.overlap).toBe(false);
          if (i) expect(box.left).toBeGreaterThan(boxes[i-1]!.right);
          if (phone) expect(box.right).toBeLessThanOrEqual(width);
        }
      };
      const filters = page.locator("select[data-slot=native-select]");
      // Three filters for the whole board, then "Goals only", then the time the Done column covers.
      const names = zh ? ["部门", "智能体", "目标", "完成时间"] : ["Department", "Agent", "Goal", "Finished in"];
      await expect(filters).toHaveCount(names.length);
      for (const [n, name] of names.entries()) await expect(filters.nth(n)).toHaveAccessibleName(name);
      await expect(filters.nth(1).locator("option")).toHaveCount(29);
      const columns = page.getByRole("navigation", { name: zh ? "列" : "Columns", exact: true });
      const board = page.getByRole("group", { name: zh ? "看板" : "Board", exact: true });
      await page.evaluate(() => document.fonts.ready);
      await checkFit();
      await screenshot();
      const goals = page.getByRole("button", { name: zh ? "仅目标" : "Goals only" });
      await filters.nth(3).focus();
      await page.keyboard.press("Shift+Tab");
      await expect(goals).toBeFocused();
      for (const n of [2, 1, 0]) {
        await page.keyboard.press("Shift+Tab");
        await expect(filters.nth(n)).toBeFocused();
        await expect(filters.nth(n)).toHaveCSS("outline-style", "solid");
        await expect(filters.nth(n)).toHaveCSS("outline-width", "2px");
      }
      if (phone) {
        const buttons = columns.getByRole("button");
        await expect(buttons).toHaveCount(6);
        await expect(buttons.nth(1)).toHaveAttribute("aria-pressed", "true");
        for (const n of [0, 2, 3, 4, 5]) {
          await buttons.nth(n).click();
          await expect(buttons.nth(n)).toHaveAttribute("aria-pressed", "true");
          await checkFit();
        }
        expect(await columns.evaluate(el => el.scrollLeft)).toBeGreaterThan(0);
      } else {
        await board.hover({ position: { x: 100, y: 30 } });
        await page.mouse.wheel(1800, 0);
        await expect.poll(() => board.evaluate(el => el.scrollLeft + el.clientWidth >= el.scrollWidth - 1)).toBe(true);
      }
      await expect(task(page, 6)).toBeInViewport();
      await screenshot("-end");
      if (phone) await columns.getByRole("button").nth(1).click();
      else await board.evaluate(el => { el.scrollLeft = 0; });

      await filters.nth(0).selectOption(id("dep", 0));
      await expect(task(page, 10)).toHaveCount(0);
      await filters.nth(1).selectOption(id("agt", 0));
      await filters.nth(2).selectOption(id("wrk", 1));
      await expect(task(page, 3)).toBeVisible();
      await expect(lanes(page).getByRole("link")).toHaveCount(phone ? 1 : 2);
      await goals.click();
      await expect(task(page, 3)).toHaveCount(0);
      const clear = page.getByRole("button", { name: zh ? "清除筛选器" : "Clear filters" });
      await clear.click();
      await filters.nth(2).selectOption(id("wrk", 999));
      await expect(lanes(page).getByRole("link")).toHaveCount(1);
      await expect(task(page, 10)).toBeVisible();
      await clear.click();
      // Keyboard activation opens the full title, including text past line three.
      await task(page, 10).focus();
      await page.keyboard.press("Shift+Tab");
      await expect(task(page, 3)).toBeFocused();
      await expect(task(page, 3)).toHaveCSS("outline-width", "2px");
      await screenshot("-focus");
      await page.keyboard.press("Enter");
      await expect(page.getByRole("heading", { name: "Task 3 · " + german })).toBeVisible();
      await page.getByRole("link", { name: room, exact: true }).click();
      await expect(page).toHaveURL(/board=1/);
      await expect(task(page, 3)).toBeVisible();
      await expect(task(page, 10)).toBeVisible();
      await checkFit();
    });
  }
}

for (const changing of [false, true]) {
  test("30 seconds " + (changing ? "live" : "quiet"), async ({ page }) => {
    test.setTimeout(75000);
    await open(page);
    await expect(task(page, 3)).toBeVisible();
    const result = await page.evaluate(async changing => {
      const { calls, change } = window.boardProbe;
      const start = calls.length;
      for (let n = 0; n < 30; n++) {
        if (changing) change();
        await new Promise(resolve => setTimeout(resolve, 1000));
      }
      const delta = calls.slice(start);
      return { start, total: delta.length, counts: Object.fromEntries([...new Set(delta)].map(k => [k, delta.filter(v => v === k).length])) };
    }, changing);
    console.log(result);
    expect(result.total).toBeLessThanOrEqual(changing ? 230 : 0);
    if (changing) expect(result.counts.working).toBeGreaterThanOrEqual(9);
  });
}

const lane = (page: Page, name: string) => page.getByRole("region", { name: new RegExp("^" + name) });

test("all outcomes, outstanding questions, work for a department and an unloaded goal", async ({ page }) => {
  await open(page);
  await expect(task(page, 3)).toBeVisible();
  await expect(lane(page, "In progress")).toContainText(agent);
  await expect(lane(page, "In progress")).toContainText("Qualitätssicherungsabteilung");
  await expect(lane(page, "Needs you").getByRole("link", { name: /^Task 4 ·/ })).toBeVisible();
  await expect(lane(page, "Waiting")).toContainText("Rosa");
  await expect(lane(page, "To do")).toContainText("Limit reached");
  await expect(lane(page, "In progress")).toContainText("Build service");
  await expect(lane(page, "Done")).toContainText("Failed");
  await page.getByRole("group", { name: "Board" }).evaluate(el => { el.scrollLeft = el.scrollWidth; });
  await page.screenshot({ path: "/tmp/board-done.png" });
  await expect(lane(page, "Done")).toContainText("Canceled");
  await expect(lane(page, "Done")).toContainText("Rejected");
  await expect(task(page, 10).locator("..")).toContainText(/part/i);
  await expect(task(page, 17).locator("../..")).toContainText("Agent 15");
  await expect(task(page, 60).locator("../..")).toContainText("Unknown");
});

test("a refused status read hides cached cards", async ({ page }) => {
  await open(page, "lost");
  await expect(task(page, 3)).toBeVisible();
  await page.evaluate(() => { window.boardProbe.recover(); window.boardProbe.change(); });
  await expect(page.getByText(/don’t have access/)).toBeVisible();
  await expect(task(page, 3)).toHaveCount(0);
});

test("the latest revision wins when two lists contain the same work", async ({ page }) => {
  await open(page, "moving");
  await expect(lane(page, "Done")).toContainText("Task 3 ·");
  await expect(task(page, 3)).toHaveCount(1);
  await expect(lane(page, "In progress")).not.toContainText("Task 3 ·");
});

for (const scenario of ["outage", "next"] as const) {
  test("retries a failed list without losing other work: " + scenario, async ({ page }) => {
    await open(page, scenario);
    await expect(task(page, 4)).toBeVisible();
    const retry = page.getByRole("alert").getByRole("button", { name: "Retry" });
    await expect(retry).toBeVisible();
    await expect(lane(page, "In progress").getByRole("heading")).toContainText(scenario === "next" ? "30+" : "5+");
    await page.evaluate(() => window.boardProbe.recover());
    await retry.click();
    await expect(retry).toHaveCount(0);
    await expect(task(page, scenario === "next" ? 150 : 3)).toBeVisible();
  });
}

test("reads four pages then lets the person continue past 120", async ({ page }) => {
  await open(page, "many");
  const working = lane(page, "In progress");
  await expect(working.getByRole("heading")).toContainText("120+");
  expect(await page.evaluate(() => window.boardProbe.calls.filter(c => c === "working").length)).toBeLessThanOrEqual(5);
  await working.getByRole("button", { name: "Load more" }).click();
  await expect(working.getByRole("heading")).toContainText("134");
  await expect(working.getByRole("listitem")).toHaveCount(134);
});

for (const scenario of ["viewer", "visitor", "stopped", "refused"] as const) {
  test("read boundaries: " + scenario, async ({ page }) => {
    await open(page, scenario);
    if (scenario === "refused") {
      await expect(page.getByText(/don’t have access/).first()).toBeVisible();
      await expect(task(page, 3)).toHaveCount(0);
      expect(await page.evaluate(() => window.boardProbe.calls)).not.toContain("working");
      return;
    }
    await expect(task(page, 3)).toBeVisible();
    if (scenario === "stopped") await expect(page.getByText("Maintenance")).toBeVisible();
    else await expect(page.getByRole("button", { name: "Workspace settings" })).toHaveCount(0);
    if (scenario === "visitor") await expect(lane(page, "Needs you").getByRole("link")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Create work" })).toHaveCount(0);
    await task(page, 3).click();
    await expect(page.getByRole("heading", { name: /^Task 3/ })).toBeVisible();
    await expect(page.getByRole("button", { name: /Assign work|Start work|Cancel work|Post comment/ })).toHaveCount(0);
    expect(await page.evaluate(() => window.boardProbe.calls)).not.toContain("write");
  });
}
