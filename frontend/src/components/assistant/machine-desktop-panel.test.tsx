import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachineDesktopPanel } from "./machine-desktop-panel";
const { contexts } = vi.hoisted(() => ({ contexts: vi.fn() }));
vi.mock("@tanstack/react-router", () => ({
  Link: ({ children, to }: { children: React.ReactNode; to: string }) => <a href={to}>{children}</a>,
}));
vi.mock("@/hooks/use-public-config", () => ({
  usePublicConfig: () => ({ data: { node_ws_url: "https://nyxid.example" } }),
}));
vi.mock("@/hooks/use-machines", () => ({
  useMachineDesktops: () => ({ data: [] }),
}));
vi.mock("@/hooks/use-machine-access", () => ({
  useMachineContexts: contexts,
}));
class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 1;
  bufferedAmount = 0;
  binaryType = "";
  onmessage: ((event: { data: string | ArrayBuffer }) => void) | null = null;
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  send = vi.fn();
  close = vi.fn();
  readonly url: string;
  constructor(url: string) {
    this.url = url;
    Socket.instances.push(this);
  }
  message(value: unknown) {
    this.onmessage?.({ data: JSON.stringify(value) });
  }
  lastControl() {
    return JSON.parse(this.send.mock.lastCall![0]) as { type: string; request_id: string; note?: string };
  }
}
beforeEach(() => {
  contexts.mockReturnValue({ data: [], isError: false });
  Socket.instances = [];
  vi.stubGlobal("WebSocket", Socket);
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    clearRect: vi.fn(),
  } as unknown as CanvasRenderingContext2D);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});
it("uses the browser's authenticated origin even when node ingress is on another host", () => {
  render(<MachineDesktopPanel nodeId="node" conversationId="thread" />);
  const url = new URL(Socket.instances[0]!.url);
  expect(url.host).toBe(window.location.host);
  expect(url.pathname).toBe("/api/v1/assistant/nyxagent/machines/node/desktop");
  expect(url.searchParams.get("conversation_id")).toBe("thread");
});
it("can manually reconnect when the initial connection never finishes", () => {
  vi.useFakeTimers();
  render(<MachineDesktopPanel nodeId="node" />);
  const stalled = Socket.instances[0]!;
  expect(screen.getByText("Connecting…")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  act(() => vi.advanceTimersByTime(7999));
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  act(() => vi.advanceTimersByTime(1));
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(stalled.close).toHaveBeenCalledOnce();
  expect(Socket.instances).toHaveLength(2);
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  act(() => Socket.instances[1]!.message({ type: "connected", session_id: "id", controller: "agent" }));
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
});
it("offers reconnect immediately on an error and cancels the stall timer on connection", () => {
  vi.useFakeTimers();
  render(<MachineDesktopPanel nodeId="node" />);
  act(() => Socket.instances[0]!.onerror?.());
  expect(screen.getByRole("button", { name: "Reconnect" })).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  act(() => Socket.instances[1]!.message({ type: "connected", session_id: "id", controller: "agent" }));
  act(() => vi.advanceTimersByTime(9000));
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
});
it.each([
  ["taking", "Takeover awaiting confirmation"],
  ["returning", "Release awaiting confirmation"],
])("can retry a pending server control change (%s)", (controller, label) => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({
    type: "connected", session_id: "id", controller, control_results: true,
  }));
  expect(screen.getByText(label)).toBeVisible();
  expect(screen.getByRole("img", { name: label })).toHaveClass("bg-warning");
  expect(screen.queryByText("Viewing only")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Dev browser" })).toBeDisabled();
  expect(screen.getByRole("link", { name: "Back to machines" })).toBeVisible();

  fireEvent.click(screen.getByRole("button", { name: "Retry takeover" }));
  const first = socket.lastControl();
  expect(first).toMatchObject({ type: "take_control", request_id: expect.any(String) });
  expect(screen.getByRole("button", { name: "Taking control…" })).toBeDisabled();
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), { key: "x" });
  expect(socket.send).toHaveBeenCalledOnce();
  act(() => socket.message({
    type: "control_result", action: "take_control", request_id: first.request_id, ok: false,
  }));
  expect(screen.getByRole("alert")).toHaveTextContent("Could not take desktop control.");
  fireEvent.click(screen.getByRole("button", { name: "Retry takeover" }));
  const second = socket.lastControl();
  expect(second.request_id).not.toEqual(first.request_id);
  act(() => {
    socket.message({ type: "state", controller: "owner", controls: true });
    socket.message({ type: "control_result", action: "take_control", request_id: second.request_id, ok: true });
  });
  expect(screen.getByText("You are in control")).toBeVisible();
  expect(screen.getByRole("button", { name: "Exit control" })).toBeEnabled();
});
it("watches, requests control, protects owner input, and hands back with a note", async () => {
  const view = render(
    <MachineDesktopPanel
      nodeId="node"
      conversationId="thread"
      reason="Please sign in"
    />,
  );
  const socket = Socket.instances[0]!;
  expect(screen.getByText("Connecting…")).toBeInTheDocument();
  expect(screen.getByRole("status")).toHaveTextContent("Please sign in");
  act(() =>
    socket.message({
      type: "connected",
      session_id: "12345678-1234-4234-8234-123456789abc",
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  fireEvent.keyDown(canvas, { key: "x" });
  expect(socket.send).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  expect(socket.lastControl()).toEqual({
    type: "take_control",
    request_id: expect.any(String),
  });
  expect(screen.getByRole("button", { name: "Taking control…" })).toBeDisabled();
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  expect(screen.getByRole("button", { name: "Taking control…" })).toBeDisabled();
  act(() =>
    socket.message({ type: "state", controller: "owner", controls: true }),
  );
  expect(screen.getByText("You are in control")).toBeInTheDocument();
  fireEvent.keyDown(canvas, { key: "ArrowLeft" });
  const frame = socket.send.mock.lastCall![0] as ArrayBuffer;
  expect(
    JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30))),
  ).toEqual({ tool: "press_key", arguments: { key: "LEFT" } });
  fireEvent.change(screen.getByLabelText("Hand-back note"), {
    target: { value: "logged in" },
  });
  await act(async () =>
    fireEvent.submit(
      screen.getByRole("button", { name: "Hand back" }).closest("form")!,
    ),
  );
  expect(socket.lastControl()).toEqual({
    type: "hand_back",
    note: "logged in",
    request_id: expect.any(String),
  });
  expect(screen.getByRole("button", { name: "Handing back control…" })).toBeDisabled();
  act(() =>
    socket.message({ type: "state", controller: "agent", controls: false }),
  );
  const sent = socket.send.mock.calls.length;
  fireEvent.keyDown(canvas, { key: "x" });
  expect(socket.send).toHaveBeenCalledTimes(sent);
  expect(screen.getByText("Desktop control handed back.")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  expect(socket.lastControl()).toEqual({ type: "stop" });
  view.unmount();
  expect(socket.close).toHaveBeenCalledOnce();
});
it("waits for the matching control result, retains failed hand-back notes, and keeps control after Stop", async () => {
  render(<MachineDesktopPanel nodeId="node" conversationId="thread" />);
  const socket = Socket.instances[0]!;
  const state = (controller: string, controls: boolean) => act(() => socket.message({ type: "state", controller, controls }));
  const result = (action: string, requestId: string, ok: boolean, message?: string) => act(() =>
    socket.message({ type: "control_result", request_id: requestId, action, ok, message }),
  );
  act(() => socket.message({ type: "connected", session_id: "id", controller: "agent", control_results: true }));
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  const take = socket.lastControl();
  fireEvent.click(screen.getByRole("button", { name: "Taking control…" }));
  expect(socket.send).toHaveBeenCalledTimes(1);
  state("owner", true);
  result("take_control", "stale", true);
  expect(screen.getByRole("button", { name: "Taking control…" })).toBeDisabled();
  result("take_control", take.request_id, true);
  expect(screen.getByText("You have desktop control.")).toBeVisible();

  const note = screen.getByLabelText("Hand-back note");
  fireEvent.change(note, { target: { value: "keep this note" } });
  await act(async () => fireEvent.submit(note.closest("form")!));
  const failedHandBack = socket.lastControl();
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  const stop = socket.lastControl();
  result("hand_back", failedHandBack.request_id, false, "Hand back was refused.");
  expect(screen.getByRole("alert")).toHaveTextContent("Hand back was refused.");
  state("owner", true);
  expect(screen.getByRole("button", { name: "Stopping agent…" })).toBeDisabled();
  result("stop", stop.request_id, true);
  expect(screen.getByText("Stop request accepted.")).toBeVisible();
  expect(screen.getByRole("alert")).toHaveTextContent("Hand back was refused.");
  expect(screen.getByText("You are in control")).toBeInTheDocument();
  expect(note).toHaveValue("keep this note");

  await act(async () => fireEvent.submit(note.closest("form")!));
  const handBack = socket.lastControl();
  expect(handBack.note).toBe("keep this note");
  state("agent", false);
  expect(screen.getByRole("button", { name: "Handing back control…" })).toBeDisabled();
  result("hand_back", failedHandBack.request_id, true);
  expect(screen.getByRole("button", { name: "Handing back control…" })).toBeDisabled();
  result("hand_back", handBack.request_id, true);
  expect(screen.getByText("Desktop control handed back.")).toBeVisible();
  state("owner", true);
  expect(screen.getByLabelText("Hand-back note")).toHaveValue("");
});

it("reports a legacy Stop as sent immediately and surfaces a specific refusal", () => {
  vi.useFakeTimers();
  render(<MachineDesktopPanel nodeId="node" conversationId="thread" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: "id", controller: "agent" }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  const sent = "Stop request sent. This server cannot confirm the result.";
  expect(socket.lastControl()).toEqual({ type: "stop" });
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  expect(socket.send).toHaveBeenCalledTimes(1);
  expect(screen.getByText(sent)).toBeVisible();
  expect(screen.getByRole("button", { name: "Hand back" })).toBeEnabled();
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  act(() => vi.advanceTimersByTime(15_000));
  expect(screen.getByText(sent)).toBeVisible();
  expect(screen.queryByText("Stop request accepted.")).not.toBeInTheDocument();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  act(() => socket.message({
    type: "error",
    message: "No agent turn is linked to this desktop. Take control to pause work in this context.",
  }));
  expect(screen.queryByText(sent)).not.toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("No agent turn is linked to this desktop.");
});

it("times out a missing correlated Stop result and clears pending actions on reconnect", () => {
  vi.useFakeTimers();
  render(<MachineDesktopPanel nodeId="node" conversationId="thread" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: "id", controller: "agent", control_results: true }));
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  expect(screen.getByRole("button", { name: "Stopping agent…" })).toBeDisabled();
  act(() => vi.advanceTimersByTime(15_000));
  expect(screen.getByRole("alert")).toHaveTextContent("Stop confirmation timed out");
  expect(screen.queryByText("Stop request accepted.")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  act(() => socket.onclose?.());
  expect(screen.getByText(/desktop disconnected before confirmation/)).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  const next = Socket.instances[1]!;
  act(() => next.message({ type: "connected", session_id: "next", controller: "agent" }));
  act(() => vi.advanceTimersByTime(15_000));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Stop agent" })).toBeEnabled();
});

it("clears authority after disconnect and reconnects with a fresh socket", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      session_id: "12345678-1234-4234-8234-123456789abc",
      controller: "owner",
      controls: true,
    }),
  );
  act(() => socket.onclose?.());
  expect(screen.getByRole("alert")).toHaveTextContent("disconnected");
  expect(screen.getByRole("button", { name: "Control this computer" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(Socket.instances).toHaveLength(2);
  expect(socket.close).toHaveBeenCalledOnce();
});

it("starts standalone in viewing mode and waits for release before offering Back to machines", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  const state = (controller: string, controls: boolean) => act(() => socket.message({ type: "state", controller, controls }));
  const result = (action: string, request_id: string, ok: boolean) => act(() =>
    socket.message({ type: "control_result", request_id, action, ok }),
  );
  act(() => socket.message({ type: "connected", session_id: "id", controller: "agent", control_results: true }));
  const canvas = screen.getByLabelText(/Machine screen/);
  const viewing = screen.getByText("Viewing only");
  const hint = screen.getByText(/use another device to avoid a repeating picture/);
  const take = screen.getByRole("button", { name: "Control this computer" });
  expect(viewing).toBeVisible();
  expect(hint).toBeVisible();
  expect(hint.compareDocumentPosition(canvas) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(take.compareDocumentPosition(canvas) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(screen.queryByRole("button", { name: /Stop agent|Hand back/ })).toBeNull();
  expect(screen.getByRole("link", { name: "Back to machines" })).toHaveAttribute("href", "/assistant/machines");
  fireEvent.click(take);
  expect(screen.queryByRole("link", { name: "Back to machines" })).toBeNull();
  const takeRequest = socket.lastControl();
  state("owner", true);
  result("take_control", takeRequest.request_id, true);
  expect(screen.getByText("You are in control")).toBeVisible();
  expect(screen.queryByLabelText("Hand-back note")).toBeNull();
  expect(screen.getByText(/Option\+Shift\+Esc on Mac\) to exit control/)).toBeVisible();
  const exit = screen.getByRole("button", { name: "Exit control" });
  expect(exit.compareDocumentPosition(canvas) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  fireEvent.click(exit);
  const firstExit = socket.lastControl();
  expect(firstExit).toEqual({ type: "hand_back", request_id: expect.any(String) });
  expect(screen.getByRole("button", { name: "Exiting control…" })).toBeDisabled();
  result("hand_back", firstExit.request_id, false);
  expect(screen.getByRole("alert")).toHaveTextContent("Could not exit desktop control.");
  expect(screen.getByRole("button", { name: "Exit control" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Exit control" }));
  const retryExit = socket.lastControl();
  state("agent", false);
  expect(screen.queryByRole("link", { name: "Back to machines" })).toBeNull();
  result("hand_back", retryExit.request_id, true);
  expect(screen.getByText("Desktop control ended.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Back to machines" })).toBeVisible();
});

it("keeps standalone viewing neutral on a reused task desktop", () => {
  render(<MachineDesktopPanel nodeId="node" reason="Please sign in" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: "id", controller: "requested", reason: "Please sign in" }));
  expect(screen.getByText("Viewing only")).toBeVisible();
  expect(screen.queryByText(/Needs you|Please sign in/i)).toBeNull();
  act(() => socket.message({ type: "state", controller: "owner", controls: false }));
  expect(screen.getByText("Owner in control in another tab")).toBeVisible();
});
it("sends touch keyboard input only under owner control and retains text while the socket is busy", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  const label = "Type in the selected field on the remote computer";
  expect(screen.queryByLabelText(label)).not.toBeInTheDocument();
  act(() => socket.message({
    type: "connected", session_id: "12345678-1234-4234-8234-123456789abc",
    controller: "owner", controls: true,
  }));
  expect(screen.queryByLabelText(label)).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Keyboard" }));
  const field = screen.getByLabelText(label);
  expect(field).toHaveFocus();
  expect(field).toHaveAttribute("type", "password");
  const form = field.closest("form")!;
  const sentInput = () => {
    const frame = socket.send.mock.lastCall![0] as ArrayBuffer;
    return JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30)));
  };
  fireEvent.change(field, { target: { value: "fixture text" } });
  socket.bufferedAmount = 65537;
  await act(async () => fireEvent.submit(form));
  expect(field).toHaveValue("fixture text");
  expect(socket.send).not.toHaveBeenCalled();
  socket.bufferedAmount = 0;
  await act(async () => fireEvent.submit(form));
  expect(sentInput()).toEqual({ tool: "type_text", arguments: { text: "fixture text" } });
  expect(field).toHaveValue("");
  expect(screen.queryByRole("button", { name: /Backspace|Enter|Scroll down/, hidden: true })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Hide keyboard" }));
  expect(screen.queryByLabelText(label)).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Keyboard" })).toHaveFocus();
  const canvas = screen.getByLabelText(/Machine screen/);
  fireEvent.keyDown(canvas, { key: "Escape" });
  expect(sentInput()).toEqual({ tool: "press_key", arguments: { key: "ESC" } });
  fireEvent.keyDown(canvas, { key: "Escape", altKey: true, shiftKey: true });
  expect(socket.lastControl()).toEqual({ type: "hand_back", request_id: expect.any(String) });
  const sent = socket.send.mock.calls.length;
  fireEvent.keyDown(canvas, { key: "Escape", altKey: true, shiftKey: true });
  fireEvent.keyDown(canvas, { key: "ArrowLeft" });
  expect(socket.send).toHaveBeenCalledTimes(sent);
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  expect(screen.queryByLabelText(label)).not.toBeInTheDocument();
});

it("uses taps and vertical swipes for touch and preserves dragging with a mouse", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({
    type: "connected", session_id: "12345678-1234-4234-8234-123456789abc",
    controller: "owner", controls: true,
  }));
  const canvas = screen.getByLabelText(/Machine screen/);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 640, 400));
  const sentInput = () => {
    const frame = socket.send.mock.lastCall![0] as ArrayBuffer;
    return JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30)));
  };
  const start = { pointerId: 1, pointerType: "touch", button: 0, clientX: 320, clientY: 200 };
  fireEvent.pointerDown(canvas, start);
  fireEvent.pointerUp(canvas, { ...start, clientY: 203 });
  expect(sentInput()).toEqual({ tool: "click", arguments: { x: 640, y: 400, button: "left", count: 1 } });

  fireEvent.pointerDown(canvas, start);
  fireEvent.pointerUp(canvas, { ...start, clientY: 80 });
  expect(sentInput()).toEqual({ tool: "scroll", arguments: { x: 640, y: 400, direction: "down", amount: 3 } });
  fireEvent.pointerDown(canvas, start);
  fireEvent.pointerUp(canvas, { ...start, clientY: 280 });
  expect(sentInput()).toEqual({ tool: "scroll", arguments: { x: 640, y: 400, direction: "up", amount: 2 } });

  const mouseStart = { ...start, pointerType: "mouse" };
  fireEvent.pointerDown(canvas, mouseStart);
  fireEvent.pointerUp(canvas, { ...mouseStart, clientY: 80 });
  expect(sentInput()).toEqual({
    tool: "drag",
    arguments: { from_x: 640, from_y: 400, to_x: 640, to_y: 160, button: "left", duration_ms: expect.any(Number) },
  });
});

it("forwards pointer input when capture is unavailable and recovers after losing a captured pointer", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({
    type: "connected", session_id: "12345678-1234-4234-8234-123456789abc",
    controller: "owner", controls: true,
  }));
  const canvas = screen.getByLabelText(/Machine screen/);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 640, 400));
  const capture = vi.spyOn(canvas, "setPointerCapture").mockImplementation(() => {
    throw new DOMException("Pointer not active", "NotFoundError");
  });
  const point = { pointerId: 1, button: 0, clientX: 320, clientY: 200 };
  fireEvent.pointerDown(canvas, point);
  fireEvent.pointerUp(canvas, point);
  expect(canvas).toHaveFocus();
  const frame = socket.send.mock.lastCall![0] as ArrayBuffer;
  expect(JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30)))).toEqual({
    tool: "click",
    arguments: { x: 640, y: 400, button: "left", count: 1 },
  });

  capture.mockImplementation(() => {});
  fireEvent.pointerDown(canvas, point);
  fireEvent.lostPointerCapture(canvas, point);
  fireEvent.pointerUp(canvas, point);
  expect(socket.send).toHaveBeenCalledTimes(1);
  fireEvent.pointerDown(canvas, point);
  fireEvent.pointerUp(canvas, { ...point, pointerId: 2 });
  expect(socket.send).toHaveBeenCalledTimes(1);
  fireEvent.pointerUp(canvas, point);
  expect(socket.send).toHaveBeenCalledTimes(2);
});

it("paints ordered dirty rectangles and requests a full frame when a base is missing", async () => {
  const drawImage = vi.fn();
  vi.mocked(HTMLCanvasElement.prototype.getContext).mockReturnValue({
    drawImage,
    clearRect: vi.fn(),
  } as unknown as CanvasRenderingContext2D);
  const close = vi.fn();
  const decode = vi
    .fn()
    .mockResolvedValueOnce({ width: 1280, height: 800, close })
    .mockResolvedValueOnce({ width: 64, height: 64, close });
  vi.stubGlobal("createImageBitmap", decode);
  const id = "12345678-1234-4234-8234-123456789abc";
  const packet = (sequence: bigint, base: bigint) => {
    const bytes = new Uint8Array(54 + 3);
    bytes.set([78, 89, 88, 77, 1, 0]);
    const hex = id.replaceAll("-", "");
    for (let n = 0; n < 16; n++)
      bytes[6 + n] = Number.parseInt(hex.slice(n * 2, n * 2 + 2), 16);
    const view = new DataView(bytes.buffer);
    view.setBigUint64(22, sequence);
    bytes.set([78, 89, 88, 68], 30);
    const rectangle =
      base === 0n ? [1280, 800, 0, 0, 1280, 800] : [1280, 800, 64, 128, 64, 64];
    rectangle.forEach((value, n) => view.setUint16(34 + n * 2, value));
    view.setBigUint64(46, base);
    return bytes.buffer;
  };
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({ type: "connected", session_id: id, controller: "agent" }),
  );
  await act(async () => {
    socket.onmessage?.({ data: packet(1n, 0n) });
    socket.onmessage?.({ data: packet(2n, 1n) });
  });
  expect(decode).toHaveBeenCalledTimes(2);
  expect(drawImage).toHaveBeenCalledWith(
    expect.objectContaining({ width: 64 }),
    64,
    128,
  );
  expect(close).toHaveBeenCalledTimes(2);
  await act(async () => socket.onmessage?.({ data: packet(4n, 3n) }));
  expect(decode).toHaveBeenCalledTimes(2);
  expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({
    type: "refresh_frame",
  });
});

it("remembers a collapsed strip per conversation and keeps its Stop control", () => {
  localStorage.clear();
  const view = render(
    <MachineDesktopPanel
      nodeId="node"
      conversationId="collapse-thread"
      name="Work machine"
      turnActive
    />,
  );
  act(() =>
    Socket.instances[0]!.message({
      type: "connected",
      session_id: "id",
      controller: "agent",
    }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Minimise desktop" }));
  expect(screen.getByRole("button", { name: "Show desktop" })).toHaveAttribute(
    "aria-expanded",
    "false",
  );
  expect(screen.getByLabelText(/Machine screen/)).not.toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Stop agent" }));
  expect(Socket.instances[0]!.lastControl()).toEqual({
    type: "stop",
  });
  view.unmount();
  const reopened = render(
    <MachineDesktopPanel nodeId="node" conversationId="collapse-thread" />,
  );
  expect(
    screen.getByRole("button", { name: "Show desktop" }),
  ).toBeInTheDocument();
  reopened.unmount();
  render(<MachineDesktopPanel nodeId="node" conversationId="another-thread" />);
  expect(
    screen.getByRole("button", { name: "Minimise desktop" }),
  ).toBeInTheDocument();
  localStorage.clear();
});

it("collapses after a turn ends without recent machine activity", () => {
  vi.useFakeTimers();
  const view = render(
    <MachineDesktopPanel
      nodeId="node"
      conversationId="idle-thread"
      turnActive
    />,
  );
  act(() =>
    Socket.instances[0]!.message({
      type: "connected",
      session_id: "id",
      controller: "agent",
    }),
  );
  view.rerender(
    <MachineDesktopPanel
      nodeId="node"
      conversationId="idle-thread"
      turnActive={false}
    />,
  );
  act(() => vi.advanceTimersByTime(3001));
  expect(
    screen.getByRole("button", { name: "Show desktop" }),
  ).toBeInTheDocument();
  view.unmount();
  vi.useRealTimers();
  localStorage.clear();
});

it("switches capture sockets by display and keeps owner input on its controller", () => {
  const view = render(<MachineDesktopPanel nodeId="node" />);
  const secure = Socket.instances[0]!;
  expect(secure.url).not.toContain("display=dev");
  expect(
    screen.getByRole("button", { name: "Secure browser" }),
  ).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(screen.getByRole("button", { name: "Dev browser" }));
  expect(secure.close).toHaveBeenCalledOnce();
  const dev = Socket.instances[1]!;
  expect(dev.url).toContain("display=dev");
  act(() =>
    dev.message({
      type: "connected",
      session_id: "12345678-1234-4234-8234-123456789abc",
      controller: "owner",
      controls: true,
    }),
  );
  expect(screen.getByRole("button", { name: "Secure browser" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Dev browser" }));
  expect(screen.getByRole("button", { name: "Exit control" })).toBeEnabled();
  expect(screen.queryByText("Connecting…")).not.toBeInTheDocument();
  expect(Socket.instances).toHaveLength(2);
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), {
    key: "ArrowLeft",
  });
  expect(dev.send).toHaveBeenCalledOnce();
  expect(secure.send).not.toHaveBeenCalled();
  view.unmount();
});

it("offers named context choices without exposing context ids in labels", () => {
  contexts.mockReturnValue({
    data: [{
      context_id: "ctx-secret",
      agent_id: "agent-secret",
      agent_name: "Luna",
      actor_label: "Owner session",
      group_id: null,
      generation: 2,
    }],
    isError: false,
  });
  render(<MachineDesktopPanel nodeId="node" />);
  fireEvent.click(screen.getByRole("combobox", { name: "Desktop context" }));
  expect(screen.getByRole("option", { name: /Luna · Owner session/ })).toBeInTheDocument();
  expect(screen.queryByText("ctx-secret")).not.toBeInTheDocument();
});

it("labels an unattributed persisted context as Unknown agent", () => {
  contexts.mockReturnValue({
    data: [{
      context_id: "legacy-context",
      agent_id: "old-agent",
      agent_name: "Unknown agent",
      actor_label: "Owner session",
      group_id: null,
      generation: 1,
    }],
    isError: false,
  });
  render(<MachineDesktopPanel nodeId="node" />);
  fireEvent.click(screen.getByRole("combobox", { name: "Desktop context" }));
  expect(screen.getByRole("option", { name: /Unknown agent · Owner session/ })).toBeInTheDocument();
});
