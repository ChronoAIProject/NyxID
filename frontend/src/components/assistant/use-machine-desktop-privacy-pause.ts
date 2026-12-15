import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { DesktopInputError } from "@/lib/machine-desktop";
import { readControlWait, reduceDelivery, remainingControlSeconds, type ControlWait, type DeliveryHold } from "./machine-desktop-recovery-state";

export type DesktopPrivacyPause = {
  readonly nodePaused: boolean;
  readonly textNotInserted: boolean;
};

const capacities = new Map<string, DesktopPrivacyPause>();
const deliveryHolds = new Map<string, DeliveryHold>();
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
  const pause = useSyncExternalStore(subscribe, () => capacities.get(scope), () => undefined);
  const delivery = useSyncExternalStore(subscribe, () => deliveryHolds.get(scope), () => undefined);
  const blocked = useCallback(() => capacities.has(scope) || deliveryHolds.has(scope), [scope]);
  const canChangeControl = useCallback(() => !deliveryHolds.has(scope), [scope]);
  const observeDelivery = useCallback((event: Parameters<typeof reduceDelivery>[1]) => {
    const prior = deliveryHolds.get(scope);
    const next = reduceDelivery(prior, event);
    if (next === prior) return next;
    resuming.current = null;
    if (next) deliveryHolds.set(scope, next);
    else deliveryHolds.delete(scope);
    notify();
    return next;
  }, [scope]);

  const record = useCallback((refusal: DesktopInputError, holdsControl: boolean) => {
    if (!holdsControl || refusal.reason !== "redactor_full") return false;
    const prior = capacities.get(scope);
    resuming.current = null;
    capacities.set(scope, {
      nodePaused: prior?.nodePaused === true || refusal.inputPaused === true,
      textNotInserted: prior?.textNotInserted === true || refusal.textNotInserted === true,
    });
    notify();
    return true;
  }, [scope]);

  const request = useCallback((explicitResume: boolean) => {
    if (deliveryHolds.has(scope)) return false;
    const current = capacities.get(scope);
    if (!current) return true;
    if (!explicitResume || !current.nodePaused) return false;
    resuming.current = scope;
    return true;
  }, [scope]);

  const confirm = useCallback(() => {
    if (resuming.current !== scope) return;
    resuming.current = null;
    if (!deliveryHolds.has(scope) && capacities.delete(scope)) notify();
  }, [scope]);

  const cancel = useCallback(() => { resuming.current = null; }, []);
  return { pause, delivery, blocked, canChangeControl, observeDelivery, record, request, confirm, cancel };
}

export function useDesktopControlWait() {
  const current = useRef<ControlWait | undefined>(undefined);
  const [wait, setWait] = useState<ControlWait>();
  const [seconds, setSeconds] = useState(0);
  const clearWait = useCallback(() => {
    current.current = undefined;
    setWait(undefined);
    setSeconds(0);
  }, []);
  const updateWait = useCallback((value: unknown, leaseRefusal = false) => {
    const now = performance.now();
    const observed = readControlWait(value, now);
    const next: ControlWait | undefined = leaseRefusal && observed?.kind !== "lease_active"
      ? { kind: "unavailable" }
      : observed;
    if (!next) return;
    current.current = next;
    setWait(next);
    setSeconds(next.kind === "lease_active" ? remainingControlSeconds(next.until, now) : 0);
    return next;
  }, []);
  const waitingForLease = useCallback(() =>
    current.current?.kind === "lease_active" && current.current.until > performance.now(), []);
  useEffect(() => {
    if (wait?.kind !== "lease_active") return;
    const deadline = wait.until;
    const delayUntilNextSecond = (now: number, remaining: number) =>
      Math.max(1, deadline - now - (remaining - 1) * 1_000);
    const tick = () => {
      if (current.current !== wait) return;
      const now = performance.now();
      const remaining = remainingControlSeconds(deadline, now);
      setSeconds(remaining);
      if (remaining > 0) timer = window.setTimeout(tick, delayUntilNextSecond(now, remaining));
    };
    const now = performance.now();
    const remaining = remainingControlSeconds(deadline, now);
    let timer = window.setTimeout(tick, remaining ? delayUntilNextSecond(now, remaining) : 0);
    return () => window.clearTimeout(timer);
  }, [wait]);
  return { wait, seconds, updateWait, clearWait, waitingForLease };
}
