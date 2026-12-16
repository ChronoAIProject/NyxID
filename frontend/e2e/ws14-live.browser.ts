// Invoked by the ignored Rust live-stack tests. Every application request uses
// the compiled server's production routers; this driver installs no HTTP mocks.
import { chromium, expect, type Locator } from "@playwright/test";
import fs from "node:fs/promises";
import path from "node:path";

const info = JSON.parse(process.env.WS14_LIVE_INFO!);
const browser = await chromium.launch();
const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
// Seed both cookies issued by a browser login; identity still comes from the
// real HttpOnly session and the live /users/me check below.
await context.addCookies([
  { name: "nyx_session", value: process.env.WS14_LIVE_SESSION!, url: info.base, httpOnly: true, sameSite: "Lax" },
  { name: "nyxid_app_hint", value: "1", url: info.base, sameSite: "Lax" },
]);
const page = await context.newPage();
async function openJourneyPage(pathname: string, ready: Locator) {
  await page.goto(`${info.base}${pathname}`);
  const skip = page.getByRole("button", { name: "Skip for now", exact: true });
  await expect.poll(async () => await skip.isVisible() || await ready.isVisible(), { timeout: 30_000 }).toBe(true);
  if (await skip.isVisible()) await skip.click();
  await expect(ready).toBeVisible({ timeout: 30_000 });
}
const requests: { method: string; path: string }[] = [];
page.on("request", (request) => {
  const url = new URL(request.url());
  if (url.origin === info.base) requests.push({ method: request.method(), path: url.pathname });
});
const evidence: Record<string, unknown> = { case: info.case, browserRequestInterception: false };
try {
  const profile = await context.request.get(`${info.base}/api/v1/users/me`);
  expect(profile.status(), `live session profile: ${await profile.text()}`).toBe(200);
  if (info.case === "web-sheets") {
    const composer = page.locator("[data-composer-textbox]");
    await openJourneyPage("/assistant", composer);
    await composer.fill("WS14 web task: delegate to sheetwriter, set Acceptance!A1 to 42, independently read it, and report here.");
    await composer.press("Enter");
    await expect(page).toHaveURL(/c=nyxa-/, { timeout: 30_000 });
    const original = new URL(page.url()).searchParams.get("c")!;
    // The assigning NyxBot runs in Full access; its specialist has Ask every time.
    await expect.poll(async () => {
      const r = await context.request.get(`${info.base}/api/v1/assistant/nyxagent/conversations/${info.specialist}`);
      const v = await r.json();
      return JSON.stringify(v).includes("sheetwriter");
    }, { timeout: 30_000 }).toBe(true);
    await page.goto(`${info.base}/assistant?c=${info.specialist}`);
    const allow = page.getByRole("main").getByRole("button", { name: "Allow", exact: true });
    await expect(allow).toHaveCount(1, { timeout: 30_000 });
    await allow.click();
    // A separate legacy service approval is raised by the continued model call.
    const approveWrite = page.getByRole("main").getByRole("button", { name: "Approve", exact: true });
    await expect(approveWrite).toHaveCount(1, { timeout: 30_000 });
    const writeCard = page.locator("section").filter({
      has: page.getByRole("button", { name: "Approve", exact: true }),
    }).last();
    await expect(writeCard.locator("details")).toHaveCount(1);
    await expect(writeCard.locator("details")).not.toHaveAttribute("open");
    await expect(writeCard.getByRole("heading")).toContainText(/spreadsheet|values|Sheets/i);
    await approveWrite.click();
    await expect(page.getByText("Acceptance!A1 independently reads 42", { exact: true })).toBeVisible({ timeout: 45_000 });
    await expect(page.getByRole("main").getByRole("button", { name: /^(Allow|Deny|Approve(?: and send)?|Reject)$/ })).toHaveCount(0);
    await expect(page.getByText("Waiting for the server", { exact: true })).toHaveCount(0);
    const history = await context.request.get(`${info.base}/api/v1/assistant/nyxagent/conversations/${info.specialist}`);
    const rows = await history.json();
    const elapsed = rows.approval_history.filter((row: { status: string; expires_at: string }) => row.status === "pending" && Date.parse(row.expires_at) <= Date.now());
    // The unlinked elapsed sibling remains in DB history without creating a
    // pending-tail card. Linked expired decisions have separate UI regressions.
    expect(elapsed.length).toBeGreaterThan(0);
    await page.screenshot({ path: path.join(info.evidence, "web-sheets-specialist-settled.png"), fullPage: true });
    await page.goto(`${info.base}/assistant?c=${original}`);
    await expect(page.getByText("NyxBot confirmed Acceptance!A1 = 42", { exact: true })).toBeVisible({ timeout: 45_000 });
    await page.screenshot({ path: path.join(info.evidence, "web-sheets-original-nxybot-reply.png"), fullPage: true });
    const actionDecisions = requests.filter((request) => request.method === "POST" && /\/acknowledgements\//.test(request.path));
    const writeDecisions = requests.filter((request) => request.method === "POST" && /\/approvals\/requests\/[^/]+\/decide$/.test(request.path));
    expect(actionDecisions).toHaveLength(1);
    expect(writeDecisions).toHaveLength(1);
    Object.assign(evidence, { originalConversation: original, specialist: info.specialist, confirmedValue: 42, remainingPendingDecisionButtons: 0, elapsedDatabasePendingRows: elapsed.length, actionDecisionPosts: actionDecisions.length, writeDecisionPosts: writeDecisions.length });
  } else if (info.case === "owner-chat-review") {
    const decisionRequests: string[] = [];
    page.on("request", (request) => {
      if (request.method() === "POST" && /\/approvals\/requests\/[^/]+\/(decide|execution-decision)(?:[/?]|$)/.test(request.url())) decisionRequests.push(request.url());
    });
    for (const viewport of [{ width: 1280, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(viewport);
      await openJourneyPage("/approvals/history", page.getByText("Decide in the original owner chat", { exact: true }).filter({ visible: true }).first());
      const exactReview = page.locator(`a[href*="card=${info.request}"]:visible`).filter({ hasText: "Review" }).first();
      await expect(exactReview).toBeVisible();
      await expect(exactReview).toHaveAttribute("href", info.reviewPath);
      await page.screenshot({ path: path.join(info.evidence, `owner-chat-history-${viewport.width}.png`), fullPage: true });
      await exactReview.click();
      await expect(page).toHaveURL(new RegExp(`card=${info.request}`));
      await page.goto(`${info.base}${info.ownerReviewPath}`);
      await expect(page.getByText(/original owner chat|original private chat/).filter({ visible: true }).first()).toBeVisible({ timeout: 30_000 });
      const ownerReview = page.locator("section").filter({
        has: page.getByRole("heading", { name: "Decide in the original owner chat", exact: true }),
      }).last();
      await expect(ownerReview.locator("p").first()).toContainText(/Update/i);
      await expect(ownerReview.locator("details")).toHaveCount(1);
      await expect(ownerReview.locator("details")).not.toHaveAttribute("open");
      await expect(page.getByRole("main").getByRole("button", { name: /^(Allow|Deny|Approve(?: and send)?|Reject)$/ })).toHaveCount(0);
      await page.screenshot({ path: path.join(info.evidence, `owner-chat-exact-review-${viewport.width}.png`), fullPage: true });
    }
    expect(decisionRequests).toEqual([]);
    Object.assign(evidence, { viewports: ["1280x900", "390x844"], exactReviewPath: info.reviewPath, interactiveWebDecisions: 0, webDecisionPosts: decisionRequests.length });
  } else if (info.case === "fallback-settlement") {
    const approvals = await context.newPage();
    await openJourneyPage(`/assistant?c=${info.specialist}&card=${info.request}`, page.getByText("Decide in the original owner chat").filter({ visible: true }).first());
    await approvals.goto(`${info.base}/assistant/approvals`);
    const selectedReview = approvals.locator(`[data-request-id="${info.request}"]`);
    await selectedReview.click();
    await expect(selectedReview).toHaveAttribute("aria-selected", "true");
    await expect(approvals.getByText("Decide in the original owner chat").filter({ visible: true }).first()).toBeVisible({ timeout: 30_000 });
    // An independent real SSE reader records bytes without intercepting the
    // app's own connection or its history/list refreshes.
    await page.evaluate(() => {
      const observed = window as typeof window & { ws14Events?: string[] };
      observed.ws14Events = [];
      void (async () => {
        const response = await fetch("/api/v1/assistant/nyxagent/live");
        const reader = response.body!.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        for (;;) {
          const chunk = await reader.read();
          if (chunk.done) break;
          buffer += decoder.decode(chunk.value, { stream: true });
          let boundary: number;
          while ((boundary = buffer.indexOf("\n\n")) >= 0) {
            const frame = buffer.slice(0, boundary); buffer = buffer.slice(boundary + 2);
            for (const line of frame.split("\n")) if (line.startsWith("data:")) observed.ws14Events!.push(line.slice(5).trim());
          }
        }
      })();
    });
    const observedEvents = () => page.evaluate(() => (window as typeof window & { ws14Events: string[] }).ws14Events);
    await expect.poll(async () => (await observedEvents()).some((data) => JSON.parse(data).type === "ready")).toBe(true);
    await fs.writeFile(path.join(info.evidence, "fallback-mounted"), "mounted");
    await expect.poll(async () => fs.access(path.join(info.evidence, "fallback-armed")).then(() => true, () => false), { timeout: 20_000 }).toBe(true);
    await page.bringToFront();
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
    await expect.poll(async () => fs.access(path.join(info.evidence, "fallback-cleared")).then(() => true, () => false), { timeout: 60_000 }).toBe(true);
    await expect(page.getByRole("main").getByRole("button", { name: "Deny", exact: true })).toHaveCount(1, { timeout: 20_000 });
    await expect(approvals.getByRole("button", { name: "Deny", exact: true })).toHaveCount(1, { timeout: 20_000 });
    await expect.poll(async () => (await observedEvents()).some((data) => JSON.parse(data).type === "approvals")).toBe(true);
    const events = await observedEvents();
    expect(events.filter((data) => JSON.parse(data).type === "approvals").every((data) => Object.keys(JSON.parse(data)).join() === "type")).toBe(true);
    await fs.writeFile(path.join(info.evidence, "settlement-mounted"), "mounted");
    await expect.poll(async () => fs.access(path.join(info.evidence, "settlement-armed")).then(() => true, () => false), { timeout: 20_000 }).toBe(true);
    let staleHistoryArrived = false;
    const staleHistory = page.waitForResponse((response) => {
      const request = response.request();
      const timing = request.timing();
      return request.method() === "GET" &&
        new URL(response.url()).pathname === `/api/v1/assistant/nyxagent/conversations/${info.specialist}` &&
        timing.responseStart - timing.requestStart >= 4_500;
    }, { timeout: 30_000 }).then((response) => {
      staleHistoryArrived = true;
      return response;
    });
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
    await expect.poll(async () => fs.access(path.join(info.evidence, "settlement-captured")).then(() => true, () => false), { timeout: 20_000 }).toBe(true);
    expect(staleHistoryArrived).toBe(false);
    await page.getByRole("main").getByRole("button", { name: "Deny", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "Request denied" }).first()).toBeVisible({ timeout: 15_000 });
    expect(staleHistoryArrived).toBe(false);
    const staleResponse = await staleHistory;
    expect(staleResponse.status()).toBe(200);
    await staleResponse.finished();
    await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    await expect(page.getByRole("status").filter({ hasText: "Request denied" }).first()).toBeVisible();
    await expect(page.getByRole("main").getByRole("button", { name: "Deny", exact: true })).toHaveCount(0);
    await page.screenshot({ path: path.join(info.evidence, "fallback-terminal-receipt.png"), fullPage: true });
    Object.assign(evidence, { fallbackWithoutReload: true, slowHistoryResponse: true, stalePendingHistoryAfterDecision: true, metadataOnlyApprovals: true, terminalReceipt: true, sseEvents: events });
    await approvals.close();
  } else throw new Error(`Unknown live browser case ${info.case}`);
  evidence.requests = requests;
  evidence.success = true;
  await fs.writeFile(path.join(info.evidence, `${info.case}-browser.json`), JSON.stringify(evidence, null, 2));
  console.log(JSON.stringify(evidence));
} catch (error) {
  await page.screenshot({ path: path.join(info.evidence, `${info.case}-failure.png`), fullPage: true });
  await fs.writeFile(path.join(info.evidence, `${info.case}-failure.json`), JSON.stringify({ url: page.url(), text: await page.locator("body").innerText(), requests, error: String(error) }, null, 2));
  throw error;
} finally {
  await browser.close();
}
