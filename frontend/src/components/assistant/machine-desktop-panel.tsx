import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { flushSync } from "react-dom";
import { Link } from "@tanstack/react-router";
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
import { Label } from "@/components/ui/label";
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
  desktopKey,
  desktopActivity,
  type DesktopActivity,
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

const CONTROL_COPY = {
  take_control: {
    pending: "Taking control…",
    confirmed: "You have desktop control.",
    failed: "Could not take desktop control.",
    timedOut: "Taking control timed out. Check the desktop before trying again.",
  },
  hand_back: {
    pending: "Handing back control…",
    confirmed: "Desktop control handed back.",
    failed: "Could not hand back desktop control.",
    timedOut: "Handing back control timed out. Check the desktop before trying again.",
  },
  stop: {
    pending: "Stopping agent…",
    confirmed: "Stop request accepted.",
    failed: "Stop request failed.",
    timedOut: "Stop confirmation timed out. Check the agent before trying again.",
  },
} as const;

const MANUAL_CONTROL_COPY = {
  ...CONTROL_COPY,
  hand_back: {
    pending: "Exiting control…",
    confirmed: "Desktop control ended.",
    failed: "Could not exit desktop control.",
    timedOut: "Exiting control timed out. Check the desktop before trying again.",
  },
} as const;

type ControlAction = keyof typeof CONTROL_COPY;
type ControlRequest = {
  readonly id: string;
  readonly timeout: number;
  readonly startedUnderOwnerControl: boolean;
};
type ControlFeedback = {
  readonly status: "confirmed" | "sent" | "error";
  readonly message: string;
  readonly detail?: string;
};
type DesktopFeedback = Partial<Record<"ownership" | "stop" | "connection", ControlFeedback>>;
const CONTROL_TIMEOUT_MS = 15_000;
const LEGACY_STOP_REPEAT_MS = 750;
const LEGACY_CONTROL_ERRORS = new Map<string, ControlAction>([
  ["Hand-back note is too long", "hand_back"],
  ["No agent turn is linked to this desktop. Take control to pause work in this context.", "stop"],
]);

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
  const linkedToConversation = Boolean(conversationId);
  const controlCopy = linkedToConversation ? CONTROL_COPY : MANUAL_CONTROL_COPY;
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
  const supportsControlResults = useRef(false);
  const lastLegacyStopAt = useRef(-Infinity);
  const controlRequests = useRef(new Map<ControlAction, ControlRequest>());
  const controlRequestSequence = useRef(0);
  const session = useRef("");
  const sequence = useRef(0n);
  const lastMove = useRef(0);
  const pointer = useRef<{
    x: number;
    y: number;
    clientX: number;
    clientY: number;
    at: number;
    id: number;
    button: string;
  } | null>(null);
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
  const [controller, setController] = useState("agent");
  const [pendingControls, setPendingControls] = useState<readonly ControlAction[]>([]);
  const [controlFeedback, setControlFeedback] = useState<DesktopFeedback>({});
  const [handBackConfirmation, setHandBackConfirmation] = useState<string>();
  const [action, setAction] = useState("");
  const [error, setError] = useState<string>();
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
  const needsUser = linkedToConversation && (Boolean(reason) || controller === "requested");
  const controlTransition = controller === "taking" || controller === "returning";
  const taking = pendingControls.includes("take_control");
  const handingBack = pendingControls.includes("hand_back");
  const switchingControl = taking || handingBack || controlTransition;
  const controlStatus = taking ? controlCopy.take_control.pending
    : handingBack ? controlCopy.hand_back.pending
    : controller === "taking" ? "Takeover awaiting confirmation"
    : controller === "returning" ? "Release awaiting confirmation"
    : undefined;
  const status: DesktopStatus = !connected
    ? error
      ? "offline"
      : "attention"
    : error || needsUser || controller === "owner" || switchingControl
      ? "attention"
      : "live";
  const statusText = !connected
    ? error
      ? "Disconnected"
      : "Connecting…"
    : controlStatus ?? (controls
      ? "You are in control"
      : controller === "owner"
        ? "Owner in control in another tab"
        : needsUser
          ? "Needs you"
          : linkedToConversation ? "Watching the agent" : "Viewing only");
  useEffect(() => {
    onStatus?.(status);
  }, [onStatus, status]);
  const contexts = useMachineContexts(nodeId);
  const finishControl = useCallback((type: ControlAction, id: string, feedback: ControlFeedback) => {
    const request = controlRequests.current.get(type);
    if (request?.id !== id) return;
    window.clearTimeout(request.timeout);
    controlRequests.current.delete(type);
    setPendingControls([...controlRequests.current.keys()]);
    setControlFeedback((current) => ({ ...current, [type === "stop" ? "stop" : "ownership"]: feedback }));
    if (type === "hand_back" && feedback.status === "confirmed") setHandBackConfirmation(id);
  }, []);
  const clearControlRequests = useCallback(() => {
    const requests = controlRequests.current;
    const hadPending = requests.size > 0;
    for (const request of requests.values()) window.clearTimeout(request.timeout);
    requests.clear();
    return hadPending;
  }, []);
  const control = useCallback((type: ControlAction, note?: string) => {
    const requests = controlRequests.current;
    const ownerControlPending = requests.has("take_control") || requests.has("hand_back");
    if (requests.has(type) || (type !== "stop" && ownerControlPending)) return;
    const ws = socket.current;
    if (ws?.readyState !== WebSocket.OPEN || !session.current) {
      setControlFeedback((current) => ({
        ...current,
        connection: {
          status: "error",
          message: "Reconnect before trying this desktop action again.",
        },
      }));
      return;
    }
    const legacyStop = type === "stop" && !supportsControlResults.current;
    if (legacyStop && performance.now() - lastLegacyStopAt.current < LEGACY_STOP_REPEAT_MS) return;
    const id = legacyStop ? undefined : String(++controlRequestSequence.current);
    const feedbackKey = type === "stop" ? "stop" : "ownership";
    try {
      ws.send(JSON.stringify({ type, note, request_id: id }));
    } catch {
      setControlFeedback((current) => ({
        ...current,
        [feedbackKey]: {
          status: "error",
          message: "Could not send the desktop action. Reconnect and try again.",
        },
      }));
      return;
    }
    if (id === undefined) {
      lastLegacyStopAt.current = performance.now();
      setControlFeedback((current) => ({
        ...current,
        stop: {
          status: "sent",
          message: "Stop request sent. This server cannot confirm the result.",
        },
      }));
      return;
    }
    const timeout = window.setTimeout(() => finishControl(type, id, {
      status: "error",
      message: controlCopy[type].timedOut,
    }), CONTROL_TIMEOUT_MS);
    requests.set(type, { id, timeout, startedUnderOwnerControl: controls });
    setPendingControls([...requests.keys()]);
    setControlFeedback((current) => ({ ...current, [feedbackKey]: undefined }));
  }, [controls, controlCopy, finishControl]);
  useEffect(() => {
    if (!connected || !controls) return;
    const releaseControl = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !event.altKey || !event.shiftKey || event.ctrlKey || event.metaKey) return;
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) control("hand_back");
    };
    window.addEventListener("keydown", releaseControl, true);
    return () => window.removeEventListener("keydown", releaseControl, true);
  }, [connected, controls, control]);
  useEffect(() => {
    const target = canvas.current;
    setConnected(false);
    setControls(false);
    setError(undefined);
    setStalled(false);
    setPendingControls([]);
    setControlFeedback({});
    const ws = new WebSocket(
      desktopUrl(nodeId, conversationId, display, contextId),
    );
    session.current = "";
    supportsControlResults.current = false;
    lastLegacyStopAt.current = -Infinity;
    sequence.current = 0n;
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
    const paint = () => {
      if (disposed || !target || !hasFrame) return;
      target.width = surface.width;
      target.height = surface.height;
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
    ws.onopen = () => {
      if (!disposed) {
        setConnected(false);
        setControls(false);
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
          paint();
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
              paint();
            } finally {
              next.close();
            }
          })
          .catch(() => {
            if (!disposed) {
              setError("The desktop frame could not be displayed.");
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
            supportsControlResults.current = message.control_results === true;
            session.current = message.session_id;
            sequence.current = 0n;
            setConnected(true);
            setControls(false);
            setError(undefined);
          }
          if (message.type === "state" || message.type === "connected") {
            const hasControls = message.controls === true;
            if (message.type === "state" && !supportsControlResults.current) {
              const type = hasControls ? "take_control" : "hand_back";
              const targetController = hasControls ? "owner" : "agent";
              const request = controlRequests.current.get(type);
              if (request && request.startedUnderOwnerControl !== hasControls && message.controller === targetController) {
                finishControl(type, request.id, {
                  status: "confirmed",
                  message: controlCopy[type].confirmed,
                });
              }
            }
            if (message.controller !== "agent") {
              activity = undefined;
              setAction("");
              paint();
            }
            setControls(hasControls);
            setController(
              typeof message.controller === "string"
                ? message.controller
                : "agent",
            );
          }
          if (message.type === "control_result") {
            const { action, request_id: id, ok } = message;
            if ((action === "take_control" || action === "hand_back" || action === "stop") &&
              typeof id === "string" && typeof ok === "boolean") {
              finishControl(action, id, {
                status: ok ? "confirmed" : "error",
                message: controlCopy[action][ok ? "confirmed" : "failed"],
                detail: !ok && typeof message.message === "string" ? message.message : undefined,
              });
            }
          }
          if (message.type === "error") {
            const detail = typeof message.message === "string" ? message.message : "Desktop unavailable";
            const legacyAction = supportsControlResults.current ? undefined : LEGACY_CONTROL_ERRORS.get(detail);
            const request = legacyAction ? controlRequests.current.get(legacyAction) : undefined;
            if (legacyAction && request) {
              finishControl(legacyAction, request.id, {
                status: "error",
                message: controlCopy[legacyAction].failed,
                detail,
              });
            } else if (legacyAction === "stop") {
              setControlFeedback((current) => current.stop?.status === "sent"
                ? { ...current, stop: { status: "error", message: CONTROL_COPY.stop.failed, detail } }
                : current);
            } else {
              // A legacy refresh failure can use the same generic error as a control action.
              setError(detail);
            }
          }
        } catch {
          setError("The desktop connection returned an invalid message.");
        }
      }
    };
    const disconnect = (message: string) => {
      if (disposed) return;
      session.current = "";
      setConnected(false);
      setControls(false);
      setError(message);
      if (clearControlRequests()) {
        setPendingControls([]);
        setControlFeedback({
          connection: {
            status: "error",
            message: "The desktop disconnected before confirmation. Reconnect to check the result.",
          },
        });
      }
    };
    ws.onclose = () => disconnect("Desktop disconnected. Reconnect to continue.");
    ws.onerror = () => disconnect("Desktop unavailable. Check that the machine is online and computer permissions are enabled.");
    return () => {
      disposed = true;
      clearControlRequests();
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
  }, [nodeId, conversationId, attempt, display, contextId, clearControlRequests, controlCopy, finishControl]);
  const input = useCallback(
    (tool: string, args: Record<string, unknown>) => {
      if (
        !controls ||
        controlRequests.current.has("hand_back") ||
        socket.current?.readyState !== WebSocket.OPEN ||
        socket.current.bufferedAmount > 65536 ||
        !session.current
      )
        return false;
      try {
        socket.current.send(
          desktopInput(session.current, ++sequence.current, tool, args),
        );
        return true;
      } catch {
        return false;
      }
    },
    [controls],
  );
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
  const desktopControls = (
    <DesktopControls
      key={JSON.stringify([nodeId, display, contextId])}
      linkedToConversation={linkedToConversation}
      connected={connected}
      controls={controls}
      retryTakeover={controlTransition}
      control={control}
      pending={pendingControls}
      feedback={controlFeedback}
      handBackConfirmation={handBackConfirmation}
    />
  );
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
        {connected ? (
          <span
            className={linkedToConversation ? "sr-only" : "type-secondary-emphasis text-foreground"}
            aria-live="polite"
          >
            {translateUi(statusText)}
          </span>
        ) : null}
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
              disabled={(controls || switchingControl) && display !== value}
              className={cn(
                "h-6 min-h-0 px-2 text-14",
                display === value ? "bg-overlay-strong text-foreground" : "text-muted-foreground",
              )}
              onClick={() => {
                if (display === value) return;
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
        {linkedToConversation && collapsed && action ? (
          <span className="min-w-0 truncate text-muted-foreground">{action}</span>
        ) : null}
        {/* Never narrower than a shrunken picker (64px) plus the two buttons;
            the machine tabs scroll before anything here is cut off. */}
        <div className="ml-auto flex min-w-32 shrink items-center gap-1">
          <Select
            value={contextId ?? "legacy"}
            onValueChange={(value) => {
              const nextContext = value === "legacy" ? undefined : value;
              if (contextId === nextContext) return;
              setConnected(false);
              setContextId(nextContext);
            }}
            disabled={controls || switchingControl}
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
      {!linkedToConversation && (
        <div className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            {!controls && !taking && !handingBack && (
              <Button asChild size="sm" variant="ghost">
                <Link to="/assistant/machines">{translateUi("Back to machines")}</Link>
              </Button>
            )}
            <div className="ml-auto min-w-0">{desktopControls}</div>
          </div>
          {connected && !controls && !switchingControl && (
            <p className="type-secondary text-muted-foreground">
              {translateUi("If this page is open on the Mac you want to control, use another device to avoid a repeating picture.")}
            </p>
          )}
          {controls && (
            <div className="space-y-1 type-secondary text-muted-foreground">
              <p>{translateUi("Click or tap inside the remote picture to open apps or focus it for keyboard input. Exit control before switching views.")}</p>
              <p>{translateUi("Press Alt+Shift+Esc (Option+Shift+Esc on Mac) to exit control.")}</p>
            </div>
          )}
        </div>
      )}
      <div hidden={collapsed} className="relative">
        <canvas
          ref={canvas}
          width={1280}
          height={800}
          tabIndex={controls ? 0 : -1}
          aria-label={translateUi("Machine screen. Take control to use mouse and keyboard.")}
          className={`block ${pane ? "" : "max-h-[65vh] "}w-full rounded-xl bg-background object-contain focus:outline-none focus:ring-1 focus:ring-primary ${controls ? "touch-none cursor-crosshair" : "cursor-default"}`}
          onPointerMove={(event) => {
            const position = point(event);
            if (
              position &&
              event.pointerType !== "touch" &&
              !pointer.current &&
              performance.now() - lastMove.current > 40
            ) {
              lastMove.current = performance.now();
              input("move_cursor", position);
            }
          }}
          onPointerDown={(event) => {
            const position = point(event);
            if (!controls || !position || pointer.current) return;
            event.preventDefault();
            event.currentTarget.focus();
            pointer.current = {
              ...position,
              clientX: event.clientX,
              clientY: event.clientY,
              at: performance.now(),
              id: event.pointerId,
              button:
                event.button === 2
                  ? "right"
                  : event.button === 1
                    ? "middle"
                    : "left",
            };
            try {
              event.currentTarget.setPointerCapture?.(event.pointerId);
            } catch {
              // A click ending inside the picture still works without capture.
            }
          }}
          onPointerUp={(event) => {
            const start = pointer.current;
            if (!start || start.id !== event.pointerId) return;
            pointer.current = null;
            if (event.pointerType === "touch") {
              const deltaX = event.clientX - start.clientX;
              const deltaY = event.clientY - start.clientY;
              if (Math.hypot(deltaX, deltaY) < 10) {
                input("click", { x: start.x, y: start.y, button: "left", count: 1 });
              } else if (Math.abs(deltaY) >= Math.abs(deltaX)) {
                input("scroll", {
                  x: start.x,
                  y: start.y,
                  direction: deltaY < 0 ? "down" : "up",
                  amount: Math.min(8, Math.max(1, Math.round(Math.abs(deltaY) / 40))),
                });
              }
              return;
            }
            const end = point(event);
            if (!end) return;
            if (Math.hypot(end.x - start.x, end.y - start.y) > 4)
              input("drag", {
                from_x: start.x,
                from_y: start.y,
                to_x: end.x,
                to_y: end.y,
                button: start.button,
                duration_ms: Math.min(
                  10000,
                  Math.round(performance.now() - start.at),
                ),
              });
            else input("click", { ...end, button: start.button, count: 1 });
          }}
          onPointerCancel={(event) => {
            if (pointer.current?.id === event.pointerId) pointer.current = null;
          }}
          onLostPointerCapture={(event) => {
            if (pointer.current?.id === event.pointerId) pointer.current = null;
          }}
          onPointerLeave={(event) => {
            if (pointer.current?.id === event.pointerId &&
              !event.currentTarget.hasPointerCapture?.(event.pointerId)) pointer.current = null;
          }}
          onDoubleClick={(event) => {
            const position = point(event);
            if (position)
              input("click", { ...position, button: "left", count: 2 });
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
            {linkedToConversation && reason ? <p role="status" className="max-w-sm text-warning">{translateUi("NyxBot needs you on this machine: ")}{reason}</p> : null}
          </div>
        ) : null}
        {connected && !error && needsUser && !controls ? (
          <p role="status" className="absolute inset-x-3 top-3 rounded-lg bg-warning/15 px-3 py-2 text-warning backdrop-blur-sm light:bg-warning light:text-white">{translateUi("NyxBot needs you on this machine: ")}{reason ?? translateUi("Please take control.")}
          </p>
        ) : null}
      </div>
      {linkedToConversation && !collapsed && action && !controls && controller === "agent" ? (
        <p className="text-muted-foreground" aria-live="polite">{translateUi("Agent action: ")}{action}
        </p>
      ) : null}
      {linkedToConversation && desktopControls}
      {controls && !collapsed && (
        <DesktopTouchKeyboard input={input} />
      )}
      {linkedToConversation && connected && !collapsed && (
        <div className="space-y-1 text-muted-foreground">
          {controls && (
            <>
              <p>{translateUi("The agent cannot use this machine while you control it. Screen frames and input are not recorded.")}</p>
              <p>{translateUi("Press Alt+Shift+Esc (Option+Shift+Esc on Mac) to hand back control.")}</p>
            </>
          )}
          <p>{translateUi("If the live picture repeats this page, open this desktop from another device.")}</p>
        </div>
      )}
    </section>
  );
}

function DesktopTouchKeyboard({
  input,
}: {
  readonly input: (tool: string, args: Record<string, unknown>) => boolean;
}) {
  const form = useAppForm({ defaultValues: { text: "" } });
  const [open, setOpen] = useState(false);
  const [failed, setFailed] = useState(false);
  const formId = useId();
  const toggle = useRef<HTMLButtonElement>(null);
  const draft = useRef<HTMLInputElement>(null);
  const field = form.register("text");

  return (
    <div className="hidden space-y-2 pointer-coarse:block">
      <Button
        ref={toggle}
        type="button"
        size="sm"
        variant="outline"
        aria-expanded={open}
        aria-controls={formId}
        onClick={() => {
          setFailed(false);
          if (open) {
            setOpen(false);
            toggle.current?.focus();
          } else {
            // iOS opens its keyboard only if the focus stays in the tap handler.
            flushSync(() => setOpen(true));
            draft.current?.focus();
          }
        }}
      >
        {open ? translateUi("Hide keyboard") : translateUi("Keyboard")}
      </Button>
      <div id={formId}>
        {open && (
          <form
            className="flex flex-wrap items-end gap-2"
            onSubmit={form.handleSubmit(({ text }) => {
              if (!text) return;
              const sent = input("type_text", { text });
              setFailed(!sent);
              if (sent) form.reset();
            })}
          >
            <div className="min-w-0 flex-1 space-y-1">
              <Label htmlFor={`${formId}-text`}>{translateUi("Type in the selected field on the remote computer")}</Label>
              <Input
                id={`${formId}-text`}
                type="password"
                autoComplete="off"
                enterKeyHint="send"
                // Leave room in the 16 KiB input frame even for escaped JSON characters.
                maxLength={2500}
                className="text-16"
                {...field}
                ref={(element) => {
                  draft.current = element;
                  field.ref(element);
                }}
              />
            </div>
            <Button type="submit" size="sm" disabled={!form.watch("text")}>{translateUi("Send text")}</Button>
            {failed && <p role="status" className="basis-full text-destructive">{translateUi("Input could not be sent. Try again.")}</p>}
          </form>
        )}
      </div>
    </div>
  );
}

function DesktopControls({
  linkedToConversation,
  connected,
  controls,
  retryTakeover,
  control,
  pending,
  feedback,
  handBackConfirmation,
}: {
  readonly linkedToConversation: boolean;
  readonly connected: boolean;
  readonly controls: boolean;
  readonly retryTakeover: boolean;
  readonly control: (type: ControlAction, note?: string) => void;
  readonly pending: readonly ControlAction[];
  readonly feedback: DesktopFeedback;
  readonly handBackConfirmation?: string;
}) {
  useUiTranslation();
  const form = useAppForm({ defaultValues: { note: "" } });
  const { reset } = form;
  useEffect(() => {
    if (handBackConfirmation) reset();
  }, [reset, handBackConfirmation]);
  const taking = pending.includes("take_control");
  const handingBack = pending.includes("hand_back");
  const stopping = pending.includes("stop");
  const showHandBack = !taking && (controls || handingBack);
  return (
    <div className="space-y-2">
      <div className="flex min-w-0 flex-wrap items-center justify-end gap-2">
      {!showHandBack ? (
        <Button
          size="sm"
          className="shrink-0"
          variant="primary"
          disabled={!connected || taking}
          aria-busy={taking}
          onClick={() => control("take_control")}
        >
          {taking
            ? translateUi(CONTROL_COPY.take_control.pending)
            : retryTakeover
              ? translateUi("Retry takeover")
              : linkedToConversation ? translateUi("Take control") : translateUi("Control this computer")}
        </Button>
      ) : linkedToConversation ? (
        <form
          className="flex min-w-0 flex-1 gap-2"
          onSubmit={form.handleSubmit(({ note }) => control("hand_back", note))}
        >
          <Input
            className="h-8"
            aria-label={translateUi("Hand-back note")}
            placeholder={translateUi("Optional note, e.g. logged in")}
            maxLength={2000}
            readOnly={handingBack}
            {...form.register("note")}
          />
          <Button type="submit" size="sm" className="shrink-0" variant="primary" disabled={!connected || handingBack} aria-busy={handingBack}>
            {handingBack ? translateUi(CONTROL_COPY.hand_back.pending) : translateUi("Hand back")}
          </Button>
        </form>
      ) : (
        <Button
          size="sm"
          variant="primary"
          disabled={!connected || handingBack}
          aria-busy={handingBack}
          onClick={() => control("hand_back")}
        >
          {handingBack ? translateUi(MANUAL_CONTROL_COPY.hand_back.pending) : translateUi("Exit control")}
        </Button>
      )}
      {linkedToConversation && <Button
        size="sm"
        className="shrink-0"
        variant="destructive"
        disabled={!connected || stopping}
        aria-busy={stopping}
        title={translateUi("Cancel agent work. Use Hand back to release desktop control.")}
        onClick={() => control("stop")}
      >{stopping ? translateUi(CONTROL_COPY.stop.pending) : translateUi("Stop agent")}</Button>}
      </div>
      {connected && retryTakeover && !taking && !showHandBack && (
        <p role="status" className="type-secondary text-muted-foreground">
          {translateUi("Try taking control again. If the previous request is still active, wait a moment and retry.")}
        </p>
      )}
      {Object.entries(feedback).map(([key, notice]) => notice && (
        <p
          key={key}
          role={notice.status === "error" ? "alert" : "status"}
          className={cn(
            "rounded-lg border px-3 py-2 type-secondary",
            notice.status === "error"
              ? "border-destructive/30 text-destructive"
              : notice.status === "confirmed"
                ? "border-success/30 text-success"
                : "border-border text-muted-foreground",
          )}
        >
          {translateUi(notice.message)}
          {notice.detail && notice.detail !== notice.message ? ` ${translateUi(notice.detail)}` : null}
        </p>
      ))}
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
