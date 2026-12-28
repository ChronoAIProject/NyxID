import { expect, test } from "@playwright/test";

for (const nested of [false, true]) {
  test(`four products fit across the team map (${nested ? "28 agents with branches" : "27 direct agents"})`, async ({ page }) => {
    const workspace = "wsp_00000000000000000000000000";
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
    await page.route("**/api/v1/assistant/nyxagent/**", route => route.fulfill({ json: null }));
    await page.addInitScript(() => {
      globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true };
    });
    await page.goto(`/assistant/workspaces?mock=1&workspace=${workspace}&map=team`, { waitUntil: "domcontentloaded" });
    await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
    await page.evaluate(({ workspace, nested }) => {
      const { authStore } = window.__nyxApp!;
      const user = authStore.getState().user!;
      const original = globalThis.__nyxidAssistantHttpMock!;
      const place = { id: workspace, name: "Release room", state: "active", role: "owner", entered: true,
        revision: 1, owner: { type: "person", id: user.id } };
      const id = (kind: string, n: number) => kind + "_" + String(n).padStart(26, "0");
      const member = id("mem", 1);
      const as_of = "0000000000000000001";
      const products = ["North", "East", "South", "West"];
      const departments = products.flatMap((name, i) =>
        (nested ? ["", " Engineering", " Review", " Delivery"] : [""]).map((suffix, j) => ({
          name: name + suffix, id: id("dep", i * 4 + j), leader: id("agt", i * 7 + j * 2), person: false,
        })));
      const agents = Array.from({ length: nested ? 29 : 28 }, (_, i) => {
        const main = Math.floor(i / 7) * 4;
        const child = Math.floor(i % 7 / 2);
        const chief = i === (nested ? 28 : 27);
        const department_ids = chief ? [] : nested && child
          ? [id("dep", main + child), ...(i % 7 % 2 ? [] : [id("dep", main)])] : [id("dep", main)];
        return {
          id: id("agt", i), name: "Agent " + i, description: chief ? "" : i ? "Builder." : "Coordinates work across the entire product engineering department.",
          department_ids, department_count: department_ids.length, active_runs: 0, enabled: true, connected: true,
          state: "active", capabilities: [], owner: { type: "member", id: member },
          runtime_id: id("rtm", 1),
        };
      });
      globalThis.__nyxidAssistantHttpMock = request => {
        const url = new URL(request.endpoint, location.origin);
        if (url.pathname.endsWith("/workspaces/events")) return new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } });
        if (!url.pathname.endsWith("/workspaces")) return original(request);
        const start = Number(url.searchParams.get("cursor"));
        const end = start + 30 - (start ? 0 : departments.length);
        switch (url.searchParams.get("view")) {
          case "mine": return Response.json({ workspaces: [place], organizations: {}, can_create_for: [] });
          case "workspace": return Response.json(place);
          case "identity": return Response.json(member);
          case "agents": return Response.json({ items: agents });
          case "team": return Response.json({
            agents: agents.slice(start, end), as_of, coordinator: agents.at(-1)!.id, partial: false,
            departments: start ? [] : departments, next_cursor: end < agents.length ? String(end) : null,
          });
          default: return Response.json({ items: [], as_of });
        }
      };
      authStore.setState({ user: { ...user, capabilities: {
        ...user.capabilities, enabled_features: [...(user.capabilities?.enabled_features ?? []), "assistant:workspaces"],
      } } });
    }, { workspace, nested });
    const map = page.getByRole("region", { name: "Map", exact: true });
    await expect(map.getByRole("article")).toHaveCount(nested ? 29 : 28);
    await expect(map).toBeVisible();
    await expect(page.getByText(/map is incomplete|Load more/)).toHaveCount(0);
    expect(parseInt(await page.locator("output").innerText())).toBeGreaterThanOrEqual(80);
    expect(await map.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    const boxes = await map.locator("section[aria-label]").evaluateAll(elements =>
      elements.filter(el => !el.parentElement?.closest("section[aria-label]")).map(el => el.getBoundingClientRect()));
    expect(boxes).toHaveLength(4);
    for (const [i, box] of boxes.entries()) {
      expect(box.y).toEqual(boxes[0]!.y);
      expect(box.bottom).toBeLessThanOrEqual(900);
      if (i) expect(box.x).toBeGreaterThan(boxes[i - 1]!.right);
    }
    const role = map.getByText(/^Coordinates work/);
    expect(await role.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
    await role.hover();
    await expect(page.getByRole("tooltip")).toContainText("engineering department");
    await page.mouse.move(10, 10, { steps: 12 });
    await expect(page.getByRole("tooltip")).toHaveCount(0);
    await role.focus();
    await expect(page.getByRole("tooltip")).toContainText("engineering department");
    await page.keyboard.press("Escape");
    await map.getByRole("button", { name: /^North 7/ }).press("Enter");
    await expect(map.getByText("Agent 2", { exact: true })).toHaveCount(0);
  });
}
