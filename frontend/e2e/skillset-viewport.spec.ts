import { writeFileSync } from "node:fs";
import { expect, test, type Page, type TestInfo, type Locator } from "@playwright/test";
import { composerInput, sendButton } from "./helpers";
import { claims, fixture, threadId } from "./support/skill-template";

// Controlled HTTP fixtures exercise browser layout, never live Ornn/model acceptance.
const diagnostic = process.env.NYXID_VIEWPORT_DIAGNOSTIC === "1";
const details = Array.from({ length: 8 }, (_, i) => `## ${i ? `Review section ${i + 1}` : "Details"}\n\n${"Keep each claim grounded in the supplied source. Record uncertainty and missing inputs, distinguish observations from suggestions, and retain the complete author-written procedure for the reader. ".repeat(3)}`).join("\n\n") + "\n\n## Delivery\nKeep this final author section visible.";
test.describe.configure({ timeout: 90_000 });

async function geometry(page: Page) {
  return page.evaluate(() => {
    const rect = (e: Element | null) => e?.getBoundingClientRect().toJSON() ?? null;
    const measure = (e: Element) => ({ tag: e.tagName, class: e.className, rect: rect(e), scrollHeight: e.scrollHeight, clientHeight: e.clientHeight, scrollWidth: e.scrollWidth, clientWidth: e.clientWidth, scrollTop: e.scrollTop, overflowY: getComputedStyle(e).overflowY });
    const ancestors = [];
    for (let e = document.querySelector('[aria-label="Skillset overview"]'); e; e = e.parentElement) ancestors.push(measure(e));
    const transcript = document.querySelector("[data-chat-transcript]");
    return { viewport: { width: innerWidth, height: innerHeight }, document: measure(document.scrollingElement!), ancestors,
      scrollOwners: ancestors.filter(e => /^(auto|scroll)$/.test(e.overflowY) && e.scrollHeight > e.clientHeight + 1),
      start: rect([...document.querySelectorAll("button")].find(e => /^(Load & start|Start)$/.test(e.textContent ?? "")) ?? null),
      composer: rect(document.querySelector("[data-composer-dock]")), summary: rect(document.querySelector("details summary")), transcript: transcript ? measure(transcript) : null };
  });
}
async function capture(page: Page, info: TestInfo, label: string) {
  const path = info.outputPath(label + ".json");
  writeFileSync(path, JSON.stringify(await geometry(page), null, 2));
  await info.attach(label + "-geometry", { path, contentType: "application/json" });
  await page.screenshot({ path: info.outputPath(label + ".png"), fullPage: false });
}
async function geometrySettles(page: Page) {
  let previous = "";
  let stableFrames = 0;
  await expect.poll(async () => {
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    const measured = await geometry(page);
    const current = JSON.stringify({
      start: measured.start, summary: measured.summary, composer: measured.composer,
      owners: measured.scrollOwners, transcript: measured.transcript,
    });
    stableFrames = current === previous ? stableFrames + 1 : 0;
    previous = current;
    return stableFrames;
  }, { message: "scroll and overview geometry settles", timeout: 5000, intervals: [16, 32, 50] }).toBeGreaterThanOrEqual(3);
}
async function wheel(page: Page, delta: number) {
  await page.mouse.move(Math.min(page.viewportSize()!.width - 30, 900), 300);
  for (let i = 0; i < 5; i++) await page.mouse.wheel(0, delta);
  await geometrySettles(page);
}
async function wheelTo(page: Page, target: Locator) {
  await page.mouse.move(Math.min(page.viewportSize()!.width - 30, 900), 300);
  for (let i = 0; i < 6; i++) {
    const box = await target.boundingBox();
    if (!box) throw new Error("Overview end is missing");
    const delta = box.y + box.height - page.viewportSize()!.height * 0.6;
    if (Math.abs(delta) < 20) break;
    await page.mouse.wheel(0, delta);
    await geometrySettles(page);
  }
}
async function touchScroll(page: Page) {
  const session = await page.context().newCDPSession(page);
  await session.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 1 });
  await session.send("Input.synthesizeScrollGesture", { x: 200, y: 600, yDistance: -500, gestureSourceType: "touch", speed: 800 });
  await session.detach();
}
async function shellFits(page: Page, composer = false) {
  const v = await geometry(page);
  expect(v.document.scrollHeight).toBeLessThanOrEqual(v.viewport.height + 1);
  expect(v.document.scrollWidth).toBeLessThanOrEqual(v.viewport.width + 1);
  expect(v.document.scrollTop).toBe(0);
  if (composer) { expect(v.composer).not.toBeNull(); expect(v.composer!.top).toBeGreaterThanOrEqual(0); expect(v.composer!.bottom).toBeLessThanOrEqual(v.viewport.height + 1); }
}
for (const historyCount of [0, 40]) for (const viewport of [{ width: 1440, height: 900 }, { width: 1280, height: 800 }, { width: 390, height: 844 }]) {
  test(`${historyCount ? "windowed" : "short"} long skillset keeps controls and transcript reachable at ${viewport.width}x${viewport.height}`, async ({ page }, info) => {
    await page.setViewportSize(viewport);
    const state = await fixture(page, { skillset: true, overviewDetails: details, historyCount });
    await page.goto(`/assistant?skill=${claims.slug}&from=learn`);
    const overview = page.getByRole("region", { name: "Skillset overview", exact: true });
    await expect(overview.getByRole("heading", { name: "Members", exact: true })).toBeAttached();
    if (viewport.width >= 768) {
      await expect(page.getByRole("link", { name: "Learn", exact: true })).toHaveAttribute("aria-current", "page");
      await expect(page.getByRole("button", { name: "New chat", exact: true })).not.toHaveAttribute("aria-current", "page");
    }
    await capture(page, info, "prestart-top");
    if (viewport.width === 1440 && !diagnostic) {
      const before = (await geometry(page)).scrollOwners[0]?.scrollTop ?? 0;
      await page.mouse.move(viewport.width - 30, 300);
      await page.mouse.wheel(0, 500);
      await expect.poll(async () => (await geometry(page)).scrollOwners[0]?.scrollTop ?? 0,
        { message: "right gutter wheel scrolls the full-width overview owner" }).toBeGreaterThan(before);
      await geometrySettles(page);
      await capture(page, info, "prestart-gutter-wheel");
    }
    if (viewport.width === 390 && !diagnostic) {
      await touchScroll(page); await capture(page, info, "prestart-touch");
      expect((await geometry(page)).scrollOwners.some(owner => owner.scrollTop > 0)).toBe(true);
    }
    await wheel(page, 1400); await capture(page, info, "prestart-end");
    const start = page.getByRole("button", { name: "Load & start", exact: true });
    const back = page.getByRole("link", { name: "Back", exact: true });
    if (!diagnostic) {
      await expect(start).toBeInViewport(); await expect(back).toBeInViewport();
      await expect(overview.getByText("1 transitive dependency", { exact: true })).toBeInViewport();
      expect((await geometry(page)).scrollOwners).toHaveLength(1); await shellFits(page);
      await back.focus(); await expect(back).toBeInViewport();
    }
    expect(state.attachments()).toBe(0); expect(state.launches).toHaveLength(0);
    await start.focus(); await capture(page, info, "prestart-focused-start"); await start.press("Enter");
    await expect(page).toHaveURL(new RegExp(`c=${threadId}`));
    const reply = page.getByText("Please share the source for this fixture workflow.");
    await expect(reply).toBeVisible(); await capture(page, info, "chat-collapsed");
    const summary = page.locator("details summary").filter({ hasText: "Workflow overview" });
    await summary.click(); await expect(overview.getByRole("heading", { name: "Members", exact: true })).toBeAttached();
    await geometrySettles(page); await capture(page, info, "chat-expanded");
    if (!diagnostic) { await expect(summary).toBeInViewport(); await shellFits(page, true); }
    await wheel(page, -1400); await capture(page, info, "chat-overview-top");
    if (!diagnostic) await expect(overview.getByRole("heading", { name: "Audit research claims", exact: true })).toBeInViewport();
    await summary.focus(); await page.keyboard.press("PageDown");
    const end = overview.getByText("1 transitive dependency", { exact: true });
    await wheelTo(page, end); await capture(page, info, "chat-overview-end");
    if (!diagnostic) {
      await expect(overview.getByText("1 transitive dependency", { exact: true })).toBeInViewport();
      expect((await geometry(page)).scrollOwners).toHaveLength(1); await shellFits(page, true);
    }
    await composerInput(page).focus(); if (!diagnostic) await shellFits(page, true);
    await composerInput(page).fill("Viewport fixture input stays usable after reading the complete overview.");
    await sendButton(page).click(); await expect(page.getByText("Fixture delivered review.")).toBeVisible();
    if (!diagnostic) await expect(page.getByText("Fixture delivered review.")).toBeInViewport();
    await wheel(page, -10000); await summary.click(); await capture(page, info, "chat-recollapsed");
    if (historyCount) await wheel(page, 10000);
    if (!diagnostic) {
      await expect(page.getByText("Fixture delivered review.")).toBeInViewport(); await shellFits(page, true);
      if (historyCount) expect(await page.locator("[data-chat-message-index]").count()).toBeLessThan(historyCount);
    }
    await page.reload(); await expect(page.getByText("Fixture delivered review.")).toBeVisible();
    await summary.click(); await expect(overview).toBeVisible(); await wheel(page, 1400); await capture(page, info, "chat-reloaded-end");
    if (!diagnostic) await shellFits(page, true);
    expect(state.attachments()).toBe(1); expect(state.launches).toHaveLength(1); expect(state.turns).toHaveLength(1);
  });
}
