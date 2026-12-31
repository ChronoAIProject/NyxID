import { expect, test } from "@playwright/test";

for (const [levels, contentWidth] of [[1, 1600], [2, 1600], [3, 1600], [1, 758]] as const) {
  const nested = levels > 1;
  const wide = contentWidth === 1600;
  test(`four products ${wide ? "fit across" : "wrap inside"} the team map (${levels} levels, ${contentWidth}px)`, async ({ page }) => {
    const workspace = "wsp_00000000000000000000000000";
    await page.setViewportSize({ width: 1440, height: 900 });
    // The map follows the content width every Assistant page shares.
    await page.addInitScript(width => localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { chatContentWidth: width } })), contentWidth);
    await page.route(/^https?:\/\/(?!localhost:)/, route => route.abort());
    await page.route("**/api/v1/assistant/nyxagent/**", route => route.fulfill({ json: null }));
    await page.addInitScript(() => {
      globalThis.__nyxidAssistantHttpFaults = { nyxagentEnabled: true, nyxagentLive: true };
    });
    await page.goto(`/assistant/workspaces?mock=1&workspace=${workspace}&map=team`, { waitUntil: "domcontentloaded" });
    await page.waitForFunction(() => window.__nyxApp?.authStore.getState().user && !!globalThis.__nyxidAssistantHttpMock);
    await page.evaluate(({ workspace, nested, levels }) => {
      const { authStore } = window.__nyxApp!;
      const user = authStore.getState().user!;
      const original = globalThis.__nyxidAssistantHttpMock!;
      const place = { id: workspace, name: "Release room", state: "active", role: "owner", entered: true,
        revision: 1, nyxid_runtime: "rtm_00000000000000000000000000", owner: { type: "person", id: user.id } };
      const id = (kind: string, n: number) => kind + "_" + String(n).padStart(26, "0");
      const member = id("mem", 1);
      const as_of = "0000000000000000001";
      const products = ["North", "East", "South", "West"];
      const departments = products.flatMap((name, i) =>
        (nested ? ["", " Engineering", levels === 3 ? " Engineering QA" : " Review", " Delivery"] : [""]).map((suffix, j) => ({
          name: name + suffix, id: id("dep", i * 4 + j), leader: id("agt", i * 7 + j * 2), person: false,
        })));
      const agents = Array.from({ length: nested ? 29 : 28 }, (_, i) => {
        const main = Math.floor(i / 7) * 4;
        const child = Math.floor(i % 7 / 2);
        const chief = i === (nested ? 28 : 27);
        const parent = levels === 3 && child === 2 ? main + 1 : main;
        const department_ids = chief ? [] : nested && child
          ? [id("dep", main + child), ...(i % 7 % 2 ? [] : [id("dep", parent)])] : [id("dep", main)];
        return {
          id: id("agt", i), name: "Agent " + i, description: chief ? "" : i ? "Builder." : "Coordinates work across the entire product engineering department.",
          department_ids, department_count: department_ids.length, active_runs: 0, enabled: true, connected: true,
          state: "active", capabilities: [], owner: { type: "member", id: member },
          runtime_id: id("rtm", chief ? 0 : 1), computer: chief ? undefined : i < 7 ? "Studio" : "Office",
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
          case "work_stats": return Response.json({ status: "ok", items: [], next_cursor: null });
          case "work": return Response.json({ as_of, items: levels !== 3 ? [] : [1, 2].map(n => ({
            id: id("wrk", n), key: "QA-" + n, title: "Check release " + n, status: "waiting", goal: "",
            assignee: { type: "agent", id: id("agt", 5) }, department_id: id("dep", 2),
            waiting_for: { type: "decision" }, holds: [], blocked_by: [], acceptance_criteria: [],
          })) });
          case "waits": return Response.json({ as_of, items: levels !== 3 ? [] : [1, 2].map(n => ({
            item: id("wrk", n), to: { type: "member", id: member }, kind: "decision",
          })) });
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
    }, { workspace, nested, levels });
    const map = page.getByRole("region", { name: "Map", exact: true });
    await expect(map.getByRole("article")).toHaveCount(nested ? 29 : 28);
    await expect(map).toBeVisible();
    await expect(page.getByText(/map is incomplete|Load more/)).toHaveCount(0);
    await expect(map.getByText("Studio", { exact: true })).toHaveCount(1);
    await expect(map.getByText("Office", { exact: true })).toHaveCount(3);
    expect(parseInt(await page.locator("output").innerText())).toBeGreaterThanOrEqual(80);
    expect(await map.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    const boxes = await map.locator("section[aria-label]:not([aria-describedby])").evaluateAll(elements =>
      elements.map(el => el.getBoundingClientRect()));
    expect(boxes).toHaveLength(4);
    if (!wide) {
      const frame = (await map.boundingBox())!;
      expect(frame.width).toBeLessThanOrEqual(contentWidth);
      expect(new Set(boxes.map(box => Math.round(box.y))).size).toBeGreaterThan(1);
      for (const [i, box] of boxes.entries()) {
        expect(box.left).toBeGreaterThanOrEqual(frame.x);
        expect(box.right).toBeLessThanOrEqual(frame.x + frame.width);
        for (const other of boxes.slice(0, i))
          expect(box.x >= other.right || other.x >= box.right || box.y >= other.bottom || other.y >= box.bottom).toBe(true);
      }
      return;
    }
    for (const [i, box] of boxes.entries()) {
      expect(box.y).toEqual(boxes[0]!.y);
      expect(box.bottom).toBeLessThanOrEqual(900);
      if (i) expect(box.x).toBeGreaterThan(boxes[i - 1]!.right);
    }
    // Follow each rail from its parent's bottom, through the preceding
    // sibling's full subtree, to the heading of the box it connects.
    const links = await map.locator("section[aria-describedby]").evaluateAll(sections => sections.map(box => {
      const item = box.parentElement!;
      const parent = item.parentElement!.previousElementSibling!;
      const rail = box.previousElementSibling!;
      const arm = rail.firstElementChild ?? rail;
      const edge = arm.getBoundingClientRect();
      const turn = arm === rail ? edge.bottom : edge.top;
      const heading = box.querySelector("button")!.getBoundingClientRect();
      return {
        name: box.getAttribute("aria-label"), parent: parent.getAttribute("aria-label"),
        description: document.getElementById(box.getAttribute("aria-describedby")!)?.textContent,
        top: rail.getBoundingClientRect().top, start: (item.previousElementSibling ?? parent).getBoundingClientRect().bottom,
        right: edge.right, turn, heading, parentBox: parent.getBoundingClientRect(),
        line: parseFloat(getComputedStyle(rail).borderLeftWidth),
        arm: parseFloat(arm === rail ? getComputedStyle(arm).borderBottomWidth : getComputedStyle(arm).borderTopWidth),
      };
    }));
    expect(links).toHaveLength(nested ? 12 : 0);
    for (const link of links) {
      expect(link.description).toBe("Part of " + link.parent);
      expect(link.line).toBeGreaterThan(0);
      expect(link.arm).toBeGreaterThan(0);
      expect(link.top).toBeCloseTo(link.start, 0);
      expect(Math.abs(link.right - link.heading.left)).toBeLessThan(2);
      expect(link.turn).toBeGreaterThan(link.heading.top);
      expect(link.turn).toBeLessThan(link.heading.bottom);
      expect(link.heading.top).toBeGreaterThan(link.parentBox.bottom);
      expect(link.heading.left).toBeGreaterThan(link.parentBox.left);
      expect(link.heading.right).toBeLessThanOrEqual(link.parentBox.right);
    }
    if (levels === 3) expect(links[1]).toMatchObject({ name: "North Engineering QA", parent: "North Engineering" });
    const role = map.getByText(/^Coordinates work/);
    expect(await role.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
    await role.hover();
    await expect(page.getByRole("tooltip")).toContainText("engineering department");
    await page.mouse.move(10, 10, { steps: 12 });
    await expect(page.getByRole("tooltip")).toHaveCount(0);
    await role.focus();
    await expect(page.getByRole("tooltip")).toContainText("engineering department");
    await page.keyboard.press("Escape");
    if (levels === 3) {
      const qa = map.getByRole("region", { name: "North Engineering QA" });
      await expect(qa.getByRole("button", { name: /Needs a person/ })).toBeVisible();
      const lead = qa.getByRole("article").filter({ hasText: "Agent 4" });
      await expect(qa.getByRole("article").filter({ hasText: "Agent 5" })).not.toContainText(/Waiting for you|Decision needed/);
      const requests = lead.getByRole("link", { name: /Waiting for you/ });
      await expect(requests).toHaveCount(1);
      await lead.getByText("and 1 more").click();
      await expect(requests).toHaveCount(2);
      await expect(requests.first()).toHaveAttribute("href", /item=wrk_/);
      await lead.locator("summary").focus();
      await page.keyboard.press("Tab");
      await expect(requests.last()).toBeFocused();
    }
    const north = map.getByRole("button", { name: /^North 7/ });
    await north.press("Enter");
    await expect(map.getByText("Agent 2", { exact: true })).toHaveCount(0);
    if (levels === 3) await expect(map.getByRole("button", { name: /^North Needs a person/ })).toBeVisible();
  });
}
