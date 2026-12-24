import { expect, test } from "@playwright/test";
import { composerInput, sendMessage } from "./helpers";

for (const id of ["chatc-old", "nyxid-chat-old"]) {
  test(`retired link ${id} opens no transcript and offers a fresh NyxBot chat`, async ({ page }) => {
    const requests: string[] = [];
    page.on("request", (request) => {
      const path = new URL(request.url()).pathname;
      if (/\/api\/v1\/(assistant\/(conversations|chat|completions|wire-logs)|proxy\/s\/aevatar)\b/.test(path)) {
        requests.push(path);
      }
    });
    await page.goto(`/assistant?mock=1&nyxbot=1&c=${id}`);
    await expect(page.getByRole("heading", { name: "Chat unavailable here" })).toBeVisible();
    await expect(composerInput(page)).toHaveCount(0);
    await page.getByRole("link", { name: "New chat", exact: true }).click();
    await sendMessage(page, "List connected services");
    await expect(page).toHaveURL(/c=nyxa-[a-f0-9]{32}/);
    await expect(page.getByRole("link", { name: "Connect GitHub" })).toBeVisible();
    expect(requests).toEqual([]);
  });
}

test("with both engines disabled the account menu and Studio remain reachable", async ({ page }) => {
  await page.goto("/assistant?mock=1&nyxbot=0");
  await expect(page.getByRole("heading", { name: "Chat unavailable here" })).toBeVisible();
  await expect(page.getByRole("button", { name: "New chat", exact: true })).toHaveCount(0);
  await page.getByRole("link", { name: "Automations", exact: true }).click();
  await expect(page).toHaveURL(/\/assistant\/automations/);
  await expect(page.getByRole("link", { name: "Automations", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("button", { name: "New chat", exact: true })).toHaveCount(0);
  await page.goBack();
  await page.getByRole("button", { name: "Account menu" }).click();
  await expect(page.getByText("Log out", { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByRole("main").getByRole("link", { name: "Open Studio" }).click();
  await expect(page).toHaveURL(/\/dashboard(?:[?#]|$)/);
});

test("skill links hide New chat when both engines are disabled", async ({ page }) => {
  await page.goto("/assistant?mock=1&nyxbot=0&skill=research");
  await expect(page.getByText("Enable NyxBot to use this template.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Account menu" })).toBeVisible();
  await expect(page.getByRole("button", { name: "New chat", exact: true })).toHaveCount(0);
});

test("Telegram onboarding opens the NyxBot connection picker without assigning a bot", async ({ page }) => {
  await page.goto("/assistant?mock=1&nyxbot=1");
  await expect(page.getByRole("button", { name: "Account menu" })).toBeVisible();
  await page.evaluate(() => window.__nyxApp!.router.navigate({
    to: "/nyxbot/onboarding", search: { step: "channel", channel: "telegram" },
  }));
  await page.getByRole("link", { name: "Connect channel" }).click();
  await page.getByLabel("Bot token", { exact: true }).fill("demo-bot-token");
  await page.getByLabel("Bot name", { exact: true }).fill("Onboarding helper");
  await page.getByRole("button", { name: "Connect bot", exact: true }).click();
  await page.getByRole("button", { name: "Continue to connection setup" }).click();
  await expect(page).toHaveURL(/panel=nyxbot&panelTab=channels/);
  const bots = page.getByRole("list", { name: "Channel bots you can connect" });
  await expect(bots.getByRole("button", { name: "Connect Onboarding helper" })).toBeEnabled();
});
