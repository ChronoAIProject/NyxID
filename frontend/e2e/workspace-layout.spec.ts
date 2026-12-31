import { expect, test } from "@playwright/test";
import { billingApi } from "./billing-api-fixtures";
import { openAssistant } from "./helpers";
import { sectionAddress, settingsApi } from "./settings-clarity-fixtures";

test("workspace navigation stays mounted and themed across chats and pages", async ({ page }) => {
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  const sidebar = page.locator('[data-tour="sidebar"]');
  const nyxbot = sidebar.getByRole("button", { name: /^NyxBot —/ });
  await expect(nyxbot).toBeVisible();
  const learn = sidebar.getByRole("link", { name: "Learn" });
  const original = await learn.elementHandle();
  const theme = await page.evaluateHandle(() => {
    const changes: string[] = [];
    new MutationObserver(records => {
      for (const record of records) changes.push(record.oldValue ?? "");
    }).observe(document.documentElement, { attributeFilter: ["class"], attributeOldValue: true });
    return changes;
  });

  for (const name of ["Plugins", "Approvals", "Learn"]) {
    const link = sidebar.getByRole("link", { name });
    await link.click();
    await expect(link).toHaveAttribute("aria-current", "page");
    // The link is current as soon as it is pressed; wait for its page.
    await expect(page.getByRole("main").getByRole("heading", { level: 1 })).toBeVisible();
    await nyxbot.click();
    await expect(page.getByRole("button", { name: "Threads with NyxBot", exact: true })).toBeVisible();
    expect(await learn.evaluate((row, initial) => row === initial, original)).toBe(true);
    expect(await theme.evaluate(changes => changes.filter(value => !value.includes("assistant-display")))).toEqual([]);
  }
});

test("Studio settings and billing details fill the available page height", async ({ page }) => {
  await billingApi(page);
  await settingsApi(page, { billingAvailable: true });
  await page.goto("/settings");
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: 860 });
    for (const [path, section] of [["/settings", "sessions"], ["/billing", "billing/benefits"]] as const) {
      await sectionAddress(page, path, path === "/settings" ? { tab: section } : { section });
      const pane = page.locator(`[data-grouped-section="${section}"] [data-compact-scroll]`);
      await expect(pane).toBeVisible();
      const gap = await pane.evaluate(element => window.innerHeight - element.getBoundingClientRect().bottom);
      // Leave room for the page and detail padding, without scrolling the outer page.
      expect(gap).toBeGreaterThanOrEqual(0);
      expect(gap).toBeLessThan(64);
    }
  }
});

test("short Studio windows scroll the page before squeezing detail panes", async ({ page }) => {
  await billingApi(page);
  await settingsApi(page, { billingAvailable: true });
  await page.setViewportSize({ width: 1280, height: 520 });
  await page.goto("/settings?tab=sessions");
  for (const section of ["sessions", "billing/benefits"]) {
    if (section !== "sessions") await sectionAddress(page, "/billing", { section });
    const pane = page.locator(`[data-grouped-section="${section}"] [data-compact-scroll]`);
    await expect(pane).toBeVisible();
    expect(await pane.evaluate(element => element.clientHeight)).toBeGreaterThan(350);
    const main = page.getByRole("main");
    const header = main.locator("[data-page-header]");
    expect(await header.evaluate(element => element.scrollHeight - element.clientHeight)).toBeLessThanOrEqual(1);
    await main.evaluate(element => { element.scrollTop = element.scrollHeight; });
    expect(await main.evaluate(element => element.scrollTop)).toBeGreaterThan(0);
    await expect(pane).toBeInViewport({ ratio: 1 });
  }
});
