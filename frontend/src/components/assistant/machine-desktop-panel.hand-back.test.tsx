import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MachineDesktopPanel } from "./machine-desktop-panel";

vi.mock("@/hooks/use-machine-access", () => ({
  useMachineContexts: () => ({ data: [], isError: false }),
}));

class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 1;
  bufferedAmount = 0;
  onmessage: ((event: { data: string }) => void) | null = null;
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  send = vi.fn();
  close = vi.fn();
  constructor() {
    Socket.instances.push(this);
  }
  message(value: unknown) {
    act(() => this.onmessage?.({ data: JSON.stringify(value) }));
  }
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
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

function connect(socket: Socket, controller = "agent") {
  socket.message({
    type: "connected",
    session_id: "12345678-1234-4234-8234-123456789abc",
    controller,
  });
}

function setup() {
  render(<MachineDesktopPanel nodeId="node" initialContextId="context" />);
  const socket = Socket.instances[0]!;
  connect(socket);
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
  const socket = setup();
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
  let socket = setup();
  await handBack();
  socket.message({ type: "error", message: "The control change could not finish. Refresh the panel and try again; the agent remains paused during an incomplete takeover." });
  socket.message({ type: "state", controller: "returning", controls: false });
  expect(screen.getByRole("alert")).toHaveTextContent("The control change could not finish");
  act(() => vi.advanceTimersByTime(50000));
  if (reconnect) {
    const oldSocket = socket;
    fireEvent.click(screen.getByRole("button", { name: "Reconnect" }));
    expect(oldSocket.close).toHaveBeenCalledOnce();
    socket = Socket.instances[1]!;
    connect(socket, "returning");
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
  const socket = setup();
  await handBack();
  socket.message({ type: "error", message: "Hand-back note is too long" });
  act(() => {
    if (failure === "close") {
      socket.readyState = 3;
      socket.onclose?.();
    } else {
      socket.onerror?.();
    }
  });
  const message = failure === "close"
    ? "Desktop disconnected. Reconnect to continue."
    : "Desktop unavailable. Check that the machine is online and computer permissions are enabled.";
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
