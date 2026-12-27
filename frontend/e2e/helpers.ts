import { expect, type Page } from "@playwright/test";
import type { AssistantHttpFixtureFaults } from "../src/lib/assistant/assistant-http-fixtures";

/**
 * Shared driver for the assistant chat flow specs.
 *
 * Everything here addresses the screen the way a user (or their screen
 * reader) sees it: roles, visible text, and the three dedicated state markers
 * the thread already exposes (`data-assistant-halo`, `data-streaming-dots`,
 * `data-empty-turn-error`). No selectors reach into implementation classes.
 */

export async function openAssistant(
  page: Page,
  options: { conversation?: string; faults?: AssistantHttpFixtureFaults } = {},
): Promise<void> {
  if (options.faults) {
    const faults = options.faults;
    await page.addInitScript((value: AssistantHttpFixtureFaults) => {
      (
        window as { __nyxidAssistantHttpFaults?: AssistantHttpFixtureFaults }
      ).__nyxidAssistantHttpFaults = value;
    }, faults);
  }
  const search = new URLSearchParams({ mock: "1" });
  if (options.conversation) search.set("c", options.conversation);
  // Remote fonts need not finish loading before the app becomes interactive.
  // The visible-control assertion below waits for the actual React surface.
  await page.goto(`/assistant?${search.toString()}`, { waitUntil: "domcontentloaded" });
  // The earlier engines' sidebar leads with "New chat"; the NyxAgent sidebar
  // has none (chats start from the NyxBot home or an agent) and leads with
  // its agents instead.
  await expect
    .poll(
      async () =>
        (await page
          .getByRole("button", { name: "New chat", exact: true })
          .first()
          .isVisible()) ||
        (await page.getByRole("button", { name: "Create new agent", exact: true }).first().isVisible()) ||
        (await page.getByRole("button", { name: "Open chats" }).isVisible()),
      { timeout: 20_000 },
    )
    .toBe(true);
}

/** The chat surface (thread + composer), excluding sidebar and header. */
export function thread(page: Page) {
  return page.getByRole("main");
}

/** Dev-server harness only: wait for onResolved, which dismisses the mobile drawer. */
export async function waitForAssistantNavigation(page: Page): Promise<void> {
  await expect.poll(() => page.evaluate(() => {
    const app = (window as { __nyxApp?: { router: { state: { status: string; resolvedLocation?: { href: string }; location: { href: string } } } } }).__nyxApp;
    return !!app && app.router.state.status === "idle" && app.router.state.resolvedLocation?.href === app.router.state.location.href;
  })).toBe(true);
}

export function composerInput(page: Page) {
  // Placeholder flips to "Assistant is working..." while a turn runs; match
  // the element, not one placeholder value.
  return page.locator("[data-composer-textbox]");
}

/** Opens the sidebar account menu, through the drawer on narrow viewports. */
export async function openAccountMenu(page: Page): Promise<void> {
  const drawer = page.getByRole("button", { name: "Open chats" });
  if (await drawer.isVisible()) await drawer.click();
  const workspace = page.getByRole("button", { name: "Back to workspace", exact: true });
  if (await workspace.isVisible()) await workspace.click();
  await page.getByRole("button", { name: "Account menu" }).click();
}

export async function openNyxBotSettings(page: Page): Promise<void> {
  const drawer = page.getByRole("button", { name: "Open chats" });
  if (await drawer.isVisible()) await drawer.click();
  const options = page.getByRole("button", { name: "Options for NyxBot", exact: true });
  await options.focus();
  await options.press("Enter");
  await page.getByRole("menuitem", { name: "NyxBot settings", exact: true }).click();
}

export async function sendMessage(page: Page, text: string): Promise<void> {
  const input = composerInput(page);
  await input.fill(text);
  await input.press("Enter");
}

export function stopButton(page: Page) {
  return page.getByRole("button", { name: "Stop assistant turn" });
}

export function sendButton(page: Page) {
  return page.getByRole("button", { name: "Send message" });
}

/**
 * Sidebar row select-button for a conversation. `exact` so the row's
 * "Options for <title>" menu trigger can never match instead.
 */
export function conversationRow(page: Page, title: string) {
  return page
    .getByRole("navigation")
    .getByRole("button", { name: title, exact: true });
}
