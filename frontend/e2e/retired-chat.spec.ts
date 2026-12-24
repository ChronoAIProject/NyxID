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
