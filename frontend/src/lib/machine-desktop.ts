const HEADER = 30;
const MAGIC = [78, 89, 88, 77];
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

/** Maximum UTF-8 bytes accepted for one JSON-encoded desktop input frame. */
export const DESKTOP_INPUT_MAX_BYTES = 16384;
/** Maximum cumulative UTF-8 bytes the node accepts in one owner input field. */
export const DESKTOP_OWNER_FIELD_MAX_BYTES = 16384;
/** Maximum raw UTF-8 bytes accepted by a single `type_text` frame. */
export const DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES = 8192;

// Legacy nodes type unmapped keys at ~45 ms each and stop answering the
// backend's 10 s desktop heartbeat until they finish. The viewer drops a
// desktop after 30 s without a heartbeat, so typing must end within ~20 s.
// 250 takes ~11 s, which also leaves the 60 s signing window for queued keys.
export const LEGACY_PASTE_MAX_SLOW_CHARS = 250;

const TYPE_TEXT_WRAPPER_BYTES = textEncoder.encode(
  JSON.stringify({ tool: "type_text", arguments: { text: "" } }),
).length;

function codePointUtf8Bytes(codePoint: number): number {
  if (codePoint <= 0x7f) return 1;
  if (codePoint <= 0x7ff) return 2;
  if (codePoint <= 0xffff) return 3;
  return 4;
}

function codePointJsonBytes(codePoint: number, utf8Bytes: number): number {
  if (
    codePoint === 0x22 || // "
    codePoint === 0x5c || // \
    codePoint === 0x08 || // \b
    codePoint === 0x0c || // \f
    codePoint === 0x0a || // \n
    codePoint === 0x0d || // \r
    codePoint === 0x09 // \t
  )
    return 2;
  if (codePoint < 0x20 || (codePoint >= 0xd800 && codePoint <= 0xdfff))
    return 6;
  return utf8Bytes;
}

export function utf8ByteLength(text: string): number {
  let total = 0;
  for (const ch of text) {
    total += codePointUtf8Bytes(ch.codePointAt(0)!);
  }
  return total;
}

/**
 * Splits text into ordered `type_text` chunks that each satisfy the node's raw
 * UTF-8 byte cap and serialized JSON frame cap without splitting a Unicode
 * scalar value or UTF-16 surrogate pair.
 */
export function splitDesktopTextChunks(
  text: string,
  maxChunkTextBytes = DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES,
  maxFrameBytes = DESKTOP_INPUT_MAX_BYTES,
): string[] {
  const maxJsonContentBytes = maxFrameBytes - TYPE_TEXT_WRAPPER_BYTES;
  if (maxChunkTextBytes < 4 || maxJsonContentBytes < 6) {
    throw new Error("Invalid desktop text chunk limit");
  }
  if (!text.length) return [];
  const chunks: string[] = [];
  let chunkStart = 0;
  let index = 0;
  let chunkUtf8Bytes = 0;
  let chunkJsonBytes = 0;
  for (const ch of text) {
    const codePoint = ch.codePointAt(0)!;
    const chUtf8 = codePointUtf8Bytes(codePoint);
    const chJson = codePointJsonBytes(codePoint, chUtf8);
    if (
      index > chunkStart &&
      (chunkUtf8Bytes + chUtf8 > maxChunkTextBytes ||
        chunkJsonBytes + chJson > maxJsonContentBytes)
    ) {
      chunks.push(text.slice(chunkStart, index));
      chunkStart = index;
      chunkUtf8Bytes = 0;
      chunkJsonBytes = 0;
    }
    chunkUtf8Bytes += chUtf8;
    chunkJsonBytes += chJson;
    index += ch.length;
  }
  if (index > chunkStart) {
    chunks.push(text.slice(chunkStart, index));
  }
  return chunks;
}

export type DesktopPastePlan =
  | { readonly kind: "empty" }
  | { readonly kind: "legacy_limit" }
  | {
      readonly kind: "ok";
      readonly bytes: number;
      readonly chunks: readonly string[];
    }
  | {
      readonly kind: "too_large";
      readonly bytes: number;
      readonly limitBytes: number;
      readonly remainingBytes: number;
      readonly usedFieldBytes: number;
    };

export function planDesktopPaste(
  text: string,
  usedFieldBytes = 0,
  ownerPasteChunks = false,
): DesktopPastePlan {
  if (!text.length) return { kind: "empty" };
  const bytes = utf8ByteLength(text);
  let chunks: string[] | undefined;
  if (!ownerPasteChunks) {
    if (bytes > DESKTOP_TYPE_TEXT_MAX_CHUNK_BYTES) return { kind: "legacy_limit" };
    let slowChars = 0;
    for (const ch of text) {
      if (ch.codePointAt(0)! > 0xff) slowChars++;
      if (slowChars > LEGACY_PASTE_MAX_SLOW_CHARS) return { kind: "legacy_limit" };
    }
    chunks = splitDesktopTextChunks(text);
    if (chunks.length > 1) return { kind: "legacy_limit" };
  }
  const used = Math.max(
    0,
    Math.min(DESKTOP_OWNER_FIELD_MAX_BYTES, Math.floor(usedFieldBytes)),
  );
  const remaining = Math.max(0, DESKTOP_OWNER_FIELD_MAX_BYTES - used);
  if (bytes > remaining) {
    return {
      kind: "too_large",
      bytes,
      limitBytes: DESKTOP_OWNER_FIELD_MAX_BYTES,
      remainingBytes: remaining,
      usedFieldBytes: used,
    };
  }
  return {
    kind: "ok",
    bytes,
    chunks: chunks ?? splitDesktopTextChunks(text),
  };
}

/**
 * Mirrors the node's per-field `owner_text` UTF-8 byte counter
 * (`cli/src/node/machine/desktop.rs`) without retaining typed characters.
 */
export class OwnerFieldTracker {
  private readonly codePointBytes = new Uint8Array(
    DESKTOP_OWNER_FIELD_MAX_BYTES,
  );
  private count = 0;
  private totalBytes = 0;

  get bytes(): number {
    return this.totalBytes;
  }

  reset(): void {
    this.count = 0;
    this.totalBytes = 0;
  }

  record(tool: string, args: Record<string, unknown>): void {
    if (tool === "type_text" && typeof args.text === "string") {
      for (const ch of args.text) {
        const len = codePointUtf8Bytes(ch.codePointAt(0)!);
        if (this.count < this.codePointBytes.length) {
          this.codePointBytes[this.count] = len;
          this.count++;
        }
        this.totalBytes += len;
      }
    } else if (tool === "press_key" && args.key === "BACKSPACE") {
      if (this.count > 0) {
        this.count--;
        this.totalBytes = Math.max(
          0,
          this.totalBytes - this.codePointBytes[this.count]!,
        );
      }
    } else if (
      tool === "click" ||
      tool === "drag" ||
      tool === "press_key" ||
      tool === "hotkey"
    ) {
      this.reset();
    }
  }
}
export interface DesktopFrame {
  sequence: bigint;
  image: Blob;
  rectangle?: {
    width: number;
    height: number;
    x: number;
    y: number;
    patchWidth: number;
    patchHeight: number;
    base: bigint;
  };
}
export function desktopFrame(
  buffer: ArrayBuffer,
  session: string,
): DesktopFrame | undefined {
  const bytes = new Uint8Array(buffer);
  if (
    bytes.length < HEADER ||
    bytes.length > HEADER + 5 * 1024 * 1024 ||
    MAGIC.some((byte, i) => bytes[i] !== byte) ||
    bytes[4] !== 1
  )
    return;
  const id = Array.from(bytes.slice(6, 22), (b) =>
    b.toString(16).padStart(2, "0"),
  ).join("");
  if (id !== session.replaceAll("-", "")) return;
  const view = new DataView(buffer);
  const sequence = view.getBigUint64(22);
  if (
    bytes.length >= HEADER + 24 &&
    bytes
      .slice(HEADER, HEADER + 4)
      .every((value, i) => value === [78, 89, 88, 68][i])
  ) {
    const rectangle = {
      width: view.getUint16(HEADER + 4),
      height: view.getUint16(HEADER + 6),
      x: view.getUint16(HEADER + 8),
      y: view.getUint16(HEADER + 10),
      patchWidth: view.getUint16(HEADER + 12),
      patchHeight: view.getUint16(HEADER + 14),
      base: view.getBigUint64(HEADER + 16),
    };
    if (
      !rectangle.width ||
      !rectangle.height ||
      rectangle.width > 1920 ||
      rectangle.height > 1200 ||
      !rectangle.patchWidth ||
      !rectangle.patchHeight ||
      rectangle.x + rectangle.patchWidth > rectangle.width ||
      rectangle.y + rectangle.patchHeight > rectangle.height
    )
      return;
    if (
      rectangle.base === 0n &&
      (rectangle.x !== 0 ||
        rectangle.y !== 0 ||
        rectangle.patchWidth !== rectangle.width ||
        rectangle.patchHeight !== rectangle.height)
    )
      return;
    return {
      sequence,
      rectangle,
      image: new Blob([buffer.slice(HEADER + 24)], { type: "image/jpeg" }),
    };
  }
  return {
    sequence,
    image: new Blob([buffer.slice(HEADER)], { type: "image/jpeg" }),
  };
}
export function desktopInput(
  session: string,
  sequence: bigint,
  tool: string,
  args: Record<string, unknown>,
): ArrayBuffer {
  const data = textEncoder.encode(
    JSON.stringify({ tool, arguments: args }),
  );
  if (
    data.length > DESKTOP_INPUT_MAX_BYTES ||
    !/^[\da-f]{8}(-[\da-f]{4}){3}-[\da-f]{12}$/.test(session)
  )
    throw new Error("Invalid desktop input");
  const bytes = new Uint8Array(HEADER + data.length);
  bytes.set(MAGIC);
  bytes[4] = 2;
  const uuid = session.replaceAll("-", "");
  for (let i = 0; i < 16; i++)
    bytes[6 + i] = Number.parseInt(uuid.slice(i * 2, i * 2 + 2), 16);
  new DataView(bytes.buffer).setBigUint64(22, sequence);
  bytes.set(data, HEADER);
  return bytes.buffer;
}
export function desktopUrl(
  node: string,
  conversation?: string,
  display: "secure" | "dev" = "secure",
  contextId?: string,
): string {
  // Human sessions use the same-origin API proxy and its cookies/CSP. The
  // public node_ws_url is companion ingress, not the browser's auth origin.
  const url = new URL(window.location.origin);
  url.protocol =
    url.protocol === "https:" || url.protocol === "wss:" ? "wss:" : "ws:";
  url.pathname = `/api/v1/assistant/nyxagent/machines/${encodeURIComponent(node)}/desktop`;
  url.search = conversation
    ? new URLSearchParams({ conversation_id: conversation }).toString()
    : "";
  if (display === "dev") url.searchParams.set("display", display);
  if (contextId) url.searchParams.set("context_id", contextId);
  url.hash = "";
  return url.toString();
}

/** Convert a pointer through object-contain letterboxing into capture pixels. */
export function desktopPoint(
  rect: { left: number; top: number; width: number; height: number },
  width: number,
  height: number,
  clientX: number,
  clientY: number,
): { x: number; y: number } | undefined {
  if (!width || !height || !rect.width || !rect.height) return;
  const scale = Math.min(rect.width / width, rect.height / height);
  const x = (clientX - rect.left - (rect.width - width * scale) / 2) / scale;
  const y = (clientY - rect.top - (rect.height - height * scale) / 2) / scale;
  if (x < 0 || y < 0 || x >= width || y >= height) return;
  return { x, y };
}

export const POINTER_DRAG_THRESHOLD_PX = 4;
export const TOUCH_DRAG_SLOP_CSS_PX = 8;

export interface DesktopPointerStart {
  readonly x: number;
  readonly y: number;
  readonly clientX: number;
  readonly clientY: number;
  readonly at: number;
  readonly pointerType: string;
  readonly button: "left" | "middle" | "right";
}

export type DesktopPointerAction =
  | {
      readonly tool: "click";
      readonly args: {
        readonly x: number;
        readonly y: number;
        readonly button: "left" | "middle" | "right";
        readonly count: 1;
      };
    }
  | {
      readonly tool: "drag";
      readonly args: {
        readonly from_x: number;
        readonly from_y: number;
        readonly to_x: number;
        readonly to_y: number;
        readonly button: "left" | "middle" | "right";
        readonly duration_ms: number;
      };
    };

/**
 * Classify a completed pointer press/release as one click (count: 1) or one
 * drag. Touch uses CSS-pixel slop so minor finger roll on a narrow viewport
 * does not turn a tap into a tiny drag in scaled capture coordinates.
 */
export function desktopPointerRelease(
  start: DesktopPointerStart,
  end: { readonly x: number; readonly y: number },
  clientX: number,
  clientY: number,
  now: number,
): DesktopPointerAction {
  const isDrag =
    start.pointerType === "touch"
      ? Math.hypot(clientX - start.clientX, clientY - start.clientY) >
          TOUCH_DRAG_SLOP_CSS_PX &&
        Math.hypot(end.x - start.x, end.y - start.y) > POINTER_DRAG_THRESHOLD_PX
      : Math.hypot(end.x - start.x, end.y - start.y) >
        POINTER_DRAG_THRESHOLD_PX;
  if (isDrag) {
    return {
      tool: "drag",
      args: {
        from_x: start.x,
        from_y: start.y,
        to_x: end.x,
        to_y: end.y,
        button: start.button,
        duration_ms: Math.min(10000, Math.max(0, Math.round(now - start.at))),
      },
    };
  }
  return {
    tool: "click",
    args: { ...end, button: start.button, count: 1 },
  };
}

export function desktopKey(key: string): string {
  const names: Record<string, string> = {
    ArrowLeft: "LEFT",
    ArrowRight: "RIGHT",
    ArrowUp: "UP",
    ArrowDown: "DOWN",
    Enter: "ENTER",
    Escape: "ESC",
    Backspace: "BACKSPACE",
    Delete: "DELETE",
    Tab: "TAB",
    Home: "HOME",
    End: "END",
    PageUp: "PAGEUP",
    PageDown: "PAGEDOWN",
    " ": "SPACE",
  };
  return names[key] ?? key.toUpperCase();
}

function desktopControlPayload(
  buffer: ArrayBuffer,
  session: string,
): Record<string, unknown> | undefined {
  const bytes = new Uint8Array(buffer);
  if (
    bytes.length < HEADER ||
    bytes.length > HEADER + 1024 ||
    MAGIC.some((byte, i) => bytes[i] !== byte) ||
    bytes[4] !== 11
  )
    return;
  const id = Array.from(bytes.slice(6, 22), (b) =>
    b.toString(16).padStart(2, "0"),
  ).join("");
  if (id !== session.replaceAll("-", "")) return;
  try {
    const parsed: unknown = JSON.parse(textDecoder.decode(bytes.slice(HEADER)));
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
      return;
    return parsed as Record<string, unknown>;
  } catch {
    return;
  }
}

export interface DesktopActivity {
  tool: string;
  cursor?: { x: number; y: number };
}
export function desktopActivity(
  buffer: ArrayBuffer,
  session: string,
): DesktopActivity | undefined {
  const value = desktopControlPayload(buffer, session);
  if (!value) return;
  if (typeof value.tool !== "string" || !/^[a-z_]{1,40}$/.test(value.tool))
    return;
  const cursor = value.cursor as { x?: unknown; y?: unknown } | undefined;
  if (
    cursor &&
    (typeof cursor.x !== "number" ||
      typeof cursor.y !== "number" ||
      !Number.isFinite(cursor.x) ||
      !Number.isFinite(cursor.y) ||
      cursor.x < 0 ||
      cursor.x > 1 ||
      cursor.y < 0 ||
      cursor.y > 1)
  )
    return;
  return {
    tool: value.tool,
    cursor: cursor
      ? { x: cursor.x as number, y: cursor.y as number }
      : undefined,
  };
}

export type DesktopInputErrorReason =
  | "field_limit_exceeded"
  | "input_limit_exceeded"
  | "text_limit_exceeded"
  | "redactor_full"
  | "input_queue_full"
  | "paste_not_accepted"
  | "input_refused";

const INPUT_ERROR_REASONS = new Set<DesktopInputErrorReason>([
  "field_limit_exceeded",
  "input_limit_exceeded",
  "text_limit_exceeded",
  "redactor_full",
  "input_queue_full",
  "paste_not_accepted",
  "input_refused",
]);

export interface DesktopInputError {
  readonly inputTool: string;
  readonly reason: DesktopInputErrorReason;
  readonly limitBytes?: number;
  readonly code?: number;
}

export function desktopInputError(
  buffer: ArrayBuffer,
  session: string,
): DesktopInputError | undefined {
  const value = desktopControlPayload(buffer, session);
  if (!value || value.event !== "input_error") return;
  if (
    typeof value.input_tool !== "string" ||
    !/^[a-z_]{1,40}$/.test(value.input_tool)
  )
    return;
  const rawReason = value.reason;
  const reason: DesktopInputErrorReason =
    typeof rawReason === "string" &&
    INPUT_ERROR_REASONS.has(rawReason as DesktopInputErrorReason)
      ? (rawReason as DesktopInputErrorReason)
      : "input_refused";
  const limitBytes =
    typeof value.limit_bytes === "number" &&
    Number.isInteger(value.limit_bytes) &&
    value.limit_bytes > 0
      ? value.limit_bytes
      : undefined;
  const code =
    typeof value.code === "number" &&
    Number.isInteger(value.code) &&
    value.code > 0
      ? value.code
      : undefined;
  return {
    inputTool: value.input_tool,
    reason,
    limitBytes,
    code,
  };
}
