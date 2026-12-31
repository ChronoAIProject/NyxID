import { expect, test, type Locator, type Page } from "@playwright/test";
import { openAssistant, sendMessage, stopButton } from "./helpers";

// Headless Chromium hides every scrollbar unless told not to.
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

const sidebar = (page: Page) => page.locator('aside[data-tour="sidebar"]:visible');
const sidebarScroller = (page: Page) => sidebar(page).locator(".assistant-scroller");
const mainScroller = (page: Page) => page.getByRole("main").locator(".assistant-scroller");

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [] } }));
  await page.route("**/api/v1/triggers", (route) => route.fulfill({ json: { triggers: [] } }));
});

const middle = async (target: Locator) => {
  const box = (await target.boundingBox())!;
  return box.x + box.width / 2;
};

/** The bar's gutter and thumb as styled, and whether the content overflows. */
const bar = (scroller: Locator) => scroller.evaluate((element) => {
  const thumb = getComputedStyle(element, "::-webkit-scrollbar-thumb");
  return {
    gutter: (element as HTMLElement).offsetWidth - element.clientWidth,
    size: getComputedStyle(element, "::-webkit-scrollbar").width,
    thumb: `${thumb.backgroundColor} ${thumb.borderRightWidth}`,
    overflows: element.scrollHeight > element.clientHeight,
  };
});

/** How many rows of the bar's middle are painted unlike the gutter's edge, which is the thumb. */
async function paintedThumb(page: Page, scroller: Locator) {
  const box = (await scroller.boundingBox())!;
  const shot = await page.screenshot({ clip: { x: box.x + box.width - 8, y: box.y, width: 8, height: box.height } });
  return page.evaluate(async (png) => {
    const image = await createImageBitmap(await (await fetch(`data:image/png;base64,${png}`)).blob());
    const context = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
    context.drawImage(image, 0, 0);
    const { data } = context.getImageData(0, 0, image.width, image.height);
    const scale = image.width / 8;
    const at = (x: number, y: number) => [0, 1, 2].map((channel) => data[(y * image.width + Math.round(x * scale)) * 4 + channel]!);
    let rows = 0;
    for (let y = 0; y < image.height; y++) {
      const [thumb, edge] = [at(4, y), at(0.5, y)];
      if (Math.max(...thumb.map((value, channel) => Math.abs(value - edge[channel]!))) > 24) rows++;
    }
    return rows / scale;
  }, shot.toString("base64"));
}

for (const [label, height, gutter] of [["fits", 1150, 8], ["overflows", 420, 8], ["has no scrollbar gutter", 420, 0]] as const) {
  test(`the + menu stands under Hide sidebar at every width when the sidebar ${label}`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height });
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    if (!gutter) await page.addStyleTag({ content: ".assistant-scroller::-webkit-scrollbar { width: 0 !important; }" });
    await expect.poll(async () => (await bar(sidebarScroller(page))).gutter).toBe(gutter);
    const plus = page.getByRole("button", { name: "Create new agent", exact: true });
    const hide = page.getByRole("button", { name: "Hide sidebar", exact: true });
    const heading = sidebar(page).getByText("Personal agents", { exact: true });
    const handle = page.getByRole("separator", { name: "Resize sidebar" });
    expect((await bar(sidebarScroller(page))).overflows).toBe(height === 420);
    const left = (await heading.boundingBox())!.x;
    for (const key of [undefined, "Home", "End"]) {
      if (key) await handle.press(key);
      await expect.poll(async () => Math.abs(await middle(plus.locator("svg")) - await middle(hide.locator("svg")))).toBeLessThanOrEqual(0.5);
      expect((await heading.boundingBox())!.x).toBe(left);
      const box = (await plus.boundingBox())!;
      expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(24);
    }
    await plus.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("menu")).toBeVisible();
  });
}

for (const theme of ["light", "dark"] as const) {
  test(`every page and the sidebar show the same scrollbar while they overflow (${theme})`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 420 });
    await page.addInitScript((mode) => localStorage.setItem("nyxid.theme", JSON.stringify({ version: 2, state: { mode } })), theme);
    await openAssistant(page, { faults: { nyxagentEnabled: true } });
    const side = await bar(sidebarScroller(page));
    expect(side).toMatchObject({ gutter: 8, size: "8px", overflows: true });
    // With the pointer elsewhere the thumb is still there, clear of the fades at either end.
    await page.mouse.move(640, 5);
    expect(await paintedThumb(page, sidebarScroller(page))).toBeGreaterThan(28);
    expect(await paintedThumb(page, mainScroller(page))).toBeGreaterThan(28);
    expect(await bar(mainScroller(page))).toEqual(side);

    for (const name of ["Automations", "Machines", "Plugins", "Approvals"]) {
      await sidebar(page).getByRole("link", { name: new RegExp(`^${name}`) }).click();
      await expect(page).toHaveURL(new RegExp(`/assistant/${name.toLowerCase()}`));
      await expect.poll(async () => ({ ...await bar(mainScroller(page)), overflows: true })).toEqual(side);
    }
  });
}

test("a chat's scrollbar appears without moving its text, drags and stays when the pointer leaves", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await sendMessage(page, "List connected services");
  await expect(page.getByText("Your connected services are ready.")).toBeVisible();
  await expect(stopButton(page)).not.toBeVisible();
  const scroller = mainScroller(page);
  const text = page.getByText("Your connected services are ready.");
  const x = (await text.boundingBox())!.x;
  expect(await bar(scroller)).toMatchObject({ gutter: 8, overflows: false });
  expect(await paintedThumb(page, scroller)).toBe(0);

  await page.setViewportSize({ width: 1280, height: 330 });
  await expect.poll(async () => (await bar(scroller)).overflows).toBe(true);
  expect((await text.boundingBox())!.x).toBe(x);
  await scroller.evaluate((element) => { element.scrollTop = 0; });
  await page.mouse.move(640, 5);
  await expect.poll(() => paintedThumb(page, scroller)).toBeGreaterThan(28);

  const box = (await scroller.boundingBox())!;
  await page.mouse.move(box.x + box.width - 4, box.y + 12);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 4, box.y + 60, { steps: 4 });
  await page.mouse.up();
  expect(await scroller.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
});

test("the sidebar's scrollbar can be grabbed across its whole width, beside the resize handle", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 420 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  const scroller = sidebarScroller(page);
  const box = (await scroller.boundingBox())!;
  for (const inset of [1, 7]) {
    await scroller.evaluate((element) => { element.scrollTop = 0; });
    await page.mouse.move(box.x + box.width - inset, box.y + 12);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width - inset, box.y + 100, { steps: 4 });
    await page.mouse.up();
    expect(await scroller.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
  }
  const width = (await sidebar(page).boundingBox())!.width;
  await page.mouse.move(box.x + box.width + 4, box.y + 100);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width + 44, box.y + 100, { steps: 4 });
  await page.mouse.up();
  await expect.poll(async () => (await sidebar(page).boundingBox())!.width).toBe(width + 40);
});

test("on a phone the drawer's + stands under its close button and both scrollers match", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 480 });
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  const main = await bar(mainScroller(page));
  await page.getByRole("button", { name: "Open chats", exact: true }).click();
  expect(await bar(sidebarScroller(page))).toEqual({ ...main, overflows: expect.any(Boolean) });
  const plus = sidebar(page).getByRole("button", { name: "Create new agent", exact: true });
  const close = sidebar(page).getByRole("button", { name: "Close chats", exact: true });
  await expect.poll(async () => Math.abs(await middle(plus.locator("svg")) - await middle(close.locator("svg")))).toBeLessThanOrEqual(0.5);
  await sidebar(page).getByRole("button", { name: /^NyxBot —/ }).click();
  await expect(sidebar(page).getByRole("button", { name: "Back to workspace", exact: true })).toBeVisible();
  expect((await bar(sidebarScroller(page))).gutter).toBe(8);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});
