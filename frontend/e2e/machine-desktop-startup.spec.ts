import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import { mockDashboard } from "./managed-onboarding-fixtures";

const sessionId = "12345678-1234-4234-8234-123456789abc";
const starting = { type: "starting", code: "node_starting", retry_after_ms: 1_000 };

async function fullFrame(page: Page) {
  const image = await page.evaluate(() => {
    const canvas = document.createElement("canvas");
    canvas.width = 4;
    canvas.height = 4;
    const context = canvas.getContext("2d")!;
    context.fillStyle = "white";
    context.fillRect(0, 0, 4, 4);
    return canvas.toDataURL("image/jpeg").split(",")[1]!;
  });
  const header = Buffer.alloc(30);
  header.write("NYXM");
  header[4] = 1;
  Buffer.from(sessionId.replaceAll("-", ""), "hex").copy(header, 6);
  header.writeBigUInt64BE(1n, 22);
  return Buffer.concat([header, Buffer.from(image, "base64")]);
}

async function visit(page: Page) {
  await mockDashboard(page);
  await page.route("**/api/v1/assistant/nyxagent/machines/*/contexts", (route) =>
    route.fulfill({ json: [] }));
  const sockets: WebSocketRoute[] = [];
  const commands: string[] = [];
  await page.routeWebSocket("**/api/v1/assistant/nyxagent/machines/*/desktop**", (socket) => {
    sockets.push(socket);
    socket.onMessage((data) => commands.push(String(data)));
    socket.send(JSON.stringify(starting));
  });
  await page.goto("/assistant/machines/node/desktop?context_id=context");
  await expect(page.getByText("The machine is preparing its desktop…")).toBeVisible();
  return { sockets, commands };
}

test("starting resolves on the same desktop socket", async ({ page }) => {
  const { sockets, commands } = await visit(page);
  const take = page.getByRole("button", { name: "Take control", exact: true });
  await expect(take).toBeDisabled();
  expect(commands).toEqual([]);
  const connectionCount = sockets.length;
  const socket = sockets.at(-1)!;
  socket.send(JSON.stringify({ type: "connected", session_id: sessionId, controller: "agent" }));
  await expect(page.getByText("Waiting for the desktop image…")).toBeVisible();
  await expect(take).toBeDisabled();
  socket.send(await fullFrame(page));
  await expect(take).toBeEnabled();
  expect(sockets).toHaveLength(connectionCount);
});

test("startup expiry and close schedule one retry within the shared cap", async ({ page }) => {
  await page.clock.install();
  const { sockets, commands } = await visit(page);
  const connectionCount = sockets.length;
  for (let attempt = 0; attempt < 5; attempt++) {
    const socket = sockets.at(-1)!;
    socket.send(JSON.stringify({ ...starting, type: "error" }));
    await socket.close({ code: 1013, reason: "node_starting" });
    if (attempt < 4) {
      await expect(page.getByText(`Reconnecting to the desktop… (${attempt + 1}/4)`)).toBeVisible();
      await page.clock.runFor(1_250 * 2 ** attempt);
      await expect.poll(() => sockets.length).toBe(connectionCount + attempt + 1);
    }
  }
  await expect(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  await page.clock.runFor(20_000);
  expect(sockets).toHaveLength(connectionCount + 4);
  expect(commands).toEqual([]);
});

test("terminal policy close cancels startup without retrying", async ({ page }) => {
  const { sockets } = await visit(page);
  const connectionCount = sockets.length;
  sockets.at(-1)!.send(JSON.stringify({ ...starting, type: "error" }));
  await sockets.at(-1)!.close({ code: 1008, reason: "Desktop session ended" });
  await expect(page.getByRole("alert")).toHaveText("Desktop session ended");
  await expect(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  expect(sockets).toHaveLength(connectionCount);
});
