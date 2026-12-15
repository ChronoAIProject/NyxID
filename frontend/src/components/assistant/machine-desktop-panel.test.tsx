import { act, fireEvent, render, screen } from "@testing-library/react";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachineDesktopPage } from "@/pages/machine-desktop";
import { getAssistantIdentityUserId, transitionAssistantIdentity } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { MachineDesktopPanel } from "./machine-desktop-panel";
const { contexts, access } = vi.hoisted(() => ({ contexts: vi.fn(), access: vi.fn() }));
vi.mock("@/hooks/use-public-config", () => ({
  usePublicConfig: () => ({ data: { node_ws_url: "https://nyxid.example" } }),
}));
vi.mock("@/hooks/use-machines", () => ({
  useMachineDesktops: () => ({ data: [] }),
}));
vi.mock("@/hooks/use-machine-access", () => ({
  useMachineContexts: contexts,
  useMachineAccess: access,
}));
class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 1;
  bufferedAmount = 0;
  binaryType = "";
  onmessage: ((event: { data: string | ArrayBuffer }) => void) | null = null;
  onopen: (() => void) | null = null;
  onclose: ((event: { code: number; reason?: string }) => void) | null = null;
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
  access.mockReturnValue({ data: [] });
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
it("shows only the current request across takeover, hand-back and reconnect", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" reason="Old request" />);
  const socket = Socket.instances[0]!;
  act(() => socket.message({ type: "connected", session_id: "id", controller: "requested", reason: "Please sign in" }));
  await drawFullFrame(socket, setupPresentation(screen.getByLabelText(/Machine screen/)));
  expect(screen.getByText(/Please sign in/)).toBeVisible();
  for (const controller of ["taking", "owner", "returning", "agent"]) {
    act(() => socket.message({ type: "state", controller, controls: false, reason: "Please sign in" }));
    expect(screen.queryByText(/NyxBot needs you/)).toBeNull();
  }
  act(() => socket.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(1000));
  act(() => Socket.instances[1]!.message({ type: "connected", session_id: "id", controller: "agent", reason: "Old request" }));
  expect(screen.queryByText(/NyxBot needs you/)).toBeNull();
});

it("offers Dev in a separated context only with developer browser access", () => {
  contexts.mockReturnValue({ data: [{ context_id: "ctx", agent_id: "agent", agent_name: "Bot" }] });
  const panel = () => <MachineDesktopPanel nodeId="node" initialContextId="ctx" />;
  access.mockReturnValue({ data: [{ node_id: "node", capabilities: { developer_browser: false } }] });
  const view = render(panel());
  expect(screen.queryByRole("button", { name: "Dev browser" })).toBeNull();
  access.mockReturnValue({ data: [{ node_id: "node", capabilities: { developer_browser: true } }] });
  view.rerender(panel());
  expect(screen.getByRole("button", { name: "Dev browser" })).toBeEnabled();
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
  await drawFullFrame(socket, setupPresentation(canvas));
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
it("automatically recovers a fresh frame and requires another server-confirmed takeover", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  const canvas = screen.getByLabelText(/Machine screen/);
  const presentation = setupPresentation(canvas);
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  await drawFullFrame(socket, presentation);
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  fireEvent.keyDown(canvas, { key: "x" });
  expect(socket.send.mock.calls.filter(([data]) => data instanceof ArrayBuffer)).toHaveLength(1);
  const oldMessage = socket.onmessage;
  act(() => socket.onclose?.({ code: 1006 }));
  expect(screen.getByText("Reconnecting to the desktop… (1/4)")).toBeVisible();
  expect(presentation.visible.clearRect).toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(999));
  expect(Socket.instances).toHaveLength(1);
  act(() => vi.advanceTimersByTime(1));
  const recovered = Socket.instances[1]!;
  await drawFullFrame(recovered, presentation);
  expect(presentation.visible.drawImage).toHaveBeenCalledTimes(1);
  act(() =>
    recovered.message({
      type: "connected",
      session_id: desktopSession,
      controller: "owner",
      controls: true,
    }),
  );
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  await act(async () => oldMessage?.({ data: framePacket(9n, 0n) }));
  await act(async () => recovered.onmessage?.({ data: framePacket(2n, 1n) }));
  presentation.advanceFrame();
  expect(presentation.visible.drawImage).toHaveBeenCalledTimes(1);
  await drawFullFrame(recovered, presentation);
  expect(presentation.visible.drawImage).toHaveBeenCalledTimes(2);
  act(() => recovered.message({ type: "state", controller: "owner", controls: true }));
  fireEvent.keyDown(canvas, { key: "y" });
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  fireEvent.keyDown(canvas, { key: "y" });
  expect(recovered.send.mock.calls.filter(([data]) => data instanceof ArrayBuffer)).toHaveLength(0);
  act(() => recovered.message({ type: "state", controller: "owner", controls: true }));
  fireEvent.keyDown(canvas, { key: "x", repeat: true });
  fireEvent.keyDown(canvas, { key: "y" });
  const replay = recovered.send.mock.calls.filter(([data]) => data instanceof ArrayBuffer);
  expect(replay).toHaveLength(1);
  expect(new DataView(replay[0]![0]).getBigUint64(22)).toBe(1n);
});

it("exhausts four handshake failures, offers manual reconnect, and stops immediately on policy refusal", () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" />);
  act(() => Socket.instances[0]!.message({ type: "connected", session_id: desktopSession }));
  for (const [index, delay] of [1000, 2000, 4000, 8000].entries()) {
    act(() => Socket.instances[index]!.onclose?.({ code: 1006 }));
    act(() => vi.advanceTimersByTime(delay));
    expect(Socket.instances).toHaveLength(index + 2);
  }
  act(() => Socket.instances[4]!.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(60_000));
  expect(Socket.instances).toHaveLength(5);
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  act(() => {
    Socket.instances[5]!.onerror?.();
    Socket.instances[5]!.onclose?.({ code: 1008, reason: "Desktop permission revoked" });
  });
  expect(screen.getByRole("alert")).toHaveTextContent("Desktop permission revoked");
  act(() => vi.advanceTimersByTime(60_000));
  expect(Socket.instances).toHaveLength(6);
});

it.each(["switch", "close"])("cancels a retry on viewer %s", (action) => {
  vi.useFakeTimers();
  const view = render(<MachineDesktopPanel nodeId="old" />);
  const old = Socket.instances[0]!;
  act(() => old.message({ type: "connected", session_id: desktopSession }));
  act(() => old.onclose?.({ code: 1006 }));
  if (action === "switch") view.rerender(<MachineDesktopPanel nodeId="new" />);
  else view.unmount();
  act(() => vi.advanceTimersByTime(10_000));
  expect(Socket.instances).toHaveLength(action === "switch" ? 2 : 1);
  expect(Socket.instances.at(-1)?.url).toContain(`/${action === "switch" ? "new" : "old"}/desktop`);
});

it("distinguishes confirmed node loss, local offline, and an unknown interruption", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" />);
  const first = Socket.instances[0]!;
  const take = screen.getByRole("button", { name: "Take control" });
  const presentation = setupPresentation(screen.getByLabelText(/Machine screen/));
  act(() => first.onopen?.());
  expect(screen.getByText("Connecting…")).toBeVisible();
  expect(take).toBeDisabled();
  act(() => first.message({ type: "connected", session_id: desktopSession }));
  expect(screen.getByText("Waiting for the desktop image…")).toBeVisible();
  await drawFullFrame(first, presentation);
  expect(take).toBeEnabled();
  act(() => first.message({ type: "error", code: "node_offline" }));
  expect(screen.getByText("Remote machine is offline.")).toBeVisible();
  expect(take).toBeDisabled();
  act(() => window.dispatchEvent(new Event("offline")));
  expect(screen.getByText("Waiting for network…")).toBeVisible();
  act(() => vi.advanceTimersByTime(60_000));
  expect(Socket.instances).toHaveLength(1);
  act(() => window.dispatchEvent(new Event("online")));
  expect(screen.getByText("Desktop connection interrupted.")).toBeVisible();
  act(() => vi.advanceTimersByTime(1000));
  const second = Socket.instances[1]!;
  act(() => second.onclose?.({ code: 1006 }));
  expect(screen.getByText("Desktop connection interrupted.")).toBeVisible();
  act(() => vi.advanceTimersByTime(2000));
  const third = Socket.instances[2]!;
  act(() => third.onclose?.({ code: 1013, reason: "node_offline" }));
  expect(screen.getByText("Remote machine is offline.")).toBeVisible();
});

it("requests the missing first frame despite live status and keeps a drawn static desktop healthy", async () => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" />);
  const presentation = setupPresentation(screen.getByLabelText(/Machine screen/));
  const first = Socket.instances[0]!;
  const status = { type: "state", controller: "agent", controls: false };
  act(() => first.message({ type: "connected", session_id: desktopSession }));
  act(() => vi.advanceTimersByTime(10_000));
  act(() => first.message(status));
  act(() => vi.advanceTimersByTime(2000));
  expect(first.send).toHaveBeenCalledWith(JSON.stringify({ type: "refresh_frame" }));
  expect(screen.getByText("Waiting for the desktop image…")).toBeVisible();
  act(() => vi.advanceTimersByTime(12_000));
  expect(first.close).toHaveBeenCalledOnce();
  act(() => vi.advanceTimersByTime(1000));
  const second = Socket.instances[1]!;
  act(() => second.message({ type: "connected", session_id: desktopSession }));
  expect(screen.getByText("Waiting for the desktop image…")).toBeVisible();
  await drawFullFrame(second, presentation);
  for (let i = 0; i < 5; i++) {
    act(() => vi.advanceTimersByTime(10_000));
    act(() => second.message(status));
  }
  expect(second.send).not.toHaveBeenCalled();
  expect(second.close).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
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

async function drawFullFrame(socket: Socket, presentation: ReturnType<typeof setupPresentation>) {
  vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 1280, height: 800, close: vi.fn() }));
  await act(async () => socket.onmessage?.({ data: framePacket(1n, 0n) }));
  presentation.advanceFrame();
}

it("cancels the previous account's desktop work on the same standalone route", async () => {
  const originalAuth = useAuthStore.getState();
  const originalIdentity = getAssistantIdentityUserId();
  const root = createRootRoute();
  const desktop = createRoute({
    getParentRoute: () => root,
    path: "/assistant/machines/$nodeId/desktop",
    component: MachineDesktopPage,
  });
  const path = "/assistant/machines/node/desktop";
  const router = createRouter({
    routeTree: root.addChildren([desktop]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  const switchTo = (id: string) => useAuthStore.getState().setUser({ id } as User);
  switchTo("first-account");
  let unmount: (() => void) | undefined;
  try {
    await router.load();
    ({ unmount } = render(<RouterProvider router={router} />));
    const firstCanvas = await screen.findByLabelText(/Machine screen/);
    vi.useFakeTimers();
    vi.spyOn(Math, "random").mockReturnValue(0.5);
    const first = Socket.instances[0]!;
    const firstPresentation = setupPresentation(firstCanvas);
    act(() => first.message({ type: "connected", session_id: desktopSession }));
    await drawFullFrame(first, firstPresentation);
    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    act(() => first.message({ type: "state", controller: "owner", controls: true }));
    expect(screen.getByRole("button", { name: "Hand back" })).toBeEnabled();

    const oldMessage = first.onmessage;
    await act(async () => oldMessage?.({ data: framePacket(2n, 0n) }));
    act(() => switchTo("second-account"));
    const secondCanvas = screen.getByLabelText(/Machine screen/);
    expect(secondCanvas).not.toBe(firstCanvas);
    expect(first.close).toHaveBeenCalledOnce();
    expect(firstPresentation.visible.clearRect).toHaveBeenCalled();
    firstPresentation.advanceFrame();
    expect(firstPresentation.visible.drawImage).toHaveBeenCalledOnce();
    expect(Socket.instances).toHaveLength(2);
    const second = Socket.instances[1]!;
    const secondPresentation = setupPresentation(secondCanvas);
    act(() => second.message({ type: "connected", session_id: desktopSession, controls: true }));
    expect(screen.getByText("Waiting for the desktop image…")).toBeVisible();
    expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
    await drawFullFrame(second, secondPresentation);
    act(() => second.message({ type: "state", controller: "owner", controls: true }));
    fireEvent.keyDown(secondCanvas, { key: "x" });
    expect(second.send).not.toHaveBeenCalled();

    act(() => second.onclose?.({ code: 1006 }));
    expect(screen.getByText("Reconnecting to the desktop… (1/4)")).toBeVisible();
    act(() => switchTo("first-account"));
    expect(router.state.location.pathname).toBe(path);
    expect(Socket.instances).toHaveLength(3);
    const third = Socket.instances[2]!;
    act(() => third.message({ type: "connected", session_id: desktopSession }));
    await drawFullFrame(third, setupPresentation(screen.getByLabelText(/Machine screen/)));
    for (let i = 0; i < 4; i++) {
      act(() => vi.advanceTimersByTime(10_000));
      act(() => third.message({ type: "state", controller: "agent", controls: false }));
    }
    expect(Socket.instances).toHaveLength(3);
    expect(first.send.mock.calls).toEqual([[JSON.stringify({ type: "take_control" })]]);
    expect(second.send).not.toHaveBeenCalled();
    expect(third.send).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
  } finally {
    unmount?.();
    useAuthStore.setState(originalAuth);
    transitionAssistantIdentity(originalIdentity);
  }
});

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

it("switches capture sockets by display and keeps owner input on its controller", async () => {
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
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await drawFullFrame(dev, setupPresentation(canvas));
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() => dev.message({ type: "state", controller: "owner", controls: true }));
  dev.send.mockClear();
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

function decodeInputFrames(socket: Socket) {
  return socket.send.mock.calls
    .map((call) => call[0])
    .filter((value): value is ArrayBuffer => value instanceof ArrayBuffer)
    .map((buffer) => {
      const bytes = new Uint8Array(buffer);
      const sequence = new DataView(buffer).getBigUint64(22);
      const body = JSON.parse(new TextDecoder().decode(bytes.slice(30))) as {
        tool: string;
        arguments: Record<string, unknown>;
      };
      return { kind: bytes[4], sequence, byteLength: bytes.length - 30, ...body };
    });
}

function pasteText(target: HTMLElement, text: string) {
  fireEvent.paste(target, {
    clipboardData: {
      getData: (type: string) => (type === "text/plain" ? text : ""),
    },
  });
}

async function setupInteractiveCanvas(
  rect = { left: 0, top: 0, width: 390, height: 244, right: 390, bottom: 244, x: 0, y: 0, toJSON: () => ({}) },
) {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  const canvas = screen.getByLabelText<HTMLCanvasElement>(/Machine screen/);
  vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue(rect as DOMRect);
  const captured = new Set<number>();
  const setPointerCapture = vi.fn((id: number) => {
    captured.add(id);
  });
  const releasePointerCapture = vi.fn((id: number) => {
    captured.delete(id);
  });
  const hasPointerCapture = vi.fn((id: number) => captured.has(id));
  canvas.setPointerCapture = setPointerCapture;
  canvas.releasePointerCapture = releasePointerCapture;
  canvas.hasPointerCapture = hasPointerCapture;
  act(() =>
    socket.message({
      type: "connected",
      session_id: desktopSession,
      controller: "agent",
      controls: false,
    }),
  );
  await drawFullFrame(socket, setupPresentation(canvas));
  return { socket, canvas, setPointerCapture, releasePointerCapture };
}

async function grantControl(socket: Socket, canvas: HTMLElement) {
  await drawFullFrame(socket, setupPresentation(canvas));
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() =>
    socket.message({
      type: "state",
      controller: "owner",
      controls: true,
    }),
  );
  socket.send.mockClear();
}

it("disables browser touch scrolling only on the controlled canvas and turns a narrow-screen touch swipe into one drag", async () => {
  const { socket, canvas, setPointerCapture, releasePointerCapture } = await setupInteractiveCanvas();
  const section = canvas.closest("section")!;

  // View-only mode keeps default touch-action so the page can scroll over the canvas.
  expect(canvas).not.toHaveClass("touch-none");
  expect(section).not.toHaveClass("touch-none");
  fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "touch", isPrimary: true, button: 0, clientX: 169, clientY: 137 });
  fireEvent.pointerMove(canvas, { pointerId: 1, pointerType: "touch", isPrimary: true, clientX: 217, clientY: 137 });
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "touch", isPrimary: true, button: 0, clientX: 217, clientY: 137 });
  expect(decodeInputFrames(socket)).toEqual([]);

  // Taking control disables touch-action on the canvas alone, not on surrounding UI.
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() =>
    socket.message({
      type: "state",
      controller: "owner",
      controls: true,
    }),
  );
  expect(canvas).toHaveClass("touch-none", "select-none");
  expect(section).not.toHaveClass("touch-none");

  // 48 CSS px horizontal touch drag on a 390 px screen becomes one drag from start to end.
  fireEvent.pointerDown(canvas, { pointerId: 7, pointerType: "touch", isPrimary: true, button: 0, clientX: 169, clientY: 137 });
  expect(setPointerCapture).toHaveBeenCalledWith(7);
  // Secondary finger down/up/cancel must not abort or overwrite the active primary drag.
  fireEvent.pointerDown(canvas, { pointerId: 8, pointerType: "touch", isPrimary: false, button: 0, clientX: 50, clientY: 50 });
  fireEvent.pointerCancel(canvas, { pointerId: 8, pointerType: "touch", isPrimary: false });
  fireEvent.pointerMove(canvas, { pointerId: 7, pointerType: "touch", isPrimary: true, clientX: 217, clientY: 137 });
  fireEvent.pointerUp(canvas, { pointerId: 7, pointerType: "touch", isPrimary: true, button: 0, clientX: 217, clientY: 137 });
  expect(releasePointerCapture).toHaveBeenCalledWith(7);

  const dragFrames = decodeInputFrames(socket);
  expect(dragFrames).toHaveLength(1);
  expect(dragFrames[0]!.tool).toBe("drag");
  expect(dragFrames[0]!.arguments).toMatchObject({
    button: "left",
  });
  expect(dragFrames[0]!.arguments.from_x as number).toBeCloseTo((169 / 390) * 1280, 1);
  expect(dragFrames[0]!.arguments.to_x as number).toBeCloseTo((217 / 390) * 1280, 1);

  // A touch tap (with slight 3 CSS px finger roll) stays one click; long-press prevents contextmenu.
  socket.send.mockClear();
  fireEvent.pointerDown(canvas, { pointerId: 9, pointerType: "touch", isPrimary: true, button: 0, clientX: 100, clientY: 100 });
  fireEvent.pointerUp(canvas, { pointerId: 9, pointerType: "touch", isPrimary: true, button: 0, clientX: 103, clientY: 101 });
  const tapFrames = decodeInputFrames(socket);
  expect(tapFrames).toHaveLength(1);
  expect(tapFrames[0]!.tool).toBe("click");
  expect(tapFrames[0]!.arguments).toMatchObject({ button: "left", count: 1 });

  socket.send.mockClear();
  fireEvent.pointerDown(canvas, { pointerId: 10, pointerType: "touch", isPrimary: true, button: 0, clientX: 120, clientY: 110 });
  const contextMenu = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
  canvas.dispatchEvent(contextMenu);
  expect(contextMenu.defaultPrevented).toBe(true);
  fireEvent.pointerUp(canvas, { pointerId: 10, pointerType: "touch", isPrimary: true, button: 0, clientX: 120, clientY: 110 });
  const longPressFrames = decodeInputFrames(socket);
  expect(longPressFrames).toHaveLength(1);
  expect(longPressFrames[0]!.tool).toBe("click");
  expect(longPressFrames[0]!.arguments).toMatchObject({ button: "left", count: 1 });

  // Handing back restores default touch scrolling over the canvas.
  act(() =>
    socket.message({
      type: "state",
      controller: "agent",
      controls: false,
    }),
  );
  expect(canvas).not.toHaveClass("touch-none");
});

it("sends exactly one count=1 click per physical press for single, double and triple clicks across mouse and touch", async () => {
  const { socket, canvas } = await setupInteractiveCanvas({
    left: 0, top: 0, width: 1280, height: 800, right: 1280, bottom: 800, x: 0, y: 0, toJSON: () => ({}),
  });
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() =>
    socket.message({
      type: "state",
      controller: "owner",
      controls: true,
    }),
  );

  // Mouse double-click fires two pointerdown/pointerup pairs plus dblclick:
  // must emit exactly two count=1 frames and never an extra count=2 frame.
  fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 200, clientY: 150 });
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 200, clientY: 150 });
  fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 200, clientY: 150 });
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 200, clientY: 150 });
  fireEvent.doubleClick(canvas, { clientX: 200, clientY: 150 });
  expect(decodeInputFrames(socket).map((f) => ({ tool: f.tool, args: f.arguments }))).toEqual([
    { tool: "click", args: { x: 200, y: 150, button: "left", count: 1 } },
    { tool: "click", args: { x: 200, y: 150, button: "left", count: 1 } },
  ]);

  // Mouse triple-click emits exactly three count=1 frames.
  socket.send.mockClear();
  for (let n = 0; n < 3; n++) {
    fireEvent.pointerDown(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 240, clientY: 180 });
    fireEvent.pointerUp(canvas, { pointerId: 1, pointerType: "mouse", isPrimary: true, button: 0, clientX: 240, clientY: 180 });
    if (n === 1) fireEvent.doubleClick(canvas, { clientX: 240, clientY: 180 });
  }
  expect(decodeInputFrames(socket).map((f) => f.arguments.count)).toEqual([1, 1, 1]);

  // Touch double-tap emits exactly two count=1 frames even when the browser synthesizes dblclick.
  socket.send.mockClear();
  fireEvent.pointerDown(canvas, { pointerId: 2, pointerType: "touch", isPrimary: true, button: 0, clientX: 300, clientY: 220 });
  fireEvent.pointerUp(canvas, { pointerId: 2, pointerType: "touch", isPrimary: true, button: 0, clientX: 300, clientY: 220 });
  fireEvent.pointerDown(canvas, { pointerId: 3, pointerType: "touch", isPrimary: true, button: 0, clientX: 301, clientY: 220 });
  fireEvent.pointerUp(canvas, { pointerId: 3, pointerType: "touch", isPrimary: true, button: 0, clientX: 301, clientY: 220 });
  fireEvent.doubleClick(canvas, { clientX: 301, clientY: 220 });
  expect(decodeInputFrames(socket).map((f) => ({ tool: f.tool, count: f.arguments.count }))).toEqual([
    { tool: "click", count: 1 },
    { tool: "click", count: 1 },
  ]);
});

it("preserves exact frame sequence order for Ctrl+L followed immediately by URL text and Enter", async () => {
  const { socket, canvas } = await setupInteractiveCanvas();
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() =>
    socket.message({
      type: "state",
      controller: "owner",
      controls: true,
    }),
  );

  const url = "http://127.0.0.1:36729/ticket";
  fireEvent.keyDown(canvas, { key: "Control", ctrlKey: true });
  fireEvent.keyDown(canvas, { key: "l", ctrlKey: true });
  for (const ch of url) {
    fireEvent.keyDown(canvas, { key: ch, shiftKey: ch === ":" });
  }
  fireEvent.keyDown(canvas, { key: "Enter" });

  const frames = decodeInputFrames(socket);
  expect(frames[0]).toMatchObject({
    kind: 2,
    sequence: 1n,
    tool: "hotkey",
    arguments: { keys: ["CTRL", "L"] },
  });
  const textFrames = frames.slice(1, -1);
  expect(textFrames.every((frame) => frame.tool === "type_text")).toBe(true);
  expect(textFrames.map((frame) => frame.arguments.text).join("")).toBe(url);
  expect(frames.at(-1)).toMatchObject({
    tool: "press_key",
    arguments: { key: "ENTER" },
  });
  expect(frames.map((frame) => frame.sequence)).toEqual(
    frames.map((_, index) => BigInt(index + 1)),
  );
});

it.each([undefined, false])("refuses a long paste after reconnecting with chunk support %s", async (ownerPasteChunks) => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  render(<MachineDesktopPanel nodeId="node" />);
  const first = Socket.instances[0]!;
  act(() => first.message({
    type: "connected", session_id: desktopSession, controller: "agent", owner_paste_chunks: true,
  }));
  act(() => first.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(1000));
  const socket = Socket.instances[1]!;
  act(() => socket.message({
    type: "connected", session_id: desktopSession, controller: "agent", owner_paste_chunks: ownerPasteChunks,
  }));
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);

  const handover = "handover" + "reviewed QA 已签收 ✅📦\n".repeat(405) + "qamxgly6np-final-approved";
  pasteText(canvas, handover);
  expect(socket.send).not.toHaveBeenCalled();
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(/older NyxID/i);
  expect(alert).toHaveTextContent(/8,?192/);
  expect(alert).toHaveTextContent(/250/);
  expect(alert).toHaveTextContent(/update/i);

  const singleFrame = "a".repeat(8192);
  pasteText(canvas, singleFrame);
  pasteText(canvas, singleFrame);
  fireEvent.keyDown(canvas, { key: "Tab" });
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(decodeInputFrames(socket).map((frame) => [frame.sequence, frame.arguments])).toEqual([
    [1n, { text: singleFrame }],
    [2n, { text: singleFrame }],
    [3n, { key: "TAB" }],
    [4n, { key: "ENTER" }],
  ]);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("splits a 9,383-character paste into ordered node-safe frames without truncating", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      owner_paste_chunks: true,
      session_id: desktopSession,
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);
  const marker = "HANDOVER-END-SIGN-OFF-3426";
  const text = `${"a".repeat(9383 - marker.length)}${marker}`;
  expect(text).toHaveLength(9383);

  pasteText(canvas, text);

  const frames = decodeInputFrames(socket);
  expect(frames.length).toBe(2);
  expect(frames.every((frame) => frame.kind === 2)).toBe(true);
  expect(frames.map((frame) => frame.sequence)).toEqual([1n, 2n]);
  expect(frames.every((frame) => frame.tool === "type_text")).toBe(true);
  expect(frames.every((frame) => frame.byteLength <= 16384)).toBe(true);
  const combined = frames
    .map((frame) => String(frame.arguments.text))
    .join("");
  expect(combined).toBe(text);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("refuses an over-limit paste without sending any frames and shows the size and limit", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      owner_paste_chunks: true,
      session_id: desktopSession,
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);
  pasteText(canvas, "x".repeat(16385));

  expect(socket.send).not.toHaveBeenCalled();
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(/16,?385/);
  expect(alert).toHaveTextContent(/16,?384/);
  expect(alert).toHaveTextContent(/smaller parts/i);
});

it("splits multi-byte and newline-heavy pastes cleanly and ignores empty pastes", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      owner_paste_chunks: true,
      session_id: desktopSession,
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);

  pasteText(canvas, "");
  expect(socket.send).not.toHaveBeenCalled();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  const payload = `${"line\n".repeat(1638)}🌿交接日志é"${"\\".repeat(100)}END`;
  pasteText(canvas, payload);

  const frames = decodeInputFrames(socket);
  expect(frames.length).toBeGreaterThanOrEqual(2);
  expect(frames.every((frame) => frame.byteLength <= 16384)).toBe(true);
  const combined = frames
    .map((frame) => String(frame.arguments.text))
    .join("");
  expect(combined).toBe(payload);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("tracks bytes already typed in the current field across heartbeats and resets on Enter", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      owner_paste_chunks: true,
      session_id: desktopSession,
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);

  pasteText(canvas, "a".repeat(10000));
  const sentAfterFirst = socket.send.mock.calls.length;
  expect(sentAfterFirst).toBe(2);

  // Periodic owner heartbeat state message must not reset the field tracker.
  act(() =>
    socket.message({ type: "state", controller: "owner", controls: true }),
  );

  pasteText(canvas, "b".repeat(8000));
  expect(socket.send).toHaveBeenCalledTimes(sentAfterFirst);
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(/8,?000/);
  expect(alert).toHaveTextContent(/6,?384/);
  expect(alert).toHaveTextContent(/16,?384/);

  // Pressing Enter flushes owner_text on the node and clears the notice.
  fireEvent.keyDown(canvas, { key: "Enter" });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  const sentAfterEnter = socket.send.mock.calls.length;
  pasteText(canvas, "b".repeat(8000));
  expect(socket.send).toHaveBeenCalledTimes(sentAfterEnter + 1);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("surfaces node input refusal frames while in control without disconnecting the panel", async () => {
  render(<MachineDesktopPanel nodeId="input-refusals-node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      session_id: desktopSession,
      controller: "agent",
      controls: false,
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await drawFullFrame(socket, setupPresentation(canvas));

  const makeRefusal = (payload: Record<string, unknown>) =>
    desktopPacket(11, new TextEncoder().encode(JSON.stringify(payload)), 5n);

  // Ignored when this viewer is not controlling the desktop.
  act(() =>
    socket.onmessage?.({
      data: makeRefusal({
        tool: "",
        event: "input_error",
        input_tool: "type_text",
        reason: "field_limit_exceeded",
        limit_bytes: 16384,
      }),
    }),
  );
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() =>
    socket.message({ type: "state", controller: "owner", controls: true }),
  );
  act(() =>
    socket.onmessage?.({
      data: makeRefusal({
        tool: "",
        event: "input_error",
        input_tool: "type_text",
        reason: "field_limit_exceeded",
        limit_bytes: 16384,
      }),
    }),
  );
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent(/16,?384/);
  expect(screen.queryByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  act(() =>
    socket.onmessage?.({
      data: makeRefusal({
        tool: "",
        event: "input_error",
        input_tool: "type_text",
        reason: "paste_not_accepted",
        code: 12407,
      }),
    }),
  );
  expect(screen.getByRole("alert")).toHaveTextContent(/did not accept pasted text/i);

  act(() =>
    socket.onmessage?.({
      data: makeRefusal({
        tool: "",
        event: "input_error",
        input_tool: "type_text",
        reason: "input_refused",
      }),
    }),
  );
  expect(screen.getByRole("alert")).toHaveTextContent(/partial text/i);

  act(() =>
    socket.onmessage?.({
      data: makeRefusal({
        tool: "",
        event: "input_error",
        input_tool: "press_key",
        reason: "redactor_full",
      }),
    }),
  );
  expect(screen.getByRole("alert")).toHaveTextContent(/limit for hiding typed text from the agent/i);
  expect(screen.getByRole("alert")).toHaveTextContent(/restart the NyxID node on this machine/i);
  expect(screen.getByRole("alert")).toHaveTextContent(/agent may then see text typed before the restart/i);
});

it("warns without sending partial chunks when the WebSocket buffer is full", async () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const socket = Socket.instances[0]!;
  act(() =>
    socket.message({
      type: "connected",
      owner_paste_chunks: true,
      session_id: desktopSession,
      controller: "agent",
    }),
  );
  const canvas = screen.getByLabelText(/Machine screen/);
  await grantControl(socket, canvas);
  socket.bufferedAmount = 70000;
  pasteText(canvas, "a".repeat(9383));
  expect(socket.send).not.toHaveBeenCalled();
  expect(screen.getByRole("alert")).toHaveTextContent(/busy/i);
});

async function grantDesktopControl(socket: Socket, canvas: HTMLElement) {
  act(() => socket.message({ type: "connected", session_id: desktopSession, controller: "agent" }));
  await drawFullFrame(socket, setupPresentation(canvas));
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  act(() => socket.message({ type: "state", controller: "owner", controls: true }));
  socket.send.mockClear();
}

async function setupCursorInput(grant = true, correlation = false) {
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
  if (grant) await grantDesktopControl(socket, canvas);
  else {
    act(() => socket.message({
      type: "connected", session_id: desktopSession, controller: "agent", takeover_correlation: correlation,
    }));
    await drawFullFrame(socket, setupPresentation(canvas));
  }
  return { view, canvas, socket, move };
}

function sentDesktopInputs(socket: Socket) {
  return socket.send.mock.calls.flatMap(([frame]) =>
    frame instanceof ArrayBuffer
      ? [JSON.parse(new TextDecoder().decode(new Uint8Array(frame).slice(30))) as unknown]
      : [],
  );
}

it("sends A immediately and only the final valid move C at the end of the window", async () => {
  const { socket, move } = await setupCursorInput();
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

it("spaces continuously queued moves by at least 40 ms", async () => {
  const { socket, move } = await setupCursorInput();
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
    args: { button: "left", from_x: 50, from_y: 60, to_x: 90, to_y: 110 },
  },
].flatMap((action) => ["mouse", "touch"].flatMap((pointerType) =>
  [10, 40].map((releaseAt) => ({ ...action, pointerType, releaseAt })),
)))("cancels queued movement across a $pointerType $tool released at $releaseAt ms", async ({ tool, clientX, clientY, args, pointerType, releaseAt }) => {
  const { canvas, socket, move } = await setupCursorInput();
  move(10);
  move(20);
  fireEvent.pointerDown(canvas, { pointerId: 1, pointerType, isPrimary: true, clientX: 50, clientY: 60, button: 0 });
  move(70);
  act(() => vi.advanceTimersByTime(releaseAt));
  expect(socket.send).toHaveBeenCalledTimes(1);
  fireEvent.pointerUp(canvas, { pointerId: 1, pointerType, isPrimary: true, clientX, clientY });
  const expected = [
    { tool: "move_cursor", arguments: { x: 10, y: 10 } },
    { tool, arguments: tool === "drag" ? { ...args, duration_ms: releaseAt } : args },
  ];
  expect(sentDesktopInputs(socket)).toEqual(expected);
  // No queued hover may follow release while the node executes its paced drag.
  act(() => vi.advanceTimersByTime(600));
  expect(sentDesktopInputs(socket)).toEqual(expected);
});

it.each(["hand back", "lose control", "close", "reconnect", "switch", "unmount"])(
  "discards a pending move on %s",
  async (action) => {
    const { view, canvas, socket, move } = await setupCursorInput();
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
        act(() => socket.onclose?.({ code: 1008, reason: "Desktop closed" }));
        expect(screen.getByRole("button", { name: "Reconnect" })).toBeVisible();
        break;
      case "reconnect":
        act(() => socket.onclose?.({ code: 1006 }));
        expect(screen.getByText("Reconnecting to the desktop… (1/4)")).toBeVisible();
        break;
      case "switch":
        view.rerender(<MachineDesktopPanel nodeId="other-node" />);
        expect(socket.close).toHaveBeenCalledOnce();
        await grantDesktopControl(Socket.instances[1]!, canvas);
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

it.each(["closed", "backlogged"])("checks a %s socket when the queued move is due", async (condition) => {
  const { socket, move } = await setupCursorInput();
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
  const { socket, move } = await setupCursorInput();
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

function requestTakeover(socket: Socket): string {
  fireEvent.click(screen.getByRole("button", { name: "Take control" }));
  const command = JSON.parse(socket.send.mock.lastCall![0]) as { takeover_id: string };
  return command.takeover_id;
}

const ownerState = { type: "state", controller: "owner", controls: true };

it("keeps a correlated takeover pending through unrelated errors and ignores late refusals", async () => {
  const { socket, move } = await setupCursorInput(false, true);
  const first = requestTakeover(socket);
  act(() => socket.message({ type: "error", message: "Stop failed" }));
  expect(screen.getByText(/Waiting for control/)).toBeVisible();
  expect(first).toMatch(/^[0-9a-f-]{36}$/);
  act(() => socket.message({ type: "error", takeover_id: first, message: "Takeover refused" }));
  expect(screen.getByRole("alert")).toHaveTextContent("Takeover refused");
  expect(screen.queryByText(/Waiting for control/)).toBeNull();
  const second = requestTakeover(socket);
  expect(second).not.toBe(first);
  act(() => socket.message({ type: "error", takeover_id: first, message: "Late refusal" }));
  act(() => socket.message({ ...ownerState, takeover_id: first, grant_id: "1" }));
  act(() => socket.message({ ...ownerState, grant_id: "2" }));
  act(() => socket.message(ownerState));
  move(5);
  expect(sentDesktopInputs(socket)).toEqual([]);
  expect(screen.getByText(/Waiting for control/)).toBeVisible();
  act(() => socket.message({ ...ownerState, takeover_id: second, grant_id: "2" }));
  act(() => socket.message({ type: "error", takeover_id: second, message: "Duplicate refusal" }));
  expect(screen.queryByRole("alert")).toBeNull();
  move(10);
  move(20);
  act(() => socket.message({ ...ownerState, grant_id: "2" }));
  act(() => vi.advanceTimersByTime(40));
  expect(sentDesktopInputs(socket)).toHaveLength(2);
});

it("rejects a retired grant during a new takeover and stops input on transfer", async () => {
  const { socket, canvas } = await setupCursorInput(false, true);
  const old = { ...ownerState, takeover_id: requestTakeover(socket), grant_id: "9007199254740992" };
  act(() => socket.message(old));
  await act(async () => fireEvent.submit(screen.getByRole("button", { name: "Hand back" }).closest("form")!));
  act(() => socket.message({ type: "state", controller: "agent", controls: false }));
  const current = requestTakeover(socket);
  act(() => socket.message(old));
  act(() => socket.message({ ...old, takeover_id: current }));
  fireEvent.keyDown(canvas, { key: "x" });
  expect(sentDesktopInputs(socket)).toEqual([]);
  const grant = { ...ownerState, takeover_id: current, grant_id: "9007199254740993" };
  act(() => socket.message(grant));
  act(() => socket.message(old));
  fireEvent.keyDown(canvas, { key: "ArrowLeft" });
  act(() => socket.message({
    ...ownerState, controls: false, grant_id: "9007199254740994",
    control_wait: { kind: "lease_active", retry_after_ms: 1_500 },
  }));
  act(() => socket.message({ ...grant, control_wait: { kind: "none" } }));
  fireEvent.keyDown(canvas, { key: "y" });
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  expect(screen.getByText("Owner in control in another tab")).toBeVisible();
  expect(sentDesktopInputs(socket)).toEqual([{ tool: "press_key", arguments: { key: "LEFT" } }]);
});

it("requires a matching takeover on the replacement socket even for the same desktop session", async () => {
  const { socket, canvas } = await setupCursorInput(false, true);
  const old = { ...ownerState, takeover_id: requestTakeover(socket), grant_id: "1" };
  act(() => socket.message(old));
  act(() => socket.onclose?.({ code: 1006 }));
  act(() => vi.advanceTimersByTime(1500));
  const next = Socket.instances[1]!;
  act(() => next.message({
    type: "connected", session_id: desktopSession, controller: "owner", takeover_correlation: true,
  }));
  await drawFullFrame(next, setupPresentation(canvas));
  act(() => next.message(old));
  fireEvent.keyDown(canvas, { key: "x" });
  const current = requestTakeover(next);
  act(() => next.message(old));
  fireEvent.keyDown(canvas, { key: "y" });
  expect(sentDesktopInputs(next)).toEqual([]);
  act(() => next.message({ ...ownerState, takeover_id: current, grant_id: "2" }));
  fireEvent.keyDown(canvas, { key: "z" });
  expect(sentDesktopInputs(next)).toHaveLength(1);
});

it("sends only one pending Take control and keeps same-grant heartbeat movement", async () => {
  const { socket, move } = await setupCursorInput(false);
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
  const { socket, move } = await setupCursorInput();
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

it("requires a fresh Take control after a refused request", async () => {
  const { socket, move } = await setupCursorInput(false);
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
