import { expect, test, type Page } from "@playwright/test";
import { composerInput, openAssistant, openThreads, sendMessage, stopButton, threadsMenu } from "./helpers";

async function seedThreads(page: Page) {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [] } }));
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(page.getByRole("button", { name: /^NyxBot —/ })).toBeVisible();
  await page.evaluate(() => {
    const key = "nyxagent-http-fixture-v5";
    const fixture = JSON.parse(sessionStorage.getItem(key)!);
    const nyxbot = fixture.agents.find((agent: { kind: string }) => agent.kind === "nyxbot");
    const template = fixture.rows.find(([, row]: [string, { agentId: string }]) => row.agentId === nyxbot.id)[1];
    for (let index = 0; index < 12; index++) {
      const row = structuredClone(template);
      const id = `nyxa-${(index + 100).toString(16).padStart(32, "0")}`;
      row.history.messages = [];
      row.history.acknowledgements = [];
      row.history.conversation = { ...row.history.conversation, id, title: `Thread ${index + 1}`,
        channel: null, message_count: 0, pending_acknowledgements: 0, active_turn: null,
        last_message_at: new Date(Date.now() - index * 1000).toISOString() };
      fixture.rows.push([id, row]);
    }
    sessionStorage.setItem(key, JSON.stringify(fixture));
  });
  await page.reload();
  await expect(page.getByRole("button", { name: /^NyxBot —/ })).toBeVisible();
}

const roster = (page: Page) => page.getByRole("navigation", { name: "Agents and conversations" });
const trigger = (page: Page, agent = "NyxBot") => page.getByRole("button", { name: `Threads with ${agent}`, exact: true });

test("an agent's threads open from the chat header and leave the chat its full width", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await seedThreads(page);
  // Home lists no threads, and no page keeps a thread column.
  await expect(trigger(page)).toHaveCount(0);
  await expect(page.getByRole("complementary", { name: "Threads", exact: true })).toHaveCount(0);
  await expect(roster(page).getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(0);

  const nyxbot = roster(page).getByRole("button", { name: /^NyxBot —/ });
  await nyxbot.click();
  await expect(trigger(page)).toBeVisible();
  await expect(page.getByRole("complementary", { name: "Threads", exact: true })).toHaveCount(0);
  await expect(roster(page).getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(0);
  const chat = (await page.getByRole("main").boundingBox())!;
  const sidebar = (await page.locator('aside[data-tour="sidebar"]:visible').boundingBox())!;
  expect(chat.x).toBeCloseTo(sidebar.x + sidebar.width, 0);
  expect(chat.x + chat.width).toBeCloseTo(1440, 0);

  let menu = await openThreads(page);
  await expect(menu.getByRole("searchbox", { name: "Search threads" })).toBeFocused();
  await expect(menu.getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(12);
  await menu.getByRole("button", { name: "Thread 12", exact: true }).click();
  await expect(menu).toHaveCount(0);
  await expect(page).toHaveURL(/c=nyxa-0+6f/);

  // The menu belongs to the open chat's agent and marks the open thread.
  menu = await openThreads(page);
  await expect(menu.getByRole("button", { name: "Thread 12", exact: true })).toHaveAttribute("aria-current", "page");
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(trigger(page)).toBeFocused();
  await roster(page).getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect(trigger(page)).toHaveCount(0);
  menu = await openThreads(page, "researcher");
  await expect(menu.getByRole("heading", { name: "researcher", exact: true })).toBeVisible();
  await expect(menu.getByRole("button", { name: "researcher", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(menu.getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(0);
  await page.keyboard.press("Escape");

  // Reload keeps the chat, and the menu starts closed.
  await page.reload();
  await expect(trigger(page, "researcher")).toBeVisible();
  await expect(threadsMenu(page, "researcher")).toHaveCount(0);
  await page.getByRole("link", { name: "Automations", exact: true }).click();
  await expect(trigger(page, "researcher")).toHaveCount(0);
});

test("the Threads menu searches, starts a chat and opens the agent's details", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await seedThreads(page);
  await roster(page).getByRole("button", { name: /^NyxBot —/ }).click();
  let menu = await openThreads(page);
  const search = menu.getByRole("searchbox", { name: "Search threads" });
  await search.fill("Morning");
  await expect(menu.getByRole("button", { name: "Morning briefing", exact: true })).toBeVisible();
  await expect(menu.getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(0);
  await search.fill("nothing matches this");
  await expect(menu.getByRole("status")).toHaveText("No matching threads");
  await menu.getByRole("button", { name: "Clear search" }).click();
  await expect(search).toHaveValue("");

  await menu.getByRole("button", { name: "Agent details", exact: true }).click();
  await expect(menu).toHaveCount(0);
  const details = page.getByRole("dialog", { name: "Agent details" });
  await details.getByRole("button", { name: "Close agent details" }).click();
  await expect(details).toHaveCount(0);

  menu = await openThreads(page);
  await menu.getByRole("button", { name: "New chat with NyxBot", exact: true }).click();
  await expect(menu).toHaveCount(0);
  await expect(page).toHaveURL(/draft=true/);
  await expect(composerInput(page)).toHaveText("");
  await sendMessage(page, "A chat started from the menu");
  await expect(page).toHaveURL(/c=nyxa-/);
  await expect(stopButton(page)).not.toBeVisible();
  menu = await openThreads(page);
  await expect(menu.getByRole("button", { name: "A chat started from the menu", exact: true })).toHaveAttribute("aria-current", "page");
});

test("mobile browses an agent's threads in a full-screen list and in the header", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await seedThreads(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole("button", { name: "Open chats" }).click();
  const drawer = page.locator('aside[data-tour="sidebar"]:visible');
  await drawer.getByRole("button", { name: /^NyxBot —/ }).click();
  await expect(drawer.getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(12);
  await drawer.getByRole("button", { name: "Back to workspace", exact: true }).click();
  await expect(drawer.getByRole("button", { name: /^Thread \d+$/ })).toHaveCount(0);
  await drawer.getByRole("button", { name: /^researcher, specialist/ }).click();
  await expect(drawer.getByRole("heading", { name: "researcher", exact: true })).toBeVisible();
  await drawer.getByRole("button", { name: "Back to workspace", exact: true }).click();
  await drawer.getByRole("button", { name: /^NyxBot —/ }).click();
  await drawer.getByRole("button", { name: "Thread 12", exact: true }).click();
  await expect(drawer).toHaveCount(0);

  const menu = await openThreads(page);
  await expect(menu.getByRole("button", { name: "Thread 12", exact: true })).toHaveAttribute("aria-current", "page");
  const box = (await menu.boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(390);
  expect(box.y + box.height).toBeLessThanOrEqual(844);
  expect(await menu.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
});

for (const mode of ["light", "dark"] as const) {
  test(`the Threads menu is a solid panel that opens from its button in ${mode} mode`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.addInitScript((mode) => {
      localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode, motion: "reduce" } }));
    }, mode);
    await seedThreads(page);
    await roster(page).getByRole("button", { name: /^NyxBot —/ }).click();
    for (const width of [1440, 1024]) {
      await page.setViewportSize({ width, height: 900 });
      const button = trigger(page);
      const menu = await openThreads(page);
      const from = (await button.boundingBox())!;
      // It laps 4 px over the button it grows from. Radix first lays it out off screen.
      await expect.poll(async () => (await menu.boundingBox())!.y).toBeCloseTo(from.y + from.height - 4, 0);
      const panel = (await menu.boundingBox())!;
      expect(panel.x + panel.width).toBeCloseTo(from.x + from.width, 0);
      expect(panel.width).toBeLessThanOrEqual(360);
      expect(panel.y + panel.height).toBeLessThanOrEqual(900);
      expect(await menu.evaluate((element) => {
        const context = document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
        context.fillStyle = getComputedStyle(element).backgroundColor;
        context.fillRect(0, 0, 1, 1);
        return context.getImageData(0, 0, 1, 1).data[3];
      })).toBe(255);
      await page.screenshot({ path: testInfo.outputPath(`threads-menu-${width}-${mode}.png`) });
      await page.keyboard.press("Escape");
      await expect(menu).toHaveCount(0);
    }
  });
}
