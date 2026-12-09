import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachineDesktopPanel } from "./machine-desktop-panel";
const { contexts } = vi.hoisted(() => ({ contexts: vi.fn() }));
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
  expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({
    type: "take_control",
  });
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
  expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({
    type: "hand_back",
    note: "logged in",
  });
  act(() =>
    socket.message({ type: "state", controller: "agent", controls: false }),
  );
  const sent = socket.send.mock.calls.length;
  fireEvent.keyDown(canvas, { key: "x" });
  expect(socket.send).toHaveBeenCalledTimes(sent);
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({ type: "stop" });
  view.unmount();
  expect(socket.close).toHaveBeenCalledOnce();
});
it("clears authority after disconnect and reconnects with a fresh socket", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  grantDesktopControl(socket);
  act(() => socket.onclose?.());
  expect(screen.getByRole("alert")).toHaveTextContent("disconnected");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(Socket.instances).toHaveLength(2);
  expect(socket.close).toHaveBeenCalledOnce();
});
const desktopSession = "12345678-1234-4234-8234-123456789abc";

function desktopPacket(kind: number, payload: Uint8Array, sequence = 0n) {
  const bytes = new Uint8Array(30 + payload.length);
  bytes.set([78, 89, 88, 77, kind, 0]);
  const hex = desktopSession.replaceAll("-", "");
  for (let n = 0; n < 16; n++)
    bytes[6 + n] = Number.parseInt(hex.slice(n * 2, n * 2 + 2), 16);
  new DataView(bytes.buffer).setBigUint64(22, sequence);
  bytes.set(payload, 30);
  return bytes.buffer;
}

function framePacket(sequence: bigint, base: bigint, x = 64, y = 128, width = 1280) {
  const payload = new Uint8Array(24 + 3);
  payload.set([78, 89, 88, 68]);
  const view = new DataView(payload.buffer);
  const rectangle = base === 0n ? [width, 800, 0, 0, width, 800] : [width, 800, x, y, 64, 64];
  rectangle.forEach((value, n) => view.setUint16(4 + n * 2, value));
  view.setBigUint64(16, base);
  return desktopPacket(1, payload, sequence);
}

function cursorPacket(x: number, y: number) {
  const payload = new TextEncoder().encode(
    JSON.stringify({ tool: "move", cursor: { x, y } }),
  );
  return desktopPacket(11, payload);
}

function setupPresentation(target: HTMLElement) {
  const visible = {
    drawImage: vi.fn(), clearRect: vi.fn(), beginPath: vi.fn(),
    arc: vi.fn(), fill: vi.fn(), stroke: vi.fn(),
  };
  const offscreen = { drawImage: vi.fn() };
  const getContext = vi.mocked(HTMLCanvasElement.prototype.getContext);
  getContext.mockImplementation(function (this: HTMLCanvasElement) {
    return (this === target ? visible : offscreen) as unknown as CanvasRenderingContext2D;
  });
  const pending = new Map<number, FrameRequestCallback>();
  let nextId = 0;
  const request = vi.fn((callback: FrameRequestCallback) => {
    const id = nextId++;
    pending.set(id, callback);
    return id;
  });
  const cancel = vi.fn((id: number) => { pending.delete(id); });
  vi.stubGlobal("requestAnimationFrame", request);
  vi.stubGlobal("cancelAnimationFrame", cancel);
  return {
    visible, offscreen, request, cancel,
    advanceFrame() {
      const callbacks = [...pending.values()];
      pending.clear();
      act(() => callbacks.forEach((callback) => callback(performance.now())));
    },
  };
}

it("presents dependent dirty rectangles and the latest cursor in one canvas copy without resizing", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const target = screen.getByLabelText<HTMLCanvasElement>(/Machine screen/);
  const { visible, offscreen, request, advanceFrame } = setupPresentation(target);
  const setWidth = vi.spyOn(HTMLCanvasElement.prototype, "width", "set");
  const setHeight = vi.spyOn(HTMLCanvasElement.prototype, "height", "set");
  const close = vi.fn();
  const firstPatch = { width: 64, height: 64, close };
  const secondPatch = { width: 64, height: 64, close };
  vi.stubGlobal("createImageBitmap", vi.fn()
    .mockResolvedValueOnce({ width: 1280, height: 800, close })
    .mockResolvedValueOnce(firstPatch)
    .mockResolvedValueOnce(secondPatch));
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  await act(async () => {
    socket.onmessage?.({ data: cursorPacket(0.25, 0.25) });
    socket.onmessage?.({ data: framePacket(1n, 0n) });
  });
  advanceFrame();
  const surface = visible.drawImage.mock.lastCall![0];
  expect(visible.arc).toHaveBeenLastCalledWith(320, 200, 9, 0, Math.PI * 2);
  expect([target.width, target.height]).toEqual([1280, 800]);
  visible.drawImage.mockClear();
  visible.arc.mockClear();
  offscreen.drawImage.mockClear();
  request.mockClear();
  setWidth.mockClear();
  setHeight.mockClear();

  await act(async () => {
    socket.onmessage?.({ data: framePacket(2n, 1n) });
    socket.onmessage?.({ data: cursorPacket(0.5, 0.75) });
    socket.onmessage?.({ data: framePacket(3n, 2n, 192, 256) });
  });
  expect(offscreen.drawImage.mock.calls).toEqual([
    [firstPatch, 64, 128],
    [secondPatch, 192, 256],
  ]);
  expect(close).toHaveBeenCalledTimes(3);
  expect(socket.send).not.toHaveBeenCalled();
  expect(request).toHaveBeenCalledOnce();
  expect(visible.drawImage).not.toHaveBeenCalled();

  advanceFrame();
  expect(visible.drawImage.mock.calls).toEqual([[surface, 0, 0]]);
  expect(visible.arc.mock.calls).toEqual([[640, 600, 9, 0, Math.PI * 2]]);
  expect(setWidth).not.toHaveBeenCalled();
  expect(setHeight).not.toHaveBeenCalled();
});

it("requests and presents a recovery frame after a missing base", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const target = screen.getByLabelText<HTMLCanvasElement>(/Machine screen/);
  const { visible, request, advanceFrame } = setupPresentation(target);
  const close = vi.fn();
  const decode = vi.fn()
    .mockResolvedValueOnce({ width: 1280, height: 800, close })
    .mockResolvedValueOnce({ width: 1600, height: 800, close });
  vi.stubGlobal("createImageBitmap", decode);
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  await act(async () => socket.onmessage?.({ data: framePacket(1n, 0n) }));
  advanceFrame();
  const setWidth = vi.spyOn(HTMLCanvasElement.prototype, "width", "set");
  const setHeight = vi.spyOn(HTMLCanvasElement.prototype, "height", "set");
  request.mockClear();
  visible.drawImage.mockClear();

  await act(async () => socket.onmessage?.({ data: framePacket(4n, 3n) }));
  expect(decode).toHaveBeenCalledOnce();
  expect(socket.send.mock.calls).toEqual([[JSON.stringify({ type: "refresh_frame" })]]);
  expect(request).not.toHaveBeenCalled();

  await act(async () => socket.onmessage?.({ data: framePacket(5n, 0n, 0, 0, 1600) }));
  advanceFrame();
  expect(visible.drawImage).toHaveBeenCalledOnce();
  expect([target.width, target.height]).toEqual([1600, 800]);
  expect(setWidth.mock.contexts.filter((canvas) => canvas === target)).toHaveLength(1);
  expect(setHeight.mock.contexts).not.toContain(target);
});

it.each(["session switch", "unmount"])("cancels pending canvas presentation on %s", async (reason) => {
  const view = render(<MachineDesktopPanel nodeId="node" conversationId="old" />);
  const target = screen.getByLabelText(/Machine screen/);
  const { visible, request, cancel, advanceFrame } = setupPresentation(target);
  vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 1280, height: 800, close: vi.fn() }));
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  await act(async () => {
    socket.onmessage?.({ data: framePacket(1n, 0n) });
    socket.onmessage?.({ data: cursorPacket(0.5, 0.75) });
  });
  expect(request).toHaveBeenCalledOnce();

  if (reason === "session switch") {
    view.rerender(<MachineDesktopPanel nodeId="node" conversationId="new" />);
    expect(Socket.instances).toHaveLength(2);
  } else {
    view.unmount();
  }
  expect(socket.close).toHaveBeenCalledOnce();
  expect(cancel).toHaveBeenCalledWith(request.mock.results[0]!.value);
  advanceFrame();
  expect(visible.drawImage).not.toHaveBeenCalled();
  expect(visible.arc).not.toHaveBeenCalled();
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
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  expect(JSON.parse(Socket.instances[0]!.send.mock.lastCall![0])).toEqual({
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
  grantDesktopControl(dev);
  expect(screen.getByRole("button", { name: "Secure browser" })).toBeDisabled();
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

function grantDesktopControl(socket: Socket) {
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  socket.send.mockClear();
}

function setupCursorInput(grant = true) {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
  const view = render(<MachineDesktopPanel nodeId="node" />);
  const canvas = screen.getByLabelText<HTMLCanvasElement>(/Machine screen/);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 1280, 800));
  canvas.setPointerCapture = vi.fn();
  canvas.releasePointerCapture = vi.fn();
  const socket = Socket.instances[0]!;
  const move = (clientX: number, clientY = clientX) => fireEvent.pointerMove(canvas, { clientX, clientY });
  move(5);
  expect(socket.send).not.toHaveBeenCalled();
  if (grant) grantDesktopControl(socket);
  else act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  return { view, canvas, socket, move };
}

function sentDesktopInputs(socket: Socket) {
  return socket.send.mock.calls.flatMap(([frame]) =>
    frame instanceof ArrayBuffer
      ? [JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30))) as unknown]
      : [],
  );
}

it("sends A immediately and only the final valid move C at the end of the window", () => {
  const { socket, move } = setupCursorInput();
  move(10, 15);
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 15 } },
  ]);
  act(() => vi.advanceTimersByTime(10));
  move(20, 25);
  act(() => vi.advanceTimersByTime(10));
  move(30, 35);
  move(-1, 35);
  act(() => vi.advanceTimersByTime(19));
  expect(socket.send).toHaveBeenCalledTimes(1);
  act(() => vi.advanceTimersByTime(1));
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 15 } },
    { tool: "move_cursor", arguments: { x: 30, y: 35 } },
  ]);
  act(() => vi.advanceTimersByTime(80));
  expect(socket.send).toHaveBeenCalledTimes(2);
});

it("spaces continuously queued moves by at least 40 ms", () => {
  const { socket, move } = setupCursorInput();
  const sentAt: number[] = [];
  socket.send.mockImplementation(() => { sentAt.push(performance.now()); });
  for (let x = 10; x <= 130; x += 10) {
    move(x);
    act(() => vi.advanceTimersByTime(10));
  }
  act(() => vi.advanceTimersByTime(30));
  expect(sentAt).toEqual([0, 40, 80, 120, 160]);
  expect(sentDesktopInputs(socket).at(-1)).toEqual({ tool: "move_cursor", arguments: { x: 130, y: 130 } });
});

it.each([
  { tool: "click", clientX: 52, clientY: 61, args: { button: "left", count: 1, x: 52, y: 61 } },
  {
    tool: "drag", clientX: 90, clientY: 110,
    args: { button: "left", from_x: 50, from_y: 60, to_x: 90, to_y: 110, duration_ms: 40 },
  },
])("cancels the queued move on pointer press and uses the $tool coordinates", ({ tool, clientX, clientY, args }) => {
  const { canvas, socket, move } = setupCursorInput();
  move(10);
  move(20);
  fireEvent.pointerDown(canvas, { pointerId: 1, clientX: 50, clientY: 60, button: 0 });
  move(70);
  act(() => vi.advanceTimersByTime(40));
  expect(socket.send).toHaveBeenCalledTimes(1);
  fireEvent.pointerUp(canvas, { pointerId: 1, clientX, clientY });
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 10 } },
    { tool, arguments: args },
  ]);
});

it.each(["hand back", "lose control", "close", "switch", "unmount"])(
  "discards a pending move on %s",
  async (action) => {
    const { view, socket, move } = setupCursorInput();
    move(10);
    move(20);
    switch (action) {
      case "hand back":
        await act(async () => fireEvent.submit(screen.getByRole("button", { name: "Hand back" }).closest("form")!));
        expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({ type: "hand_back", note: "" });
        break;
      case "lose control":
        // A grant before the timer expires must not revive the old move.
        act(() => {
          socket.message({ type: "state", controller: "agent", controls: false });
          socket.message({ type: "state", controller: "owner", controls: true });
        });
        break;
      case "close":
        act(() => socket.onclose?.());
        expect(screen.getByRole("button", { name: "Reconnect" })).toBeVisible();
        break;
      case "switch":
        view.rerender(<MachineDesktopPanel nodeId="other-node" />);
        expect(socket.close).toHaveBeenCalledOnce();
        grantDesktopControl(Socket.instances[1]!);
        break;
      case "unmount":
        view.unmount();
        expect(socket.close).toHaveBeenCalledOnce();
        break;
    }
    act(() => vi.advanceTimersByTime(40));
    expect(sentDesktopInputs(socket)).toEqual([{ tool: "move_cursor", arguments: { x: 10, y: 10 } }]);
    if (action === "switch") {
      const replacement = Socket.instances[1]!;
      expect(replacement.send).not.toHaveBeenCalled();
      move(30);
      expect(sentDesktopInputs(replacement)).toEqual([{ tool: "move_cursor", arguments: { x: 30, y: 30 } }]);
    }
  },
);

it.each(["closed", "backlogged"])("checks a %s socket when the queued move is due", (condition) => {
  const { socket, move } = setupCursorInput();
  move(10);
  move(20);
  if (condition === "closed") socket.readyState = 3;
  else socket.bufferedAmount = 65537;
  act(() => vi.advanceTimersByTime(40));
  expect(socket.send).toHaveBeenCalledTimes(1);
  socket.readyState = Socket.OPEN;
  socket.bufferedAmount = 0;
  move(30);
  expect(sentDesktopInputs(socket).at(-1)).toEqual({ tool: "move_cursor", arguments: { x: 30, y: 30 } });
  expect(socket.send).toHaveBeenCalledTimes(2);
});

it.each([false, true])("rejects moves after Hand back while its reply is pending (owner heartbeat: %s)", async (heartbeat) => {
  const { socket, move } = setupCursorInput();
  act(() => vi.advanceTimersByTime(50));
  move(10);
  act(() => vi.advanceTimersByTime(10));
  move(20);
  await act(async () => fireEvent.submit(screen.getByRole("button", { name: "Hand back" }).closest("form")!));
  expect(JSON.parse(socket.send.mock.lastCall![0])).toEqual({ type: "hand_back", note: "" });
  move(30);
  if (heartbeat) {
    // A status sent before the relay reads Hand back can still say owner.
    act(() => socket.message({ type: "state", controller: "owner", controls: true }));
    move(40);
  }
  act(() => vi.advanceTimersByTime(30));
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 10 } },
  ]);
});

it("sends only one pending Take control and keeps same-grant heartbeat movement", () => {
  const { socket, move } = setupCursorInput(false);
  const take = screen.getByRole("button", { name: "Take control" });
  fireEvent.click(take);
  fireEvent.click(take);
  expect(socket.send.mock.calls).toEqual([[JSON.stringify({ type: "take_control" })]]);
  // A heartbeat already in flight does not finish the pending request.
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  fireEvent.click(take);
  move(5);
  expect(socket.send).toHaveBeenCalledOnce();
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  act(() => vi.advanceTimersByTime(50));
  move(10);
  act(() => vi.advanceTimersByTime(10));
  move(20);
  // With one takeover request, another true state is status for that grant.
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  act(() => vi.advanceTimersByTime(30));
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 10 } },
    { tool: "move_cursor", arguments: { x: 20, y: 20 } },
  ]);
});

it.each([false, true])("waits for Hand back before a fresh takeover and never replays the old grant's move (error: %s)", async (error) => {
  const { socket, move } = setupCursorInput();
  move(10);
  move(20);
  await act(async () => fireEvent.submit(screen.getByRole("button", { name: "Hand back" }).closest("form")!));
  const take = screen.getByRole("button", { name: "Take control" });
  expect(take).toBeDisabled();
  if (error) act(() => socket.message({ type: "error", message: "The control change could not finish." }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  expect(take).toBeDisabled();
  fireEvent.click(take);
  move(30);
  expect(socket.send.mock.calls.filter(([frame]) => typeof frame === "string")).toHaveLength(1);
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  expect(take).toBeEnabled();
  fireEvent.click(take);
  move(40);
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  act(() => vi.advanceTimersByTime(40));
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 10, y: 10 } },
  ]);
  move(50);
  move(60);
  act(() => vi.advanceTimersByTime(40));
  expect(sentDesktopInputs(socket).slice(1)).toEqual([
    { tool: "move_cursor", arguments: { x: 50, y: 50 } },
    { tool: "move_cursor", arguments: { x: 60, y: 60 } },
  ]);
});

it("requires a fresh Take control after a refused request", () => {
  const { socket, move } = setupCursorInput(false);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() => socket.message({ type: "error", message: "The control change could not finish." }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  move(10);
  expect(sentDesktopInputs(socket)).toEqual([]);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  expect(socket.send.mock.calls).toHaveLength(2);
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  move(20);
  expect(sentDesktopInputs(socket)).toEqual([
    { tool: "move_cursor", arguments: { x: 20, y: 20 } },
  ]);
});
