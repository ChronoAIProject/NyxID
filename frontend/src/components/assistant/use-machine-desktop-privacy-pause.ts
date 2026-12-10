import { useCallback, useRef, useSyncExternalStore } from "react";
import type { DesktopInputError } from "@/lib/machine-desktop";

export type DesktopPrivacyPause = {
  readonly nodePaused: boolean;
  readonly textNotInserted: boolean;
};

// Keep metadata across panel remounts in this tab, scoped to the viewer and desktop.
const pauses = new Map<string, DesktopPrivacyPause>();
const listeners = new Set<() => void>();

function notify() {
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useMachineDesktopPrivacyPause(scope: string) {
  const resuming = useRef<string | null>(null);
  const pause = useSyncExternalStore(subscribe, () => pauses.get(scope), () => undefined);
  const blocked = useCallback(() => pauses.has(scope), [scope]);
  const record = useCallback((refusal: DesktopInputError) => {
    if (refusal.reason !== "redactor_full") return false;
    const prior = pauses.get(scope);
    resuming.current = null;
    pauses.set(scope, {
      nodePaused: prior?.nodePaused === true || refusal.inputPaused === true,
      textNotInserted: prior?.textNotInserted === true || refusal.textNotInserted === true,
    });
    notify();
    return true;
  }, [scope]);

  const request = useCallback((explicitResume: boolean) => {
    const current = pauses.get(scope);
    if (!current) return true;
    if (!explicitResume || !current.nodePaused) return false;
    resuming.current = scope;
    return true;
  }, [scope]);

  const confirm = useCallback(() => {
    if (resuming.current !== scope) return;
    resuming.current = null;
    pauses.delete(scope);
    notify();
  }, [scope]);

  const cancel = useCallback(() => { resuming.current = null; }, []);
  return { pause, blocked, record, request, confirm, cancel };
}
