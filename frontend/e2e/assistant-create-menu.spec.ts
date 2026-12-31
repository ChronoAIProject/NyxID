import { expect, test, type Locator, type Page } from "@playwright/test";
import { openAssistant } from "./helpers";

/** Organizations of the person, with organization agents and crews switched on. */
async function openWithOrgs(page: Page, orgs: { id: string; display_name: string; your_role: string }[]) {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.evaluate((orgs) => {
    const { authStore } = window.__nyxApp!;
    const user = authStore.getState().user!;
    authStore.getState().setUser({ ...user, capabilities: { ...user.capabilities!, enabled_features: [...user.capabilities!.enabled_features, "assistant:org-agents"] } });
    const client = window.__nyxQueryClient!;
    client.setQueryDefaults(["orgs"], { staleTime: Infinity });
    client.setQueryData(["orgs", "list"], orgs.map((org) => ({ slug: org.id, avatar_url: null, ...org })));
  }, orgs);
}

const JUNIPER = { id: "org-juniper", display_name: "Juniper", your_role: "member" };
const QUARTZ = { id: "org-quartz", display_name: "Quartz", your_role: "admin" };
const ITEMS = ["Personal agent", "Personal crew", "Organization agent", "Organization crew"];

/** Adds an agent that belongs to Quartz to the person's agents. */
async function addQuartzAgent(page: Page) {
  // The page's own code installs the fixtures a moment after the sidebar shows.
  await page.waitForFunction(() => Boolean(globalThis.__nyxidAssistantHttpFixtureWorld));
  await page.evaluate(async (owner) => {
    // Changed on the fixtures themselves: every later install hands out their handler again.
    const world = globalThis.__nyxidAssistantHttpFixtureWorld!;
    const previous = world.handler;
    const handler: typeof previous = async (request) => {
      const response = await previous(request);
      if (!/\/agents(\?|$)/.test(request.endpoint) || (request.init.method ?? "GET") !== "GET" || !response?.ok) return response;
      const data = await response.clone().json();
      const researcher = data.agents.find((agent: { name: string }) => agent.name === "researcher");
      return Response.json({ ...data, agents: [...data.agents, { ...researcher, id: "00000000-0000-4000-8000-0000000000a1", name: "quartz-scout",
        owner_id: owner, owner_kind: "org", owner_name: "Quartz", org_role: "admin", can_use: true, can_maintain: true }] });
    };
    Object.assign(world, { handler });
    globalThis.__nyxidAssistantHttpMock = handler;
    const client = window.__nyxQueryClient!;
    const roster = { predicate: (query: { queryKey: readonly unknown[] }) => query.queryKey.includes("agents") };
    // Invalidating joins a first read that is under way instead of repeating it.
    await client.cancelQueries(roster);
    await client.invalidateQueries(roster);
  }, QUARTZ.id);
}

/** How long the menu's own animation takes, and the point of the page it grows from. */
const growth = (menu: Locator) => menu.evaluate((element) => {
  const animation = element.getAnimations().find((candidate) => candidate.effect instanceof KeyframeEffect);
  const origin = getComputedStyle(element).transformOrigin.split(" ").map(Number.parseFloat);
  const place = element.parentElement!.getBoundingClientRect();
  return {
    duration: Number(animation?.effect?.getTiming().duration ?? 0),
    x: place.x + origin[0]!,
    y: place.y + origin[1]!,
  };
});

for (const layout of ["expanded", "rail", "mobile"] as const) {
  test(`the create menu opens from its button with all four choices in the ${layout} sidebar`, async ({ page }) => {
    await page.setViewportSize({ width: layout === "mobile" ? 390 : 1280, height: 700 });
    await openWithOrgs(page, [JUNIPER, QUARTZ]);
    if (layout === "mobile") await page.getByRole("button", { name: "Open chats", exact: true }).click();
    if (layout === "rail") await page.getByRole("button", { name: "Hide sidebar", exact: true }).click();
    const trigger = page.getByRole("button", { name: "Create new agent", exact: true });
    await trigger.focus();
    const from = (await trigger.boundingBox())!;
    // Hold the opening animation so its start can be read.
    await page.addStyleTag({ content: ".assistant-menu[data-state=open] { animation-play-state: paused !important; }" });
    await page.keyboard.press("Enter");
    const menu = page.getByRole("menu");
    await expect(menu.getByRole("menuitem")).toHaveText(ITEMS);
    await expect(menu.getByRole("menuitem").first()).toBeFocused();
    await expect.poll(async () => (await growth(menu)).x).toBeCloseTo(from.x + from.width / 2, 0);
    const start = await growth(menu);
    expect(start.y).toBeCloseTo(from.y + from.height / 2, 0);
    expect(start.duration).toBe(200);
    const place = await menu.evaluate((element) => element.parentElement!.getBoundingClientRect().toJSON() as DOMRect);
    expect(place.x).toBeGreaterThanOrEqual(0);
    expect(place.y).toBeGreaterThanOrEqual(0);
    expect(place.x + place.width).toBeLessThanOrEqual(layout === "mobile" ? 390 : 1280);
    expect(place.y + place.height).toBeLessThanOrEqual(700);
    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
    await expect(trigger).toBeFocused();
  });
}

for (const setting of ["system", "display"] as const) {
  test(`the create menu opens at once with reduced motion from the ${setting} setting`, async ({ page }) => {
    if (setting === "system") await page.emulateMedia({ reducedMotion: "reduce" });
    else await page.addInitScript(() => localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode: "light", motion: "reduce" } })));
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await page.getByRole("button", { name: "Create new agent", exact: true }).click();
    const menu = page.getByRole("menu");
    await expect(menu).toBeVisible();
    const duration = await menu.evaluate((element) => Number.parseFloat(getComputedStyle(element).animationDuration));
    expect(duration).toBeLessThan(0.001);
    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
  });
}

for (const width of [1280, 390]) {
  test(`an organization crew needs its organization before it can be created at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await openWithOrgs(page, [JUNIPER, QUARTZ]);
    await addQuartzAgent(page);
    if (width === 390) await page.getByRole("button", { name: "Open chats", exact: true }).click();
    await page.getByRole("button", { name: "Create new agent", exact: true }).click();
    await page.getByRole("menuitem", { name: "Organization crew", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "New crew", exact: true });
    const ownership = dialog.getByRole("combobox", { name: "Ownership", exact: true });
    await expect(ownership).toHaveText("Choose an organization");
    await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("Launch crew");
    await expect(dialog.getByRole("button", { name: "Create crew", exact: true })).toBeDisabled();
    await expect(dialog.getByRole("list", { name: "Agents" })).toHaveCount(0);

    // The list opens over the field, edge to edge and inside the window.
    await ownership.focus();
    await page.keyboard.press("Enter");
    const list = page.getByRole("listbox");
    await expect(list.getByRole("option")).toHaveText(["Juniper", "Quartz"]);
    // By id: an open list hides the rest of the page from roles. Polled until window and list are still.
    const gap = async () => {
      const field = (await page.locator("#group-owner").boundingBox())!;
      const box = (await list.boundingBox())!;
      return Math.max(
        Math.min(Math.abs(box.y - field.y), Math.abs(box.y + box.height - field.y - field.height)),
        Math.abs(box.x - field.x),
        Math.abs(box.width - field.width),
      );
    };
    await expect.poll(gap).toBeLessThanOrEqual(1);
    const box = (await list.boundingBox())!;
    expect(box.y).toBeGreaterThanOrEqual(0);
    expect(box.y + box.height).toBeLessThanOrEqual(844);
    // The list moves its focus a moment after the key.
    await page.keyboard.press("ArrowDown");
    await expect(list.getByRole("option", { name: "Quartz", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(ownership).toHaveText("Quartz");
    await expect(ownership).toBeFocused();
    // Only that organization's agents can join.
    await expect(dialog.getByRole("list", { name: "Agents" }).getByRole("checkbox")).toHaveCount(1);
    await expect(dialog.getByRole("checkbox", { name: /quartz-scout/ })).toBeVisible();
  });
}

test("an organization crew starts on the only organization", async ({ page }) => {
  await openWithOrgs(page, [JUNIPER, { ...QUARTZ, your_role: "viewer" }]);
  await page.getByRole("button", { name: "Create new agent", exact: true }).click();
  await page.getByRole("menuitem", { name: "Organization crew", exact: true }).click();
  await expect(page.getByRole("dialog", { name: "New crew", exact: true }).getByRole("combobox", { name: "Ownership", exact: true })).toHaveText("Juniper");
});
