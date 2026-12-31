import { expect, test, type Locator, type Page } from "@playwright/test";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { openAssistant } from "./helpers";

async function revealNavigation(page: Page, assistant: boolean) {
  // URL commitment precedes onResolved, which dismisses the mobile drawer.
  // Reopen only after that event rather than racing it with a second click.
  await expect.poll(() => page.evaluate(() => {
    const app = (window as { __nyxApp?: { router: { state: { status: string; resolvedLocation?: { href: string }; location: { href: string } } } } }).__nyxApp;
    return !!app && app.router.state.status === "idle" && app.router.state.resolvedLocation?.href === app.router.state.location.href;
  })).toBe(true);
  const toggle = page.getByRole("button", { name: assistant ? "Open chats" : "Open menu", exact: true });
  if (page.viewportSize()!.width < 768) await toggle.click();
}
async function installWorkspaceFixtures(page: Page) {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", route => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", route => route.fulfill({ json: { sessions: [] } }));
  await page.route("**/api/v1/triggers", route => route.fulfill({ json: { triggers: [] } }));
  await page.route("**/api/v1/machines/updates", route => route.fulfill({ json: [] }));
  await page.route("**/api/v1/service-pools", route => route.fulfill({ json: { pools: [] } }));
  await page.route("**/api/v1/service-preferences", route => route.fulfill({ status: 404, json: { message: "No saved ordering" } }));
}
async function alignment(rows: Locator) {
  return rows.evaluateAll(rows => rows.map(row => {
    const icon = row.querySelector(":scope > svg")!.getBoundingClientRect();
    const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    let label: Text | undefined;
    while (walker.nextNode()) if (walker.currentNode.textContent?.trim()) { label = walker.currentNode as Text; break; }
    const range = document.createRange();
    range.selectNodeContents(label!);
    const box = row.getBoundingClientRect();
    return { name: label!.textContent!.trim(), iconX: icon.x, labelX: range.getBoundingClientRect().x, iconWidth: icon.width, top: box.top, bottom: box.bottom };
  }));
}
const restFrame = (glyph: Locator) => glyph.evaluate(element => element.innerHTML);

for (const theme of ["light", "dark"] as const) {
  for (const mode of ["expanded", "rail", "mobile"] as const) test(`workspace icons hold still while rows open by pointer and keyboard (${theme}, ${mode})`, async ({ browser }) => {
    const context = await browser.newContext({ viewport: { width: mode === "mobile" ? 390 : 1440, height: 1000 }, hasTouch: mode === "mobile", isMobile: mode === "mobile", reducedMotion: "no-preference" });
    const page = await context.newPage(), errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installWorkspaceFixtures(page);
    await page.addInitScript(theme => { localStorage.setItem("nyxid.theme", JSON.stringify({ state: { mode: theme, motion: "system" }, version: 2 })); }, theme);
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    if (mode === "rail") await page.getByRole("button", { name: "Hide sidebar", exact: true }).click();
    await revealNavigation(page, true);
    const scope = mode === "rail" ? page.getByRole("navigation", { name: "Workspace and agents", exact: true }) : page.locator('aside[data-tour="sidebar"]:visible');
    const newChat = scope.getByRole("button", { name: "New chat", exact: true });
    for (const activate of ["pointer", "Enter"] as const) {
      for (const name of ["plugins", "approvals", "automations", "machines"]) {
        const glyph = scope.locator(`svg[data-nav-glyph="${name}"]`);
        const row = glyph.locator("..");
        const rest = await restFrame(glyph);
        await row.hover();
        await row.focus();
        if (activate === "Enter") await row.press("Enter"); else if (mode === "mobile") await row.tap(); else await row.click();
        await expect(page).toHaveURL(new RegExp(`/assistant/${name}(?:\\?|$)`));
        await revealNavigation(page, true);
        await expect(row).toHaveAttribute("aria-current", "page");
        expect(await restFrame(glyph)).toBe(rest);
        expect(await glyph.evaluate(element => element.getAnimations({ subtree: true }).length)).toBe(0);
        if (process.env.NYX_REVIEW_SHOTS) {
          await mkdir(process.env.NYX_REVIEW_SHOTS, { recursive: true });
          await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, `${theme}-${mode}-${name}-open.png`) });
        }
      }
      // New chat is Home, from any page and again from Home itself.
      for (let again = 0; again < 2; again++) {
        if (activate === "Enter") await newChat.press("Enter"); else if (mode === "mobile") await newChat.tap(); else await newChat.click();
        await expect(page).toHaveURL(/\/assistant(?:\?|$)/);
        await expect(page.locator("[data-home-composer-slot] [data-composer-textbox]")).toBeFocused();
        await revealNavigation(page, true);
        await expect(newChat).toHaveAttribute("aria-current", "page");
      }
    }
    expect(errors).toEqual([]);
    await context.close();
  });

  for (const width of [1440, 390]) for (const scale of [0.5, 1, 1.5, 2]) for (const density of [1, 1.4]) test(`all workspace nav rows align (${theme}, ${width}, text ${scale}×, spacing ${density}×)`, async ({ browser }) => {
    const context = await browser.newContext({ viewport: { width, height: 1000 }, isMobile: width === 390, hasTouch: width === 390, reducedMotion: "reduce" });
    const page = await context.newPage();
    await installWorkspaceFixtures(page);
    await page.addInitScript(({ theme, scale, density }) => { localStorage.setItem("nyxid.theme", JSON.stringify({ state: { mode: theme, textScale: scale, density, motion: "reduce" }, version: 2 })); }, { theme, scale, density });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await revealNavigation(page, true);
    const rows = page.locator('aside[data-tour="sidebar"]:visible a[href="/assistant/plugins"]').locator("..").locator(":scope > *");
    await expect(rows.first()).toBeVisible();
    const assistant = await alignment(rows);
    expect(assistant.map(row => row.name)).toEqual(["New chat", "Learn", "Automations", "Machines", "Plugins", "Approvals"]);
    // The rows sit evenly under each other and never overlap, at any text size or spacing.
    const gaps = assistant.slice(1).map((row, i) => row.top - assistant[i]!.bottom);
    for (const gap of gaps) {
      expect(gap).toBeGreaterThanOrEqual(-0.1);
      expect(gap).toBeCloseTo(gaps[0]!, 1);
    }
    for (const row of assistant) {
      expect(row.iconX, row.name).toBeCloseTo(assistant[0]!.iconX, 1);
      expect(row.labelX, row.name).toBeCloseTo(assistant[0]!.labelX, 1);
      expect(row.iconWidth, row.name).toBeCloseTo(assistant[0]!.iconWidth, 1);
    }
    if (process.env.NYX_REVIEW_SHOTS && [1, 2].includes(scale) && density === 1.4) await page.screenshot({ path: join(process.env.NYX_REVIEW_SHOTS, `${theme}-${width}-${scale}-workspace-alignment.png`) });
    await page.goto("/keys?mock=1");
    await revealNavigation(page, false);
    const studioRows = page.locator('.shell-nav-stack:visible').first().locator(':scope > .shell-nav-item');
    const studio = await alignment(studioRows);
    expect(studio.length).toBeGreaterThan(1);
    for (const row of studio) {
      expect(row.iconX, row.name).toBeCloseTo(studio[0]!.iconX, 1);
      expect(row.labelX, row.name).toBeCloseTo(studio[0]!.labelX, 1);
      expect(row.iconWidth, row.name).toBeCloseTo(studio[0]!.iconWidth, 1);
    }
    if (process.env.NYX_REVIEW_SHOTS) await writeFile(join(process.env.NYX_REVIEW_SHOTS, `${theme}-${width}-${scale}-${density}-workspace-alignment.json`), JSON.stringify({ assistant, studio }, null, 2));
    await context.close();
  });
}
