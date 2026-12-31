import { expect, test } from "@playwright/test";

// The update notice itself only shows in production builds; it tells pages how
// much room it takes at the bottom in `--update-notice-space`.
const NOTICE = 180;
for (const path of ["/login", "/terms", "/privacy"]) for (const width of [1440, 880, 390, 320]) {
  test(`legal links on ${path} end above the update notice at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 760 });
    await page.goto(path);
    const links = page.locator('a[href*="/terms"]:visible, a[href*="/privacy"]:visible');
    await expect(links.first()).toBeVisible();
    await page.evaluate((space) => document.documentElement.style.setProperty("--update-notice-space", `${space}px`), NOTICE);
    for (const name of [/^Terms/, /^Privacy/]) {
      const link = page.getByRole("link", { name }).last();
      await link.evaluate((element) => {
        // As far as the page and every scroller around the link can go.
        for (let parent: Element | null = element.parentElement; parent; parent = parent.parentElement) parent.scrollTop = parent.scrollHeight;
        window.scrollTo(0, document.documentElement.scrollHeight);
      });
      await expect.poll(async () => { const box = (await link.boundingBox())!; return box.y + box.height; }).toBeLessThanOrEqual(760 - NOTICE);
    }
  });
}
