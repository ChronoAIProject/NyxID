import { act, screen } from "@testing-library/react";
import { afterEach, beforeEach, vi } from "vitest";

export class Socket {
  static OPEN = 1;
  static instances: Socket[] = [];
  readyState = 1;
  bufferedAmount = 0;
  onmessage: ((event: { data: string | ArrayBuffer }) => void) | null = null;
  onopen: (() => void) | null = null;
  onclose: ((event: { code: number; reason?: string }) => void) | null = null;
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

export const desktopSession = "12345678-1234-4234-8234-123456789abc";

function framePacket(sequence: bigint) {
  const payload = new Uint8Array(24 + 3);
  payload.set([78, 89, 88, 68]);
  const payloadView = new DataView(payload.buffer);
  [1280, 800, 0, 0, 1280, 800].forEach((value, n) => payloadView.setUint16(4 + n * 2, value));
  payloadView.setBigUint64(16, 0n);
  const bytes = new Uint8Array(30 + payload.length);
  bytes.set([78, 89, 88, 77, 1, 0]);
  const hex = desktopSession.replaceAll("-", "");
  for (let n = 0; n < 16; n++) bytes[6 + n] = Number.parseInt(hex.slice(n * 2, n * 2 + 2), 16);
  new DataView(bytes.buffer).setBigUint64(22, sequence);
  bytes.set(payload, 30);
  return bytes.buffer;
}

export async function drawFullFrame(socket: Socket, target: HTMLElement) {
  const visible = { drawImage: vi.fn(), clearRect: vi.fn() };
  const surface = { drawImage: vi.fn() };
  const pending: FrameRequestCallback[] = [];
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (this: HTMLCanvasElement) {
    return (this === target ? visible : surface) as unknown as CanvasRenderingContext2D;
  });
  vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 1280, height: 800, close: vi.fn() }));
  vi.stubGlobal("requestAnimationFrame", vi.fn((cb: FrameRequestCallback) => pending.push(cb)));
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  await act(async () => socket.onmessage?.({ data: framePacket(1n) }));
  act(() => {
    for (const cb of pending.splice(0)) cb(0);
  });
}

export function installDesktopSocketFixtures() {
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
}

export async function connect(socket: Socket, controller = "agent", ownerPasteChunks?: boolean) {
  socket.message({
    type: "connected",
    session_id: desktopSession,
    controller,
    owner_paste_chunks: ownerPasteChunks,
  });
  await drawFullFrame(socket, screen.getByLabelText(/Machine screen/));
}
