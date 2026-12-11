import { useCallback, useState } from "react";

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

export function createDesktopStartup(initiallyOffline: boolean, setPreparing: (value: boolean) => void) {
  let offline = initiallyOffline;
  let startupError = false;
  let retryingStartup = false;
  let finished = false;

  return {
    get offline() { return offline; },
    message(message: Record<string, unknown>, connected: boolean) {
      const signal = desktopStartupSignal(message, connected);
      if (signal === "starting") setPreparing(true);
      if (signal === "retry") startupError = true;
      return signal !== undefined;
    },
    connected() {
      setPreparing(false);
    },
    resetSocket() {
      startupError = false;
      setPreparing(false);
    },
    close(
      event: Pick<CloseEvent, "code" | "reason">,
      connected: boolean,
      disconnect: (label: string, terminal: boolean, retryEarly: boolean) => void,
    ) {
      const { label, terminal, retryEarly } = desktopCloseOutcome(event, connected, startupError);
      disconnect(label, terminal, retryEarly);
    },
    retry(established: boolean, terminal: boolean, retryEarly: boolean, retry: number) {
      retryingStartup = retryEarly;
      if (!desktopRetryAllowed({ established, offline, retryEarly, terminal, retry })) {
        finished = true;
        return "stop";
      }
      return offline ? "wait" : "schedule";
    },
    pause() {
      if (finished || offline) return;
      offline = true;
      return { retryEarly: retryingStartup };
    },
    resume(established: boolean) {
      if (finished || !offline) return;
      offline = false;
      return established || retryingStartup ? { retryEarly: retryingStartup } : "open";
    },
  };
}

export function useDesktopStartup() {
  const [preparing, setPreparing] = useState(false);
  const beginStartup = useCallback(() => {
    setPreparing(false);
    return createDesktopStartup(navigator.onLine === false, setPreparing);
  }, []);
  return { preparing, beginStartup };
}
