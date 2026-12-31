import { expect, test, type Page } from "@playwright/test";
import { openAccountMenu, openAssistant, sendMessage } from "./helpers";

const destinations = [
  { label: "Plugins", pathname: "/assistant/plugins" },
  { label: "Approvals", pathname: "/assistant/approvals" },
  { label: "Studio", pathname: "/dashboard" },
] as const;

const sources = [
  { label: "bare", conversation: false },
  { label: "selected chat", conversation: true },
] as const;

async function expectPathname(page: Page, pathname: string): Promise<void> {
  await expect.poll(() => new URL(page.url()).pathname).toBe(pathname);
}

test.describe("assistant sidebar navigation", () => {
  for (const avatars of [false, true]) {
    test(`keeps agent buttons mounted across selection and controls (avatars=${avatars})`, async ({ page }) => {
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      if (avatars) {
        await page.evaluate(() => {
          const { authStore } = (window as unknown as { __nyxApp: {
            authStore: typeof import("../src/stores/auth-store").useAuthStore;
          } }).__nyxApp;
          const user = authStore.getState().user!;
          authStore.setState({ user: { ...user, capabilities: {
            ...user.capabilities,
            enabled_features: [...(user.capabilities?.enabled_features ?? []), "assistant:avatars"],
          } } });
        });
      }
      const nyxbot = page.getByRole("button", { name: /^NyxBot.*personal agent/ });
      const specialist = page.getByRole("button", { name: /^researcher, specialist/ });
      const nyxbotNode = await nyxbot.elementHandle();
      const specialistNode = await specialist.elementHandle();
      const avatarNode = await nyxbot.locator(avatars ? '[data-agent-avatar="face-v1"]' : "img").elementHandle();
      if (!nyxbotNode || !specialistNode) throw new Error("Expected both agent buttons");
      if (!avatarNode) throw new Error("Expected the NyxBot avatar");
      for (let round = 0; round < 3; round += 1) {
        await specialist.click();
        await expect(specialist).toHaveAttribute("aria-current", "page");
        expect(await nyxbotNode.evaluate(node => node.isConnected)).toBe(true);
        expect(await specialistNode.evaluate(node => node.isConnected)).toBe(true);
        await nyxbot.click();
        await expect(nyxbot).toHaveAttribute("aria-current", "page");
        expect(await nyxbotNode.evaluate(node => node.isConnected)).toBe(true);
        expect(await specialistNode.evaluate(node => node.isConnected)).toBe(true);
        if (avatarNode) expect(await avatarNode.evaluate(node => node.isConnected)).toBe(true);
      }
      for (let round = 0; round < 2; round += 1) {
        const home = page.getByRole("button", { name: "New chat", exact: true });
        await home.click();
        await expect(home).toHaveAttribute("aria-current", "page");
        expect(await nyxbotNode.evaluate(node => node.isConnected)).toBe(true);
        expect(await avatarNode.evaluate(node => node.isConnected)).toBe(true);
      }
      await nyxbot.hover();
      if (avatarNode) {
        expect(await avatarNode.evaluate(node => {
          const masks: string[] = [];
          for (let element: Element | null = node; element && !element.hasAttribute("data-agent-id"); element = element.parentElement) {
            const mask = getComputedStyle(element).maskImage;
            if (mask && mask !== "none") masks.push(mask);
          }
          return masks;
        })).toEqual([]);
      }
      await page.getByRole("button", { name: "Options for NyxBot", exact: true }).click();
      await expect(page.getByRole("menuitem", { name: "New chat", exact: true })).toBeVisible();
      await page.keyboard.press("Escape");
      await page.getByRole("button", { name: "Search", exact: true }).click();
      await expect(page.getByRole("dialog")).toBeVisible();
      expect(await nyxbotNode.evaluate(node => node.isConnected)).toBe(true);
      await page.keyboard.press("Escape");
      await expect(page.getByRole("dialog")).toHaveCount(0);
      expect(await nyxbotNode.evaluate(node => node.isConnected)).toBe(true);
    });
  }

  for (const source of sources) {
    for (const destination of destinations) {
      test(`desktop: ${source.label} opens ${destination.label} on the first click`, async ({
        page,
      }) => {
        await openAssistant(page);
        if (source.conversation) {
          await sendMessage(page, "Check service access");
          await expect(page).toHaveURL(/c=nyxa-/);
        }

        if (destination.label === "Studio") {
          await openAccountMenu(page);
          await page.getByRole("menuitem", { name: "Open Studio", exact: true }).click();
        } else await page.getByRole("link", { name: destination.label }).click();

        await expectPathname(page, destination.pathname);
      });

      test(`mobile drawer: ${source.label} opens ${destination.label} on the first click`, async ({
        page,
      }) => {
        await page.setViewportSize({ width: 390, height: 844 });
        await openAssistant(page);
        if (source.conversation) {
          await sendMessage(page, "Check service access");
          await expect(page).toHaveURL(/c=nyxa-/);
        }
        await page.getByRole("button", { name: "Open chats" }).click();
        await expect(
          page.getByRole("button", { name: "Close chats" }).first(),
        ).toBeVisible();

        if (destination.label === "Studio") {
          await page.getByRole("button", { name: "Account menu", exact: true }).click();
          await page.getByRole("menuitem", { name: "Open Studio", exact: true }).click();
        } else await page.getByRole("link", { name: destination.label }).click();

        await expectPathname(page, destination.pathname);
        await expect(
          page.getByRole("button", { name: "Close chats" }),
        ).toHaveCount(0);
      });
    }
  }
});
