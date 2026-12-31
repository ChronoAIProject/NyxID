import { expect, test, type Page } from "@playwright/test";
import { composerInput, openAssistant, openThreads } from "./helpers";

/** Connects bots to NyxBot and the researcher, then opens a new chat with NyxBot. */
async function openNewChat(page: Page, bots: { nyxbot: string[]; researcher: string[] }, language = "en") {
  await page.route("**/api/v1/assistant/nyxagent/machines?**", (route) => route.fulfill({ json: [] }));
  await page.route("**/api/v1/assistant/nyxagent/cma-sessions?**", (route) => route.fulfill({ json: { sessions: [] } }));
  await openAssistant(page, { faults: { nyxagentEnabled: true } });
  await expect.poll(() => page.evaluate(() => sessionStorage.getItem("nyxagent-http-fixture-v5"))).toContain("researcher");
  await page.evaluate(({ bots, language }) => {
    const key = "nyxagent-http-fixture-v5";
    const fixture = JSON.parse(sessionStorage.getItem(key)!);
    const researcher = fixture.agents.find((agent: { name: string }) => agent.name === "researcher").id;
    const row = (platform: string, agent_id: string | null, status: string) => ({
      id: crypto.randomUUID(), channel_bot_id: crypto.randomUUID(), platform, bot_label: "Private bot name", bot_username: null,
      transport: "direct", status, last_error: null, owner_linked: true, agent_id, org_id: null, private_chats: "owner",
      private_chat_posts: false, delivery_status: null, delivery_error: null, delivery_reason: null, delivery_failed_at: null,
      inbound_hint: null, created_at: new Date().toISOString(),
    });
    fixture.channels = [
      ...bots.nyxbot.map((platform) => row(platform, null, "active")),
      ...bots.researcher.map((platform) => row(platform, researcher, "active")),
      row("whatsapp", null, "error"),
    ];
    sessionStorage.setItem(key, JSON.stringify(fixture));
    localStorage.setItem("nyxid.language", language);
  }, { bots, language });
  await page.goto("/assistant?mock=1&draft=true", { waitUntil: "domcontentloaded" });
  await expect(page.locator("[data-new-chat-empty]")).toBeVisible();
}

test("a new chat names its own agent's connected channels, and none when there are none", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openNewChat(page, { nyxbot: ["telegram-new", "slack", "telegram"], researcher: [] });
  const list = page.getByRole("list", { name: "Connected channels" });
  await expect(list.getByRole("listitem")).toHaveText(["Telegram", "Slack"]);
  const empty = page.locator("[data-new-chat-empty]");
  await expect(empty).not.toContainText("Private bot name");
  await empty.getByRole("button", { name: "Write a message", exact: true }).click();
  await expect(composerInput(page)).toBeFocused();

  await page.getByRole("button", { name: /^researcher, specialist/ }).click();
  await (await openThreads(page, "researcher")).getByRole("button", { name: "New chat with researcher", exact: true }).click();
  await expect(empty.getByRole("heading", { name: "New chat with researcher" })).toBeVisible();
  await expect(list).toHaveCount(0);
});

for (const [language, label] of [["en", "Connected channels"], ["zh-CN", "已连接的频道"], ["zh-TW", "已連結的頻道"]] as const) {
  test(`connected channels wrap in the middle of a narrow screen (${language})`, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 700 });
    await openNewChat(page, { nyxbot: ["telegram", "slack", "discord", "lark", "feishu", "x"], researcher: [] }, language);
    const items = page.getByRole("list", { name: label }).getByRole("listitem");
    await expect(items).toHaveCount(6);
    const boxes = await items.evaluateAll((elements) => elements.map((element) => element.getBoundingClientRect().toJSON() as DOMRect));
    expect(new Set(boxes.map((box) => Math.round(box.y))).size).toBeGreaterThan(1);
    const place = (await page.locator("[data-connected-channels]").boundingBox())!;
    expect(Math.abs(place.x + place.width / 2 - 160)).toBeLessThanOrEqual(4.5);
    for (const box of boxes) {
      expect(box.left).toBeGreaterThanOrEqual(16);
      expect(box.right).toBeLessThanOrEqual(304);
    }
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  });
}
