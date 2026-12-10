import { expect, test, type WebSocketRoute } from "@playwright/test";
import { mockDashboard } from "./managed-onboarding-fixtures";

for (const recovery of ["retry note", "take over returning"] as const) {
  test(`desktop pointer recovers on the same socket after ${recovery}`, async ({ page }) => {
    await mockDashboard(page);
    await page.route("**/api/v1/assistant/nyxagent/machines/*/contexts", (route) =>
      route.fulfill({ json: [] }));
    const sockets: WebSocketRoute[] = [];
    const commands: { type: string; note?: string }[] = [];
    const inputs: { tool: string }[] = [];
    await page.routeWebSocket("**/api/v1/assistant/nyxagent/machines/*/desktop**", (socket) => {
      sockets.push(socket);
      socket.onMessage((data) => {
        if (typeof data === "string") commands.push(JSON.parse(data));
        else inputs.push(JSON.parse(data.subarray(30).toString()));
      });
      socket.send(JSON.stringify({
        type: "connected",
        session_id: "12345678-1234-4234-8234-123456789abc",
        controller: "agent",
      }));
    });
    await page.goto("/assistant/machines/node/desktop?context_id=context");
    const take = page.getByRole("button", { name: "Take control", exact: true });
    const canvas = page.getByLabel(/Machine screen/);
    await take.click();
    await expect.poll(() => commands).toEqual([{ type: "take_control" }]);
    const socket = sockets.at(-1)!;
    const connectionCount = sockets.length;
    const state = (controller: string, controls: boolean) =>
      socket.send(JSON.stringify({ type: "state", controller, controls }));
    state("owner", true);
    await expect(canvas).toHaveAttribute("tabindex", "0");
    await canvas.click();
    await expect.poll(() => inputs.filter(({ tool }) => tool === "click").length).toBe(1);
    inputs.length = 0;

    const note = page.getByLabel("Hand-back note");
    await note.fill("字".repeat(1000));
    await page.getByRole("button", { name: "Hand back", exact: true }).click();
    await expect.poll(() => commands.at(-1)).toEqual({ type: "hand_back", note: "字".repeat(1000) });
    const error = recovery === "retry note"
      ? "Hand-back note is too long"
      : "The control change could not finish. Refresh the panel and try again; the agent remains paused during an incomplete takeover.";
    socket.send(JSON.stringify({ type: "error", message: error }));
    state("owner", true);
    await expect(page.getByRole("alert")).toHaveText(error);
    await expect(note).toHaveValue("字".repeat(1000));
    await expect(canvas).toHaveAttribute("tabindex", "-1");

    if (recovery === "retry note") {
      await note.fill("logged in");
      await page.getByRole("button", { name: "Hand back", exact: true }).click();
      await expect.poll(() => commands.at(-1)).toEqual({ type: "hand_back", note: "logged in" });
      state("agent", false);
      await expect(page.getByRole("alert")).toHaveCount(0);
      state("owner", true);
      await expect(canvas).toHaveAttribute("tabindex", "-1");
      await canvas.click();
      await page.keyboard.press("x");
      expect(inputs).toEqual([]);
    } else {
      // Model the server's persisted returning status after a failed hand-back.
      state("returning", false);
      await expect(page.getByRole("alert")).toHaveText(error);
    }
    await take.click();
    await take.click();
    await expect.poll(() => commands.filter(({ type }) => type === "take_control").length).toBe(2);
    await expect(canvas).toHaveAttribute("tabindex", "-1");
    expect(inputs).toEqual([]);
    state("owner", true);
    await expect(canvas).toHaveAttribute("tabindex", "0");
    await expect(page.getByRole("alert")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Reconnect" })).toHaveCount(0);

    // Browser hit testing and a normal click must reach the recovered canvas.
    expect(await canvas.evaluate((element) => {
      const rect = element.getBoundingClientRect();
      return document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2) === element;
    })).toBe(true);
    await canvas.click();
    await expect.poll(() => inputs.filter(({ tool }) => tool === "click").length).toBe(1);
    expect(sockets).toHaveLength(connectionCount);

    await socket.close();
    await expect(page.getByRole("alert")).toHaveText("Desktop disconnected. Reconnect to continue.");
    await expect(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  });
}
