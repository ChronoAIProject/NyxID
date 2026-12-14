import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import { mockDashboard } from "./managed-onboarding-fixtures";

const desktopSession = "12345678-1234-4234-8234-123456789abc";

async function fullFrame(page: Page, color: string) {
  const jpeg = await page.evaluate((fill) => {
    const canvas = document.createElement("canvas");
    canvas.width = 1280;
    canvas.height = 800;
    const context = canvas.getContext("2d")!;
    context.fillStyle = fill;
    context.fillRect(0, 0, canvas.width, canvas.height);
    return canvas.toDataURL("image/jpeg").split(",")[1]!;
  }, color);
  const header = Buffer.alloc(30);
  header.write("NYXM");
  header[4] = 1;
  Buffer.from(desktopSession.replaceAll("-", ""), "hex").copy(header, 6);
  header.writeBigUInt64BE(1n, 22);
  return Buffer.concat([header, Buffer.from(jpeg, "base64")]);
}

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
        session_id: desktopSession,
        controller: "agent",
      }));
    });
    await page.goto("/assistant/machines/node/desktop?context_id=context");
    const take = page.getByRole("button", { name: "Take control", exact: true });
    const canvas = page.getByLabel(/Machine screen/);
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
    await expect(take).toBeDisabled();
    const initialFrame = await fullFrame(page, "white");
    const socket = sockets.at(-1)!;
    socket.send(initialFrame);
    await expect(take).toBeEnabled();
    await take.click();
    await expect.poll(() => commands).toEqual([{ type: "take_control" }]);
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
    await expect(take).toBeDisabled();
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

    commands.length = 0;
    inputs.length = 0;
    await socket.close();
    await expect(page.getByText("Reconnecting to the desktop… (1/4)")).toBeVisible();
    await expect(take).toBeDisabled();
    await expect(canvas).toHaveAttribute("tabindex", "-1");
    await expect.poll(() => sockets.length).toBe(connectionCount + 1);
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
    const replacement = sockets.at(-1)!;
    expect(replacement).not.toBe(socket);
    await expect(take).toBeDisabled();
    replacement.send(await fullFrame(page, "black"));
    await expect(take).toBeEnabled();
    await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) =>
      Array.from(element.getContext("2d")!.getImageData(0, 0, 1, 1).data),
    )).toEqual([0, 0, 0, 255]);

    // A fresh frame and unsolicited owner state must not restore the old grant.
    const ownerState = JSON.stringify({ type: "state", controller: "owner", controls: true });
    replacement.send(ownerState);
    await expect(canvas).toHaveAttribute("tabindex", "-1");
    await canvas.click();
    await page.keyboard.press("x");
    expect(commands).toEqual([]);
    expect(inputs).toEqual([]);
    await take.click();
    await expect.poll(() => commands).toEqual([{ type: "take_control" }]);
    await expect(canvas).toHaveAttribute("tabindex", "-1");
    await canvas.click();
    await page.keyboard.press("Control+l");
    expect(inputs).toEqual([]);
    replacement.send(ownerState);
    await expect(canvas).toHaveAttribute("tabindex", "0");
    await expect(page.getByRole("alert")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Reconnect" })).toHaveCount(0);
    await page.keyboard.type("https://example.test/ticket");
    await page.keyboard.press("Enter");
    await canvas.click();
    await expect.poll(() => inputs.filter(({ tool }) => tool === "click").length).toBe(1);
    expect(inputs.filter(({ tool }) => tool !== "move_cursor").map(({ tool }) => tool)).toEqual(["click"]);
    expect(sockets).toHaveLength(connectionCount + 1);

    await replacement.close({ code: 1008, reason: "Desktop disconnected. Reconnect to continue." });
    await expect(page.getByRole("alert")).toHaveText("Desktop disconnected. Reconnect to continue.");
    await expect(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  });
}

const desktopPage = "/assistant/machines/node/desktop?context_id=context";
const ownerState = { type: "state", controller: "owner", controls: true };
const restartCopy = /Text may already have arrived/;

async function recoveryViewer(page: Page, readState: () => Record<string, unknown> | undefined) {
  await mockDashboard(page);
  await page.route("**/api/v1/assistant/nyxagent/machines/*/contexts", (route) =>
    route.fulfill({ json: [] }));
  const sockets: WebSocketRoute[] = [];
  const commands: string[] = [];
  let inputCount = 0;
  await page.routeWebSocket("**/api/v1/assistant/nyxagent/machines/*/desktop**", (socket) => {
    sockets.push(socket);
    socket.onMessage((data) => {
      if (typeof data === "string") commands.push(JSON.parse(data).type);
      else inputCount++;
    });
    const state = readState();
    if (!state) return;
    socket.send(JSON.stringify({
      type: "connected",
      session_id: desktopSession,
      owner_paste_chunks: true,
      ...state,
    }));
  });
  await page.goto(desktopPage);
  const canvas = page.getByLabel(/Machine screen/);
  const take = page.getByRole("button", { name: "Take control", exact: true });
  const handBack = page.getByRole("button", { name: "Hand back", exact: true });
  const currentSocket = () => sockets.at(-1)!;
  const send = (message: Record<string, unknown>) => currentSocket().send(JSON.stringify(message));
  const frame = await fullFrame(page, "white");
  async function draw() {
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
    currentSocket().send(frame);
    await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) =>
      element.getContext("2d")!.getImageData(0, 0, 1, 1).data[0],
    )).toBe(255);
  }
  return { canvas, take, handBack, sockets, commands, inputCount: () => inputCount, send, draw, currentSocket };
}

function delivery(runtime_id: string, delivery_state: "uncertain" | "confirmed" | "in_flight") {
  return { version: 1, runtime_id, session_id: desktopSession, delivery_state };
}

for (const genericFirst of [false, true]) {
  test(`hand-back uncertainty restores after a real reload (generic first: ${genericFirst})`, async ({ page }) => {
    let recovery = delivery("runtime-1", "confirmed");
    const view = await recoveryViewer(page, () => ({
      controller: "owner",
      input_recovery: recovery,
      control_wait: { kind: "none" },
    }));
    await view.draw();
    await view.take.click();
    await expect.poll(() => view.commands).toEqual(["take_control"]);
    view.send(ownerState);
    await expect(view.canvas).toHaveAttribute("tabindex", "0");
    await view.canvas.focus();
    await view.canvas.evaluate((element) => {
      const data = new DataTransfer();
      data.setData("text/plain", "a".repeat(9_000));
      element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true }));
    });
    await expect.poll(view.inputCount).toBeGreaterThan(0);
    const admittedInputs = view.inputCount();
    await view.handBack.click();
    await expect.poll(() => view.commands.at(-1)).toBe("hand_back");
    recovery = delivery("runtime-1", "uncertain");
    const refusal = { type: "error", code: "input_delivery_uncertain", error_code: 12426, input_recovery: recovery };
    const generic = { type: "error", message: "The control change could not finish. Refresh the panel and try again." };
    const messages = genericFirst ? [generic, refusal] : [refusal, generic];
    messages.forEach(view.send);

    const checkRecovery = async () => {
      await expect(page.getByRole("alert")).toHaveCount(1);
      await expect(page.getByRole("alert")).toHaveText(restartCopy);
      await expect(page.getByText(/Refresh the panel/)).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Reconnect", exact: true })).toHaveCount(0);
      await expect(view.take).toBeDisabled();
      await expect(view.handBack).toBeDisabled();
      await expect(view.canvas).toHaveAttribute("tabindex", "-1");
      expect(await view.canvas.evaluate((element) => {
        const bounds = element.getBoundingClientRect();
        return document.elementFromPoint(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2) !== element;
      })).toBe(true);
    };
    await checkRecovery();
    await page.reload();
    await view.draw();
    await checkRecovery();
    await page.keyboard.press("Enter");
    expect(view.commands).toEqual(["take_control", "hand_back"]);
    expect(view.inputCount()).toBe(admittedInputs);
  });
}

test("reopened viewers wait for the lease and request fresh control after restart", async ({ page, context }) => {
  let recovery = delivery("runtime-1", "uncertain");
  const readState = () => ({
    controller: "returning",
    input_recovery: recovery,
    control_wait: { kind: "lease_active", retry_after_ms: 2_500 },
  });
  const first = await recoveryViewer(page, readState);
  await first.draw();
  await expect(page.getByRole("alert")).toHaveText(restartCopy);
  await page.close();

  const next = await context.newPage();
  await next.clock.install();
  const view = await recoveryViewer(next, readState);
  await view.draw();
  await expect(view.take).toBeDisabled();
  recovery = delivery("runtime-2", "confirmed");
  await next.reload();
  await view.draw();
  await expect(next.getByText(restartCopy)).toHaveCount(0);
  await expect(next.getByText(/Try Take control again in (?:1 second|[23] seconds)\./)).toBeVisible();
  await expect(view.take).toBeDisabled();
  await next.clock.fastForward(3_000);
  await expect(next.getByText(/Control has not changed automatically/)).toBeVisible();
  await expect(view.take).toBeEnabled();
  view.send(ownerState);
  await expect(view.canvas).toHaveAttribute("tabindex", "-1");
  expect(view.commands).toEqual([]);
  await view.take.focus();
  await next.keyboard.press("Enter");
  await expect.poll(() => view.commands).toEqual(["take_control"]);
  await expect(view.canvas).toHaveAttribute("tabindex", "-1");
  view.send(ownerState);
  await expect(view.canvas).toHaveAttribute("tabindex", "0");
  expect(view.inputCount()).toBe(0);
});

test("after transport retries end, restart guidance offers an explicit reload", async ({ page }) => {
  await page.clock.install();
  const view = await recoveryViewer(page, () => ({
    controller: "returning",
    input_recovery: delivery("runtime-1", "uncertain"),
  }));
  await view.draw();
  for (let retry = 0; retry < 5; retry++) {
    const connections = view.sockets.length;
    await view.currentSocket().close({ code: 1011 });
    if (retry < 4) {
      await expect(page.getByText(/Reconnecting to the desktop/)).toBeVisible();
      await page.clock.fastForward(11_000);
      await expect.poll(() => view.sockets.length).toBe(connections + 1);
      await view.draw();
    }
  }
  await expect(page.getByRole("alert")).toHaveText(restartCopy);
  await expect(page.getByRole("button", { name: "Reconnect", exact: true })).toHaveCount(0);
  await Promise.all([
    page.waitForEvent("load"),
    page.getByRole("button", { name: "Reload page after restarting the node" }).click(),
  ]);
  await view.draw();
  await expect(page.getByRole("alert")).toHaveText(restartCopy);
  expect(view.commands).toEqual([]);
  expect(view.inputCount()).toBe(0);
});

test("manual reconnect during delivery checking requires a fresh control grant", async ({ page }) => {
  await page.clock.install();
  let admit = true;
  const view = await recoveryViewer(page, () => admit ? {
    controller: "owner",
    input_recovery: delivery("runtime-1", "confirmed"),
  } : undefined);
  await view.draw();
  view.send({
    type: "error", code: "input_delivery_uncertain", error_code: 12426,
    input_recovery: delivery("runtime-1", "in_flight"),
  });
  const checking = page.getByRole("alert");
  await expect(checking).toHaveText(/checks text delivery/);
  const reconnect = checking.getByRole("button", { name: "Reconnect", exact: true });
  admit = false;
  for (let attempt = 1; attempt <= 4; attempt++) {
    const connections = view.sockets.length;
    await view.currentSocket().close({ code: 1011 });
    await expect(checking).toHaveText(new RegExp(`Reconnecting to the desktop.*\\(${attempt}/4\\)`));
    await expect(reconnect).toHaveCount(0);
    await page.clock.fastForward(1_250 * 2 ** (attempt - 1));
    await expect.poll(() => view.sockets.length).toBe(connections + 1);
  }
  await view.currentSocket().close({ code: 1011 });
  await expect(reconnect).toBeVisible();
  await expect(view.take).toBeDisabled();
  await expect(view.handBack).toBeDisabled();
  await expect(view.canvas).toHaveAttribute("tabindex", "-1");

  admit = true;
  await reconnect.click();
  await view.draw();
  await expect(checking).toHaveCount(0);
  view.send(ownerState);
  await expect(view.canvas).toHaveAttribute("tabindex", "-1");
  expect(view.commands).toEqual([]);
  expect(view.inputCount()).toBe(0);
  await view.take.click();
  await expect.poll(() => view.commands).toEqual(["take_control"]);
  await expect(view.canvas).toHaveAttribute("tabindex", "-1");
  view.send(ownerState);
  await expect(view.canvas).toHaveAttribute("tabindex", "0");
});

for (const [locale, restart, lease, take, handBack] of [
  ["zh-CN", /请重启此机器上的 NyxID 节点/, /请在 \d+ 秒后再次尝试接管控制/, "接管控制", "交还控制"],
  ["zh-TW", /請重新啟動此機器上的 NyxID 節點/, /請在 \d+ 秒後再次嘗試接手控制/, "接手控制", "交還控制"],
] as const) {
  test(`restart guidance fits a phone in ${locale}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.addInitScript(language => localStorage.setItem("nyxid.language", language), locale);
    await recoveryViewer(page, () => ({
      controller: "returning",
      input_recovery: delivery("runtime-1", "uncertain"),
    }));
    const notice = page.getByRole("alert");
    await expect(notice).toHaveText(restart);
    await expect(page.getByRole("button", { name: take, exact: true })).toBeDisabled();
    await expect(page.getByRole("button", { name: handBack, exact: true })).toBeDisabled();
    expect(await notice.evaluate((element) => {
      const bounds = element.getBoundingClientRect();
      return bounds.left >= 0 && bounds.right <= innerWidth && element.scrollWidth <= element.clientWidth;
    })).toBe(true);
  });

  test(`typed refusals use the ${locale} catalog despite English fallback messages`, async ({ page }) => {
    await page.addInitScript(language => localStorage.setItem("nyxid.language", language), locale);
    const view = await recoveryViewer(page, () => ({
      controller: "owner",
      input_recovery: delivery("runtime-1", "confirmed"),
    }));
    await expect(page.getByRole("button", { name: "停止", exact: true })).toBeEnabled();
    const leaseFallback = "A previous desktop control session is still active. Try Take control again in 30 seconds. If the previous viewer is open, hand back there first.";
    view.send({
      type: "error", code: "desktop_control_lease_active", error_code: 12425,
      message: leaseFallback, control_wait: { kind: "lease_active", retry_after_ms: 30_000 },
    });
    await expect(page.getByText(lease)).toBeVisible();
    await expect(page.getByText(leaseFallback, { exact: true })).toHaveCount(0);

    const deliveryFallback = "Text may already have arrived. Restart the NyxID node on this machine, then reload this page. The agent may then see text typed before the restart.";
    view.send({
      type: "error", code: "input_delivery_uncertain", error_code: 12426,
      message: deliveryFallback, input_recovery: delivery("runtime-1", "uncertain"),
    });
    await expect(page.getByRole("alert")).toHaveText(restart);
    await expect(page.getByText(deliveryFallback, { exact: true })).toHaveCount(0);
    await expect(page.getByText(lease)).toHaveCount(0);
  });
}
