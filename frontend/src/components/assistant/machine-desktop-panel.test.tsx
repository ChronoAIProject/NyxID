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
it("retains developer setup guidance through close and lets the owner return to Secure", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  expect(screen.getByRole("combobox", { name: "Desktop context" })).toHaveTextContent(
    "Shared legacy desktop",
  );
  fireEvent.click(screen.getByRole("button", { name: "Dev browser" }));
  const dev = Socket.instances[1]!;
  const message =
    "The developer browser could not start. Install Google Chrome Beta and check its managed policies, or switch to Secure.";
  act(() => {
    dev.message({ type: "error", message });
    dev.onerror?.();
    dev.onclose?.({ code: 1006 });
  });
  expect(screen.getByRole("alert")).toHaveTextContent(message);
  expect(screen.getByRole("button", { name: "Reconnect" })).toBeVisible();

  fireEvent.click(screen.getByRole("button", { name: "Secure browser" }));
  expect(Socket.instances[2]!.url).toBe(Socket.instances[0]!.url);
  act(() => Socket.instances[2]!.message({ type: "connected", session_id: "secure" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("distinguishes a failed first connection from a lost live developer desktop", () => {
  render(
    <MachineDesktopPanel
      nodeId="node"
      conversationId="thread"
      initialDisplay="dev"
      initialContextId="context"
    />,
  );
  const first = Socket.instances[0]!;
  act(() => first.onclose?.({ code: 1006, reason: "Unknown close reason" }));
  expect(screen.getByRole("alert")).toHaveTextContent(/developer browser are set up/);
  expect(screen.getByRole("alert")).not.toHaveTextContent(/disconnected|Unknown close reason/i);

  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  const connected = Socket.instances[1]!;
  act(() => {
    connected.message({ type: "connected", session_id: "dev" });
    connected.onerror?.();
    connected.onclose?.({ code: 1006 });
  });
  expect(screen.getByRole("alert")).toHaveTextContent("Desktop disconnected.");
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(Socket.instances.map(({ url }) => url)).toEqual([
    first.url,
    first.url,
    first.url,
  ]);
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
  act(() =>
    socket.message({
      type: "connected",
      session_id: "12345678-1234-4234-8234-123456789abc",
      controller: "owner",
      controls: true,
    }),
  );
  act(() => socket.onclose?.({ code: 1006 }));
  expect(screen.getByRole("alert")).toHaveTextContent("disconnected");
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
  expect(Socket.instances).toHaveLength(2);
  expect(socket.close).toHaveBeenCalledOnce();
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
  act(() =>
    dev.message({
      type: "connected",
      session_id: "12345678-1234-4234-8234-123456789abc",
      controller: "owner",
      controls: true,
    }),
  );
  expect(screen.getByRole("button", { name: "Secure browser" })).toBeDisabled();
  fireEvent.keyDown(screen.getByLabelText(/Machine screen/), {
    key: "ArrowLeft",
  });
  expect(dev.send).toHaveBeenCalledOnce();
  expect(secure.send).not.toHaveBeenCalled();
  view.unmount();
});
it("ignores delayed messages and closes from the previous display", () => {
  render(<MachineDesktopPanel nodeId="node" />);
  const secure = Socket.instances[0]!;
  const staleClose = secure.onclose;
  const staleMessage = secure.onmessage;
  fireEvent.click(screen.getByRole("button", { name: "Dev browser" }));
  const dev = Socket.instances[1]!;
  act(() => {
    dev.message({ type: "connected", session_id: "dev" });
    staleMessage?.({ data: JSON.stringify({ type: "state", controller: "owner", controls: true }) });
    staleMessage?.({ data: JSON.stringify({ type: "error", message: "Old error" }) });
    staleClose?.({ code: 1006 });
  });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Take control" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Secure browser" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "Dev browser" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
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
