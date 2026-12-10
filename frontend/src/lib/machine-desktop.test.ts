import { describe, expect, it } from "vitest";
import {
  desktopFrame,
  desktopInput,
  desktopKey,
  desktopPoint,
  desktopPointerRelease,
  desktopUrl,
} from "./machine-desktop";
const id = "12345678-1234-4234-8234-123456789abc";
describe("desktop transport and input", () => {
  it("binds frames to their session and enforces byte caps", () => {
    const bytes = desktopInput(id, 9n, "click", { x: 10, y: 20 });
    new Uint8Array(bytes)[4] = 1;
    expect(desktopFrame(bytes, id)?.sequence).toBe(9n);
    expect(
      desktopFrame(bytes, "00000000-0000-0000-0000-000000000000"),
    ).toBeUndefined();
    expect(desktopFrame(new ArrayBuffer(6 * 1024 * 1024), id)).toBeUndefined();
    expect(() =>
      desktopInput(id, 1n, "type_text", { text: "a".repeat(20000) }),
    ).toThrow();
    expect(() => desktopInput("invalid", 1n, "click", {})).toThrow();
  });
  it("maps object-contain pixels and ignores letterbox clicks", () => {
    const rect = { left: 10, top: 20, width: 1000, height: 1000 };
    expect(desktopPoint(rect, 1280, 800, 510, 520)).toEqual({ x: 640, y: 400 });
    expect(desktopPoint(rect, 1280, 800, 510, 21)).toBeUndefined();
    expect(desktopPoint(rect, 1280, 800, 1010, 520)).toBeUndefined();
  });
  it("maps browser keys to the portable cua contract and chooses authenticated WS", () => {
    expect(desktopKey("ArrowLeft")).toBe("LEFT");
    expect(desktopKey("Escape")).toBe("ESC");
    expect(desktopKey("PageDown")).toBe("PAGEDOWN");
    expect(
      desktopUrl("node", "thread"),
    ).toBe(
      `${window.location.origin.replace(/^http/, "ws")}/api/v1/assistant/nyxagent/machines/node/desktop?conversation_id=thread`,
    );
    expect(
      desktopUrl("node", "thread", "secure", "ctx-1"),
    ).toContain("context_id=ctx-1");
  });
});

it("validates JPEG dirty rectangles and preserves their required base sequence", () => {
  const session = "11111111-2222-3333-4444-555555555555";
  const packet = new Uint8Array(30 + 24 + 3);
  packet.set([78, 89, 88, 77, 1, 0]);
  const id = session.replaceAll("-", "");
  for (let n = 0; n < 16; n++)
    packet[6 + n] = Number.parseInt(id.slice(n * 2, n * 2 + 2), 16);
  const view = new DataView(packet.buffer);
  view.setBigUint64(22, 9n);
  packet.set([78, 89, 88, 68], 30);
  [1280, 800, 64, 128, 64, 64].forEach((n, i) => view.setUint16(34 + i * 2, n));
  view.setBigUint64(46, 8n);
  const frame = desktopFrame(packet.buffer, session)!;
  expect(frame.rectangle).toEqual({
    width: 1280,
    height: 800,
    x: 64,
    y: 128,
    patchWidth: 64,
    patchHeight: 64,
    base: 8n,
  });
  expect(frame.sequence).toBe(9n);
  view.setBigUint64(46, 0n);
  expect(desktopFrame(packet.buffer, session)).toBeUndefined();
  view.setBigUint64(46, 8n);
  view.setUint16(42, 1920);
  expect(desktopFrame(packet.buffer, session)).toBeUndefined();
});

describe("desktopPointerRelease", () => {
  it("turns a 48 CSS px touch move on a narrow viewport into one drag and keeps taps as one click", () => {
    const rect = { left: 0, top: 0, width: 390, height: 244 };
    const startPoint = desktopPoint(rect, 1280, 800, 170, 137)!;
    const start = {
      ...startPoint,
      clientX: 170,
      clientY: 137,
      at: 1000,
      pointerType: "touch",
      button: "left" as const,
    };

    const dragEnd = desktopPoint(rect, 1280, 800, 218, 137)!;
    expect(desktopPointerRelease(start, dragEnd, 218, 137, 1340)).toEqual({
      tool: "drag",
      args: {
        from_x: startPoint.x,
        from_y: startPoint.y,
        to_x: dragEnd.x,
        to_y: dragEnd.y,
        button: "left",
        duration_ms: 340,
      },
    });

    // 3 CSS px of finger roll on a 390 px screen is ~10 capture px (> 4),
    // but stays inside touch slop so a tap remains one click.
    const tapJitterEnd = desktopPoint(rect, 1280, 800, 173, 138)!;
    expect(Math.hypot(tapJitterEnd.x - startPoint.x, tapJitterEnd.y - startPoint.y)).toBeGreaterThan(4);
    expect(desktopPointerRelease(start, tapJitterEnd, 173, 138, 1080)).toEqual({
      tool: "click",
      args: { ...tapJitterEnd, button: "left", count: 1 },
    });

    // Stationary touch long press stays one click; long-press then move drags.
    expect(desktopPointerRelease(start, startPoint, 170, 137, 1750)).toEqual({
      tool: "click",
      args: { ...startPoint, button: "left", count: 1 },
    });
    expect(desktopPointerRelease(start, dragEnd, 218, 137, 1750)).toEqual({
      tool: "drag",
      args: {
        from_x: startPoint.x,
        from_y: startPoint.y,
        to_x: dragEnd.x,
        to_y: dragEnd.y,
        button: "left",
        duration_ms: 750,
      },
    });
  });

  it("keeps mouse drag threshold in capture pixels and clamps drag duration", () => {
    const start = {
      x: 100,
      y: 200,
      clientX: 100,
      clientY: 200,
      at: 500,
      pointerType: "mouse",
      button: "right" as const,
    };
    expect(desktopPointerRelease(start, { x: 103, y: 202 }, 103, 202, 540)).toEqual({
      tool: "click",
      args: { x: 103, y: 202, button: "right", count: 1 },
    });
    expect(desktopPointerRelease(start, { x: 110, y: 200 }, 110, 200, 25000)).toEqual({
      tool: "drag",
      args: {
        from_x: 100,
        from_y: 200,
        to_x: 110,
        to_y: 200,
        button: "right",
        duration_ms: 10000,
      },
    });
    expect(desktopPointerRelease(start, { x: 110, y: 200 }, 110, 200, 400)).toEqual({
      tool: "drag",
      args: {
        from_x: 100,
        from_y: 200,
        to_x: 110,
        to_y: 200,
        button: "right",
        duration_ms: 0,
      },
    });
  });
});
