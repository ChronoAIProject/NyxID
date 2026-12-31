import { expect, test, type Locator, type Page } from "@playwright/test";
import { composerInput, openAccountMenu, openAssistant, selectAccountSection, sendMessage } from "./helpers";

test.beforeEach(async ({ page }) => {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
});

test.afterEach(async ({ page }, testInfo) => {
  if (testInfo.status !== testInfo.expectedStatus) await page.screenshot({ path: testInfo.outputPath("display-failure.png") });
});

async function openDisplay(page: Page) {
  await openAccountMenu(page);
  const menu = page.getByRole("menu");
  await expectContained(menu);
  const bounds = await menu.boundingBox();
  expect(bounds!.y).toBeGreaterThanOrEqual(0);
  expect(bounds!.y + bounds!.height).toBeLessThanOrEqual(page.viewportSize()!.height);
  await page.getByRole("menuitem", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Account Settings" });
  await selectAccountSection(page, "Display");
  return dialog;
}

async function chooseScale(dialog: Locator, label: string, value: number) {
  const slider = dialog.getByRole("slider", { name: label, exact: true });
  // This is a layout matrix, not a test of 150 native key repeats. Dispatch the
  // native range input event once; display-scale.spec covers real keyboard steps.
  await slider.evaluate((element, next) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(element, String(next));
    element.dispatchEvent(new Event("input", { bubbles: true }));
  }, value);
  await expect(slider).toHaveValue(String(value));
}

async function expectContained(element: Locator) {
  const bounds = await element.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    return {
      width: el.clientWidth,
      scrollWidth: el.scrollWidth,
      overflowing: Array.from(el.querySelectorAll("*")).filter((child) => child.getBoundingClientRect().right > rect.right + 1).slice(0, 8).map((child) => child.outerHTML.slice(0, 200)),
    };
  });
  expect(bounds.scrollWidth, JSON.stringify(bounds.overflowing)).toBeLessThanOrEqual(bounds.width + 1);
}

async function expectPaddedIcon(control: Locator, density: number, iconOnly = false) {
  const size = await control.evaluate((element) => {
    const style = getComputedStyle(element);
    const icon = element.querySelector("svg")!.getBoundingClientRect();
    return {
      font: parseFloat(style.fontSize),
      rootFont: parseFloat(getComputedStyle(document.documentElement).fontSize),
      icon: icon.width,
      width: element.clientWidth,
      height: element.clientHeight,
      horizontalPadding: parseFloat(style.paddingLeft),
      verticalPadding: parseFloat(style.paddingTop),
    };
  });
  expect(size.icon).toBeCloseTo(Math.max(0.75 * size.rootFont, 1.125 * size.font), 1);
  expect(size.horizontalPadding).toBeCloseTo(size.font * (iconOnly ? 0.5 : 0.75) * density, 1);
  expect(size.verticalPadding).toBeCloseTo(size.font * (iconOnly ? 0.5 : 0.375) * density, 1);
  expect(size.width).toBeGreaterThanOrEqual(size.icon + size.horizontalPadding * 2 - 1);
  expect(size.height).toBeGreaterThanOrEqual(size.icon + size.verticalPadding * 2 - 1);
}

for (const width of [320, 1280]) {
  for (const [textScale, spacing] of [[0.5, 2], [1, 1], [1.83, 0.83], [2, 0.5], [2, 2]]) {
    test(`display choices remain usable at ${width}px, text ${textScale}× and spacing ${spacing}×`, async ({ page }, testInfo) => {
      await page.setViewportSize({ width, height: 900 });
      await openAssistant(page, { faults: { nyxagentEnabled: true } });
      const message = `A readable message with a long identifier: ${"abcdefghij".repeat(35)}`;
      await sendMessage(page, message);
      await expect(page.getByText("Your connected services are ready.", { exact: false })).toBeVisible();
      await composerInput(page).fill(Array.from({ length: 8 }, (_, index) => `Draft line ${index + 1}`).join("\n"));

      const dialog = await openDisplay(page);
      await chooseScale(dialog, "Spacing", spacing);
      await chooseScale(dialog, "Text size", textScale);
      await expect(dialog.getByRole("slider", { name: "Text size", exact: true })).toHaveValue(String(textScale));
      await expectContained(dialog);
      const theme = dialog.getByRole("radiogroup", { name: "Theme", exact: true });
      for (const option of ["Dark", "Light", "System"]) {
        const button = theme.getByRole("radio", { name: option, exact: true });
        await button.click();
        await expect(button).toHaveAttribute("aria-checked", "true");
        const size = await button.evaluate((el) => ({ height: el.clientHeight, lineHeight: parseFloat(getComputedStyle(el).lineHeight) }));
        expect(size.height).toBeGreaterThanOrEqual(size.lineHeight);
        await expectPaddedIcon(button, spacing);
      }
      // The list beside the page when wide, the way back to it when narrow.
      const list = dialog.getByRole("navigation", { name: "Account Settings", exact: true });
      const wide = await list.isVisible();
      const way = wide ? list.getByRole("button", { name: "Display", exact: true }) : dialog.getByRole("button", { name: "Account Settings", exact: true });
      if (wide) await expect(way).toHaveAttribute("aria-current", "page");
      await way.scrollIntoViewIfNeeded();
      await expect(way).toBeInViewport({ ratio: 0.99 });
      await expectContained(way);
      await dialog.getByRole("button", { name: "Reset display settings" }).scrollIntoViewIfNeeded();
      await expectPaddedIcon(dialog.getByRole("button", { name: "Reset display settings" }), spacing);
      await expectPaddedIcon(dialog.getByRole("button", { name: "Close", exact: true }), spacing, true);
      if ((textScale === 2 && spacing === 0.5) || (width === 1280 && textScale === 1 && spacing === 1)) {
        const label = textScale === 1 ? "default-display" : "large-text-compact-spacing";
        const screenshot = testInfo.outputPath(`${label}.png`);
        await page.screenshot({ path: screenshot });
        await testInfo.attach(label, { path: screenshot, contentType: "image/png" });
      }
      await page.keyboard.press("Escape");

      const input = composerInput(page);
      await expect.poll(() => input.evaluate((el) => parseFloat(getComputedStyle(el).fontSize))).toBeCloseTo(13.6 * textScale, 2);
      await expect.poll(() => input.evaluate((el) => ({
        height: el.clientHeight,
        content: el.scrollHeight,
        overflow: getComputedStyle(el).overflowY,
      }))).toMatchObject({ overflow: "scroll" });
      const bubble = page.getByText(message, { exact: true });
      expect(await bubble.evaluate((el) => parseFloat(getComputedStyle(el).fontSize))).toBeCloseTo(13.6 * textScale, 2);
      await expectContained(bubble);
      await expectContained(page.getByRole("main"));
      const send = await page.getByRole("button", { name: "Send message", exact: true }).boundingBox();
      expect(send!.x).toBeGreaterThanOrEqual(0);
      expect(send!.x + send!.width).toBeLessThanOrEqual(width);
      expect(send!.y + send!.height).toBeLessThanOrEqual(900);
      await expectPaddedIcon(page.getByRole("button", { name: "Send message", exact: true }), spacing, true);

      await page.reload({ waitUntil: "domcontentloaded" });
      await composerInput(page).waitFor({ state: "visible" });
      await expect.poll(() => composerInput(page).evaluate((el) => parseFloat(getComputedStyle(el).fontSize))).toBeCloseTo(13.6 * textScale, 2);
      const reopened = await openDisplay(page);
      await expect(reopened.getByRole("slider", { name: "Text size", exact: true })).toHaveValue(String(textScale));
      await expect(reopened.getByRole("slider", { name: "Spacing", exact: true })).toHaveValue(String(spacing));
      await reopened.getByRole("button", { name: "Reset display settings" }).click();
      await expect(reopened.getByRole("slider", { name: "Text size", exact: true })).toHaveValue("1");
      await expect(reopened.getByRole("slider", { name: "Spacing", exact: true })).toHaveValue("1");
    });
  }
}
