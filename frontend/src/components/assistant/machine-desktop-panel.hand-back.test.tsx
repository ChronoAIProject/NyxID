import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MachineDesktopPanel } from "./machine-desktop-panel";
import { Socket, connect, desktopSession, drawFullFrame, installDesktopSocketFixtures } from "./machine-desktop-panel.test-fixtures";
import { MAX_DESKTOP_RETRIES } from "@/lib/machine-desktop-startup";
import "@/i18n";

vi.mock("@/hooks/use-machine-access", () => ({
  useMachineContexts: () => ({ data: [], isError: false }),
  useMachineAccess: () => ({ data: [] }),
}));

installDesktopSocketFixtures();

async function setup(nodeId = "node") {
  render(<MachineDesktopPanel nodeId={nodeId} initialContextId="context" />);
  const socket = Socket.instances[0]!;
  await connect(socket);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  socket.message({ type: "state", controller: "owner", controls: true });
  socket.send.mockClear();
  return socket;
}

async function handBack() {
  await act(async () => fireEvent.submit(
    screen.getByRole("button", { name: "Hand back" }).closest("form")!,
  ));
}

function commands(socket: Socket) {
  return socket.send.mock.calls.flatMap(([value]) =>
    typeof value === "string" ? [JSON.parse(value) as unknown] : [],
  );
}

function inputs(socket: Socket) {
  return socket.send.mock.calls.filter(([value]) => value instanceof ArrayBuffer);
}

it("a rejected Hand-back note remains correctable without replacing the socket", async () => {
  const socket = await setup();
  const note = "字".repeat(1000);
  expect(new TextEncoder().encode(note)).toHaveLength(3000);
  fireEvent.change(screen.getByLabelText("Hand-back note"), { target: { value: note } });
  await handBack();
  expect(commands(socket)).toEqual([{ type: "hand_back", note }]);
  socket.message({ type: "error", message: "Hand-back note is too long" });

  for (let n = 0; n < 6; n++) {
    act(() => vi.advanceTimersByTime(10000));
    socket.message({ type: "state", controller: "owner", controls: true });
    fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  }
  expect(inputs(socket)).toEqual([]);
  expect(screen.getByRole("alert")).toHaveTextContent("Hand-back note is too long");
  expect(screen.getByRole("button", { name: "Hand back" })).toBeEnabled();
  expect(screen.getByLabelText("Hand-back note")).toHaveValue(note);

  fireEvent.change(screen.getByLabelText("Hand-back note"), { target: { value: "logged in" } });
  await handBack();
  expect(commands(socket).at(-1)).toEqual({ type: "hand_back", note: "logged in" });
  expect(screen.queryByRole("button", { name: "Hand back" })).not.toBeInTheDocument();
  socket.message({ type: "state", controller: "owner", controls: true });
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toEqual([]);

  socket.message({ type: "state", controller: "agent", controls: false });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  socket.message({ type: "state", controller: "owner", controls: true });
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toEqual([]);
  expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  socket.message({ type: "state", controller: "owner", controls: true });
  expect(screen.getByLabelText("Hand-back note")).toHaveValue("");
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toHaveLength(1);
  expect(Socket.instances).toHaveLength(1);
});

it.each([false, true])("an incomplete server hand-back remains recoverable after lease expiry (reconnect: %s)", async (reconnect) => {
  let socket = await setup();
  await handBack();
  socket.message({ type: "error", message: "The control change could not finish. Refresh the panel and try again; the agent remains paused during an incomplete takeover." });
  socket.message({ type: "state", controller: "returning", controls: false });
  expect(screen.getByRole("alert")).toHaveTextContent("The control change could not finish");
  for (let n = 0; n < 5; n++) {
    act(() => vi.advanceTimersByTime(10000));
    socket.message({ type: "state", controller: "returning", controls: false });
  }
  if (reconnect) {
    const oldSocket = socket;
    fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
    expect(oldSocket.close).toHaveBeenCalledOnce();
    socket = Socket.instances[1]!;
    await connect(socket, "returning");
    socket.message({ type: "state", controller: "returning", controls: false });
  }
  const take = screen.getByRole("button", { name: "Take control" });
  expect(take).toBeEnabled();
  socket.message({ type: "state", controller: "owner", controls: true });
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toEqual([]);
  socket.send.mockClear();

  fireEvent.click(take);
  fireEvent.click(take);
  expect(commands(socket)).toEqual([{ type: "take_control" }]);
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toEqual([]);
  socket.message({ type: "state", controller: "owner", controls: true });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toHaveLength(1);
  await handBack();
  socket.message({ type: "state", controller: "agent", controls: false });
  expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(inputs(socket)).toHaveLength(1);
  expect(Socket.instances).toHaveLength(reconnect ? 2 : 1);
});

it.each(["close", "error"] as const)("keeps the Reconnect overlay after a socket %s despite a control recovery", async (failure) => {
  const socket = await setup();
  await handBack();
  socket.message({ type: "error", message: "Hand-back note is too long" });
  act(() => {
    if (failure === "close") {
      socket.readyState = 3;
      socket.onclose?.({ code: 1008, reason: "Desktop disconnected. Reconnect to continue." });
    } else {
      socket.onmessage?.({ data: "{" });
    }
  });
  const message = failure === "close"
    ? "Desktop disconnected. Reconnect to continue."
    : "The desktop connection returned an invalid message.";
  socket.message({ type: "state", controller: "agent", controls: false });
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(screen.getByRole("button", { name: "Reconnect" })).toBeEnabled();
  if (failure === "error") {
    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    socket.message({ type: "state", controller: "owner", controls: true });
    expect(screen.getByRole("alert")).toHaveTextContent(message);
    expect(screen.getByRole("button", { name: "Reconnect" })).toBeEnabled();
  }
});

it("drops the address and Enter following a shortcut pressed before takeover confirmation after refresh", async () => {
  const first = await setup();
  await handBack();
  first.message({ type: "state", controller: "agent", controls: false });
  cleanup();

  render(<MachineDesktopPanel nodeId="node" initialContextId="context" />);
  const socket = Socket.instances[1]!;
  await connect(socket);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  const canvas = screen.getByLabelText(/Machine screen/);
  canvas.focus();
  const press = (key: string, ctrlKey = false) => fireEvent.keyDown(document.activeElement!, { key, ctrlKey });
  press("l", true);
  expect(inputs(socket)).toHaveLength(0);
  socket.message({ type: "state", controller: "owner", controls: true });
  act(() => vi.advanceTimersByTime(500));
  const address = "https://example.test/ticket";
  for (const key of address) press(key);
  press("Enter");
  expect(inputs(socket)).toHaveLength(0);

  canvas.focus();
  press("l", true);
  socket.message({ type: "state", controller: "owner", controls: true });
  for (const key of address) press(key);
  press("Enter");
  const payloads = inputs(socket).map(([frame]) => JSON.parse(new TextDecoder().decode(frame.slice(30))));
  expect(payloads).toEqual([
    { tool: "hotkey", arguments: { keys: ["CTRL", "L"] } },
    ...Array.from(address, text => ({ tool: "type_text", arguments: { text } })),
    { tool: "press_key", arguments: { key: "ENTER" } },
  ]);
});

function reportPrivacyRefusal(socket: Socket, modern: boolean, reason = "redactor_full") {
  const payload = new TextEncoder().encode(JSON.stringify({
    tool: "",
    event: "input_error",
    input_tool: modern ? "type_text" : "press_key",
    reason,
    code: 12407,
    ...(modern ? { input_paused: true } : {}),
    ...(modern && reason === "redactor_full" ? { text_not_inserted: true } : {}),
  }));
  const frame = new Uint8Array(30 + payload.length);
  frame.set([78, 89, 88, 77, 11, 0]);
  const hex = desktopSession.replaceAll("-", "");
  for (let n = 0; n < 16; n++) frame[n + 6] = Number.parseInt(hex.slice(2 * n, 2 * n + 2), 16);
  frame.set(payload, 30);
  act(() => socket.onmessage?.({ data: frame.buffer }));
}

it("uncertain delivery blocks input and hand-back across reconnect and remount without replay", async () => {
  const nodeId = "uncertain-delivery-node";
  const socket = await setup(nodeId);
  const canvas = screen.getByLabelText(/Machine screen/);
  fireEvent.paste(canvas, { clipboardData: { getData: () => "synthetic text" } });
  expect(inputs(socket)).toHaveLength(1);

  reportPrivacyRefusal(socket, true, "input_delivery_uncertain");
  const notice = screen.getByRole("alert");
  expect(notice).toHaveTextContent("Text may already have arrived.");
  expect(notice).toHaveTextContent("Restart the NyxID node on this machine, then reload this page.");
  expect(notice).toHaveTextContent("The agent may then see text typed before the restart.");
  expect(screen.getByRole("button", { name: "Hand back" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: /resume navigation/i })).not.toBeInTheDocument();
  fireEvent.keyDown(canvas, { key: "Enter" });
  const multiFramePaste = { clipboardData: { getData: () => "a".repeat(8193) } };
  fireEvent.paste(canvas, multiFramePaste);
  expect(screen.queryByText(/older NyxID/i)).not.toBeInTheDocument();
  await handBack();
  expect(inputs(socket)).toHaveLength(1);
  expect(commands(socket)).toEqual([]);

  act(() => socket.onclose?.({ code: 1006 }));
  expect(screen.getByText(/Text may already have arrived/)).toBeVisible();
  act(() => vi.advanceTimersByTime(1500));
  const next = Socket.instances[1]!;
  await connect(next, "owner", true);
  next.message({ type: "state", controller: "owner", controls: true });
  fireEvent.paste(screen.getByLabelText(/Machine screen/), multiFramePaste);
  expect(screen.getByText(/Text may already have arrived/)).toBeVisible();
  expect(inputs(next)).toEqual([]);
  cleanup();

  render(<MachineDesktopPanel nodeId={nodeId} initialContextId="context" />);
  const remounted = Socket.instances[2]!;
  await connect(remounted);
  expect(screen.getByRole("alert")).toHaveTextContent("The agent may then see text typed before the restart.");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: /resume navigation/i })).not.toBeInTheDocument();
  expect(inputs(remounted)).toEqual([]);
});

it("privacy refusal blocks text and keys until an explicit navigation grant", async () => {
  const socket = await setup();
  reportPrivacyRefusal(socket, true);
  expect(screen.getByRole("alert")).toHaveTextContent("this text was not entered");
  expect(screen.getByRole("alert")).toHaveTextContent("Reopening this panel does not free the privacy limit.");
  const canvas = screen.getByLabelText(/Machine screen/);
  fireEvent.keyDown(canvas, { key: "Enter" });
  fireEvent.paste(canvas, { clipboardData: { getData: () => "more text" } });
  expect(inputs(socket)).toHaveLength(0);
  expect(screen.getByRole("alert")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Hand back to resume navigation" }));
  expect(commands(socket)).toEqual([{ type: "hand_back" }]);
  socket.message({ type: "state", controller: "agent", controls: false });
  expect(screen.getByRole("alert")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Resume navigation" }));
  expect(commands(socket).at(-1)).toEqual({ type: "take_control" });
  fireEvent.keyDown(canvas, { key: "Tab" });
  expect(inputs(socket)).toHaveLength(0);
  socket.message({ type: "state", controller: "owner", controls: true });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(inputs(socket)).toHaveLength(0);
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(inputs(socket)).toHaveLength(1);
});

it("legacy privacy refusal remains visible across reconnect with honest copy", async () => {
  render(<MachineDesktopPanel nodeId="legacy-privacy-node" initialContextId="context" />);
  const socket = Socket.instances[0]!;
  await connect(socket);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  socket.message({ type: "state", controller: "owner", controls: true });
  reportPrivacyRefusal(socket, false);
  expect(screen.getByRole("alert")).toHaveTextContent("some text or earlier actions may already have arrived");
  expect(screen.getByRole("alert")).toHaveTextContent(/agent may then see text typed before the restart/i);
  expect(screen.getByRole("alert")).not.toHaveTextContent(/this text was not entered/i);
  expect(screen.queryByRole("button", { name: /resume navigation/i })).not.toBeInTheDocument();
  act(() => socket.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(1500));
  const next = Socket.instances[1]!;
  await connect(next);
  expect(screen.getByRole("alert")).toHaveTextContent("some text or earlier actions may already have arrived");
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  expect(commands(next)).toEqual([]);
});

it("restores a single restart notice from the connected snapshot with empty tab state", async () => {
  render(<MachineDesktopPanel nodeId="fresh-recovery-viewer" conversationId="fresh-recovery-conversation" />);
  const socket = Socket.instances[0]!;
  socket.message({
    type: "connected",
    controller: "returning",
    session_id: desktopSession,
    input_recovery: {
      version: 1,
      runtime_id: "runtime-1",
      session_id: desktopSession,
      delivery_state: "uncertain",
    },
    control_wait: { kind: "lease_active", retry_after_ms: 20_000 },
  });
  await drawFullFrame(socket, screen.getByLabelText(/Machine screen/));
  expect(screen.getByRole("alert")).toHaveTextContent("Text may already have arrived.");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Hand back" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Minimise desktop" }));
  expect(screen.getByRole("alert")).toBeVisible();
});

function deliverySnapshot(delivery_state: "confirmed" | "in_flight" | "uncertain", runtime_id = "first-runtime") {
  return { version: 1, runtime_id, session_id: desktopSession, delivery_state };
}

it("settles a checking refusal without restoring control, and honors late uncertainty", async () => {
  const socket = await setup("checking-delivery-node");
  await handBack();
  socket.message({
    type: "error", code: "input_delivery_uncertain", error_code: 12426,
    input_recovery: deliverySnapshot("in_flight"),
  });
  expect(screen.getByRole("alert")).toHaveTextContent("The control change is paused while the node checks text delivery.");
  expect(screen.getByRole("button", { name: "Hand back" })).toBeDisabled();

  const owner = { type: "state", controller: "owner", controls: true };
  socket.message({ ...owner, input_recovery: deliverySnapshot("confirmed", "stray-runtime") });
  expect(screen.getByRole("alert")).toHaveTextContent("checks text delivery");
  socket.message({ ...owner, input_recovery: deliverySnapshot("confirmed") });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  const canvas = screen.getByLabelText(/Machine screen/);
  expect(canvas).toHaveAttribute("tabindex", "-1");
  expect(canvas).not.toHaveFocus();
  expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
  expect(inputs(socket)).toEqual([]);
  expect(commands(socket)).toEqual([{ type: "hand_back", note: "" }]);

  socket.message({ ...owner, input_recovery: deliverySnapshot("uncertain") });
  socket.message({ ...owner, input_recovery: deliverySnapshot("confirmed") });
  expect(screen.getByRole("alert")).toHaveTextContent("Text may already have arrived.");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();

  const lateMessage = socket.onmessage!;
  act(() => socket.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(1500));
  const next = Socket.instances[1]!;
  next.message({
    type: "connected", session_id: desktopSession, controller: "returning",
    input_recovery: deliverySnapshot("confirmed", "new-runtime"),
    control_wait: { kind: "lease_active", retry_after_ms: 5_000 },
  });
  await drawFullFrame(next, canvas);
  act(() => lateMessage({ data: JSON.stringify({ ...owner, input_recovery: deliverySnapshot("uncertain") }) }));
  expect(screen.queryByText(/Text may already have arrived/)).not.toBeInTheDocument();
  expect(screen.getByText(/Try Take control again in 5 seconds/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  expect(inputs(next)).toEqual([]);
  expect(commands(next)).toEqual([]);
});

it("updates a typed lease wait with a monotonic clock and requires an explicit retry", async () => {
  render(<MachineDesktopPanel nodeId="lease-countdown-node" />);
  const socket = Socket.instances[0]!;
  await connect(socket, "owner");
  const take = screen.getByRole("button", { name: "Take control" });
  fireEvent.click(take);
  socket.message({
    type: "error", code: "desktop_control_lease_active", error_code: 12425,
    control_wait: { kind: "lease_active", retry_after_ms: 1_500 },
  });
  expect(screen.getByText(/Try Take control again in 2 seconds/)).toBeVisible();
  expect(screen.getByText(/This node cannot report recovery status/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  expect(take).toBeDisabled();
  fireEvent.click(take);

  act(() => vi.setSystemTime(Date.now() + 86_400_000));
  expect(take).toBeDisabled();
  act(() => vi.advanceTimersByTime(700));
  expect(screen.getByText(/Try Take control again in 1 second\./)).toBeVisible();
  socket.message({
    type: "state", controller: "owner", controls: false,
    control_wait: { kind: "lease_active", retry_after_ms: 2_100 },
  });
  expect(screen.getByText(/Try Take control again in 3 seconds/)).toBeVisible();
  act(() => vi.advanceTimersByTime(2_100));
  expect(screen.getByText(/Control has not changed automatically/)).toBeVisible();
  expect(take).toBeEnabled();
  expect(commands(socket)).toEqual([{ type: "take_control" }]);
  expect(inputs(socket)).toEqual([]);
  fireEvent.click(take);
  expect(commands(socket)).toEqual([{ type: "take_control" }, { type: "take_control" }]);
  expect(screen.getByLabelText(/Machine screen/)).toHaveAttribute("tabindex", "-1");

  socket.message({
    type: "state", controller: "owner", controls: false,
    control_wait: { kind: "lease_active", retry_after_ms: 8_000 },
  });
  act(() => socket.onclose?.({ code: 1006 }));
  expect(screen.queryByText(/Try Take control again in/)).not.toBeInTheDocument();
  expect(take).toBeDisabled();
});

it("reconnects after checking exhausts its retries and waits for a fresh control grant", async () => {
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="checking-transport-node" />);
  const canvas = screen.getByLabelText(/Machine screen/);
  const take = screen.getByRole("button", { name: "Take control" });
  const confirmed = deliverySnapshot("confirmed");
  const connected = { type: "connected", controller: "owner", session_id: desktopSession };
  const owner = { type: "state", controller: "owner", controls: true };
  const initial = Socket.instances[0]!;
  initial.message({ ...connected, input_recovery: confirmed });
  await drawFullFrame(initial, canvas);
  initial.message({
    type: "error", code: "input_delivery_uncertain", error_code: 12426,
    input_recovery: deliverySnapshot("in_flight"),
  });
  const cover = canvas.nextElementSibling;
  expect(cover).toHaveClass("backdrop-blur-md");
  for (let retry = 0; retry < MAX_DESKTOP_RETRIES; retry++) {
    const socket = Socket.instances.at(-1)!;
    act(() => socket.onerror?.());
    expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    act(() => socket.onclose?.({ code: 1006 }));
    expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    act(() => vi.advanceTimersByTime(1000 * 2 ** retry));
    expect(Socket.instances).toHaveLength(retry + 2);
  }
  act(() => Socket.instances.at(-1)!.onclose?.({ code: 1006 }));
  expect(screen.getByRole("alert")).toHaveTextContent("Desktop connection interrupted.");
  expect(screen.getByRole("alert")).toHaveTextContent("checks text delivery");
  expect(screen.queryByRole("button", { name: "Reload page after restarting the node" })).not.toBeInTheDocument();
  expect(take).toBeDisabled();
  expect(screen.getByRole("button", { name: "Hand back" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Stop" })).toBeDisabled();
  expect(canvas.nextElementSibling).toBe(cover);

  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(Socket.instances).toHaveLength(MAX_DESKTOP_RETRIES + 2);
  const replacement = Socket.instances.at(-1)!;
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  expect(canvas.nextElementSibling).toBe(cover);
  expect(take).toBeDisabled();
  replacement.message({ ...connected, input_recovery: confirmed });
  await drawFullFrame(replacement, canvas);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  replacement.message(owner);
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(replacement.send).not.toHaveBeenCalled();
  expect(canvas).toHaveAttribute("tabindex", "-1");
  expect(canvas).not.toHaveFocus();

  fireEvent.click(take);
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(commands(replacement)).toEqual([{ type: "take_control" }]);
  expect(inputs(replacement)).toEqual([]);
  replacement.message(owner);
  expect(canvas).toHaveAttribute("tabindex", "0");
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(inputs(replacement)).toHaveLength(1);

  replacement.message({ ...owner, input_recovery: deliverySnapshot("uncertain") });
  expect(screen.getByRole("alert")).toHaveTextContent("Text may already have arrived.");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
});
