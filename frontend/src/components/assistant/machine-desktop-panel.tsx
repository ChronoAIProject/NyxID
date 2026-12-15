import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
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
import { useMachineAccess, useMachineContexts } from "@/hooks/use-machine-access";
import { conversationDesktopKey, type MachineDesktopMetadata } from "@/hooks/use-machines";
import { useNodes } from "@/hooks/use-nodes";
import { useAuthStore } from "@/stores/auth-store";
import {
  DESKTOP_PREPARING, INTERRUPTED_COPY, MAX_DESKTOP_RETRIES as MAX_RETRIES, NODE_OFFLINE_COPY,
  useDesktopStartup,
} from "@/lib/machine-desktop-startup";
import { cn } from "@/lib/utils";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  OwnerFieldTracker,
  desktopFrame,
  desktopInput,
  desktopInputError,
  desktopUrl,
  desktopPoint,
  desktopPointerRelease,
  desktopKey,
  desktopActivity,
  planDesktopPaste,
  type DesktopActivity,
  type DesktopPointerStart,
} from "@/lib/machine-desktop";
import { useDesktopControlWait, useMachineDesktopPrivacyPause } from "./use-machine-desktop-privacy-pause";
import { controlRefusal, readDeliverySnapshot, readRefusalRecovery } from "./machine-desktop-recovery-state";
import { MachineDesktopRecoveryNotice } from "./machine-desktop-recovery-notice";
import { MachineDesktopInputNotice, MachineDesktopPrivacyNotice, type InputNotice } from "./machine-desktop-input-notice";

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

const LIVENESS_MS = 30_000;
const FIRST_FRAME_MS = 12_000;
const CURSOR_MOVE_INTERVAL_MS = 40;
const CONTROLLERS = ["agent", "owner", "requested", "taking", "returning"];
const DESKTOP_REFUSALS = [8000, 12400, 12401, 12408, 12409, 12413, 12415, 12416, 12419, 12420, 12421];
const UNAVAILABLE_COPY = "Desktop unavailable. Check that the machine is online and computer permissions are enabled.";
const FRAME_FAILURE_COPY = "The desktop frame could not be displayed.";
const INVALID_MESSAGE_COPY = "The desktop connection returned an invalid message.";
const RECOVERY_TRANSPORT_COPY = [
  NODE_OFFLINE_COPY, INTERRUPTED_COPY, UNAVAILABLE_COPY, FRAME_FAILURE_COPY,
  INVALID_MESSAGE_COPY, "Desktop permission or runtime unavailable.",
];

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
  const ownerPasteChunks = useRef(false);
  const sequence = useRef(0n);
  const fieldTracker = useRef(new OwnerFieldTracker());
  const granted = useRef(false);
  const takeoverCorrelation = useRef(false);
  const controlIntent = useRef<{ takeover_id?: string } | null>(null);
  const returningControl = useRef(false);
  const send = useRef<(value: string | ArrayBuffer) => boolean>(() => false);
  const pressedKeys = useRef(new Set<string>());
  const composing = useRef(false);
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
  const [drawn, setDrawn] = useState(false);
  const [recovery, setRecovery] = useState(0);
  const [interruption, setInterruption] = useState<string>();
  const [waitingNetwork, setWaitingNetwork] = useState(false);
  const { preparing, beginStartup } = useDesktopStartup();
  const accountId = useAuthStore((state) => state.user?.id);
  const [controlState, setControlState] = useState<"watching" | "requesting" | "granted">("watching");
  const controls = controlState === "granted";
  const [handBack, setHandBack] = useState<"idle" | "pending" | "failed">("idle");
  const updateControls = useCallback((allowed: boolean) => {
    if (!allowed || !granted.current) {
      cancelPendingMove();
      fieldTracker.current.reset();
    }
    // A shortcut typed before the grant was dropped. Its following text must
    // not reach the previously focused remote field when control arrives.
    if (allowed && !granted.current) canvas.current?.blur();
    granted.current = allowed;
    if (!allowed) {
      controlIntent.current = null;
      returningControl.current = false;
      setHandBack("idle");
      setInputNotice(undefined);
      if (pointer.current && canvas.current?.hasPointerCapture?.(pointer.current.id)) {
        canvas.current.releasePointerCapture(pointer.current.id);
      }
      pointer.current = null;
      pressedKeys.current.clear();
      composing.current = false;
    }
    setControlState(allowed ? "granted" : "watching");
  }, [cancelPendingMove]);
  const [controller, setController] = useState("agent");
  const [requestReason, setRequestReason] = useState(reason);
  const [action, setAction] = useState("");
  const [connectionFailure, setConnectionFailure] = useState<{
    kind: "pending" | "stopped";
    label: string;
  }>();
  const connectionError = connectionFailure?.label;
  const [controlError, setControlError] = useState<string>();
  const [inputNotice, setInputNotice] = useState<InputNotice>();
  const {
    pause: privacyPause, delivery, blocked: privacyBlocked, canChangeControl,
    observeDelivery, record: recordPrivacyRefusal,
    request: requestPrivacyResume, confirm: confirmPrivacyResume, cancel: cancelPrivacyResume,
  } = useMachineDesktopPrivacyPause(JSON.stringify([accountId, nodeId, display, contextId]));
  const [reportsDelivery, setReportsDelivery] = useState(false);
  const { wait, seconds, updateWait, clearWait, waitingForLease } = useDesktopControlWait();
  const leaseWait = seconds > 0 || wait?.kind === "unavailable";
  const error = connectionError ?? (!delivery && !leaseWait ? controlError : undefined);
  const privacyControlBlocked = Boolean(delivery);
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
  const status: DesktopStatus = !drawn
    ? error
      ? "offline"
      : "attention"
    : error || delivery || leaseWait || controller === "requested" || controller === "owner"
      ? "attention"
      : "live";
  const statusText = !connected || !drawn
    ? error
      ? "Disconnected"
      : "Connecting…"
    : controls
      ? "You are in control"
      : controller === "owner"
        ? "Owner in control in another tab"
        : controller === "requested"
          ? "Needs you"
          : "Watching the agent";
  useEffect(() => {
    onStatus?.(status);
  }, [onStatus, status]);
  const contexts = useMachineContexts(nodeId);
  const agentId = contexts.data?.find(context => context.context_id === contextId)?.agent_id;
  const access = useMachineAccess(agentId ?? "", Boolean(agentId));
  const showDev = !contextId || display === "dev" ||
    access.data?.some(machine => machine.node_id === nodeId && machine.capabilities.developer_browser);
  const control = useCallback((type: string, note?: string, resume = false) => {
    if (!session.current || socket.current?.readyState !== WebSocket.OPEN) return;
    if (type === "take_control") {
      if (!drawn || connectionError || controlIntent.current || returningControl.current ||
        waitingForLease() || !requestPrivacyResume(resume)) return;
      controlIntent.current = takeoverCorrelation.current ? { takeover_id: crypto.randomUUID() } : {};
      setControlState("requesting");
      send.current(JSON.stringify({ type, ...controlIntent.current }));
      return;
    }
    if (type === "hand_back") {
      if (connectionError || !canChangeControl()) return;
      updateControls(false);
      returningControl.current = true;
      setHandBack("pending");
      setController("returning");
    }
    send.current(JSON.stringify({ type, note }));
  }, [drawn, connectionError, updateControls, canChangeControl, requestPrivacyResume, waitingForLease]);
  const reconnect = () => setAttempt((value) => value + 1);
  useEffect(() => {
    const target = canvas.current;
    const startup = beginStartup();
    setConnected(false);
    updateControls(false);
    setDrawn(false);
    setRecovery(0);
    setInterruption(undefined);
    setWaitingNetwork(false);
    setConnectionFailure(undefined);
    setControlError(undefined);
    setInputNotice(undefined);
    setStalled(false);
    let retryTimer: number | undefined;
    let cleanupSocket: (() => void) | undefined;
    let established = false;
    let retry = 0;
    let lostConnection: ((label: string, terminal?: boolean, retryEarly?: boolean) => void) | undefined;
    const retryConnection = (label: string, terminal = false, retryEarly = false) => {
      const next = startup.retry(established, terminal, retryEarly, retry);
      if (next === "stop") {
        setRecovery(0);
        setWaitingNetwork(false);
        setConnectionFailure({ kind: "stopped", label });
        return;
      }
      setInterruption(label);
      setConnectionFailure(undefined);
      setControlError(undefined);
      if (next === "wait") {
        setWaitingNetwork(true);
        return;
      }
      const delay = 1000 * 2 ** retry * (0.75 + Math.random() * 0.5);
      setRecovery(retry + 1);
      retryTimer = window.setTimeout(() => {
        retry++;
        open();
      }, delay);
    };
    const open = () => {
      const ws = new WebSocket(
        desktopUrl(nodeId, conversationId, display, contextId),
      );
      session.current = "";
      sequence.current = 0n;
      lastMove.current = -Infinity;
      fieldTracker.current.reset();
      pointer.current = null;
      ws.binaryType = "arraybuffer";
      socket.current = ws;
      let disposed = false;
      let liveTimer: number | undefined;
      let firstFrameTimer: number | undefined;
      let errorTimer: number | undefined;
      let drawnAt: number | undefined;
      let runtimeId: string | undefined;
      const observe = (kind: "admission" | "status" | "refusal", value: unknown) => {
        const snapshot = readDeliverySnapshot(value, session.current, runtimeId);
        if (snapshot) {
          runtimeId = snapshot.runtime_id;
          setReportsDelivery(true);
        }
        if (kind === "refusal") observeDelivery({ kind, snapshot, runtimeId });
        else if (snapshot) observeDelivery({ kind, snapshot });
        if (kind === "refusal" || !canChangeControl()) {
          target?.blur();
          updateControls(false);
        }
      };
      // Keep the revision after hand-back so it cannot satisfy a later request.
      let lastGrant = 0n;
      const disconnect = (label: string, terminal = false, retryEarly = false) => {
        if (disposed) return;
        cleanupSocket?.();
        setConnected(false);
        setDrawn(false);
        setStalled(false);
        setAction("");
        setController("agent");
        setRequestReason(null);
        retryConnection(label, terminal, retryEarly);
      };
      lostConnection = disconnect;
      const watchStatus = () => {
        window.clearTimeout(liveTimer);
        liveTimer = window.setTimeout(() => disconnect(INTERRUPTED_COPY), LIVENESS_MS);
      };
      send.current = (value) => {
        if (disposed || ws.readyState !== WebSocket.OPEN) return false;
        try {
          ws.send(value);
          return true;
        } catch {
          disconnect(INTERRUPTED_COPY);
          return false;
        }
      };
      watchStatus();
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
          send.current(JSON.stringify({ type: "refresh_frame" }));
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
        if (drawnAt === undefined) {
          drawnAt = performance.now();
          window.clearTimeout(firstFrameTimer);
          setDrawn(true);
          setRecovery(0);
          setConnectionFailure(undefined);
        }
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
      ws.onmessage = (event) => {
        if (disposed || socket.current !== ws) return;
        if (event.data instanceof ArrayBuffer) {
          if (!session.current) return;
          const refusal = desktopInputError(event.data, session.current);
          if (refusal) {
            if (refusal.reason === "input_delivery_uncertain") {
              observe("refusal", readRefusalRecovery(event.data));
            } else if (!recordPrivacyRefusal(refusal, granted.current) && granted.current) {
              setInputNotice({
                kind: "node_refused",
                inputTool: refusal.inputTool,
                reason: refusal.reason,
                limitBytes: refusal.limitBytes,
              });
            }
            return;
          }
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
              if (disposed || frame.sequence <= lastFrame) return;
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
              if (!disposed) refresh();
            })
            .finally(() => {
              queued--;
            });
        } else if (typeof event.data === "string") {
          try {
            const message = JSON.parse(event.data) as Record<string, unknown>;
            if (startup.message(message, Boolean(session.current))) return;
            if (
              message.type === "connected" &&
              typeof message.session_id === "string" &&
              !session.current
            ) {
              if (typeof message.name === "string") setMachineName(message.name);
              session.current = message.session_id;
              observe("admission", message.input_recovery);
              updateWait(message.control_wait);
              ownerPasteChunks.current = message.owner_paste_chunks === true;
              takeoverCorrelation.current = message.takeover_correlation === true;
              sequence.current = 0n;
              fieldTracker.current.reset();
              established = true;
              window.clearTimeout(errorTimer);
              watchStatus();
              setConnected(true);
              startup.connected();
              updateControls(false);
              setStalled(false);
              setConnectionFailure(undefined);
              setControlError(undefined);
              setInputNotice(undefined);
              setInterruption(undefined);
              firstFrameTimer = window.setTimeout(() => {
                if (disposed) return;
                refresh();
                if (!disposed) firstFrameTimer = window.setTimeout(
                  () => disconnect(FRAME_FAILURE_COPY),
                  FIRST_FRAME_MS,
                );
              }, FIRST_FRAME_MS);
              if (typeof message.controller === "string") setController(message.controller);
              setRequestReason(message.controller === "requested" && typeof message.reason === "string" ? message.reason : null);
            }
            if (
              session.current && message.type === "state" &&
              typeof message.controls === "boolean" &&
              typeof message.controller === "string" && CONTROLLERS.includes(message.controller)
            ) {
              watchStatus();
              if (drawnAt !== undefined && performance.now() - drawnAt >= LIVENESS_MS) retry = 0;
              observe("status", message.input_recovery);
              // A delayed grant also carries the lease status from that older revision.
              if (takeoverCorrelation.current && message.controls) {
                const id = controlIntent.current?.takeover_id;
                if (!id || message.controller !== "owner" || typeof message.grant_id !== "string" ||
                  !/^[1-9]\d{0,18}$/.test(message.grant_id)) return;
                const revision = BigInt(message.grant_id);
                if (granted.current) {
                  if (revision !== lastGrant) return;
                } else {
                  if (message.takeover_id !== id || revision <= lastGrant) return;
                  lastGrant = revision;
                }
              }
              if (message.controller !== "agent") {
                activity = undefined;
                setAction("");
                schedulePaint();
              }
              if (updateWait(message.control_wait)?.kind === "lease_active") setControlError(undefined);
              const allowed = canChangeControl() && !waitingForLease() && controlIntent.current !== null && !returningControl.current &&
                drawnAt !== undefined &&
                message.controls && message.controller === "owner";
              if (allowed || (message.controller === "agent" && !message.controls)) {
                setControlError(undefined);
              }
              if (allowed) {
                confirmPrivacyResume();
                updateControls(true);
              }
              else if (granted.current || waitingForLease() || (returningControl.current && !message.controls)) {
                updateControls(false);
              }
              setController(returningControl.current ? "returning" : message.controller);
              setRequestReason(message.controller === "requested" && typeof message.reason === "string" ? message.reason : null);
            }
            if (message.type === "error") {
              if (message.code === "node_offline") {
                disconnect(NODE_OFFLINE_COPY);
                return;
              }
              const label = typeof message.message === "string" && message.message.trim()
                ? message.message.slice(0, 500) : "Desktop unavailable";
              const code = message.error_code ?? message.errorCode;
              if (
                (typeof code === "number" && DESKTOP_REFUSALS.includes(code)) ||
                [401, 403].includes(Number(message.statusCode))
              ) disconnect(label, true);
              else {
                const refusal = session.current ? controlRefusal(message) : undefined;
                if (refusal === "input_delivery_uncertain") {
                  observe("refusal", message.input_recovery);
                  setControlError(undefined);
                  return;
                }
                if (takeoverCorrelation.current) {
                  const pending = granted.current ? undefined : controlIntent.current?.takeover_id;
                  if (message.takeover_id !== undefined && message.takeover_id !== pending) return;
                  if (pending && message.takeover_id === undefined) {
                    setControlError(label);
                    return;
                  }
                }
                if (refusal === "desktop_control_lease_active") {
                  updateControls(false);
                  updateWait(message.control_wait, true);
                  setControlError(undefined);
                  return;
                }
                const awaitingHandBack = returningControl.current;
                updateControls(false);
                returningControl.current = awaitingHandBack;
                if (awaitingHandBack) setHandBack("failed");
                setControlError(label);
              }
            }
          } catch {
            disconnect(INVALID_MESSAGE_COPY, true);
          }
        }
      };
      ws.onclose = (event) => startup.close(event, Boolean(session.current), disconnect);
      ws.onerror = () => {
        if (disposed) return;
        updateControls(false);
        clearWait();
        if (!established) setConnectionFailure({ kind: "pending", label: UNAVAILABLE_COPY });
        // Browsers dispatch a close after an error, which supplies the policy code.
        window.clearTimeout(errorTimer);
        errorTimer = window.setTimeout(() => disconnect(established ? INTERRUPTED_COPY : UNAVAILABLE_COPY), 1000);
      };
      cleanupSocket = () => {
        disposed = true;
        cleanupSocket = undefined;
        lostConnection = undefined;
        window.clearTimeout(liveTimer);
        window.clearTimeout(firstFrameTimer);
        window.clearTimeout(errorTimer);
        cancelPrivacyResume();
        clearWait();
        setReportsDelivery(false);
        updateControls(false);
        startup.resetSocket();
        session.current = "";
        send.current = () => false;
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
    };
    const pause = () => {
      const paused = startup.pause();
      if (!paused) return;
      window.clearTimeout(retryTimer);
      if (lostConnection) lostConnection(INTERRUPTED_COPY, false, paused.retryEarly);
      else setWaitingNetwork(true);
    };
    const resume = () => {
      const resumed = startup.resume(established);
      if (!resumed) return;
      setWaitingNetwork(false);
      if (resumed === "open") open();
      else retryConnection(INTERRUPTED_COPY, false, resumed.retryEarly);
    };
    window.addEventListener("offline", pause);
    window.addEventListener("online", resume);
    if (startup.offline) setWaitingNetwork(true);
    else open();
    return () => {
      window.removeEventListener("offline", pause);
      window.removeEventListener("online", resume);
      window.clearTimeout(retryTimer);
      cleanupSocket?.();
      cancelPendingMove();
    };
  }, [accountId, nodeId, conversationId, attempt, display, contextId, beginStartup, cancelPendingMove,
    updateControls, recordPrivacyRefusal, confirmPrivacyResume, cancelPrivacyResume,
    canChangeControl, observeDelivery, updateWait, clearWait, waitingForLease]);
  const input = useCallback(
    (tool: string, args: Record<string, unknown>) => {
      if (privacyBlocked()) return false;
      const ws = socket.current;
      if (
        !granted.current ||
        ws?.readyState !== WebSocket.OPEN ||
        ws.bufferedAmount > 65536 ||
        !session.current
      )
        return false;
      let frame: ArrayBuffer;
      try {
        frame = desktopInput(session.current, sequence.current + 1n, tool, args);
      } catch {
        return false;
      }
      if (!send.current(frame)) return false;
      sequence.current++;
      const resetsField =
        tool === "click" ||
        tool === "drag" ||
        tool === "hotkey" ||
        (tool === "press_key" && args.key !== "BACKSPACE");
      fieldTracker.current.record(tool, args);
      if (resetsField) {
        setInputNotice((current) =>
          current?.kind === "paste_field_remaining" ||
          (current?.kind === "node_refused" &&
            current.reason === "field_limit_exceeded")
            ? undefined
            : current,
        );
      }
      return true;
    },
    [privacyBlocked],
  );
  const sendText = useCallback(
    (text: string) => {
      if (!granted.current || privacyBlocked()) return;
      const plan = planDesktopPaste(text, fieldTracker.current.bytes, ownerPasteChunks.current);
      if (plan.kind === "empty") return;
      if (plan.kind === "legacy_limit") {
        setInputNotice(plan);
        return;
      }
      if (plan.kind === "too_large") {
        setInputNotice(
          plan.usedFieldBytes > 0 && plan.bytes <= plan.limitBytes
            ? {
                kind: "paste_field_remaining",
                bytes: plan.bytes,
                remainingBytes: plan.remainingBytes,
                limitBytes: plan.limitBytes,
              }
            : {
                kind: "paste_too_large",
                bytes: plan.bytes,
                limitBytes: plan.limitBytes,
              },
        );
        return;
      }
      const ws = socket.current;
      if (!ws || ws.readyState !== WebSocket.OPEN || !session.current) return;
      if (ws.bufferedAmount > 65536) {
        setInputNotice({ kind: "socket_busy" });
        return;
      }
      const baseSequence = sequence.current;
      let frames: ArrayBuffer[];
      try {
        frames = plan.chunks.map((chunk, index) =>
          desktopInput(
            session.current,
            baseSequence + BigInt(index + 1),
            "type_text",
            { text: chunk },
          ),
        );
      } catch {
        return;
      }
      for (let i = 0; i < frames.length; i++) {
        if (!send.current(frames[i]!)) return;
        sequence.current = baseSequence + BigInt(i + 1);
        fieldTracker.current.record("type_text", { text: plan.chunks[i]! });
      }
      setInputNotice(undefined);
    },
    [privacyBlocked],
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
  let recoverTransport: (() => void) | undefined;
  if (!connected) {
    if (delivery?.kind === "restart" && connectionError) {
      recoverTransport = () => window.location.reload();
    } else if (delivery?.kind === "checking" && connectionFailure?.kind === "stopped") {
      recoverTransport = reconnect;
    }
  }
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
          {(["secure", "dev"] as const).filter(value => value === "secure" || showDev).map((value) => (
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
          tabIndex={controls && !privacyPause ? 0 : -1}
          aria-label={translateUi("Machine screen. Take control to use mouse and keyboard.")}
          className={`block ${pane ? "" : "max-h-[65vh] "}w-full rounded-xl bg-background object-contain focus:outline-none focus:ring-1 focus:ring-primary ${controls ? "cursor-crosshair touch-none select-none" : "cursor-default"}`}
          onPointerMove={(event) => {
            if (event.pointerType === "touch" || !granted.current || pointer.current) return;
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
          onCompositionStart={() => { composing.current = granted.current; }}
          onCompositionEnd={(event) => {
            if (composing.current && event.data) sendText(event.data);
            composing.current = false;
          }}
          onPaste={(event) => {
            if (controls) {
              event.preventDefault();
              sendText(event.clipboardData.getData("text/plain"));
            }
          }}
          onKeyDown={(event) => {
            if (!granted.current) {
              if (controlIntent.current && event.key !== "Tab") event.preventDefault();
              return;
            }
            if (
              (event.repeat && !pressedKeys.current.has(event.code || event.key)) ||
              event.nativeEvent.isComposing ||
              event.key === "Shift" ||
              event.key === "Control" ||
              event.key === "Alt" ||
              event.key === "Meta"
            )
              return;
            pressedKeys.current.add(event.code || event.key);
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
              sendText(event.key);
            else if (modifiers.length)
              input("hotkey", { keys: [...modifiers, desktopKey(event.key)] });
            else input("press_key", { key: desktopKey(event.key) });
          }}
          onKeyUp={(event) => pressedKeys.current.delete(event.code || event.key)}
        />
        {delivery ? (
          <div aria-hidden="true" className="absolute inset-0 rounded-xl bg-background/80 backdrop-blur-md" />
        ) : !drawn || error ? (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 rounded-xl bg-background/70 p-4 text-center backdrop-blur-[2px] dark:bg-black/60">
            {error ? (
              <>
                <p role="alert" className="max-w-sm text-destructive">{translateUi(error)}</p>
              </>
            ) : (
              <p aria-live="polite" className="flex items-center gap-2 text-muted-foreground">
                <span className="h-1.5 w-1.5 rounded-full bg-warning motion-safe:animate-pulse" aria-hidden="true" />
                {waitingNetwork ? translateUi("Waiting for network…")
                  : preparing ? translateUi(DESKTOP_PREPARING)
                  : connected ? translateUi("Waiting for the desktop image…")
                    : recovery
                      ? <span>{interruption && <span className="block">{translateUi(interruption)}</span>}
                        {translateUi("Reconnecting to the desktop… ({{attempt}}/{{limit}})", { attempt: recovery, limit: MAX_RETRIES })}</span>
                      : translateUi("Connecting…")}
              </p>
            )}
            {error || (!waitingNetwork && !recovery && !connected && stalled) ? (
              <Button size="sm" onClick={reconnect}>{translateUi("Reconnect")}</Button>
            ) : null}
            {requestReason ? <p role="status" className="max-w-sm text-warning">{translateUi("NyxBot needs you on this machine: ")}{requestReason}</p> : null}
          </div>
        ) : null}
        {drawn && !delivery && !error && controller === "requested" && !controls ? (
          <p role="status" className="absolute inset-x-3 top-3 rounded-lg bg-warning/15 px-3 py-2 text-warning backdrop-blur-sm light:bg-warning light:text-white">{translateUi("NyxBot needs you on this machine: ")}{requestReason ?? translateUi("Please take control.")}
          </p>
        ) : null}
      </div>
      <MachineDesktopRecoveryNotice
        delivery={delivery}
        wait={wait}
        seconds={seconds}
        legacyGuidance={connected && !reportsDelivery && (
          Boolean(controlError) || wait?.kind === "lease_active" || wait?.kind === "unavailable" ||
          (!controls && ["owner", "taking", "returning"].includes(controller))
        )}
        transportStatus={delivery && connectionError
          ? translateUi(RECOVERY_TRANSPORT_COPY.includes(connectionError) ? connectionError : "Disconnected")
          : delivery && waitingNetwork
            ? translateUi("Waiting for network…")
            : delivery && recovery
              ? translateUi("Reconnecting to the desktop… ({{attempt}}/{{limit}})", { attempt: recovery, limit: MAX_RETRIES })
              : undefined}
        recoverTransport={recoverTransport}
      />
      {privacyPause && !delivery ? (
        <MachineDesktopPrivacyNotice
          pause={privacyPause}
          collapsed={collapsed}
          connected={connected}
          drawn={drawn && seconds === 0}
          holdsControl={controls}
          controller={controller}
          handBackPending={handBack === "pending"}
          controlRequested={controlState === "requesting"}
          handBack={() => control("hand_back")}
          takeControl={() => control("take_control", undefined, true)}
        />
      ) : null}
      {!collapsed && !privacyPause && !delivery && inputNotice && connected && !error ? (
        <MachineDesktopInputNotice notice={inputNotice} dismiss={() => setInputNotice(undefined)} />
      ) : null}
      {!collapsed && action && !controls && controller === "agent" ? (
        <p className="text-muted-foreground" aria-live="polite">{translateUi("Agent action: ")}{action}
        </p>
      ) : null}
      {controlState === "requesting" && (
        <p role="status" className="text-muted-foreground">{translateUi("Waiting for control. When Hand back appears, click or tab to the machine screen to type.")}</p>
      )}
      <DesktopControls
        connected={connected}
        drawn={drawn && !connectionError}
        controls={controls}
        controlRequested={controlState === "requesting"}
        handBack={handBack}
        controlBlocked={privacyControlBlocked}
        leaseActive={seconds > 0}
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
  drawn,
  controls,
  controlRequested,
  handBack,
  controlBlocked,
  leaseActive,
  control,
}: {
  readonly connected: boolean;
  readonly drawn: boolean;
  readonly controls: boolean;
  readonly controlRequested: boolean;
  readonly handBack: "idle" | "pending" | "failed";
  readonly controlBlocked: boolean;
  readonly leaseActive: boolean;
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
          disabled={controlBlocked || leaseActive || !drawn || controlRequested || handBack !== "idle"}
          onClick={() => control("take_control")}
        >{translateUi("Take control")}</Button>
      ) : null}
      {controls || handBack === "failed" || controlBlocked ? (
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
            disabled={controlBlocked}
            {...form.register("note")}
          />
          <Button type="submit" size="sm" className="shrink-0" variant="primary" disabled={controlBlocked}>{translateUi("Hand back")}</Button>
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
            ) : desktop.status === "requested" ? (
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
          reason={shown.status === "requested" ? shown.reason : null}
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
