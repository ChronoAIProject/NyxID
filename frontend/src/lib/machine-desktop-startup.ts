export const MAX_DESKTOP_RETRIES = 4;
export const DESKTOP_PREPARING = "The machine is preparing its desktop…";
export const INTERRUPTED_COPY = "Desktop connection interrupted.";
export const NODE_OFFLINE_COPY = "Remote machine is offline.";

type StartupSignal = "starting" | "retry";

export function desktopStartupSignal(
  message: Record<string, unknown>,
  connected: boolean,
): StartupSignal | undefined {
  if (connected) return undefined;
  if (message.code === "node_connection_changed" && message.type === "error") return "retry";
  if (message.code !== "node_starting") return undefined;
  const hint = message.retry_after_ms;
  if (typeof hint !== "number" || !Number.isInteger(hint) || hint < 1 || hint > 2_000) {
    return undefined;
  }
  if (message.type === "starting") return "starting";
  if (message.type === "error") return "retry";
}

export function desktopCloseOutcome(
  event: Pick<CloseEvent, "code" | "reason">,
  connected: boolean,
  startupError: boolean,
) {
  const terminal = [1002, 1003, 1008, 1010].includes(event.code);
  const retryEarly = !connected && !terminal && (
    (event.code === 1013 && ["node_starting", "node_connection_changed"].includes(event.reason))
    || (event.code === 1006 && startupError)
  );
  const label = terminal
    ? event.reason?.trim().slice(0, 500) || "Desktop permission or runtime unavailable."
    : event.code === 1013 && event.reason === "node_offline"
      ? NODE_OFFLINE_COPY
      : retryEarly ? DESKTOP_PREPARING : INTERRUPTED_COPY;
  return { terminal, retryEarly, label };
}

export function desktopRetryAllowed(
  { established, offline, retryEarly, terminal, retry }: {
    established: boolean;
    offline: boolean;
    retryEarly: boolean;
    terminal: boolean;
    retry: number;
  },
) {
  return !terminal && (established || offline || retryEarly) && retry < MAX_DESKTOP_RETRIES;
}
