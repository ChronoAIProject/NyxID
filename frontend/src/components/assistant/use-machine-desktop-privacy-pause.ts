import { useCallback, useRef, useSyncExternalStore } from "react";
import type { DesktopInputError } from "@/lib/machine-desktop";

export type DesktopPrivacyPause =
  | { readonly kind: "uncertain" }
  | {
      readonly kind: "capacity";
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
  const canHandBack = useCallback(() => pauses.get(scope)?.kind !== "uncertain", [scope]);
  const record = useCallback((refusal: DesktopInputError, holdsControl: boolean) => {
    const prior = pauses.get(scope);
    if (refusal.reason === "input_delivery_uncertain") {
      // A failed hand-back may cancel the local grant before its refusal arrives.
      if (prior?.kind !== "uncertain") {
        pauses.set(scope, { kind: "uncertain" });
        notify();
      }
      return true;
    }
    if (!holdsControl || refusal.reason !== "redactor_full") return false;
    if (prior?.kind === "uncertain") return true;
    resuming.current = null;
    pauses.set(scope, {
      kind: "capacity",
      nodePaused: prior?.nodePaused === true || refusal.inputPaused === true,
      textNotInserted: prior?.textNotInserted === true || refusal.textNotInserted === true,
    });
    notify();
    return true;
  }, [scope]);

  const request = useCallback((explicitResume: boolean) => {
    const current = pauses.get(scope);
    if (!current) return true;
    if (current.kind !== "capacity" || !explicitResume || !current.nodePaused) return false;
    resuming.current = scope;
    return true;
  }, [scope]);

  const confirm = useCallback(() => {
    if (resuming.current !== scope) return;
    resuming.current = null;
    if (pauses.get(scope)?.kind !== "capacity") return;
    pauses.delete(scope);
    notify();
  }, [scope]);

  const cancel = useCallback(() => { resuming.current = null; }, []);
  return { pause, blocked, canHandBack, record, request, confirm, cancel, controlBlocked: pause?.kind === "uncertain" };
}
