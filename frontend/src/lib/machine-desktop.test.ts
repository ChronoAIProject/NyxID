import { describe, expect, it } from "vitest";
import {
  DESKTOP_INPUT_MAX_BYTES,
  DESKTOP_OWNER_FIELD_MAX_BYTES,
  DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES,
  OwnerFieldTracker,
  desktopActivity,
  desktopFrame,
  desktopInput,
  desktopInputError,
  desktopKey,
  desktopPoint,
  desktopPointerRelease,
  desktopUrl,
  planDesktopPaste,
  splitDesktopTextChunks,
  utf8ByteLength,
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

function hasLoneSurrogate(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const unit = text.charCodeAt(i);
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        i++;
      } else {
        return true;
      }
    } else if (unit >= 0xdc00 && unit <= 0xdfff) {
      return true;
    }
  }
  return false;
}

function encodeKind11(session: string, payload: unknown): ArrayBuffer {
  const data = new TextEncoder().encode(JSON.stringify(payload));
  const bytes = new Uint8Array(30 + data.length);
  bytes.set([78, 89, 88, 77, 11, 0]);
  const hex = session.replaceAll("-", "");
  for (let n = 0; n < 16; n++)
    bytes[6 + n] = Number.parseInt(hex.slice(n * 2, n * 2 + 2), 16);
  new DataView(bytes.buffer).setBigUint64(22, 1n);
  bytes.set(data, 30);
  return bytes.buffer;
}

describe("desktop paste chunking and limits", () => {
  const encoder = new TextEncoder();

  function assertValidChunks(text: string, chunks: readonly string[]) {
    expect(chunks.join("")).toBe(text);
    for (const chunk of chunks) {
      expect(chunk.length).toBeGreaterThan(0);
      expect(hasLoneSurrogate(chunk)).toBe(false);
      expect(encoder.encode(chunk).length).toBeLessThanOrEqual(
        DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES,
      );
      const encoded = desktopInput(id, 1n, "type_text", { text: chunk });
      expect(encoded.byteLength - 30).toBeLessThanOrEqual(
        DESKTOP_INPUT_MAX_BYTES,
      );
      const argsBytes = encoder.encode(JSON.stringify({ text: chunk })).length;
      expect(argsBytes).toBeLessThanOrEqual(DESKTOP_INPUT_MAX_BYTES);
    }
  }

  it("handles empty pastes without emitting chunks", () => {
    expect(splitDesktopTextChunks("")).toEqual([]);
    expect(planDesktopPaste("")).toEqual({ kind: "empty" });
  });

  it("accepts one legacy frame up to 8,192 raw bytes and preserves the field limit", () => {
    const text = "a".repeat(8192);
    expect(planDesktopPaste(text, 8192, false)).toEqual({
      kind: "ok",
      bytes: 8192,
      chunks: [text],
    });
    expect(planDesktopPaste(text, 8193, false).kind).toBe("too_large");
    expect(planDesktopPaste(text + "a", 0, false).kind).toBe("legacy_limit");
    expect(planDesktopPaste("\n".repeat(8192), 0, false).kind).toBe("legacy_limit");
  });

  it("caps legacy slow typing at 650 Unicode code points above U+00FF", () => {
    const text = "ÿ\n\t".repeat(700) + "🌿".repeat(649) + "Ā";
    expect(planDesktopPaste(text, 0, false).kind).toBe("ok");
    expect(planDesktopPaste(text + "中", 0, false).kind).toBe("legacy_limit");
  });

  it("splits ASCII pastes over 8,192 bytes up to the 16,384-byte field limit", () => {
    const handover = "a".repeat(9383);
    const plan = planDesktopPaste(handover, 0, true);
    expect(plan.kind).toBe("ok");
    if (plan.kind !== "ok") return;
    expect(plan.bytes).toBe(9383);
    expect(plan.chunks).toHaveLength(2);
    assertValidChunks(handover, plan.chunks);

    const exact = "b".repeat(DESKTOP_OWNER_FIELD_MAX_BYTES);
    const exactPlan = planDesktopPaste(exact, 0, true);
    expect(exactPlan.kind).toBe("ok");
    if (exactPlan.kind !== "ok") return;
    expect(exactPlan.chunks).toHaveLength(2);
    assertValidChunks(exact, exactPlan.chunks);
  });

  it("never splits multi-byte code points or UTF-16 surrogate pairs across chunk boundaries", () => {
    const cjk = "中".repeat(5461); // 16,383 UTF-8 bytes
    const cjkPlan = planDesktopPaste(cjk, 0, true);
    expect(cjkPlan.kind).toBe("ok");
    if (cjkPlan.kind !== "ok") return;
    expect(cjkPlan.bytes).toBe(16383);
    expect(cjkPlan.chunks.length).toBeGreaterThanOrEqual(2);
    assertValidChunks(cjk, cjkPlan.chunks);

    const emoji = "🌿".repeat(4096); // 16,384 UTF-8 bytes, 8,192 UTF-16 code units
    const emojiPlan = planDesktopPaste(emoji, 0, true);
    expect(emojiPlan.kind).toBe("ok");
    if (emojiPlan.kind !== "ok") return;
    expect(emojiPlan.bytes).toBe(16384);
    expect(emojiPlan.chunks).toHaveLength(2);
    assertValidChunks(emoji, emojiPlan.chunks);

    // Place a 4-byte surrogate pair and 3-byte CJK straddling byte 8,192.
    const straddle = `${"x".repeat(8190)}🌿交é${"y".repeat(2000)}`;
    const straddlePlan = planDesktopPaste(straddle, 0, true);
    expect(straddlePlan.kind).toBe("ok");
    if (straddlePlan.kind !== "ok") return;
    expect(straddlePlan.chunks).toHaveLength(2);
    expect(encoder.encode(straddlePlan.chunks[0]!).length).toBe(8190);
    expect(straddlePlan.chunks[1]!.startsWith("🌿交é")).toBe(true);
    assertValidChunks(straddle, straddlePlan.chunks);
  });

  it("accounts for JSON escaping expansion on newlines, quotes, backslashes, and control characters", () => {
    const newlines = "\n".repeat(DESKTOP_OWNER_FIELD_MAX_BYTES);
    const nlPlan = planDesktopPaste(newlines, 0, true);
    expect(nlPlan.kind).toBe("ok");
    if (nlPlan.kind !== "ok") return;
    // 8,192 newlines would expand to > 16,384 JSON bytes; must split into 3 frames.
    expect(nlPlan.chunks).toHaveLength(3);
    assertValidChunks(newlines, nlPlan.chunks);

    const quotesAndSlashes = '"\\'.repeat(8192);
    const qsPlan = planDesktopPaste(quotesAndSlashes, 0, true);
    expect(qsPlan.kind).toBe("ok");
    if (qsPlan.kind !== "ok") return;
    expect(qsPlan.chunks).toHaveLength(3);
    assertValidChunks(quotesAndSlashes, qsPlan.chunks);

    const controls = "\u0001".repeat(DESKTOP_OWNER_FIELD_MAX_BYTES);
    const ctrlPlan = planDesktopPaste(controls, 0, true);
    expect(ctrlPlan.kind).toBe("ok");
    if (ctrlPlan.kind !== "ok") return;
    // 6x JSON expansion (\u0001) fits within 7 frames.
    expect(ctrlPlan.chunks).toHaveLength(7);
    assertValidChunks(controls, ctrlPlan.chunks);
  });

  it("refuses pastes over the full or remaining field byte limit", () => {
    const overAscii = planDesktopPaste("a".repeat(16385), 0, true);
    expect(overAscii).toEqual({
      kind: "too_large",
      bytes: 16385,
      limitBytes: 16384,
      remainingBytes: 16384,
      usedFieldBytes: 0,
    });

    // 5,462 CJK chars is 16,386 UTF-8 bytes even though .length is only 5,462.
    const overCjk = planDesktopPaste("中".repeat(5462), 0, true);
    expect(overCjk).toEqual({
      kind: "too_large",
      bytes: 16386,
      limitBytes: 16384,
      remainingBytes: 16384,
      usedFieldBytes: 0,
    });

    const overRemaining = planDesktopPaste("a".repeat(5000), 12000, true);
    expect(overRemaining).toEqual({
      kind: "too_large",
      bytes: 5000,
      limitBytes: 16384,
      remainingBytes: 4384,
      usedFieldBytes: 12000,
    });
  });

  it("mirrors node owner_text byte tracking across typing, backspace, and field-resetting actions", () => {
    const tracker = new OwnerFieldTracker();
    tracker.record("type_text", { text: "aé中🌿" }); // 1 + 2 + 3 + 4 = 10 bytes
    expect(tracker.bytes).toBe(utf8ByteLength("aé中🌿"));
    expect(tracker.bytes).toBe(10);

    // Cursor move and scroll do not flush owner_text.
    tracker.record("move_cursor", { x: 10, y: 20 });
    tracker.record("scroll", { x: 10, y: 20, direction: "down", amount: 3 });
    expect(tracker.bytes).toBe(10);

    // Backspace pops one Unicode scalar value at a time.
    tracker.record("press_key", { key: "BACKSPACE" }); // pops 🌿 (4 bytes)
    expect(tracker.bytes).toBe(6);
    tracker.record("press_key", { key: "BACKSPACE" }); // pops 中 (3 bytes)
    expect(tracker.bytes).toBe(3);

    // Field-changing inputs flush owner_text to 0.
    tracker.reset();
    for (const [tool, args] of [
      ["click", { x: 1, y: 2, button: "left", count: 1 }],
      ["drag", { from_x: 1, from_y: 2, to_x: 10, to_y: 20, button: "left", duration_ms: 100 }],
      ["press_key", { key: "ENTER" }],
      ["hotkey", { keys: ["CTRL", "A"] }],
    ] as const) {
      tracker.record("type_text", { text: "hello" });
      expect(tracker.bytes).toBe(5);
      tracker.record(tool, { ...args });
      expect(tracker.bytes).toBe(0);
    }
  });

  it("recognizes an uncertainty pause without claiming text was not inserted", () => {
    const packet = encodeKind11(id, {
      tool: "",
      event: "input_error",
      input_tool: "type_text",
      reason: "input_delivery_uncertain",
      code: 12407,
      input_paused: true,
      text_not_inserted: true,
    });
    expect(desktopActivity(packet, id)).toBeUndefined();
    expect(desktopInputError(packet, id)).toEqual({
      inputTool: "type_text",
      reason: "input_delivery_uncertain",
      limitBytes: undefined,
      code: 12407,
      inputPaused: true,
    });
  });

  it("decodes owner input refusal frames without colliding with desktop activity frames", () => {
    const errorPacket = encodeKind11(id, {
      tool: "",
      event: "input_error",
      input_tool: "type_text",
      reason: "field_limit_exceeded",
      limit_bytes: 16384,
      code: 12407,
    });
    expect(desktopActivity(errorPacket, id)).toBeUndefined();
    expect(desktopInputError(errorPacket, id)).toEqual({
      inputTool: "type_text",
      reason: "field_limit_exceeded",
      limitBytes: 16384,
      code: 12407,
    });
    expect(
      desktopInputError(errorPacket, "00000000-0000-0000-0000-000000000000"),
    ).toBeUndefined();

    const normalActivity = encodeKind11(id, {
      tool: "click",
      cursor: { x: 0.5, y: 0.5 },
    });
    expect(desktopInputError(normalActivity, id)).toBeUndefined();
    expect(desktopActivity(normalActivity, id)).toEqual({
      tool: "click",
      cursor: { x: 0.5, y: 0.5 },
    });

    const pasteNotAccepted = encodeKind11(id, {
      tool: "",
      event: "input_error",
      input_tool: "type_text",
      reason: "paste_not_accepted",
      code: 12407,
    });
    expect(desktopInputError(pasteNotAccepted, id)).toEqual({
      inputTool: "type_text",
      reason: "paste_not_accepted",
      limitBytes: undefined,
      code: 12407,
    });

    const unknownReason = encodeKind11(id, {
      tool: "",
      event: "input_error",
      input_tool: "type_text",
      reason: "future_reason",
    });
    expect(desktopInputError(unknownReason, id)).toEqual({
      inputTool: "type_text",
      reason: "input_refused",
      limitBytes: undefined,
      code: undefined,
    });
  });
});
