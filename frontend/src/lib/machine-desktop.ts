const HEADER = 30;
const MAGIC = [78, 89, 88, 77];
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
  const data = new TextEncoder().encode(
    JSON.stringify({ tool, arguments: args }),
  );
  if (
    data.length > 16384 ||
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

export interface DesktopActivity {
  tool: string;
  cursor?: { x: number; y: number };
}
export function desktopActivity(
  buffer: ArrayBuffer,
  session: string,
): DesktopActivity | undefined {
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
    const value = JSON.parse(
      new TextDecoder().decode(bytes.slice(HEADER)),
    ) as DesktopActivity;
    if (!/^[a-z_]{1,40}$/.test(value.tool)) return;
    const cursor = value.cursor;
    if (
      cursor &&
      (!Number.isFinite(cursor.x) ||
        !Number.isFinite(cursor.y) ||
        cursor.x < 0 ||
        cursor.x > 1 ||
        cursor.y < 0 ||
        cursor.y > 1)
    )
      return;
    return value;
  } catch {
    return;
  }
}
