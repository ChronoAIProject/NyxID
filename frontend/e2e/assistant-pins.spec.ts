import { expect, test, type Locator, type Page } from "@playwright/test";
import { conversationRow, openAssistant, openThreads, sendMessage, stopButton, waitForAssistantNavigation } from "./helpers";

const titles = ["First pin candidate", "Second pin candidate", "Newest conversation"];

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [] } }));
  await page.route("**/api/v1/triggers", (route) => route.fulfill({ json: { triggers: [] } }));
});

async function showChats(page: Page) {
  await waitForAssistantNavigation(page);
  if (page.viewportSize()!.width < 768) {
    const drawer = page.locator('aside[data-tour="sidebar"]:visible');
    if (!(await drawer.isVisible())) await page.getByRole("button", { name: "Open chats", exact: true }).click();
    const list = drawer.getByRole("navigation", { name: "Threads with NyxBot", exact: true });
    const nyxbot = drawer.getByRole("button", { name: /^NyxBot —/ });
    // The drawer opens on the agent's threads or on the workspace.
    await expect(list.or(nyxbot).filter({ visible: true }).first()).toBeVisible();
    if (!(await list.isVisible())) await nyxbot.click();
    await expect(list).toBeVisible();
    return drawer;
  }
  const { searchParams } = new URL(page.url());
  if (!searchParams.has("c") && !searchParams.has("draft")) {
    await page.getByRole("navigation", { name: "Agents and conversations" }).getByRole("button", { name: /^NyxBot —/ }).click();
  }
  return openThreads(page);
}

/** Closes the desktop menu, which covers part of the chat; the drawer closes with its thread. */
async function hideChats(page: Page) {
  if (page.viewportSize()!.width < 768) return;
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog", { name: "Threads with NyxBot", exact: true })).toHaveCount(0);
}

async function togglePin(page: Page, title: string, pinned = false, focusAfter?: Locator) {
  await showChats(page);
  await conversationRow(page, title).hover();
  const options = page.getByRole("button", { name: `Options for ${title}`, exact: true });
  await options.focus();
  await page.keyboard.press("Enter");
  const action = page.getByRole("menuitem", { name: pinned ? "Unpin chat" : "Pin chat", exact: true });
  await expect(action).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(focusAfter ?? options).toBeFocused();
}

async function expectOrder(page: Page, expected: string[]) {
  const nav = await showChats(page);
  await expect.poll(async () => (await nav.locator('button[aria-label^="Options for "]').evaluateAll(
    (buttons) => buttons.map((button) => button.getAttribute("aria-label")!.slice("Options for ".length)),
  )).filter((title) => titles.includes(title))).toEqual(expected);
}

async function expectTopicOrder(group: Locator, titles: string[]) {
  await expect.poll(() => group.locator("[data-conversation-options]").evaluateAll(
    (buttons) => buttons.map((button) => button.getAttribute("aria-label")),
  )).toEqual(titles.map((title) => `Options for ${title}`));
}

async function seedParentChatTopics(page: Page) {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await page.evaluate(() => {
    const key = "nyxagent-http-fixture-v5";
    const state = JSON.parse(sessionStorage.getItem(key)!);
    const source = state.rows.find(([, row]: [string, { history: { conversation: { channel: unknown } } }]) => row.history.conversation.channel);
    const topics = ["Engineering", "Support"].flatMap((parent, parentIndex) => Array.from({ length: 4 }, (_, index) => {
      const row = structuredClone(source[1]);
      const id = `nyxa-${String(parentIndex + 3)}${String(index).padStart(31, "0")}`;
      row.history.conversation = {
        ...row.history.conversation, id, title: `${parent} topic ${index}`,
        last_message_at: `2026-11-${String(12 - parentIndex)}T00:0${3 - index}:00.000Z`,
        channel: { ...row.history.conversation.channel, channel_agent_id: "topics", bot_label: "Topics bot", parent_chat_id: parent, parent_title: `${parent} group`, thread_id: String(index) },
      };
      return [id, row];
    }));
    state.rows = [...state.rows.filter(([id]: [string]) => id !== source[0]), ...topics];
    sessionStorage.setItem(key, JSON.stringify(state));
  });
  await page.reload();
  const nav = await showChats(page);
  const header = nav.getByRole("button", { name: "Engineering group on Telegram, 4 threads", exact: true });
  if (await header.getAttribute("aria-expanded") === "false") await header.click();
  return { header, group: nav.getByRole("region", { name: "Connected bot chats", exact: true }) };
}

for (const viewport of [{ width: 1440, height: 900 }, { width: 390, height: 844 }]) {
  test(`channel Rename keeps keyboard focus in the title input at ${viewport.width}px`, async ({ page }) => {
    await page.setViewportSize(viewport);
    const { header, group } = await seedParentChatTopics(page);
    const selectedUrl = page.url();
    const options = group.getByRole("button", { name: "Options for Engineering topic 0", exact: true });
    await options.focus();
    await page.keyboard.press("Enter");
    await page.keyboard.press("ArrowDown");
    await expect(page.getByRole("menuitem", { name: "Rename", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    const form = group.getByRole("form", { name: "Rename chat", exact: true });
    const input = form.getByRole("textbox", { name: "Title", exact: true });
    await expect(input).toBeFocused();
    await expect(header).not.toBeFocused();
    await page.keyboard.press("End");
    await page.keyboard.type(" renamed");
    await expect(input).toHaveValue("Engineering topic 0 renamed");
    await form.getByRole("button", { name: "Save", exact: true }).click();
    await showChats(page);
    if (await header.getAttribute("aria-expanded") === "false") await header.click();
    await expect(group.getByRole("button", { name: "Options for Engineering topic 0 renamed", exact: true })).toBeVisible();
    await expect(page).toHaveURL(selectedUrl);
  });

  test(`multiple pins across two parent chats precede ordinary topics at ${viewport.width}px`, async ({ page }) => {
    await page.setViewportSize(viewport);
    let { group } = await seedParentChatTopics(page);
    const pins = ["Engineering topic 2", "Engineering topic 3", "Support topic 2", "Support topic 3"];
    for (const title of pins) await togglePin(page, title);
    await expectTopicOrder(group, [
      ...pins, "Engineering topic 0", "Engineering topic 1", "Support topic 0", "Support topic 1",
    ]);
    await page.reload();
    const nav = await showChats(page);
    group = nav.getByRole("region", { name: "Connected bot chats", exact: true });
    await expectTopicOrder(group, [
      ...pins, "Engineering topic 0", "Engineering topic 1", "Support topic 0", "Support topic 1",
    ]);
    for (const title of pins) {
      const parentGroup = group.getByRole("region", { name: `${title.split(" ")[0]} group`, exact: true })
        .filter({ has: page.getByRole("button", { name: title, exact: true }) });
      await expect(parentGroup.getByText(`${title.split(" ")[0]} group`, { exact: true })).toBeVisible();
    }
    await expect(group.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(4);
    await expectTopicOrder(group, [
      ...pins, "Engineering topic 0", "Engineering topic 1", "Support topic 0", "Support topic 1",
    ]);
  });

  test(`pins survive reload and Chat re-entry at ${viewport.width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize(viewport);
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    for (const [index, title] of titles.entries()) {
      if (index) {
        const nav = await showChats(page);
        await nav.getByRole("button", { name: "New chat with NyxBot", exact: true }).click();
      }
      await sendMessage(page, title);
      await expect(page).toHaveURL(/c=nyxa-/);
      await expect(stopButton(page)).not.toBeVisible();
      await showChats(page);
      await expect(conversationRow(page, title)).toBeVisible();
      await hideChats(page);
    }
    const selectedUrl = page.url();
    await expectOrder(page, [titles[2]!, titles[1]!, titles[0]!]);
    await togglePin(page, titles[0]!);
    await togglePin(page, titles[1]!);
    await expectOrder(page, [titles[1]!, titles[0]!, titles[2]!]);
    await expect(page).toHaveURL(selectedUrl);
    await expect(conversationRow(page, titles[2]!)).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(2);
    await testInfo.attach("multiple-pins", { body: await page.screenshot({ path: testInfo.outputPath("multiple-pins.png") }), contentType: "image/png" });

    await page.reload();
    await expectOrder(page, [titles[1]!, titles[0]!, titles[2]!]);
    await expect(conversationRow(page, titles[2]!)).toHaveAttribute("aria-current", "page");
    if (viewport.width < 768) await page.getByRole("button", { name: "Back to workspace", exact: true }).click();
    else await hideChats(page);
    await page.getByRole("link", { name: "Automations", exact: true }).click();
    await expect(page).toHaveURL(/\/assistant\/automations/);
    await waitForAssistantNavigation(page);
    if (viewport.width < 768) await page.getByRole("button", { name: "Open chats", exact: true }).click();
    await page.getByRole("button", { name: "New chat", exact: true }).click();
    await waitForAssistantNavigation(page);
    await showChats(page);
    await conversationRow(page, titles[2]!).click();
    await expect(page).toHaveURL(/[?&]c=nyxa-/);
    await expectOrder(page, [titles[1]!, titles[0]!, titles[2]!]);

    await togglePin(page, titles[0]!, true);
    await expectOrder(page, [titles[1]!, titles[2]!, titles[0]!]);
    await togglePin(page, titles[1]!, true);
    await expectOrder(page, [titles[2]!, titles[1]!, titles[0]!]);
    await expect(page.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(0);

    await togglePin(page, titles[0]!);
    await conversationRow(page, titles[0]!).hover();
    await page.getByRole("button", { name: `Options for ${titles[0]}`, exact: true }).click();
    await page.getByRole("menuitem", { name: "Delete", exact: true }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
    await expect(conversationRow(page, titles[0]!)).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => localStorage.getItem("nyxid.assistant_pins"))).toBeNull();
  });
}

test("channel pins stay within their bot across keyboard actions, reload and Show more", async ({ page }, testInfo) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  // Extend the existing HTTP fixture's durable history, keeping its real schema.
  await page.evaluate(() => {
    const key = "nyxagent-http-fixture-v5";
    const state = JSON.parse(sessionStorage.getItem(key)!);
    const source = state.rows.find(([, row]: [string, { history: { conversation: { channel: unknown } } }]) => row.history.conversation.channel);
    const extra = [];
    for (const [botIndex, bot] of ["First bot", "Second bot"].entries()) {
      for (let index = 0; index < 7; index++) {
        const row = structuredClone(source[1]);
        const id = `nyxa-${String(botIndex + 1)}${String(index).padStart(31, "0")}`;
        row.history.conversation = { ...row.history.conversation,
          id, title: `${bot} chat ${index}`, last_message_at: `2026-11-${String(12 - botIndex).padStart(2, "0")}T00:0${6-index}:00.000Z`,
          channel: { ...row.history.conversation.channel, channel_agent_id: `bot-${botIndex}`, bot_label: bot,
            parent_chat_id: `parent-${botIndex}`, parent_title: `${bot} source`, thread_id: `thread-${index}` },
        };
        extra.push([id, row]);
      }
    }
    state.rows = [...state.rows.filter(([id]: [string]) => id !== source[0]), ...extra];
    sessionStorage.setItem(key, JSON.stringify(state));
  });
  await page.reload();
  const nav = await showChats(page);
  const first = nav.getByRole("button", { name: "First bot source on Telegram, 7 threads", exact: true });
  const group = nav.locator('section:has(> button[data-channel-group="bot-1"])');
  const second = group.locator("> button[data-channel-source]").last();
  if (await first.getAttribute("aria-expanded") === "true") await first.click();
  const rows = group.locator("[data-conversation-options]");
  await expect(second).toHaveAttribute("aria-expanded", "true");
  await group.getByRole("button", { name: "Show 2 more" }).click();
  await togglePin(page, "Second bot chat 6");
  await togglePin(page, "Second bot chat 5");
  await expect(first).toHaveAttribute("aria-expanded", "false");
  await expect(second).toHaveAttribute("aria-expanded", "true");
  await expect(rows).toHaveCount(7);
  await expect(rows.nth(0)).toHaveAttribute("data-conversation-options", `nyxa-2${"5".padStart(31, "0")}`);
  await expect(rows.nth(1)).toHaveAttribute("data-conversation-options", `nyxa-2${"6".padStart(31, "0")}`);
  await expect(nav.locator("[data-channel-group]").nth(0)).toHaveAttribute("data-channel-group", "bot-0");
  await expect(nav.locator("[data-channel-group]").nth(1)).toHaveAttribute("data-channel-group", "bot-1");
  await testInfo.attach("channel-pins-in-bot", { body: await page.screenshot({ path: testInfo.outputPath("channel-pins-in-bot.png") }), contentType: "image/png" });
  await page.reload();
  await showChats(page);
  if (await first.getAttribute("aria-expanded") === "true") await first.click();
  await expect(second).toHaveAttribute("aria-expanded", "true");
  await expect(rows).toHaveCount(7);
  await expect(rows.nth(0)).toHaveAttribute("aria-label", "Options for Second bot chat 5");
  await expect(rows.nth(1)).toHaveAttribute("aria-label", "Options for Second bot chat 6");
  await togglePin(page, "Second bot chat 5", true, second);
  await expect(rows.nth(0)).toHaveAttribute("aria-label", "Options for Second bot chat 6");
  // Unpinning beyond the preview limit returns focus to the exact source header.
  const options = page.getByRole("button", { name: "Options for Second bot chat 6", exact: true });
  await options.focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press("Enter");
  await expect(second).toBeFocused();
  await expect(rows.nth(0)).toHaveAttribute("aria-label", "Options for Second bot chat 0");
  await expect(first).toHaveAttribute("aria-expanded", "false");
});

test("storage failures remain retryable and account changes clear saved pins", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await sendMessage(page, "Local pin preference");
  await expect(page).toHaveURL(/c=nyxa-/);
  await showChats(page);
  await page.evaluate(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === "nyxid.assistant_pins") {
        Storage.prototype.setItem = original;
        throw new DOMException("Storage full", "QuotaExceededError");
      }
      original.call(this, key, value);
    };
  });
  await togglePin(page, "Local pin preference");
  await expect(page.getByRole("alert")).toHaveText(/Could not save pinned chats/);
  await expect(page.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(0);
  await togglePin(page, "Local pin preference");
  await expect(page.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(1);
  await expect(page.getByText("Could not save pinned chats in this browser. Please try again.")).toHaveCount(0);
  await page.evaluate(() => {
    const { authStore } = (window as unknown as { __nyxApp: { authStore: typeof import("../src/stores/auth-store").useAuthStore } }).__nyxApp;
    authStore.getState().setUser({ ...authStore.getState().user!, id: "another-human" });
  });
  await expect.poll(() => page.evaluate(() => localStorage.getItem("nyxid.assistant_pins"))).toBeNull();
  await expect(page.getByRole("img", { name: "Pinned chat", exact: true })).toHaveCount(0);
});
