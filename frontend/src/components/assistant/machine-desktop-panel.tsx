import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { ChatHeaderCompactContext } from "./chat-header-context";
import {
  ExternalLink,
  Maximize2,
  Minimize2,
  ChevronDown,
  Monitor,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useAppForm } from "@/components/ui/form";
import { useMachineContexts } from "@/hooks/use-machine-access";
import { conversationDesktopKey, type MachineDesktopMetadata } from "@/hooks/use-machines";
import { useNodes } from "@/hooks/use-nodes";
import { cn } from "@/lib/utils";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  desktopFrame,
  desktopInput,
  desktopUrl,
  desktopPoint,
  desktopPointerRelease,
  desktopKey,
  desktopActivity,
  type DesktopActivity,
  type DesktopPointerStart,
} from "@/lib/machine-desktop";

/** Live (green), needs attention or connecting (amber), disconnected (red). */
export type DesktopStatus = "live" | "attention" | "offline";

const STATUS_LABEL: Record<DesktopStatus, string> = {
  live: "Live",
  attention: "Needs attention",
  offline: "Disconnected",
};

const STATUS_DOT: Record<DesktopStatus, string> = {
  live: "bg-success",
  attention: "bg-warning",
  offline: "bg-destructive",
};

const CURSOR_MOVE_INTERVAL_MS = 40;

function StatusDot({ status, label, pulse = false }: { readonly status: DesktopStatus; readonly label: string; readonly pulse?: boolean }) {
  useUiTranslation();
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={cn("h-2 w-2 shrink-0 rounded-full", STATUS_DOT[status], pulse && "motion-safe:animate-pulse")}
    />
  );
}

export function MachineDesktopPanel({
  nodeId,
  conversationId,
  reason,
  name,
  turnActive,
  initialDisplay = "secure",
  initialContextId,
  pane = false,
  leading,
  onStatus,
}: {
  readonly nodeId: string;
  readonly conversationId?: string;
  readonly reason?: string | null;
  readonly name?: string;
  readonly turnActive?: boolean;
  readonly initialDisplay?: "secure" | "dev";
  readonly initialContextId?: string | null;
  /** Docked in the machine column: always shown, never minimised. */
  readonly pane?: boolean;
  /**
   * Opens the toolbar row in place of the machine's name (the machine tabs
   * when there are several). Undefined shows the name; null shows nothing.
   */
  readonly leading?: ReactNode;
  /** Reports the connection state so a tab can show it. */
  readonly onStatus?: (status: DesktopStatus) => void;
}) {
  useUiTranslation();
  const collapseKey = conversationId && !pane
    ? `nyxid:desktop-collapsed:${conversationId}:${nodeId}:${initialContextId ?? "legacy"}`
    : null;
  const [storedCollapsed, setCollapsed] = useState(() => {
    try {
      return collapseKey ? localStorage.getItem(collapseKey) === "1" : false;
    } catch {
      return false;
    }
  });
  const collapsed = !pane && storedCollapsed;
  const [fullscreen, setFullscreen] = useState(false);
  useEffect(() => {
    const sync = () => setFullscreen(Boolean(panel.current) && document.fullscreenElement === panel.current);
    document.addEventListener("fullscreenchange", sync);
    return () => document.removeEventListener("fullscreenchange", sync);
  }, []);
  const [activityAt, setActivityAt] = useState(0);
  const [machineName, setMachineName] = useState(name);
  const collapse = useCallback(
    (value: boolean) => {
      setCollapsed(value);
      if (collapseKey) {
        try {
          localStorage.setItem(collapseKey, value ? "1" : "0");
        } catch {
          /* Storage may be disabled. */
        }
      }
    },
    [collapseKey],
  );
  const canvas = useRef<HTMLCanvasElement>(null);
  const panel = useRef<HTMLElement>(null);
  const socket = useRef<WebSocket | null>(null);
  const session = useRef("");
  const sequence = useRef(0n);
  const granted = useRef(false);
  const controlIntent = useRef(false);
  const returningControl = useRef(false);
  const lastMove = useRef(-Infinity);
  const pendingMove = useRef<{ x: number; y: number } | null>(null);
  const moveTimer = useRef<number | null>(null);
  const cancelPendingMove = useCallback(() => {
    if (moveTimer.current !== null) window.clearTimeout(moveTimer.current);
    moveTimer.current = null;
    pendingMove.current = null;
  }, []);
  const pointer = useRef<(DesktopPointerStart & { readonly id: number }) | null>(null);
  const [display, setDisplay] = useState<"secure" | "dev">(initialDisplay);
  const [contextId, setContextId] = useState<string | undefined>(
    initialContextId ?? undefined,
  );
  useEffect(() => {
    setContextId(initialContextId ?? undefined);
  }, [initialContextId]);
  const [attempt, setAttempt] = useState(0);
  const [connected, setConnected] = useState(false);
  const [controls, setControls] = useState(false);
  const [handBack, setHandBack] = useState<"idle" | "pending" | "failed">("idle");
  const updateControls = useCallback((allowed: boolean) => {
    if (!allowed || !granted.current) cancelPendingMove();
    granted.current = allowed;
    if (!allowed) {
      controlIntent.current = false;
      returningControl.current = false;
      setHandBack("idle");
      pointer.current = null;
    }
    setControls(allowed);
  }, [cancelPendingMove]);
  const [controller, setController] = useState("agent");
  const [action, setAction] = useState("");
  const [connectionError, setConnectionError] = useState<string>();
  const [controlError, setControlError] = useState<string>();
  const error = connectionError ?? controlError;
  const [stalled, setStalled] = useState(false);
  useEffect(() => {
    if (connected) return;
    const timer = window.setTimeout(() => setStalled(true), 8000);
    return () => window.clearTimeout(timer);
  }, [connected, nodeId, conversationId, attempt, display, contextId]);
  const wasActive = useRef(Boolean(turnActive));
  useEffect(() => {
    if (turnActive) {
      wasActive.current = true;
      return;
    }
    if (pane || !wasActive.current || controls || controller === "requested") return;
    const timer = setTimeout(
      () => collapse(true),
      Math.max(0, 3000 - (Date.now() - activityAt)),
    );
    return () => clearTimeout(timer);
  }, [pane, turnActive, activityAt, controls, controller, collapse]);
  const status: DesktopStatus = !connected
    ? error
      ? "offline"
      : "attention"
    : error || reason || controller === "requested" || controller === "owner"
      ? "attention"
      : "live";
  const statusText = !connected
    ? error
      ? "Disconnected"
      : "Connecting…"
    : controls
      ? "You are in control"
      : controller === "owner"
        ? "Owner in control in another tab"
        : reason || controller === "requested"
          ? "Needs you"
          : "Watching the agent";
  useEffect(() => {
    onStatus?.(status);
  }, [onStatus, status]);
  const contexts = useMachineContexts(nodeId);
  const control = useCallback((type: string, note?: string) => {
    if (socket.current?.readyState === WebSocket.OPEN) {
      if (type === "take_control") {
        if (!session.current || controlIntent.current || returningControl.current) return;
        controlIntent.current = true;
      }
      if (type === "hand_back") {
        updateControls(false);
        returningControl.current = true;
        setHandBack("pending");
        setController("returning");
      }
      socket.current.send(JSON.stringify({ type, note }));
    }
  }, [updateControls]);
  useEffect(() => {
    const target = canvas.current;
    setConnected(false);
    updateControls(false);
    setConnectionError(undefined);
    setControlError(undefined);
    setStalled(false);
    const ws = new WebSocket(
      desktopUrl(nodeId, conversationId, display, contextId),
    );
    session.current = "";
    sequence.current = 0n;
    lastMove.current = -Infinity;
    pointer.current = null;
    ws.binaryType = "arraybuffer";
    socket.current = ws;
    let disposed = false;
    let lastFrame = 0n;
    let queued = 0;
    let chain = Promise.resolve();
    let refreshAt = -Infinity;
    const surface = document.createElement("canvas");
    let hasFrame = false;
    const refresh = () => {
      if (
        performance.now() - refreshAt > 1000 &&
        ws.readyState === WebSocket.OPEN
      ) {
        refreshAt = performance.now();
        ws.send(JSON.stringify({ type: "refresh_frame" }));
      }
    };
    let activity: DesktopActivity | undefined;
    let paintRequest: number | null = null;
    const paint = () => {
      paintRequest = null;
      if (disposed || !target || !hasFrame) return;
      if (target.width !== surface.width) target.width = surface.width;
      if (target.height !== surface.height) target.height = surface.height;
      const context = target.getContext("2d");
      if (!context) return;
      context.drawImage(surface, 0, 0);
      if (activity?.cursor) {
        const x = activity.cursor.x * target.width,
          y = activity.cursor.y * target.height;
        context.beginPath();
        context.arc(x, y, 9, 0, Math.PI * 2);
        context.fillStyle = "#895bffc0";
        context.fill();
        context.strokeStyle = "#ffffff";
        context.lineWidth = 2;
        context.stroke();
      }
    };
    const schedulePaint = () => {
      if (target && hasFrame && paintRequest === null) {
        paintRequest = requestAnimationFrame(paint);
      }
    };
    ws.onopen = () => {
      if (!disposed) {
        setConnected(false);
        updateControls(false);
        setAction("");
      }
    };
    ws.onmessage = (event) => {
      if (event.data instanceof ArrayBuffer) {
        const update = desktopActivity(event.data, session.current);
        if (update) {
          activity = update;
          setAction(update.tool.replaceAll("_", " "));
          setActivityAt(Date.now());
          schedulePaint();
          return;
        }
        const frame = desktopFrame(event.data, session.current);
        if (!frame || frame.sequence <= lastFrame) return;
        if (queued >= 4) {
          refresh();
          return;
        }
        queued++;
        chain = chain
          .then(async () => {
            if (disposed) return;
            if (
              frame.rectangle &&
              frame.rectangle.base !== 0n &&
              frame.rectangle.base !== lastFrame
            ) {
              refresh();
              return;
            }
            const next = await createImageBitmap(frame.image);
            try {
              if (disposed) return;
              const rect = frame.rectangle;
              if (
                rect &&
                (next.width !== rect.patchWidth ||
                  next.height !== rect.patchHeight)
              ) {
                refresh();
                return;
              }
              if (!rect || rect.base === 0n) {
                surface.width = rect?.width ?? next.width;
                surface.height = rect?.height ?? next.height;
              }
              surface
                .getContext("2d")
                ?.drawImage(next, rect?.x ?? 0, rect?.y ?? 0);
              hasFrame = true;
              lastFrame = frame.sequence;
              schedulePaint();
            } finally {
              next.close();
            }
          })
          .catch(() => {
            if (!disposed) {
              setConnectionError("The desktop frame could not be displayed.");
              refresh();
            }
          })
          .finally(() => {
            queued--;
          });
      } else if (typeof event.data === "string") {
        try {
          const message = JSON.parse(event.data) as Record<string, unknown>;
          if (
            message.type === "connected" &&
            typeof message.session_id === "string"
          ) {
            if (typeof message.name === "string") setMachineName(message.name);
            session.current = message.session_id;
            sequence.current = 0n;
            setConnected(true);
            updateControls(false);
            setConnectionError(undefined);
            setControlError(undefined);
          }
          if (message.type === "state" || message.type === "connected") {
            if (message.controller !== "agent") {
              activity = undefined;
              setAction("");
              schedulePaint();
            }
            if (message.type === "state") {
              const allowed = controlIntent.current && !returningControl.current &&
                message.controls === true && message.controller === "owner";
              if (allowed || (message.controller === "agent" && message.controls === false)) {
                setControlError(undefined);
              }
              if (allowed) updateControls(true);
              else if (granted.current || (returningControl.current && message.controls === false)) {
                updateControls(false);
              }
            }
            setController(
              // Owner heartbeats and control replies have the same wire shape.
              returningControl.current ? "returning" : typeof message.controller === "string"
                ? message.controller
                : "agent",
            );
          }
          if (message.type === "error") {
            const awaitingHandBack = returningControl.current;
            updateControls(false);
            returningControl.current = awaitingHandBack;
            if (awaitingHandBack) setHandBack("failed");
            setControlError(
              typeof message.message === "string"
                ? message.message
                : "Desktop unavailable",
            );
          }
        } catch {
          setConnectionError("The desktop connection returned an invalid message.");
        }
      }
    };
    ws.onclose = () => {
      if (!disposed) {
        setConnected(false);
        updateControls(false);
        setConnectionError("Desktop disconnected. Reconnect to continue.");
      }
    };
    ws.onerror = () => {
      if (!disposed)
        setConnectionError(
          "Desktop unavailable. Check that the machine is online and computer permissions are enabled.",
        );
    };
    return () => {
      disposed = true;
      cancelPendingMove();
      if (paintRequest !== null) cancelAnimationFrame(paintRequest);
      surface.width = 0;
      surface.height = 0;
      socket.current = null;
      ws.onopen = null;
      ws.onmessage = null;
      ws.onclose = null;
      ws.onerror = null;
      ws.close();
      target?.getContext("2d")?.clearRect(0, 0, target.width, target.height);
    };
  }, [nodeId, conversationId, attempt, display, contextId, cancelPendingMove, updateControls]);
  const input = useCallback(
    (tool: string, args: Record<string, unknown>) => {
      const ws = socket.current;
      if (
        !granted.current ||
        ws?.readyState !== WebSocket.OPEN ||
        ws.bufferedAmount > 65536 ||
        !session.current
      )
        return false;
      ws.send(desktopInput(session.current, ++sequence.current, tool, args));
      return true;
    },
    [],
  );
  const flushCursorMove = useCallback(function flushCursorMove() {
    moveTimer.current = null;
    const position = pendingMove.current;
    if (!position) return;

    const remaining = lastMove.current + CURSOR_MOVE_INTERVAL_MS - performance.now();
    if (remaining > 0) {
      moveTimer.current = window.setTimeout(flushCursorMove, Math.ceil(remaining));
      return;
    }

    pendingMove.current = null;
    if (input("move_cursor", position)) lastMove.current = performance.now();
  }, [input]);
  const point = (event: { clientX: number; clientY: number }) => {
    const target = canvas.current;
    return target
      ? desktopPoint(
          target.getBoundingClientRect(),
          target.width,
          target.height,
          event.clientX,
          event.clientY,
        )
      : undefined;
  };
  useEffect(() => {
    if (!controls) pointer.current = null;
  }, [controls]);
  useEffect(() => {
    const target = canvas.current;
    if (!target || !controls) return;
    const wheel = (event: WheelEvent) => {
      event.preventDefault();
      const position = desktopPoint(
        target.getBoundingClientRect(),
        target.width,
        target.height,
        event.clientX,
        event.clientY,
      );
      if (!position) return;
      const horizontal = Math.abs(event.deltaX) > Math.abs(event.deltaY);
      input("scroll", {
        ...position,
        direction: horizontal
          ? event.deltaX > 0
            ? "right"
            : "left"
          : event.deltaY > 0
            ? "down"
            : "up",
        amount: 3,
      });
    };
    target.addEventListener("wheel", wheel, { passive: false });
    return () => target.removeEventListener("wheel", wheel);
  }, [controls, input]);
  return (
    <section
      ref={panel}
      className={cn(
        "space-y-3 text-14",
        !pane && "rounded-xl border border-border/50 bg-card p-3",
        fullscreen && "overflow-auto bg-background p-4",
      )}
      aria-label={translateUi("Live machine desktop")}
      data-private="true"
      data-ph-no-capture
    >
      {/* One row when it fits. Otherwise the machine tabs keep the first row
          and the view controls move, together and still on one line, to a
          second; a narrow row shrinks the workspace picker. */}
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        {leading === undefined ? (
          <span className="flex min-w-0 shrink items-center gap-2">
            <StatusDot status={status} label={statusText} />
            <span className="min-w-0 truncate font-medium">
              {machineName ?? name ?? nodeId}
            </span>
          </span>
        ) : leading}
        {/* Connecting and disconnected show on the screen; once live, say who drives. */}
        {connected ? <span className="sr-only" aria-live="polite">{statusText}</span> : null}
        <div className="flex min-w-0 flex-1 basis-60 items-center gap-2">
        <div
          role="group"
          aria-label={translateUi("Desktop display")}
          title={controls ? translateUi("Hand back to switch displays") : undefined}
          className="flex shrink-0 rounded-lg border border-hairline p-0.5"
        >
          {(["secure", "dev"] as const).map((value) => (
            <Button
              key={value}
              size="sm"
              variant="ghost"
              aria-pressed={display === value}
              aria-label={value === "secure" ? translateUi("Secure browser") : translateUi("Dev browser")}
              title={value === "secure" ? translateUi("Secure browser") : translateUi("Dev browser")}
              disabled={controls && display !== value}
              className={cn(
                "h-6 min-h-0 px-2 text-14",
                display === value ? "bg-overlay-strong text-foreground" : "text-muted-foreground",
              )}
              onClick={() => {
                setConnected(false);
                setDisplay(value);
              }}
            >
              {value === "secure" ? translateUi("Secure") : translateUi("Dev")}
            </Button>
          ))}
        </div>
        {conversationId && !pane ? (
          <Button
            size="sm"
            variant="ghost"
            className="h-7 w-7 shrink-0 px-0"
            aria-label={collapsed ? translateUi("Show desktop") : translateUi("Minimise desktop")}
            aria-expanded={!collapsed}
            onClick={() => collapse(!collapsed)}
          >
            {collapsed ? <ChevronDown /> : <Minimize2 />}
          </Button>
        ) : null}
        {collapsed && action ? (
          <span className="min-w-0 truncate text-muted-foreground">{action}</span>
        ) : null}
        {/* Never narrower than a shrunken picker (64px) plus the two buttons;
            the machine tabs scroll before anything here is cut off. */}
        <div className="ml-auto flex min-w-32 shrink items-center gap-1">
          <Select
            value={contextId ?? "legacy"}
            onValueChange={(value) => {
              setConnected(false);
              setContextId(value === "legacy" ? undefined : value);
            }}
            disabled={controls}
          >
            <SelectTrigger
              aria-label={translateUi("Desktop context")}
              title={contexts.isError ? translateUi("Separated contexts are unavailable on this machine") : translateUi("Workspace and browser")}
              className="h-7 w-auto min-w-16 max-w-40 shrink basis-40 text-14 [&>span]:min-w-0 [&>span]:truncate"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="legacy">{translateUi("Shared legacy desktop")}</SelectItem>
              {(contexts.data ?? []).map((context) => (
                <SelectItem key={context.context_id} value={context.context_id}>
                  {context.agent_name} · {context.actor_label}
                  {context.group_id ? translateUi(" · group task") : ""}{translateUi(" · generation ")}{context.generation}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {contexts.isError ? (
            <span role="status" className="sr-only">{translateUi("Separated contexts are unavailable on this machine.")}</span>
          ) : null}
          <Button
            size="sm"
            variant="ghost"
            className="h-7 w-7 shrink-0 px-0"
            aria-label={fullscreen ? translateUi("Exit fullscreen") : translateUi("Expand desktop")}
            title={fullscreen ? translateUi("Exit fullscreen") : translateUi("Fullscreen")}
            onClick={() => {
              if (fullscreen) void document.exitFullscreen();
              else void panel.current?.requestFullscreen();
            }}
          >
            {fullscreen ? <Minimize2 /> : <Maximize2 />}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            className="h-7 w-7 shrink-0 px-0"
            aria-label={translateUi("Pop out desktop")}
            title={translateUi("Open in a new window")}
            onClick={() =>
              window.open(
                `/assistant/machines/${encodeURIComponent(nodeId)}/desktop?display=${display}${conversationId ? `&conversation_id=${encodeURIComponent(conversationId)}` : ""}${contextId ? `&context_id=${encodeURIComponent(contextId)}` : ""}`,
                "_blank",
                "noopener,noreferrer",
              )
            }
          >
            <ExternalLink />
          </Button>
        </div>
        </div>
      </div>
      <div hidden={collapsed} className="relative">
        <canvas
          ref={canvas}
          width={1280}
          height={800}
          tabIndex={controls ? 0 : -1}
          aria-label={translateUi("Machine screen. Take control to use mouse and keyboard.")}
          className={`block ${pane ? "" : "max-h-[65vh] "}w-full rounded-xl bg-background object-contain focus:outline-none focus:ring-1 focus:ring-primary ${controls ? "cursor-crosshair touch-none select-none" : "cursor-default"}`}
          onPointerMove={(event) => {
            if (!granted.current || pointer.current || event.pointerType === "touch") return;
            const position = point(event);
            if (!position) return;
            pendingMove.current = position;
            if (moveTimer.current === null) flushCursorMove();
          }}
          onPointerDown={(event) => {
            const position = point(event);
            if (!granted.current || !position || event.isPrimary === false || pointer.current) return;
            cancelPendingMove();
            event.preventDefault();
            event.currentTarget.focus();
            try {
              event.currentTarget.setPointerCapture?.(event.pointerId);
            } catch {
              /* Synthetic or ended pointers cannot be captured. */
            }
            pointer.current = {
              ...position,
              clientX: event.clientX,
              clientY: event.clientY,
              at: performance.now(),
              id: event.pointerId,
              pointerType: event.pointerType,
              button:
                event.button === 2
                  ? "right"
                  : event.button === 1
                    ? "middle"
                    : "left",
            };
          }}
          onPointerUp={(event) => {
            const start = pointer.current;
            if (!start || start.id !== event.pointerId) return;
            pointer.current = null;
            if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
            const end = point(event);
            if (!end) return;
            const action = desktopPointerRelease(
              start,
              end,
              event.clientX,
              event.clientY,
              performance.now(),
            );
            input(action.tool, action.args);
          }}
          onPointerCancel={(event) => {
            if (pointer.current?.id !== event.pointerId) return;
            pointer.current = null;
            if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
          }}
          onContextMenu={(event) => {
            if (controls) event.preventDefault();
          }}
          onCompositionEnd={(event) => {
            if (controls && event.data)
              input("type_text", { text: event.data });
          }}
          onPaste={(event) => {
            if (controls) {
              event.preventDefault();
              input("type_text", {
                text: event.clipboardData.getData("text/plain").slice(0, 8192),
              });
            }
          }}
          onKeyDown={(event) => {
            if (
              !controls ||
              event.nativeEvent.isComposing ||
              event.key === "Shift" ||
              event.key === "Control" ||
              event.key === "Alt" ||
              event.key === "Meta"
            )
              return;
            if (
              (event.metaKey || event.ctrlKey) &&
              event.key.toLowerCase() === "v"
            )
              return;
            event.preventDefault();
            const modifiers = [
              event.ctrlKey && "CTRL",
              event.metaKey && "META",
              event.altKey && "ALT",
              event.shiftKey && "SHIFT",
            ].filter(Boolean);
            if (
              event.key.length === 1 &&
              !event.ctrlKey &&
              !event.metaKey &&
              !event.altKey
            )
              input("type_text", { text: event.key });
            else if (modifiers.length)
              input("hotkey", { keys: [...modifiers, desktopKey(event.key)] });
            else input("press_key", { key: desktopKey(event.key) });
          }}
        />
        {/* What is wrong, or what is needed, shows on the screen itself. */}
        {!connected || error ? (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 rounded-xl bg-background/70 p-4 text-center backdrop-blur-[2px] dark:bg-black/60">
            {error ? (
              <>
                <p role="alert" className="max-w-sm text-destructive">{translateUi(error)}</p>
              </>
            ) : (
              <p className="flex items-center gap-2 text-muted-foreground">
                <span className="h-1.5 w-1.5 rounded-full bg-warning motion-safe:animate-pulse" aria-hidden="true" />{translateUi("Connecting…")}</p>
            )}
            {error || (!connected && stalled) ? (
              <Button size="sm" onClick={() => setAttempt((value) => value + 1)}>{translateUi("Reconnect")}</Button>
            ) : null}
            {reason ? <p role="status" className="max-w-sm text-warning">{translateUi("NyxBot needs you on this machine: ")}{reason}</p> : null}
          </div>
        ) : null}
        {connected && !error && (reason || controller === "requested") && !controls ? (
          <p role="status" className="absolute inset-x-3 top-3 rounded-lg bg-warning/15 px-3 py-2 text-warning backdrop-blur-sm light:bg-warning light:text-white">{translateUi("NyxBot needs you on this machine: ")}{reason ?? translateUi("Please take control.")}
          </p>
        ) : null}
      </div>
      {!collapsed && action && !controls && controller === "agent" ? (
        <p className="text-muted-foreground" aria-live="polite">{translateUi("Agent action: ")}{action}
        </p>
      ) : null}
      <DesktopControls
        connected={connected}
        controls={controls}
        controller={controller}
        handBack={handBack}
        control={control}
      />
      {controls ? (
        <p className="text-muted-foreground">{translateUi("The agent cannot use this machine while you control it. Screen frames and input are not recorded.")}</p>
      ) : null}
    </section>
  );
}
function DesktopControls({
  connected,
  controls,
  controller,
  handBack,
  control,
}: {
  readonly connected: boolean;
  readonly controls: boolean;
  readonly controller: string;
  readonly handBack: "idle" | "pending" | "failed";
  readonly control: (type: string, note?: string) => void;
}) {
  useUiTranslation();
  const form = useAppForm({ defaultValues: { note: "" } });
  const { reset } = form;
  useEffect(() => {
    if (!controls && handBack === "idle") reset();
  }, [controls, handBack, reset]);
  return (
    <div className="flex min-w-0 items-center justify-end gap-2">
      {!controls ? (
        <Button
          size="sm"
          className="shrink-0"
          variant="primary"
          disabled={!connected || controller === "taking" || handBack !== "idle"}
          onClick={() => control("take_control")}
        >{translateUi("Take control")}</Button>
      ) : null}
      {controls || handBack === "failed" ? (
        <form
          className="flex min-w-0 flex-1 gap-2"
          onSubmit={form.handleSubmit(({ note }) => {
            control("hand_back", note);
          })}
        >
          <Input
            className="h-8"
            aria-label={translateUi("Hand-back note")}
            placeholder={translateUi("Optional note, e.g. logged in")}
            maxLength={2000}
            {...form.register("note")}
          />
          <Button type="submit" size="sm" className="shrink-0" variant="primary">{translateUi("Hand back")}</Button>
        </form>
      ) : null}
      <Button
        size="sm"
        className="shrink-0"
        variant="destructive"
        disabled={!connected}
        onClick={() => control("stop")}
      >{translateUi("Stop")}</Button>
    </div>
  );
}

/**
 * A conversation's open desktops. One is shown at a time; with several, tabs
 * switch between them and mark the ones the agent is using or that need you.
 * Only the shown desktop streams.
 */
function MachineDesktopSwitcher({
  conversationId,
  desktops,
  turnActive,
  pane,
}: {
  readonly conversationId: string;
  readonly desktops: readonly MachineDesktopMetadata[];
  readonly turnActive?: boolean;
  readonly pane: boolean;
}) {
  useUiTranslation();
  const nodes = useNodes();
  const [selected, setSelected] = useState<string>();
  const [shownStatus, setShownStatus] = useState<DesktopStatus>("attention");
  const shown = desktops.find((desktop) => conversationDesktopKey(desktop) === selected) ?? desktops[0];
  if (!shown) return null;
  const nodeName = (id: string) => nodes.data?.find((node) => node.id === id)?.name;
  const label = (desktop: MachineDesktopMetadata) => {
    const sameNode = desktops.filter((other) => other.node_id === desktop.node_id);
    const parts = [nodeName(desktop.node_id) ?? desktop.node_id];
    if (sameNode.some((other) => (other.display ?? "secure") !== (desktop.display ?? "secure"))) {
      parts.push(desktop.display === "dev" ? "Dev browser" : "Secure browser");
    }
    if (sameNode.some((other) => other.context_id !== desktop.context_id) && desktop.context_id) {
      parts.push(`context ${desktop.context_id.slice(0, 6)}`);
    }
    return parts.join(" · ");
  };
  const tabs = desktops.length > 1 ? (
    <div role="tablist" aria-label={translateUi("Machines")} className="flex min-w-0 max-w-full shrink-0 gap-1 overflow-x-auto">
      {desktops.map((desktop) => {
        const key = conversationDesktopKey(desktop);
        const active = desktop === shown;
        const live = turnActive && desktop.status === "agent";
        return (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={active}
            onClick={() => setSelected(key)}
            className={cn(
              "flex h-7 max-w-56 shrink-0 items-center gap-1.5 rounded-lg px-2.5 text-14 transition-colors",
              active ? "bg-overlay-strong text-foreground" : "text-muted-foreground hover:bg-overlay hover:text-foreground",
            )}
          >
            <Monitor aria-hidden="true" className="h-3.5 w-3.5 shrink-0" />
            <span className="truncate">{label(desktop)}</span>
            {active ? (
              <StatusDot status={shownStatus} label={STATUS_LABEL[shownStatus]} pulse={shownStatus === "live" && live} />
            ) : desktop.reason ? (
              <StatusDot status="attention" label={translateUi("Needs you")} />
            ) : live ? (
              <StatusDot status="live" label={translateUi("Agent working")} pulse />
            ) : null}
          </button>
        );
      })}
    </div>
  ) : null;
  return (
    <div className="flex min-h-0 flex-col">
      {/* The shell owns the preview stack's scrolling. Docked cards meet
          the slab's right wall, with square corners on that side. */}
      <div className={cn(pane && "rounded-l-2xl bg-card p-3 shadow-sm")}>
        <MachineDesktopPanel
          key={conversationDesktopKey(shown)}
          nodeId={shown.node_id}
          name={nodeName(shown.node_id)}
          conversationId={conversationId}
          reason={shown.reason}
          initialDisplay={shown.display}
          initialContextId={shown.context_id}
          turnActive={turnActive}
          pane={pane}
          leading={tabs}
          onStatus={setShownStatus}
        />
      </div>
    </div>
  );
}

/** A conversation's open desktops, inline above the transcript (narrow screens). */
export function ConversationMachineDesktops({
  conversationId,
  desktops,
  turnActive,
}: {
  readonly conversationId: string;
  readonly desktops: readonly MachineDesktopMetadata[];
  readonly turnActive?: boolean;
}) {
  useUiTranslation();
  return desktops.length ? (
    <div className="mx-auto w-full max-w-[758px] px-4 pb-3">
      <MachineDesktopSwitcher conversationId={conversationId} desktops={desktops} turnActive={turnActive} pane={false} />
    </div>
  ) : null;
}

/**
 * The machine column docked beside the chat. The shell's divider sets its
 * width; the chat's Machine button hides it. Each desktop can still go
 * fullscreen or pop out.
 */
export function MachinePane({
  conversationId,
  desktops,
  turnActive,
}: {
  readonly conversationId: string;
  readonly desktops: readonly MachineDesktopMetadata[];
  readonly turnActive?: boolean;
}) {
  useUiTranslation();
  return <MachineDesktopSwitcher conversationId={conversationId} desktops={desktops} turnActive={turnActive} pane />;
}

/** The thread's machine button: shows or hides its desktops. */
export function MachinePaneToggle({
  open,
  live,
  onToggle,
}: {
  readonly open: boolean;
  /** The agent is working on it right now. */
  readonly live: boolean;
  readonly onToggle: () => void;
}) {
  useUiTranslation();
  const compact = useContext(ChatHeaderCompactContext);
  return (
    <Button
      size={compact ? "icon" : "sm"}
      variant="ghost"
      aria-label={open ? translateUi("Hide machine") : translateUi("Show machine")}
      aria-pressed={open}
      title={open ? translateUi("Hide machine") : translateUi("Show machine")}
      className={cn("relative", open && "bg-overlay-strong text-foreground")}
      onClick={onToggle}
    >
      <Monitor aria-hidden="true" />
      <span className={compact ? "sr-only" : undefined}>{translateUi("Machine")}</span>
      {live ? (
        <span aria-hidden="true" className="absolute top-1 right-1 h-1.5 w-1.5 rounded-full bg-success motion-safe:animate-pulse" />
      ) : null}
    </Button>
  );
}
