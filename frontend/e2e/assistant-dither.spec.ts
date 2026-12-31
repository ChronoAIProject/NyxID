import { expect, test, type Page } from "@playwright/test";
import { openAssistant, sendMessage, stopButton } from "./helpers";

const HOME = "canvas[data-home-dither]";
const PAGE = "canvas[data-page-dither]";

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [], connections: [], next_cursor: null } }));
  await page.route("**/api/v1/triggers", (route) => route.fulfill({ json: { triggers: [] } }));
});

const sidebar = (page: Page) => page.locator('aside[data-tour="sidebar"]:visible');

/** Which pictures the document holds, and how the one there sits in the slab. */
const picture = (page: Page) => page.evaluate(() => {
  const art = [...document.querySelectorAll<HTMLCanvasElement>("canvas[data-home-dither], canvas[data-page-dither]")];
  const main = document.querySelector("main")!;
  const { data } = art[0]!.getContext("2d")!.getImageData(0, 0, art[0]!.width, art[0]!.height);
  let alpha = 0;
  for (let index = 3; index < data.length; index += 4) alpha += data[index]!;
  const slab = main.getBoundingClientRect(), box = art[0]!.getBoundingClientRect();
  return {
    kinds: art.map((canvas) => (canvas.hasAttribute("data-home-dither") ? "home" : "page")),
    inSlab: main.contains(art[0]!) && getComputedStyle(main).overflow === "hidden",
    covers: box.left <= slab.left + 1 && box.top <= slab.top + 1 && box.right >= slab.right - 1 && box.bottom >= slab.bottom - 1,
    inert: getComputedStyle(art[0]!).pointerEvents === "none",
    sideways: document.documentElement.scrollWidth - innerWidth,
    /** Average opacity over the page, before the night's 60%. */
    strength: alpha / 255 / (data.length / 4),
  };
});
const settled = { inSlab: true, covers: true, inert: true, sideways: 0 };

test("every page has one picture in its slab, quieter than Home's", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 860 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect(page.locator(HOME)).toHaveCount(1);
  const home = await picture(page);
  expect(home).toMatchObject({ kinds: ["home"], ...settled });

  const quieter = async () => {
    await expect(page.locator(PAGE)).toHaveCount(1);
    await expect(page.locator(HOME)).toHaveCount(0);
    const now = await picture(page);
    expect(now).toMatchObject({ kinds: ["page"], ...settled });
    expect(now.strength).toBeGreaterThan(0.005);
    expect(now.strength).toBeLessThan(home.strength * 0.7);
  };
  await sendMessage(page, "List connected services");
  await expect(stopButton(page)).toHaveCount(0, { timeout: 15_000 });
  await quieter();

  const title = page.getByRole("main").getByRole("heading").first();
  for (const name of ["Learn", "Automations", "Machines", "Plugins", "Approvals"]) {
    const before = await title.innerText();
    await sidebar(page).getByRole("link", { name: new RegExp(`^${name}`) }).click();
    await expect(page).toHaveURL(new RegExp(`/assistant/${name.toLowerCase()}`));
    await expect(title).not.toHaveText(before);
    await quieter();
  }

  await sidebar(page).getByRole("button", { name: "Create new agent" }).click();
  await page.getByRole("menuitem", { name: "Personal crew", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New crew" });
  await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("Launch");
  await dialog.getByRole("checkbox", { name: /researcher/ }).click();
  await expect(dialog.locator(`${HOME}, ${PAGE}`)).toHaveCount(0);
  await dialog.getByRole("button", { name: "Create crew" }).click();
  await expect(page).toHaveURL(/g=nyxg-/);
  await expect(page.getByRole("heading", { name: "Launch", exact: true })).toBeVisible();
  await quieter();
  await expect(sidebar(page).locator(`${HOME}, ${PAGE}`)).toHaveCount(0);

  await page.getByRole("button", { name: "New chat", exact: true }).click();
  await expect(page.locator(HOME)).toHaveCount(1);
  await expect(page.locator(PAGE)).toHaveCount(0);
});

for (const colorScheme of ["light", "dark"] as const) {
  test(`a phone shows the picture, ${colorScheme}; it drifts, holds still with reduced motion and leaves forced colours`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 810 });
    await page.emulateMedia({ colorScheme });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await sendMessage(page, "List connected services");
    await expect(stopButton(page)).toHaveCount(0, { timeout: 15_000 });
    const art = page.locator(PAGE);
    await expect(art).toHaveCount(1);
    expect(await picture(page)).toMatchObject({ kinds: ["page"], ...settled });
    expect((await picture(page)).strength).toBeGreaterThan(0.005);
    await expect(art).toHaveCSS("opacity", colorScheme === "dark" ? "0.6" : "1");

    const frame = () => art.evaluate((canvas: HTMLCanvasElement) => canvas.toDataURL());
    const first = await frame();
    await expect.poll(frame).not.toBe(first);
    await page.emulateMedia({ colorScheme, reducedMotion: "reduce" });
    // The setting reaches the page, then two reads a second apart match.
    await page.waitForTimeout(300);
    const still = await frame();
    await page.waitForTimeout(1000);
    expect(await frame()).toBe(still);
    await page.emulateMedia({ colorScheme, forcedColors: "active" });
    await expect(art).toBeHidden();
  });
}

interface Line { text: string; need: number; color: number[]; box: { x: number; y: number; width: number; height: number } }

/** The least contrast between each visible line of text in the slab and any pixel behind it, lowest first. */
async function contrasts(page: Page) {
  const lines = await page.evaluate(() => {
    const ink = new OffscreenCanvas(1, 1).getContext("2d", { willReadFrequently: true })!;
    const rgba = (color: string) => {
      ink.clearRect(0, 0, 1, 1);
      ink.fillStyle = color;
      ink.fillRect(0, 0, 1, 1);
      return [...ink.getImageData(0, 0, 1, 1).data];
    };
    const found: Line[] = [];
    const add = (element: Element, style: CSSStyleDeclaration, text: string, rects: Iterable<DOMRect>) => {
      if (element.closest("[disabled], [data-agent-avatar], .sr-only") || !element.checkVisibility({ opacityProperty: true, visibilityProperty: true })) return;
      const color = rgba(style.color);
      for (let up: Element | null = element; up; up = up.parentElement) color[3]! *= Number(getComputedStyle(up).opacity);
      const size = parseFloat(style.fontSize);
      for (const { x, y, width, height } of rects) {
        // Only what is on top there: not text scrolled under the composer or out of view.
        const top = document.elementFromPoint(x + width / 2, y + height / 2);
        if (width < 2 || !top || !(element.contains(top) || top.contains(element))) continue;
        found.push({ text: text.slice(0, 40), need: size >= 24 || (size >= 18.66 && Number(style.fontWeight) >= 700) ? 3 : 4.5, color, box: { x, y, width, height } });
      }
    };
    const main = document.querySelector("main")!;
    const walk = document.createTreeWalker(main, NodeFilter.SHOW_TEXT);
    for (let node = walk.nextNode(); node; node = walk.nextNode()) {
      if (!node.textContent!.trim()) continue;
      const range = document.createRange();
      range.selectNodeContents(node);
      add(node.parentElement!, getComputedStyle(node.parentElement!), node.textContent!.trim(), range.getClientRects());
    }
    for (const element of main.querySelectorAll("[data-placeholder]")) {
      add(element, getComputedStyle(element, "::before"), element.getAttribute("data-placeholder")!, [element.getBoundingClientRect()]);
    }
    return found;
  });
  // The canvas takes its violet from `color` too, so it keeps it.
  const hide = await page.addStyleTag({ content: "main :not(canvas), main :not(canvas)::before, main :not(canvas)::after { color: transparent !important; }" });
  const shot = await page.screenshot({ scale: "css" });
  await hide.evaluate((element) => (element as Element).remove());
  return page.evaluate(async ({ png, lines }) => {
    const image = await createImageBitmap(await (await fetch(`data:image/png;base64,${png}`)).blob());
    const context = new OffscreenCanvas(image.width, image.height).getContext("2d", { willReadFrequently: true })!;
    context.drawImage(image, 0, 0);
    const luminance = (rgb: number[]) => rgb.reduce((sum, value, index) => {
      const part = value / 255;
      return sum + [0.2126, 0.7152, 0.0722][index]! * (part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4);
    }, 0);
    return lines.map(({ text, need, color, box }) => {
      const { data } = context.getImageData(Math.round(box.x), Math.round(box.y), Math.max(1, Math.round(box.width)), Math.max(1, Math.round(box.height)));
      const alpha = color[3]! / 255;
      let least = Infinity;
      for (let index = 0; index < data.length; index += 4) {
        const behind = [data[index]!, data[index + 1]!, data[index + 2]!];
        const [light, dark] = [luminance(behind), luminance(behind.map((value, channel) => value + (color[channel]! - value) * alpha))].sort((a, b) => b - a);
        least = Math.min(least, (light! + 0.05) / (dark! + 0.05));
      }
      return { text, need, ratio: Math.round(least * 100) / 100 };
    }).sort((a, b) => a.ratio / a.need - b.ratio / b.need);
  }, { png: shot.toString("base64"), lines });
}

for (const colorScheme of ["light", "dark"] as const) for (const [width, height] of [[1280, 860], [390, 810]] as const) {
  test(`text stays readable while Home's main glow circles it, ${colorScheme} at ${width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width, height });
    await page.emulateMedia({ colorScheme });
    // The pictures follow the window's clock, so moving it samples the turn.
    await page.clock.install();
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    await expect(page.locator(HOME)).toHaveCount(1);
    // Text must not be caught fading back after a reading hid it.
    await page.addStyleTag({ content: "main *, main *::before, main *::after { transition: none !important; }" });
    const glow = page.locator("[data-home-glow]");
    const readable = async (where: string) => {
      const measured = await contrasts(page);
      await testInfo.attach(where, { body: JSON.stringify(measured, null, 1), contentType: "application/json" });
      expect(measured.length).toBeGreaterThan(3);
      expect(measured.filter(({ ratio, need }) => ratio < need), where).toEqual([]);
    };
    const places = new Set<string>();
    for (const turn of ["first", "second", "third", "last"]) {
      places.add(await glow.evaluate((element: HTMLElement) => element.style.transform));
      await readable(`Home, ${turn} quarter`);
      await page.clock.fastForward(27_500);
      await expect.poll(() => glow.evaluate((element: HTMLElement) => element.style.transform)).not.toBe([...places].at(-1));
    }
    expect(places.size).toBe(4);
    await sendMessage(page, "List connected services");
    await expect(stopButton(page)).toHaveCount(0, { timeout: 15_000 });
    await expect(page.locator(PAGE)).toHaveCount(1);
    await readable("chat");
  });
}
